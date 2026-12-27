use crate::{
    git::{self, RepositoryProbeStatus},
    importer::{normalize_repository_url, normalize_rewrite_base},
    models::NodeDefinition,
};
use axum::{
    extract::State,
    http::{header, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    Router,
};
use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use std::{
    collections::HashMap,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};
use tokio::sync::{oneshot, OnceCell, Semaphore};

const RECHECK_INTERVAL: Duration = Duration::from_secs(30);
const CACHE_TTL: Duration = Duration::from_secs(5 * 60);
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
// Bound the number of Git subprocesses a burst of loopback requests can start.
static PROBES: Semaphore = Semaphore::const_new(8);

struct CacheEntry {
    // A successful probe alone does not identify a Git operation. Record
    // when this listener actually routed a read, including cache hits.
    last_redirect: Option<Mutex<Option<DateTime<Utc>>>>,
    checked_at: Instant,
    ttl: Duration,
}

pub type Recheck = Arc<dyn Fn(String, bool) + Send + Sync>;

pub(crate) struct Discovery {
    node: NodeDefinition,
    on_probe_failure: Option<Recheck>,
    last_recheck: Mutex<Option<Instant>>,
    cache: Mutex<HashMap<String, Arc<OnceCell<CacheEntry>>>>,
}

impl Discovery {
    fn new(node: NodeDefinition, on_probe_failure: Option<Recheck>) -> Self {
        Self {
            node,
            on_probe_failure,
            last_recheck: Mutex::default(),
            cache: Mutex::default(),
        }
    }

    fn request_recheck(&self) -> Option<String> {
        let mut last = self.last_recheck.lock();
        if last.is_some_and(|at| at.elapsed() < RECHECK_INTERVAL) {
            return None;
        }
        *last = Some(Instant::now());
        Some(self.node.id.clone())
    }

    pub(crate) fn invalidate(&self, repository: &str) {
        self.cache.lock().remove(repository);
    }

    pub(crate) async fn readable(&self, repository: String, redirect: bool) -> bool {
        // Share one probe per repository. Never hold the cache lock across Git.
        let entry = {
            let mut cache = self.cache.lock();
            if cache
                .get(&repository)
                .and_then(|cell| cell.get())
                .is_none_or(|entry| entry.checked_at.elapsed() >= entry.ttl)
            {
                cache.retain(|_, cell| {
                    cell.get().map_or_else(
                        || Arc::strong_count(cell) > 1,
                        |entry| entry.checked_at.elapsed() < entry.ttl,
                    )
                });
            }
            cache.entry(repository.clone()).or_default().clone()
        };
        let result = entry
            .get_or_try_init(|| async {
                let permit = PROBES.try_acquire()?;
                let node = self.node.clone();
                let probe = tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    git::probe_repository_with_timeout(&node, &repository, PROBE_TIMEOUT)
                })
                .await;
                let transport_failure = matches!(probe, Ok(Err(git::GitFailure::Transport(_))));
                if transport_failure {
                    if let (Some(notify), Some(id)) =
                        (&self.on_probe_failure, self.request_recheck())
                    {
                        notify(id, !redirect);
                    }
                }
                Ok::<_, tokio::sync::TryAcquireError>(CacheEntry {
                    last_redirect: matches!(probe, Ok(Ok(RepositoryProbeStatus::Readable)))
                        .then(|| Mutex::new(None)),
                    checked_at: Instant::now(),
                    ttl: if transport_failure {
                        RECHECK_INTERVAL
                    } else {
                        CACHE_TTL
                    },
                })
            })
            .await;
        if let Ok(CacheEntry {
            last_redirect: Some(at),
            ..
        }) = result
        {
            if redirect {
                *at.lock() = Some(Utc::now());
            }
            return true;
        }
        false
    }
}

fn repository_path(path: &str) -> Option<String> {
    let original = format!("https://github.com/{path}");
    let repository = normalize_repository_url(&original).ok()?;
    // Keep Git's original spelling, but reject paths changed by URL normalization.
    (original == repository || Some(original.as_str()) == repository.strip_suffix(".git"))
        .then_some(repository)
}

fn redirect_to(status: StatusCode, location: String) -> Response {
    (
        status,
        [
            (header::LOCATION, location.as_str()),
            (header::CACHE_CONTROL, "no-store"),
        ],
    )
        .into_response()
}

async fn redirect(State(state): State<Arc<Discovery>>, method: Method, uri: Uri) -> Response {
    let Some(path) = uri.path().strip_prefix('/') else {
        return StatusCode::NOT_FOUND.into_response();
    };
    // Git LFS also expands insteadOf. Its API (including POST /objects/batch)
    // always belongs to GitHub. 307 preserves the method and body on the client.
    if let Some((repo, resource)) = path.split_once("/info/lfs/") {
        if repository_path(repo).is_none()
            || !resource.split('/').all(|part| {
                !matches!(part, "" | "." | "..")
                    && part
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
            })
        {
            return StatusCode::BAD_REQUEST.into_response();
        }
        return redirect_to(
            StatusCode::TEMPORARY_REDIRECT,
            format!(
                "https://github.com{}",
                uri.path_and_query().unwrap().as_str()
            ),
        );
    }
    if method != Method::GET {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let Some(path) = path.strip_suffix("/info/refs") else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(query @ ("service=git-upload-pack" | "service=git-receive-pack")) = uri.query() else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(repository) = repository_path(path) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let base = if query == "service=git-upload-pack" && state.readable(repository, true).await {
        &state.node.rewrite_base
    } else {
        "https://github.com/"
    };
    redirect_to(StatusCode::FOUND, format!("{base}{path}/info/refs?{query}"))
}

// Each listener owns one verified node and its cache. Replacing the listener
// also discards any late probe results for the previous node.
pub struct DiscoveryRouter {
    pub port: u16,
    pub(crate) state: Arc<Discovery>,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl DiscoveryRouter {
    pub fn node(&self) -> &NodeDefinition {
        &self.state.node
    }

    pub fn failed_read(&self, trace: &crate::models::CompletedTrace) -> Option<String> {
        let path = trace
            .effective_url
            .strip_prefix(&format!("http://127.0.0.1:{}/", self.port))?;
        let repository = repository_path(path.strip_suffix('/').unwrap_or(path))?;
        let mut cache = self.state.cache.lock();
        let entry = cache.get(&repository)?.get()?;
        let redirected = (*entry.last_redirect.as_ref()?.lock())?;
        let elapsed = redirected
            .signed_duration_since(trace.occurred_at)
            .to_std()
            .ok()?;
        if elapsed.as_millis() > u128::from(trace.duration_ms) {
            return None;
        }
        // Never send the next Git command back to a cached failed destination.
        cache.remove(&repository);
        self.state.request_recheck()
    }

    pub fn start(node: &NodeDefinition, on_probe_failure: Option<Recheck>) -> Result<Self, String> {
        if !node.enabled || normalize_rewrite_base(&node.rewrite_base)? != node.rewrite_base {
            return Err("自动发现需要有效的 HTTPS 加速节点".into());
        }
        let state = Arc::new(Discovery::new(node.clone(), on_probe_failure));
        Self::listen(state).map_err(|error| format!("无法启动本机自动发现服务：{error}"))
    }

    fn listen(state: Arc<Discovery>) -> std::io::Result<Self> {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let listener = {
            let _guard = runtime.enter();
            tokio::net::TcpListener::from_std(listener)?
        };
        let app = Router::new().fallback(redirect).with_state(state.clone());
        let (stop, stopped) = oneshot::channel();
        let thread = thread::Builder::new()
            .name("gitboost-router".into())
            .spawn(move || {
                runtime.block_on(async {
                    tokio::select! {
                        _ = axum::serve(listener, app) => {},
                        _ = stopped => {},
                    }
                });
                runtime.shutdown_background();
            })?;
        Ok(Self {
            port,
            state,
            stop: Some(stop),
            thread: Some(thread),
        })
    }
}

impl Drop for DiscoveryRouter {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::{blocking::Client, redirect::Policy};
    use std::{
        net::{TcpListener, TcpStream},
        process::Command,
    };

    fn client() -> Client {
        Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(8))
            .build()
            .unwrap()
    }

    #[test]
    fn real_git_caches_exact_positive_and_negative_results() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("org/project.git");
        let git = |args: &[&str]| {
            let status = Command::new("git")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("HOME", dir.path())
                .env("GIT_CONFIG_GLOBAL", dir.path().join("global.gitconfig"))
                .current_dir(&repo)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success());
        };
        std::fs::create_dir_all(&repo).unwrap();
        git(&["init", "-q"]);
        let state = Discovery::new(
            NodeDefinition {
                rewrite_base: url::Url::from_directory_path(dir.path()).unwrap().into(),
                ..NodeDefinition::fastgit()
            },
            None,
        );
        let key = "https://github.com/org/project.git";
        let other = "https://github.com/org/project-private.git";
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let read = |url: &str| rt.block_on(state.readable(url.to_owned(), true));
        // The empty repository has no HEAD. A real commit changes the upstream,
        // but the cached negative answer must hold until expiration.
        assert!(!read(key));
        git(&[
            "-c",
            "user.name=GitBoost",
            "-c",
            "user.email=test@example.org",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "initial",
        ]);
        assert!(!read(key));
        let expire = || {
            let mut cache = state.cache.lock();
            Arc::get_mut(cache.get_mut(key).unwrap())
                .unwrap()
                .get_mut()
                .unwrap()
                .checked_at -= CACHE_TTL;
        };
        expire();
        assert!(rt.block_on(state.readable(key.to_owned(), false)));
        assert!(state.cache.lock()[key]
            .get()
            .unwrap()
            .last_redirect
            .as_ref()
            .unwrap()
            .lock()
            .is_none());
        assert!(read(key));
        std::fs::rename(&repo, dir.path().join("offline")).unwrap();
        assert!(read(key));
        assert!(!read(other));
        expire();
        assert!(!read(key));
    }

    #[test]
    fn real_git_rechecks_only_failed_mirror_redirects_and_drops_the_cached_route() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("org/visible.git");
        std::fs::create_dir_all(&repo).unwrap();
        let git = || {
            let mut cmd = Command::new("git");
            cmd.current_dir(dir.path())
                .env("GIT_CONFIG_GLOBAL", dir.path().join("global"))
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_TERMINAL_PROMPT", "0")
                .env("NO_PROXY", "127.0.0.1");
            cmd
        };
        assert!(git()
            .current_dir(&repo)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success());
        assert!(git()
            .current_dir(&repo)
            .args([
                "-c",
                "user.name=GitBoost",
                "-c",
                "user.email=test@example.org",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "initial"
            ])
            .status()
            .unwrap()
            .success());
        let node = NodeDefinition {
            rewrite_base: url::Url::from_directory_path(dir.path()).unwrap().into(),
            ..NodeDefinition::fastgit()
        };
        let router = DiscoveryRouter::listen(Arc::new(Discovery::new(node.clone(), None))).unwrap();
        let failed = |name: &str| {
            let path = dir.path().join("events.json");
            let output = git()
                .env("GIT_TRACE2_EVENT", &path)
                // Make Git fail on the real 302, without contacting GitHub.
                .args([
                    "-c",
                    "http.followRedirects=false",
                    "ls-remote",
                    &format!("http://127.0.0.1:{}/org/{name}.git", router.port),
                ])
                .output()
                .unwrap();
            assert!(!output.status.success());
            let mut assembler = crate::usage::TraceAssembler::default();
            let trace = std::fs::read(&path)
                .unwrap()
                .split(|b| *b == b'\n')
                .find_map(|line| assembler.ingest(line))
                .expect("real remote-http trace");
            std::fs::remove_file(path).unwrap();
            assert_ne!(trace.exit_code, 0);
            trace
        };
        let failed_direct = failed("visible-private");
        assert_eq!(router.failed_read(&failed_direct), None);
        let failed_mirror = failed("visible");
        assert_eq!(router.failed_read(&failed_mirror), Some(node.id));
        assert_eq!(router.failed_read(&failed_mirror), None);
        assert!(!router
            .state
            .cache
            .lock()
            .contains_key("https://github.com/org/visible.git"));
        assert_eq!(
            router.failed_read(&failed("visible")),
            None,
            "burst must be coalesced"
        );
    }

    #[test]
    fn rejects_untrusted_targets_and_never_probes_writes() {
        // Check immediate socket release in a process that isn't concurrently
        // spawning Git children which can inherit the listening descriptor.
        if crate::core::tests::rerun_with_isolated_git(
            "router::tests::rejects_untrusted_targets_and_never_probes_writes",
            "GITBOOST_ROUTER_CHILD",
        ) {
            return;
        }
        let state = Arc::new(Discovery::new(NodeDefinition::fastgit(), None));
        let router = DiscoveryRouter::listen(state.clone()).unwrap();
        let address = format!("127.0.0.1:{}", router.port);
        let base = format!("http://{address}");
        let client = client();
        for path in [
            "/owner/repo/info/refs?service=git-upload-pack&url=https://example.com",
            "/owner/repo/info/refs?service=other",
            "/owner/repo/sub/info/refs?service=git-upload-pack",
            "/owner//repo/info/refs?service=git-upload-pack",
            "/owner/repo%2Fbad/info/refs?service=git-upload-pack",
            "/owner/repo.git.git/info/refs?service=git-upload-pack",
            "//example.com/repo/info/refs?service=git-upload-pack",
            "/owner/repo/git-upload-pack",
        ] {
            assert!(
                client
                    .get(format!("{base}{path}"))
                    .send()
                    .unwrap()
                    .status()
                    .is_client_error(),
                "{path}"
            );
        }
        for path in [
            "/owner/repo.git/info/lfs/objects/batch",
            "/owner/repo/info/lfs/locks/verify?limit=10",
        ] {
            let response = client
                .post(format!("{base}{path}"))
                .body("{}")
                .send()
                .unwrap();
            assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
            assert_eq!(
                response.headers()[header::LOCATION],
                format!("https://github.com{path}")
            );
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        }
        let path = "/owner/repo/info/refs?service=git-receive-pack";
        let push = client.get(format!("{base}{path}")).send().unwrap();
        assert_eq!(
            push.headers()[header::LOCATION],
            format!("https://github.com{path}")
        );
        assert_eq!(
            client
                .post(format!(
                    "{base}/owner/repo/info/refs?service=git-upload-pack"
                ))
                .send()
                .unwrap()
                .status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
        assert!(state.cache.lock().is_empty());
        drop(router);
        assert!(TcpStream::connect(address).is_err());
    }

    #[test]
    fn slow_mirror_falls_back_after_one_short_probe() {
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        // A bound TCP socket without an accept loop exercises the real timeout.
        let (tx, rx) = std::sync::mpsc::channel();
        let node = NodeDefinition {
            rewrite_base: format!("http://{}/", silent.local_addr().unwrap()),
            ..NodeDefinition::fastgit()
        };
        let router = DiscoveryRouter::listen(Arc::new(Discovery::new(
            node.clone(),
            Some(Arc::new(move |id, _| tx.send(id).unwrap())),
        )))
        .unwrap();
        let path = "/owner/repo/info/refs?service=git-upload-pack";
        let start = Instant::now();
        let response = client()
            .get(format!("http://127.0.0.1:{}{path}", router.port))
            .send()
            .unwrap();
        assert_eq!(
            response.headers()[header::LOCATION],
            format!("https://github.com{path}")
        );
        assert_eq!(rx.try_recv().unwrap(), node.id);
        assert!(start.elapsed() >= PROBE_TIMEOUT && start.elapsed() < Duration::from_secs(6));
    }
}
