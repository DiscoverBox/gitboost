use gitboost::{
    control::{self, Attempt, Outcome, Plan},
    git::{anonymous_git, real_git},
    importer::{normalize_repository_url, normalize_rewrite_base},
    models::NodeDefinition,
};
use std::{
    env,
    ffi::OsString,
    fs,
    io::{self, IsTerminal, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

mod clone_process;
use clone_process::cancelled;

fn main() {
    let status = run().unwrap_or_else(|e| {
        eprintln!("[GitBoost] {e}");
        1
    });
    std::process::exit(if cancelled() { 130 } else { status });
}

fn run() -> Result<i32, String> {
    let mut argv = env::args_os();
    let program = PathBuf::from(argv.next().unwrap_or_default());
    let explicit = !program
        .file_stem()
        .is_some_and(|s| s.eq_ignore_ascii_case("git"));
    let args: Vec<_> = argv.collect();
    let request = env::var_os("GITBOOST_ACTIVE")
        .is_none()
        .then(|| parse(&args))
        .flatten();
    // parse() intentionally treats invalid clone syntax as passthrough. Surface
    // loader failures separately without loading the core for other commands.
    #[cfg(feature = "protected-core")]
    if let Some(error) = gitboost_core::load_error() {
        return Err(error);
    }
    let git = real_git()?;
    let pass = || {
        let mut cmd = Command::new(&git);
        cmd.args(&args).env("GITBOOST_ACTIVE", &git);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            Err(format!("无法执行 Git：{}", cmd.exec()))
        }
        #[cfg(windows)]
        {
            clone_process::handle_interrupts()?;
            cmd.status()
                .map(|s| s.code().unwrap_or(1))
                .map_err(|e| e.to_string())
        }
    };
    let Some(clone) = request else { return pass() };
    let root = match gitboost::desktop::profile_path(env::var_os("GITBOOST_ISOLATED").is_none()) {
        Ok(root) => root,
        Err(_) if !explicit => return pass(),
        Err(error) => return Err(error),
    };
    let Some(conflict) = clone.compatible(&git, &root) else {
        return pass();
    };
    let (socket, plan) =
        match control::request_plan(&root, clone.canonical.clone()) {
            Ok((_, Plan::Passthrough)) => {
                if explicit && !clone.quiet {
                    eprintln!("[GitBoost] 请开启加速和智能重试，当前使用原生 Git。");
                }
                return pass();
            }
            Ok(reply) => reply,
            Err(_) if !explicit => return pass(),
            Err(_) => return Err(
                "请启动 GitBoost 并开启加速和智能重试。若本机路由失效，请在设置中恢复 Git 配置。"
                    .into(),
            ),
        };
    clone_process::handle_interrupts()?;
    let (task, nodes, discovered, direct) = match plan {
        Plan::Passthrough => unreachable!(),
        Plan::Direct { task } => (task, vec![], false, true),
        Plan::Accelerated {
            task,
            nodes,
            discovered,
            allow_direct,
        } => (task, nodes, discovered, allow_direct),
    };
    if nodes.len() > control::MAX_MIRRORS || (nodes.is_empty() && !direct) {
        return Err("无效的克隆计划".into());
    }
    let mut index = 0;
    let mut number = 0;
    loop {
        if cancelled() {
            return Ok(130);
        }
        number += 1;
        let node = nodes.get(index);
        let start = Instant::now();
        let (mut exit, mut outcome) = match clone.attempt(&git, node, conflict) {
            Ok(result) => result,
            Err(e) => {
                eprintln!("[GitBoost] {e}");
                (1, Outcome::Local)
            }
        };
        if cancelled() || exit == 130 {
            exit = 130;
            outcome = Outcome::Cancelled;
        }
        let denied = discovered && outcome == Outcome::Denied;
        index = if denied { nodes.len() } else { index + 1 };
        let finished =
            node.is_none() || (!outcome.retry() && !denied) || (index >= nodes.len() && !direct);
        let proceed = control::report(
            &socket,
            Attempt {
                task: task.clone(),
                number,
                node_id: node.map(|n| n.id.clone()),
                duration_ms: start.elapsed().as_millis() as u64,
                outcome,
                exit_code: exit,
                finished,
            },
        )
        .unwrap_or(false);
        if finished || !proceed || cancelled() {
            return Ok(exit);
        }
        if !clone.quiet {
            let reason = match outcome {
                Outcome::Slow => "持续低速",
                Outcome::Tls => "证书或 TLS 连接失败",
                Outcome::Denied => "匿名访问失败",
                Outcome::Limited => "请求受限",
                _ => "传输中断",
            };
            let next = if index < nodes.len() {
                format!("节点 {}/{}", index + 1, nodes.len())
            } else {
                "GitHub 直连".into()
            };
            eprintln!("[GitBoost] 节点 {number} {reason}，改用{next}，从头下载。");
        }
    }
}

#[derive(Debug, Default)]
struct CloneArgs {
    cwd: PathBuf,
    target: PathBuf,
    original: String,
    canonical: String,
    options: Vec<OsString>,
    branch: Option<String>,
    quiet: bool,
    no_checkout: bool,
    progress: Option<bool>,
}

// Keep opaque paths and argument boundaries. Only the URL and option names need UTF-8.
fn parse(args: &[OsString]) -> Option<CloneArgs> {
    let mut args = args.iter();
    let mut cwd = None;
    loop {
        let arg = args.next()?;
        if arg == "clone" {
            break;
        }
        let path = if arg == "-C" {
            Path::new(args.next()?)
        } else {
            Path::new(arg.to_str()?.strip_prefix("-C")?)
        };
        if !path.as_os_str().is_empty() {
            let dir = cwd
                .unwrap_or(env::current_dir().ok()?)
                .join(path)
                .canonicalize()
                .ok()?;
            if !dir.is_dir() {
                return None;
            }
            cwd = Some(dir);
        }
    }
    let mut c = CloneArgs {
        cwd: cwd.unwrap_or(env::current_dir().ok()?),
        ..Default::default()
    };
    if !c.cwd.is_dir() {
        return None;
    }
    let mut positional = vec![];
    let mut end = false;
    while let Some(arg) = args.next() {
        if end || !arg.as_encoded_bytes().starts_with(b"-") {
            positional.push(arg);
            continue;
        }
        let option = arg.to_str()?;
        match option {
            "--" => {
                end = true;
                continue;
            }
            "--single-branch" | "--no-tags" => (),
            "-q" | "--quiet" => c.quiet = true,
            "-n" | "--no-checkout" => c.no_checkout = true,
            "--progress" | "--no-progress" => c.progress = Some(option == "--progress"),
            "-b" | "--branch" | "--depth" => {
                let value = args.next()?.to_str()?;
                if value.is_empty() {
                    return None;
                }
                if option != "--depth" {
                    c.branch = Some(value.into());
                } else {
                    value.parse::<u32>().ok().filter(|n| *n > 0)?;
                }
                c.options.push(arg.clone());
                c.options.push(value.into());
                continue;
            }
            _ if option.starts_with("--depth=") => {
                option[8..].parse::<u32>().ok().filter(|n| *n > 0)?;
            }
            _ => {
                let branch = option
                    .strip_prefix("--branch=")
                    .or_else(|| option.strip_prefix("-b"))?;
                if branch.is_empty() {
                    return None;
                }
                c.branch = Some(branch.into());
            }
        }
        c.options.push(arg.clone());
    }
    let [url, rest @ ..] = &positional[..] else {
        return None;
    };
    c.original = url.to_str()?.to_owned();
    c.canonical = normalize_repository_url(&c.original).ok()?;
    let bare = c.canonical.strip_suffix(".git")?;
    let input = c.original.strip_suffix('/').unwrap_or(&c.original);
    if input != c.canonical && input != bare {
        return None;
    }
    let name = bare.rsplit('/').next()?;
    if name == "." || name == ".." || name.ends_with('.') {
        return None;
    }
    let dest = match rest {
        [] => PathBuf::from(name),
        [dest] if !dest.is_empty() => PathBuf::from(dest),
        _ => return None,
    };
    let target = c.cwd.join(dest);
    let parent = target.parent()?.canonicalize().ok()?;
    if !parent.is_dir() || target.as_os_str().as_encoded_bytes().ends_with(b"/.") {
        return None;
    }
    let leaf = target.file_name()?;
    if leaf.eq_ignore_ascii_case(".git") {
        return None;
    }
    c.target = parent.join(leaf);
    if !matches!(fs::symlink_metadata(&c.target), Err(e) if e.kind()==io::ErrorKind::NotFound) {
        return None;
    }
    Some(c)
}

fn internal(git: &Path, cwd: &Path) -> Command {
    let mut cmd = Command::new(git);
    cmd.current_dir(cwd)
        .env("GIT_TRACE2_EVENT", "0")
        .env("GITBOOST_ACTIVE", git);
    cmd
}

impl CloneArgs {
    // None means native semantics are required. A conflicting URL rewrite
    // must instead fail closed if the desktop requires a direct connection.
    fn compatible(&self, git: &Path, root: &Path) -> Option<bool> {
        for (key, _) in env::vars_os() {
            let key = key.to_string_lossy().to_ascii_uppercase();
            if matches!(
                key.as_str(),
                "GIT_DIR"
                    | "GIT_WORK_TREE"
                    | "GIT_COMMON_DIR"
                    | "GIT_INDEX_FILE"
                    | "GIT_TEMPLATE_DIR"
                    | "GIT_OBJECT_DIRECTORY"
                    | "GIT_ALTERNATE_OBJECT_DIRECTORIES"
                    | "GIT_CONFIG"
                    | "GIT_CONFIG_PARAMETERS"
                    | "GIT_CONFIG_COUNT"
                    | "GIT_EXEC_PATH"
                    | "GIT_ALLOW_PROTOCOL"
                    | "GIT_PROTOCOL_FROM_USER"
                    | "GIT_SSL_NO_VERIFY"
                    | "GIT_SHALLOW_FILE"
            ) || key.starts_with("GIT_HTTP_")
            {
                return None;
            }
        }
        // clone ignores the enclosing repository's local configuration.
        let pattern = concat!(
            r"^(core\.hookspath|init\.templatedir|clone\..*|remote\.origin\..*|",
            r"http(\..*)?\.(lowspeedlimit|lowspeedtime|version|proxy|sslverify|followredirects)|",
            r"url\..*\.(insteadof|pushinsteadof))$"
        );
        let output = internal(git, &self.cwd)
            .args([
                "config",
                "--includes",
                "--show-origin",
                "--show-scope",
                "-z",
                "--get-regexp",
                pattern,
            ])
            .output()
            .ok()?;
        if output.status.code() == Some(1) {
            return Some(false);
        }
        if !output.status.success() {
            return None;
        }
        let managed = root.join("gitboost.gitconfig").canonicalize().ok();
        let mut fields = std::str::from_utf8(&output.stdout)
            .ok()?
            .split_terminator('\0');
        let mut conflict = false;
        while let Some(scope) = fields.next() {
            let source = fields.next()?;
            let entry = fields.next()?;
            if matches!(scope, "local" | "worktree") {
                continue;
            }
            let (key, value) = entry.split_once('\n')?;
            if !key.starts_with("url.") {
                return None;
            }
            if self.canonical.starts_with(value) || self.original.starts_with(value) {
                let file = source
                    .strip_prefix("file:")
                    .and_then(|s| Path::new(s).canonicalize().ok());
                conflict |= managed.is_none() || file != managed;
            }
        }
        Some(conflict)
    }

    fn attempt(
        &self,
        git: &Path,
        node: Option<&NodeDefinition>,
        conflict: bool,
    ) -> Result<(i32, Outcome), String> {
        if conflict {
            return Err(
                "存在自定义 Git URL 重写，无法保证安全路由。请检查 insteadOf 和 pushInsteadOf。"
                    .into(),
            );
        }
        let parent = self.target.parent().unwrap();
        let dir = tempfile::Builder::new()
            .prefix(".gitboost-")
            .tempdir_in(parent)
            .map_err(|e| format!("无法创建克隆目录：{e}"))?;
        let name = self.target.file_name().unwrap();
        let repo = dir.path().join(name);
        let url = &self.canonical;
        let expected = if let Some(node) = node {
            let base = normalize_rewrite_base(&node.rewrite_base)?;
            format!("{base}{}", url.strip_prefix("https://github.com/").unwrap())
        } else {
            url.clone()
        };
        let command = || {
            let mut cmd = internal(git, dir.path());
            if node.is_some() {
                anonymous_git(&mut cmd, dir.path());
                cmd.args([
                    "-c",
                    "http.lowSpeedLimit=51200",
                    "-c",
                    "http.lowSpeedTime=30",
                    "-c",
                    "http.sslVerify=true",
                ]);
            }
            cmd.env("GIT_CEILING_DIRECTORIES", parent);
            cmd.arg("-c").arg(format!("url.{expected}.insteadOf={url}"));
            cmd
        };
        let actual = command()
            .args(["ls-remote", "--get-url", url])
            .output()
            .map_err(|e| e.to_string())?;
        if !actual.status.success()
            || !(actual.stdout == format!("{expected}\n").as_bytes()
                || actual.stdout == format!("{expected}\r\n").as_bytes())
        {
            return Err("Git URL 展开结果与计划不符，请检查 Git 配置。".into());
        }
        let mut cmd = command();
        cmd.args(["clone", "--no-checkout"]).args(&self.options);
        if self.progress.is_none() && !self.quiet && io::stderr().is_terminal() {
            cmd.arg("--progress");
        }
        cmd.arg("--").arg(url).arg(name);
        let (exit, tail) = match stream(&mut cmd) {
            Ok(output) => output,
            // Never race a process tree whose termination could not be confirmed.
            Err(error) => {
                return Err(format!(
                    "{error}。确认 Git 已退出后请检查 {}",
                    dir.keep().display()
                ))
            }
        };
        let result = if cancelled() {
            Ok((130, Outcome::Cancelled))
        } else if exit != 0 {
            Ok((
                exit,
                if node.is_some() {
                    classify(&tail)
                } else {
                    Outcome::Unknown
                },
            ))
        } else {
            self.finish_clone(git, &repo)
        };
        let path = dir.keep();
        for n in 0..5 {
            match fs::remove_dir_all(&path) {
                Ok(()) => break,
                Err(e) if e.kind() == io::ErrorKind::NotFound => break,
                Err(e) if n == 4 => return Err(format!("请手动清理 {}：{e}", path.display())),
                Err(_) => std::thread::sleep(Duration::from_millis(100)),
            }
        }
        result
    }

    // No error after the download can cause a second clone.
    fn finish_clone(&self, git: &Path, repo: &Path) -> Result<(i32, Outcome), String> {
        let populated = self.verify(git, repo)?;
        if cancelled() {
            return Ok((130, Outcome::Cancelled));
        }
        clone_process::publish(repo, &self.target)
            .map_err(|e| format!("无法移入 {}，请确认目标不存在：{e}", self.target.display()))?;
        if populated && !self.no_checkout {
            let mut cmd = internal(git, &self.target);
            cmd.arg("checkout");
            if self.quiet {
                cmd.arg("--quiet");
            }
            if let Some(show) = self.progress {
                cmd.arg(if show { "--progress" } else { "--no-progress" });
            }
            let exit = stream(&mut cmd).map(|(exit, _)| exit).unwrap_or_else(|e| {
                eprintln!("{e}");
                1
            });
            if exit != 0 || cancelled() {
                eprintln!("[GitBoost] 已保留仓库 {}，检出未完成。请排查磁盘、权限或 Git LFS 后在该目录运行 git checkout。",self.target.display());
                return Ok((exit, Outcome::Local));
            }
        }
        Ok((0, Outcome::Success))
    }

    fn verify(&self, git: &Path, repo: &Path) -> Result<bool, String> {
        let check = |args: &[&str]| -> Result<String, String> {
            let output = internal(git, repo)
                .args(args)
                .output()
                .map_err(|e| e.to_string())?;
            if !output.status.success() {
                return Err("克隆后仓库验证失败".into());
            }
            Ok(String::from_utf8_lossy(&output.stdout)
                .trim_end_matches(['\r', '\n'])
                .into())
        };
        check(&[
            "config",
            "--local",
            "--replace-all",
            "remote.origin.url",
            &self.original,
        ])?;
        let stored = check(&["config", "--local", "--get", "remote.origin.url"])?;
        let fetch = check(&["remote", "get-url", "--all", "origin"])?;
        let push = check(&["remote", "get-url", "--push", "--all", "origin"])?;
        if stored != self.original
            || push != self.original
            || fetch.contains('\n')
            || !(fetch == stored
                || fetch.starts_with("https://")
                || fetch.starts_with("http://127.0.0.1:"))
        {
            return Err("origin 的存储、读取或推送地址异常，请检查 Git URL 重写。".into());
        }
        let shallow = check(&["rev-parse", "--is-shallow-repository"])?;
        if (shallow == "true") != repo.join(".git/shallow").is_file() {
            return Err("浅克隆状态不一致".into());
        }
        if check(&["for-each-ref", "--count=1"])?.is_empty() {
            return Ok(false);
        }
        let head = check(&["rev-parse", "--verify", "HEAD^{commit}"])?;
        if let Some(branch) = &self.branch {
            let reference = check(&["symbolic-ref", "-q", "HEAD"]);
            if reference.as_deref() != Ok(&format!("refs/heads/{branch}"))
                && check(&[
                    "rev-parse",
                    "--verify",
                    &format!("refs/tags/{branch}^{{commit}}"),
                ])? != head
            {
                return Err("克隆后分支与指定分支不符".into());
            }
        }
        Ok(true)
    }
}

fn stream(cmd: &mut Command) -> Result<(i32, Vec<u8>), String> {
    const LIMIT: usize = 16 * 1024;
    if cancelled() {
        return Ok((130, vec![]));
    }
    let mut child = clone_process::spawn(cmd.stderr(Stdio::piped()))
        .map_err(|e| format!("无法启动 Git：{e}"))?;
    let mut pipe = child.process.stderr.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut tail = Vec::with_capacity(LIMIT);
        let mut buf = [0; 4096];
        while let Ok(n) = pipe.read(&mut buf) {
            if n == 0 {
                break;
            }
            let _ = io::stderr().write_all(&buf[..n]);
            let remove = (tail.len() + n).saturating_sub(LIMIT);
            tail.drain(..remove);
            tail.extend_from_slice(&buf[..n]);
        }
        tail
    });
    let exit = child.wait().map_err(|e| e.to_string())?;
    Ok((exit, reader.join().unwrap_or_default()))
}

fn classify(tail: &[u8]) -> Outcome {
    let text = String::from_utf8_lossy(tail).to_ascii_lowercase();
    let mut outcome = Outcome::Unknown;
    for line in text.split(['\r', '\n']) {
        if line.starts_with("fatal: could not read username for '")
            || line.starts_with("fatal: authentication failed for '")
            || (line.starts_with("fatal: repository '") && line.ends_with("' not found"))
        {
            return Outcome::Denied;
        }
        if ((line.starts_with("fatal: ") || line.starts_with("error: "))
            && (line.contains("no space left on device")
                || line.contains("permission denied")
                || line.contains("disk quota exceeded")))
            || line.starts_with("fatal: remote branch ")
            || line.starts_with("fatal: unable to create ")
            || line.starts_with("fatal: cannot create ")
            || line.starts_with("error: unable to write ")
            || line.starts_with("fatal: write error:")
        {
            return Outcome::Local;
        }
        let reason = if let Some(s) = line
            .strip_prefix("fatal: unable to access '")
            .and_then(|s| s.split_once("': ").map(|(_, r)| r))
        {
            s
        } else if let Some(s) = line.strip_prefix("error: rpc failed; ") {
            s
        } else if matches!(
            line,
            "fatal: early eof"
                | "fatal: the remote end hung up unexpectedly"
                | "fetch-pack: unexpected disconnect while reading sideband packet"
        ) {
            if outcome == Outcome::Unknown {
                outcome = Outcome::Transport
            }
            continue;
        } else {
            continue;
        };
        let code = reason
            .strip_prefix("the requested url returned error: ")
            .or_else(|| reason.strip_prefix("http "))
            .and_then(|s| s.split_whitespace().next());
        match code {
            Some("401" | "403" | "404") => return Outcome::Denied,
            Some("429") => return Outcome::Limited,
            Some("502" | "503" | "504") => outcome = Outcome::Transport,
            Some(_) => return Outcome::Unknown,
            None if reason.contains("operation too slow") => return Outcome::Slow,
            None if [
                "ssl certificate",
                "tls",
                "ssl connect",
                "certificate verify",
                "ssl peer",
                "schannel:",
                "ssl_error",
                "curl 60 ",
            ]
            .iter()
            .any(|p| reason.contains(p)) =>
            {
                outcome = Outcome::Tls
            }
            None if [
                "timed out",
                "timeout was reached",
                "could not resolve host",
                "failed to connect",
                "connection reset",
                "connection refused",
                "empty reply from server",
                "transfer closed",
                "recv failure",
                "send failure",
                "curl 18 ",
                "curl 28 ",
                "curl 56 ",
                "curl 92 ",
            ]
            .iter()
            .any(|p| reason.contains(p)) =>
            {
                outcome = Outcome::Transport
            }
            _ => (),
        }
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    const URL: &str = "https://github.com/org/project.git";
    fn parsed(args: &[&str]) -> Option<CloneArgs> {
        parse(&args.iter().map(OsString::from).collect::<Vec<_>>())
    }

    #[test]
    fn exact_clone_grammar_and_paths() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        let c = parsed(&[
            "-C",
            cwd,
            "-Csub",
            "clone",
            "--depth",
            "2",
            "-bmain",
            "--no-tags",
            "--single-branch",
            "--progress",
            "--no-checkout",
            "--",
            "https://github.com/org/project/",
            "中文 目录",
        ])
        .unwrap();
        assert_eq!(c.canonical, URL);
        assert_eq!(c.original, "https://github.com/org/project/");
        assert!(c.no_checkout && c.progress == Some(true));
        assert_eq!(
            c.target,
            dir.path().canonicalize().unwrap().join("sub/中文 目录")
        );
        assert_eq!(c.branch.as_deref(), Some("main"));
        for args in [
            vec!["clone", "--mirror", URL],
            vec!["fetch", URL],
            vec!["pull"],
            vec!["status"],
            vec!["-c", "test.foo=1", "clone", URL],
            vec!["clone", "-c", "k=v", URL],
            vec!["clone", "--recurse-submodules", URL],
            vec!["clone", "--filter=blob:none", URL],
            vec!["-C", cwd, "clone", URL, "sub"],
            vec!["clone", URL, "."],
            vec!["-C", cwd, "clone", URL, "missing/foo"],
            vec!["-C", cwd, "-C", "missing", "-C", cwd, "clone", URL],
        ] {
            assert!(parsed(&args).is_none(), "{args:?}")
        }
        for url in [
            "org/project",
            "https://user@github.com/org/repo",
            "https://github.com/o//a",
            "https://github.com/o/r?foo",
            "https://github.com/o/r#x",
            "https://github.com/o/a/../b",
            "https://github.com/org/repo.git.git",
            "git@github.com:org/repo",
        ] {
            assert!(parsed(&["clone", url]).is_none(), "{url}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("absent", dir.path().join("link")).unwrap();
            assert!(parsed(&["-C", cwd, "clone", URL, "link"]).is_none());
        }
    }

    #[test]
    fn only_trusted_transport_diagnostics_can_retry() {
        for (message,outcome) in [
            ("error: RPC failed; curl 28 Operation too slow. Less than 51200 bytes/sec transferred the last 30 seconds", Outcome::Slow),
            ("fatal: unable to access 'https://host/a': Connection timed out", Outcome::Transport),
            ("fatal: unable to access 'https://host/a': Could not resolve host: host",Outcome::Transport),
            ("fatal: unable to access 'https://host/a': SSL certificate problem: unknown CA",Outcome::Tls),
            ("error: RPC failed; HTTP 429 curl 22",Outcome::Limited),
            ("error: RPC failed; HTTP 504 curl 22",Outcome::Transport),
            ("fatal: unable to access 'https://host/a': The requested URL returned error: 401",Outcome::Denied),
            ("fatal: unable to access 'https://host/a': The requested URL returned error: 500",Outcome::Unknown),
            ("remote: error: RPC failed; curl 28 Operation too slow",Outcome::Unknown),
            ("fatal: unable to access 'https://host/timeout-TLS': unknown",Outcome::Unknown),
            ("fatal: Remote branch timeout not found in upstream origin",Outcome::Local),
            ("fatal: write error: No space left on device\nfatal: early EOF",Outcome::Local),
        ] {assert_eq!(classify(message.as_bytes()),outcome,"{message}")}
    }

    #[test]
    fn cannot_publish_over_an_empty_directory() {
        let temp = tempfile::tempdir().unwrap();
        let a = temp.path().join("a");
        let b = temp.path().join("b");
        fs::create_dir(&a).unwrap();
        fs::create_dir(&b).unwrap();
        fs::write(a.join("keep"), "test").unwrap();
        assert!(clone_process::publish(&a, &b).is_err());
        assert!(a.join("keep").is_file());
        assert_eq!(b.read_dir().unwrap().count(), 0);
    }

    #[cfg(windows)]
    #[test]
    fn windows_managed_clone_preserves_repo_while_locked() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let git = real_git().unwrap();
        for args in [
            &["init", "--bare", "-q", "source"][..],
            &["clone", "--no-checkout", "-q", "source", "临时 目录"],
        ] {
            let mut cmd = internal(&git, root);
            anonymous_git(&mut cmd, root);
            assert_eq!(stream(cmd.args(args)).unwrap().0, 0);
        }

        let repo = root.join("临时 目录");
        let target = root.join("project");
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(&repo)
            .unwrap();
        assert!(clone_process::publish(&repo, &target).is_err());
        assert!(!target.exists());
        drop(lock);
        clone_process::publish(&repo, &target).unwrap();
        assert!(target.join(".git/HEAD").is_file());
        assert!(!repo.exists());
    }
}
