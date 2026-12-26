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
use parking_lot::Mutex;
use std::{
    collections::HashMap,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};
use tokio::sync::{oneshot, OnceCell, Semaphore};

const CACHE_TTL: Duration = Duration::from_secs(5 * 60);
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
// Bound the number of Git subprocesses a burst of loopback requests can start.
static PROBES: Semaphore = Semaphore::const_new(8);

struct CacheEntry {
    readable: bool,
    checked_at: Instant,
}

struct Discovery {
    node: NodeDefinition,
    cache: Mutex<HashMap<String, Arc<OnceCell<CacheEntry>>>>,
}

impl Discovery {
    async fn readable(&self, repository: String) -> bool {
        // Concurrent fetches for one repository share a probe. Other repositories
        // never wait on this lock while Git is running.
        let entry = {
            let mut cache = self.cache.lock();
            if let Some(entry) = cache.get(&repository).and_then(|cell| cell.get()) {
                if entry.checked_at.elapsed() < CACHE_TTL {
                    return entry.readable;
                }
            }
            cache.retain(|_, cell| {
                cell.get().map_or_else(
                    || Arc::strong_count(cell) > 1,
                    |entry| entry.checked_at.elapsed() < CACHE_TTL,
                )
            });
            cache.entry(repository.clone()).or_default().clone()
        };
        entry
            .get_or_try_init(|| async {
                let permit = PROBES.try_acquire()?;
                let node = self.node.clone();
                let readable = tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    matches!(
                        git::probe_repository_with_timeout(&node, &repository, PROBE_TIMEOUT),
                        Ok(RepositoryProbeStatus::Readable)
                    )
                })
                .await
                .unwrap_or(false);
                Ok::<_, tokio::sync::TryAcquireError>(CacheEntry {
                    readable,
                    checked_at: Instant::now(),
                })
            })
            .await
            .is_ok_and(|entry| entry.readable)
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
    let base = if query == "service=git-upload-pack" && state.readable(repository).await {
        &state.node.rewrite_base
    } else {
        "https://github.com/"
    };
    redirect_to(StatusCode::FOUND, format!("{base}{path}/info/refs?{query}"))
}

// Each listener owns one verified node and its cache. Replacing the listener
// also discards any late probe results for the previous node.
#[derive(Debug)]
pub struct DiscoveryRouter {
    pub port: u16,
    pub rewrite_base: String,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl DiscoveryRouter {
    pub fn start(node: &NodeDefinition) -> Result<Self, String> {
        if !node.enabled || normalize_rewrite_base(&node.rewrite_base)? != node.rewrite_base {
            return Err("自动发现需要有效的 HTTPS 加速节点".into());
        }
        let state = Arc::new(Discovery {
            node: node.clone(),
            cache: Mutex::default(),
        });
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
        let rewrite_base = state.node.rewrite_base.clone();
        let app = Router::new().fallback(redirect).with_state(state);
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
            rewrite_base,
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
        let state = Discovery {
            node: NodeDefinition {
                rewrite_base: url::Url::from_directory_path(dir.path()).unwrap().into(),
                ..NodeDefinition::fastgit()
            },
            cache: Mutex::default(),
        };
        let key = "https://github.com/org/project.git";
        let other = "https://github.com/org/project-private.git";
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let read = |url: &str| rt.block_on(state.readable(url.to_owned()));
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
        assert!(read(key));
        std::fs::rename(&repo, dir.path().join("offline")).unwrap();
        assert!(read(key));
        assert!(!read(other));
        expire();
        assert!(!read(key));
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
        let state = Arc::new(Discovery {
            node: NodeDefinition::fastgit(),
            cache: Mutex::default(),
        });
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
        let router = DiscoveryRouter::listen(Arc::new(Discovery {
            node: NodeDefinition {
                rewrite_base: format!("http://{}/", silent.local_addr().unwrap()),
                ..NodeDefinition::fastgit()
            },
            cache: Mutex::default(),
        }))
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
        assert!(start.elapsed() >= PROBE_TIMEOUT && start.elapsed() < Duration::from_secs(6));
    }
}
