use crate::models::CompletedTrace;
use crate::{core::FailoverOutcome, desktop::Desktop};
use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use serde::Deserialize;
use socket2::{Domain, SockAddr, Socket, Type};
use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader},
    path::Path,
    sync::Arc,
};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

#[derive(Debug, Deserialize)]
struct TraceEnvelope {
    event: String,
    sid: String,
    time: Option<DateTime<Utc>>,
    argv: Option<Vec<String>>,
    name: Option<String>,
    child_class: Option<String>,
    code: Option<i32>,
    t_abs: Option<f64>,
}

#[derive(Debug)]
struct PendingTrace {
    occurred_at: DateTime<Utc>,
    command: String,
    original_url: Option<String>,
    effective_url: Option<String>,
}

#[derive(Default)]
pub(crate) struct TraceAssembler {
    pending: HashMap<String, PendingTrace>,
}

impl TraceAssembler {
    pub(crate) fn ingest(&mut self, bytes: &[u8]) -> Option<CompletedTrace> {
        let event: TraceEnvelope = serde_json::from_slice(bytes).ok()?;
        let root = event.sid.split('/').next()?.to_string();
        let is_root = root == event.sid;
        match event.event.as_str() {
            "start" if is_root => {
                let argv = event.argv.unwrap_or_default();
                let original_url = argv.iter().find(|arg| looks_like_https(arg)).cloned();
                self.pending.insert(
                    root,
                    PendingTrace {
                        occurred_at: event.time.unwrap_or_else(Utc::now),
                        command: command_from_argv(&argv),
                        original_url,
                        effective_url: None,
                    },
                );
            }
            "cmd_name" if is_root => {
                if let (Some(pending), Some(name)) = (self.pending.get_mut(&root), event.name) {
                    pending.command = name;
                }
            }
            "child_start"
                if matches!(
                    event.child_class.as_deref(),
                    Some("remote-https" | "remote-http")
                ) =>
            {
                if let (Some(pending), Some(argv)) = (self.pending.get_mut(&root), event.argv) {
                    pending.effective_url = argv.into_iter().last().filter(|arg| {
                        looks_like_https(arg) || arg.starts_with("http://127.0.0.1:")
                    });
                }
            }
            "exit" if is_root => {
                let pending = self.pending.remove(&root)?;
                let effective_url = pending.effective_url?;
                return Some(CompletedTrace {
                    occurred_at: pending.occurred_at,
                    command: pending.command,
                    original_url: pending.original_url,
                    effective_url,
                    exit_code: event.code.unwrap_or(-1),
                    duration_ms: (event.t_abs.unwrap_or_default() * 1000.0).round() as u64,
                });
            }
            _ => {}
        }
        None
    }
}

fn looks_like_https(value: &str) -> bool {
    value.starts_with("https://")
}

fn command_from_argv(argv: &[String]) -> String {
    argv.iter()
        .skip(1)
        .find(|arg| !arg.starts_with('-'))
        .cloned()
        .unwrap_or_else(|| "git".into())
}

pub(crate) fn bind_listener(path: &Path) -> std::io::Result<Socket> {
    let listener = Socket::new(Domain::UNIX, Type::STREAM, None)?;
    listener.bind(&SockAddr::unix(path)?)?;
    listener.listen(128)?;
    Ok(listener)
}

pub const TRACE_SOCKET: &str = "trace2.sock";

// Older desktop builds have no profile lock. Never unlink their live listener.
pub fn prepare_socket(socket_path: &Path) -> Result<(), String> {
    if socket_path.exists() {
        let address = SockAddr::unix(socket_path).map_err(|e| e.to_string())?;
        let probe = Socket::new(Domain::UNIX, Type::STREAM, None).map_err(|e| e.to_string())?;
        match probe.connect(&address) {
            Ok(()) => return Err("Trace2 监听已被占用，请先退出另一个 GitBoost 实例".into()),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
                ) =>
            {
                let meta = fs::symlink_metadata(socket_path).map_err(|e| e.to_string())?;
                #[cfg(unix)]
                let is_socket = {
                    use std::os::unix::fs::FileTypeExt;
                    meta.file_type().is_socket()
                };
                #[cfg(windows)]
                let is_socket = {
                    use std::os::windows::fs::MetadataExt;
                    // AF_UNIX sockets are reparse points, never plain files or symlinks.
                    meta.file_attributes() & 0x400 != 0 && !meta.is_symlink()
                };
                if !is_socket {
                    return Err("Trace2 路径已被其他文件占用".into());
                }
                fs::remove_file(socket_path).map_err(|e| e.to_string())?;
            }
            Err(e) => return Err(format!("无法检查 Trace2 监听状态：{e}")),
        }
    }
    Ok(())
}

pub fn start_listener(app: impl Desktop) -> Result<(), String> {
    let socket_path = app.core().trace_socket_path();
    let listener = bind_listener(&socket_path).map_err(|e| format!("Trace2 监听失败：{e}"))?;
    #[cfg(unix)]
    fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600))
        .map_err(|e| e.to_string())?;
    app.core().set_usage_listening(true);
    std::thread::spawn(move || {
        let assembler = Arc::new(Mutex::new(TraceAssembler::default()));
        loop {
            let (stream, _) = match listener.accept() {
                Ok(connection) => connection,
                Err(error) => {
                    app.core()
                        .usage_listener_failed(&format!("Trace2 socket accept failed: {error}"));
                    break;
                }
            };
            let connection_app = app.clone();
            let connection_assembler = Arc::clone(&assembler);
            std::thread::spawn(move || {
                for line in BufReader::new(stream).split(b'\n') {
                    match line {
                        Ok(line) if !line.is_empty() => {
                            let completed = connection_assembler.lock().ingest(&line);
                            if let Some(completed) = completed {
                                match connection_app.core().observe_git_operation(completed) {
                                    Ok(Some(node_id)) => {
                                        connection_app.usage_changed();
                                        start_failed_node_recheck(connection_app.clone(), node_id)
                                    }
                                    Ok(None) => connection_app.usage_changed(),
                                    Err(error) => connection_app.core().usage_connection_failed(
                                        &format!("Git operation observation failed: {error}"),
                                    ),
                                }
                            }
                        }
                        Ok(_) => {}
                        Err(error) => {
                            connection_app.core().usage_connection_failed(&format!(
                                "Trace2 socket read failed: {error}"
                            ));
                        }
                    }
                }
            });
        }
        app.core().set_usage_listening(false);
        app.usage_changed();
        let _ = fs::remove_file(&socket_path);
    });
    Ok(())
}

pub fn start_failed_node_recheck(app: impl Desktop, node_id: String) {
    start_recheck(app, node_id, false);
}

pub fn start_recheck(app: impl Desktop, node_id: String, smart: bool) {
    std::thread::spawn(move || {
        let result = app.core().recheck(&node_id, smart);
        match result {
            Ok(FailoverOutcome::Skipped) => {}
            Ok(outcome) => {
                if let Ok(snapshot) = app.core().snapshot() {
                    app.snapshot_updated(snapshot);
                }
                if smart {
                    return;
                }
                match outcome {
                    FailoverOutcome::Switched { from, to } => {
                        app.error(format!(
                            "线路 {from} 检测失败，已切换到 {to}。请重新执行刚才的 Git 命令。"
                        ));
                    }
                    FailoverOutcome::FellBackToDirect { from } => {
                        app.error(
                            format!("线路 {from} 检测失败，暂无其他可用线路，已恢复 GitHub 直连。请重新执行刚才的 Git 命令。"),
                        );
                    }
                    FailoverOutcome::Unconfirmed => {}
                    FailoverOutcome::Skipped => unreachable!(),
                }
            }
            Err(error) => {
                app.core()
                    .usage_connection_failed(&format!("automatic failover recheck failed: {error}"));
                if let Some(core_error) = gitboost_core::load_error() {
                    app.error(core_error);
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::TEST_REPOSITORY;

    #[cfg(unix)]
    #[test]
    fn cleanup_only_removes_abandoned_trace_sockets() {
        // Concurrent Git processes can briefly inherit a socket during fork.
        if crate::core::tests::rerun_with_isolated_git(
            "usage::tests::cleanup_only_removes_abandoned_trace_sockets",
            "GITBOOST_TRACE_SOCKET_CHILD",
        ) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(TRACE_SOCKET);
        let listener = bind_listener(&path).unwrap();
        assert!(prepare_socket(&path).is_err());
        drop(listener);
        prepare_socket(&path).unwrap();
        assert!(!path.exists());
        fs::write(&path, b"keep").unwrap();
        assert!(prepare_socket(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"keep");
    }

    #[test]
    fn assembles_remote_operation_without_retaining_raw_argv() {
        let mut assembler = TraceAssembler::default();
        assert!(assembler.ingest(br#"{"event":"start","sid":"root","time":"2026-08-12T07:22:37Z","argv":["git","clone","https://github.com/octocat/Hello-World.git"]}"#).is_none());
        assert!(assembler.ingest(br#"{"event":"child_start","sid":"root/child","child_class":"remote-https","argv":["git","remote-https","https://github.com/octocat/Hello-World.git","https://fastgit.cc/https://github.com/octocat/Hello-World.git"]}"#).is_none());
        let event = assembler
            .ingest(br#"{"event":"exit","sid":"root","code":0,"t_abs":1.234}"#)
            .unwrap();
        assert_eq!(event.command, "clone");
        assert_eq!(
            event.effective_url,
            "https://fastgit.cc/https://github.com/octocat/Hello-World.git"
        );
        assert_eq!(event.duration_ms, 1234);
    }

    #[test]
    fn real_git_failure_produces_a_completed_remote_trace() {
        let directory = tempfile::tempdir().unwrap();
        let trace_path = directory.path().join("trace.json");
        let rewrite_base = "https://127.0.0.1:1/https://github.com/";
        let rewrite = format!("url.{rewrite_base}.insteadOf=https://github.com/");
        let output = std::process::Command::new("git")
            .args(["-c", &rewrite, "ls-remote", TEST_REPOSITORY, "HEAD"])
            .env("GIT_TRACE2_EVENT", &trace_path)
            .output()
            .unwrap();
        assert!(!output.status.success());

        let mut assembler = TraceAssembler::default();
        let completed = fs::read(&trace_path)
            .unwrap()
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .filter_map(|line| assembler.ingest(line))
            .next()
            .expect("real Git must emit a completed remote trace");

        assert_eq!(completed.command, "ls-remote");
        assert!(completed.effective_url.starts_with(rewrite_base));
        assert_ne!(completed.exit_code, 0);
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn real_git_trace_is_read_while_another_connection_remains_open() {
        use std::{process::Stdio, time::Duration};
        use wait_timeout::ChildExt;

        let directory = tempfile::tempdir().unwrap();
        let core = crate::core::AppCore::new(directory.path().join("app-data")).unwrap();
        let app = crate::desktop::tests::TestDesktop(core.into(), Default::default());
        start_listener(app.clone()).unwrap();
        assert!(start_listener(app).is_err());

        let socket_path = directory.path().join("app-data/trace2.sock");
        assert!(prepare_socket(&socket_path).is_err());
        for _ in 0..100 {
            if socket_path.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(socket_path.exists(), "Trace2 listener did not start");

        let blocker = Socket::new(Domain::UNIX, Type::STREAM, None).unwrap();
        blocker
            .connect(&SockAddr::unix(&socket_path).unwrap())
            .unwrap();

        let global_config = directory.path().join("global.gitconfig");
        let mut config = String::new();
        for index in 0..4_000 {
            config.push_str(&format!(
                "[test \"entry-{index}\"]\n\tvalue = trace-payload-{index}\n"
            ));
        }
        fs::write(&global_config, config).unwrap();

        let trace_target = format!("af_unix:stream:{}", socket_path.display());
        let mut git = std::process::Command::new("git")
            .arg("version")
            .current_dir(directory.path())
            .env("GIT_CONFIG_GLOBAL", &global_config)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TRACE2_EVENT", trace_target)
            .env("GIT_TRACE2_CONFIG_PARAMS", "*")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();

        let status = match git.wait_timeout(Duration::from_secs(5)).unwrap() {
            Some(status) => status,
            None => {
                let _ = git.kill();
                let _ = git.wait();
                panic!("real Git blocked while another Trace2 connection remained open");
            }
        };
        assert!(status.success());
        drop(blocker);
    }
}
