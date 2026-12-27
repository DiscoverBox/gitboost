use crate::models::{
    HealthSummary, NodeDefinition, NodeStatus, RouteEntry, RouteScope, Settings, TEST_REPOSITORY,
};
use chrono::Utc;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};
use url::Url;
use wait_timeout::ChildExt;

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

const COMMAND_TIMEOUT: Duration = Duration::from_secs(18);
const SLOW_THRESHOLD_MS: u64 = 2_500;
#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Copy)]
enum GitEnvironment {
    User,
    AnonymousProbe,
}

pub fn git_version() -> Option<String> {
    run_git(["--version"], None, Duration::from_secs(5))
        .ok()
        .and_then(|output| {
            output
                .status
                .success()
                .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        })
}

pub fn git_path() -> Option<String> {
    real_git().ok()?.into_os_string().into_string().ok()
}

#[cfg(unix)]
fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    matches!((a.metadata(), b.metadata()), (Ok(x), Ok(y)) if x.dev() == y.dev() && x.ino() == y.ino())
}

#[cfg(windows)]
fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };
    fn id(path: &Path) -> Option<(u32, u32, u32)> {
        let file = fs::File::open(path).ok()?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // The handle stays open for the entire call.
        (unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } != 0).then_some((
            info.dwVolumeSerialNumber,
            info.nFileIndexHigh,
            info.nFileIndexLow,
        ))
    }
    id(a).is_some_and(|file| Some(file) == id(b))
}

pub fn real_git() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    // A renamed copy mistakenly selected as Git must not bounce between PATH entries.
    if std::env::var_os("GITBOOST_ACTIVE").is_some_and(|path| same_file(Path::new(&path), &exe)) {
        return Err("命令路径指回 GitBoost，请检查 PATH 中的系统 Git。".into());
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(if cfg!(windows) { "git.exe" } else { "git" });
        let Ok(path) = candidate.canonicalize() else {
            continue;
        };
        if !path.is_file() || same_file(&path, &exe) {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if !path
                .metadata()
                .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
                || path.ends_with("gitboost-cli")
                || path.ends_with("Contents/MacOS/GitBoost")
            {
                continue;
            }
        }
        #[cfg(windows)]
        {
            let lower = path.to_string_lossy().to_ascii_lowercase();
            if lower.ends_with(r"\wrapper\git.exe")
                || lower.ends_with(r"\gitboost.exe")
                || lower.ends_with(r"\gitboost-cli.exe")
            {
                continue;
            }
        }
        return Ok(path);
    }
    Err("找不到真实 Git，请先安装 Git 并检查 PATH。".into())
}

// Keep curl's credential sources and Git's URL-scoped settings out of anonymous reads.
pub fn anonymous_git(command: &mut Command, home: &Path) {
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy().to_ascii_uppercase();
        if name.starts_with("GIT_")
            || matches!(
                name.as_str(),
                "SSH_ASKPASS"
                    | "SSH_ASKPASS_REQUIRE"
                    | "NETRC"
                    | "CURL_HOME"
                    | "HOMEDRIVE"
                    | "HOMEPATH"
                    | "LC_ALL"
                    | "LANGUAGE"
            )
        {
            command.env_remove(key);
        }
    }
    if let Some(locale) = std::env::var_os("LC_ALL").filter(|value| !value.is_empty()) {
        command.env("LC_CTYPE", locale);
    }
    command
        .env("LC_MESSAGES", "C")
        .env("LANGUAGE", "C")
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("XDG_CONFIG_HOME", home)
        .env("GIT_CONFIG_GLOBAL", home.join("global.gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_COUNT", "2")
        .env("GIT_CONFIG_KEY_0", "credential.helper")
        .env("GIT_CONFIG_VALUE_0", "")
        .env("GIT_CONFIG_KEY_1", "http.followRedirects")
        .env("GIT_CONFIG_VALUE_1", "false")
        .env("GIT_TRACE2_EVENT", "0")
        .env("GIT_TERMINAL_PROMPT", "0");
}

#[cfg(target_os = "windows")]
fn hide_console(command: &mut Command) {
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(target_os = "windows"))]
fn hide_console(_command: &mut Command) {}

pub fn test_node(node: &NodeDefinition, previous: &HealthSummary) -> HealthSummary {
    let mut next = previous.clone();
    for _ in 0..2 {
        let started = Instant::now();
        let config = format!("url.{}.insteadOf=https://github.com/", node.rewrite_base);
        let result = run_git_with_environment(
            ["-c", config.as_str(), "ls-remote", TEST_REPOSITORY, "HEAD"],
            None,
            COMMAND_TIMEOUT,
            GitEnvironment::AnonymousProbe,
        );
        let elapsed = started.elapsed().as_millis() as u64;
        next.attempt_count = next.attempt_count.saturating_add(1);
        match result {
            Ok(output) if output.status.success() && valid_ls_remote(&output.stdout) => {
                next.success_count = next.success_count.saturating_add(1);
                next.consecutive_failures = 0;
                next.failure_reason = None;
                next.recent_latencies_ms.push(elapsed);
                if next.recent_latencies_ms.len() > 7 {
                    next.recent_latencies_ms.remove(0);
                }
            }
            Ok(output) => {
                next.consecutive_failures = next.consecutive_failures.saturating_add(1);
                let stderr = String::from_utf8_lossy(&output.stderr);
                let stdout = String::from_utf8_lossy(&output.stdout);
                next.failure_reason = Some(classify_failure(&format!("{stderr}\n{stdout}")).into());
            }
            Err(error) => {
                next.consecutive_failures = next.consecutive_failures.saturating_add(1);
                next.failure_reason = Some(error.into());
            }
        }
    }
    next.checked_at = Some(Utc::now());
    next.median_latency_ms = median(&next.recent_latencies_ms);
    next.status = if next.consecutive_failures >= 2 {
        if next
            .failure_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("Smart HTTP") || reason.contains("网页内容"))
        {
            NodeStatus::Incompatible
        } else {
            NodeStatus::Unavailable
        }
    } else if next
        .median_latency_ms
        .is_some_and(|latency| latency > SLOW_THRESHOLD_MS)
    {
        NodeStatus::Slow
    } else if next.recent_latencies_ms.is_empty() {
        NodeStatus::Unavailable
    } else {
        NodeStatus::Available
    };
    next
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepositoryProbeStatus {
    Readable,
    Empty,
}

pub fn probe_repository(
    node: &NodeDefinition,
    repository_url: &str,
) -> Result<RepositoryProbeStatus, String> {
    probe_repository_with_timeout(node, repository_url, COMMAND_TIMEOUT).map_err(Into::into)
}

pub fn probe_repository_with_timeout(
    node: &NodeDefinition,
    repository_url: &str,
    timeout: Duration,
) -> Result<RepositoryProbeStatus, GitFailure> {
    let config = format!("url.{}.insteadOf=https://github.com/", node.rewrite_base);
    let output = run_git_with_environment(
        ["-c", config.as_str(), "ls-remote", repository_url, "HEAD"],
        None,
        timeout,
        GitEnvironment::AnonymousProbe,
    )?;
    if output.status.success() && valid_ls_remote(&output.stdout) {
        Ok(RepositoryProbeStatus::Readable)
    } else if output.status.success() && output.stdout.is_empty() {
        Ok(RepositoryProbeStatus::Empty)
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        Err(classify_failure(&format!("{stderr}\n{stdout}")))
    }
}

fn valid_ls_remote(bytes: &[u8]) -> bool {
    let text = String::from_utf8_lossy(bytes);
    text.lines().any(|line| {
        let mut parts = line.split_whitespace();
        let hash = parts.next().unwrap_or_default();
        let reference = parts.next().unwrap_or_default();
        matches!(hash.len(), 40 | 64)
            && !hash.bytes().all(|byte| byte == b'0')
            && hash.chars().all(|character| character.is_ascii_hexdigit())
            && reference == "HEAD"
            && parts.next().is_none()
    })
}

// Only transport errors are evidence for a node recheck. Repository errors
// (including anonymous authentication failures) stay local to this lookup.
#[derive(Debug)]
pub enum GitFailure {
    Transport(String),
    Other(String),
}

impl From<String> for GitFailure {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}

impl From<GitFailure> for String {
    fn from(failure: GitFailure) -> Self {
        match failure {
            GitFailure::Transport(message) | GitFailure::Other(message) => message,
        }
    }
}

fn classify_failure(raw: &str) -> GitFailure {
    use GitFailure::{Other, Transport};
    let lower = raw.to_ascii_lowercase();
    let detail = sanitize_line(
        raw.lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or_default(),
    );
    let message = |summary: &str| {
        if detail.is_empty() {
            summary.to_owned()
        } else {
            format!("{summary}：{detail}")
        }
    };
    // Do not classify a repository name such as "org/timeout" as an outage.
    let reason = lower
        .rsplit_once("': ")
        .map_or(lower.as_str(), |(_, reason)| reason);
    if reason.contains("authentication") || reason.contains("terminal prompts disabled") {
        Other(message("节点要求认证，不符合公开 Smart HTTP"))
    } else if reason.contains("returned error: 429") {
        Transport(message("节点请求频率受限"))
    } else if reason.contains("not found") || reason.contains("returned error: 4") {
        Other(message("测试仓库无法访问，节点可能不兼容 Smart HTTP"))
    } else if reason.contains("timed out") || reason.contains("timeout") {
        Transport(message("连接超时"))
    } else if reason.contains("could not resolve host")
        || reason.contains("name or service not known")
    {
        Transport(message("DNS 解析失败"))
    } else if reason.contains("ssl") || reason.contains("tls") || reason.contains("certificate") {
        Transport(message("TLS 连接失败"))
    } else if reason.contains("failed to connect")
        || reason.contains("connection refused")
        || reason.contains("connection reset")
        || reason.contains("returned error: 5")
    {
        Transport(message("无法连接节点"))
    } else if reason.contains("redirect") {
        Other(message("重定向异常"))
    } else if reason.contains("html") || reason.contains("content-type") {
        Other(message("返回网页内容，不支持 Git Smart HTTP"))
    } else {
        Other(message("Git Smart HTTP 检测失败"))
    }
}

fn median(values: &[u64]) -> Option<u64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    let middle = sorted.len() / 2;
    Some(if sorted.len() % 2 == 0 {
        (sorted[middle - 1] + sorted[middle]) / 2
    } else {
        sorted[middle]
    })
}

pub fn choose_node<'a>(nodes: &'a [(NodeDefinition, HealthSummary)]) -> Option<&'a NodeDefinition> {
    let mut candidates: Vec<_> = nodes
        .iter()
        .filter(|(node, health)| {
            node.enabled
                && health.in_auto_pool
                && matches!(health.status, NodeStatus::Available | NodeStatus::Slow)
        })
        .collect();
    candidates.sort_by_key(|(_, health)| health_score(health));
    candidates.first().map(|(node, _)| node)
}

pub fn health_score(health: &HealthSummary) -> u64 {
    let failure_penalty = u64::from(health.consecutive_failures) * 100_000;
    let success_rate_penalty = if health.attempt_count == 0 {
        100_000
    } else {
        100_000 - (u64::from(health.success_count) * 100_000 / u64::from(health.attempt_count))
    };
    failure_penalty + success_rate_penalty + health.median_latency_ms.unwrap_or(u64::MAX / 4)
}

pub fn build_config(
    settings: &Settings,
    node: Option<&NodeDefinition>,
    routes: &[RouteEntry],
    trace_socket: Option<&Path>,
    discovery_port: Option<u16>,
) -> Result<String, String> {
    let mut output =
        String::from("# Managed by GitBoost. Do not store credentials in this file.\n");
    let needs_trace = settings.usage_logging_enabled || settings.acceleration_enabled;
    if needs_trace {
        if let Some(socket) = trace_socket {
            let target = format!("af_unix:stream:{}", socket.display());
            output.push_str(&format!(
                "[trace2]\n\teventTarget = \"{}\"\n\n",
                escape_subsection(&target)
            ));
        }
    }
    if !settings.acceleration_enabled {
        output.push_str("# Acceleration is disabled; GitHub remains direct.\n");
        return Ok(output);
    }
    let node = node.ok_or_else(|| "没有通过检测的可用节点".to_string())?;
    let base = escape_subsection(&node.rewrite_base);
    match settings.route_scope {
        RouteScope::Global => {
            output.push_str(&format!(
                "[url \"{base}\"]\n\tinsteadOf = https://github.com/\n\n"
            ));
        }
        RouteScope::Allowlist => {
            for route in routes {
                let repository = route
                    .repository_url
                    .strip_suffix(".git")
                    .ok_or_else(|| "路由不是规范化的 GitHub HTTPS 仓库地址".to_string())?;
                let suffix = repository
                    .strip_prefix("https://github.com/")
                    .ok_or_else(|| "路由不是 GitHub HTTPS 地址".to_string())?;
                let accelerated = escape_subsection(&format!("{}{suffix}", node.rewrite_base));
                output.push_str(&format!(
                    "[url \"{accelerated}\"]\n\tinsteadOf = {repository}\n\n"
                ));
            }
            if settings.discovery_active() {
                let port = discovery_port.ok_or("本机自动发现服务尚未启动")?;
                output.push_str(&format!(
                    "[url \"http://127.0.0.1:{port}/\"]\n\tinsteadOf = https://github.com/\n\n"
                ));
            }
        }
    }
    output.push_str("[url \"https://github.com/\"]\n\tpushInsteadOf = https://github.com/\n");
    Ok(output)
}

fn escape_subsection(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

// Remove only the generated loopback section, even if settings or Git itself
// are unavailable during crash recovery. Manual rules and Trace2 stay intact.
pub fn without_discovery(config: &str) -> String {
    let mut lines = config.split_inclusive('\n').peekable();
    let mut result = String::new();
    while let Some(line) = lines.next() {
        if line.starts_with("[url \"http://127.0.0.1:")
            && lines
                .next_if(|line| line.trim() == "insteadOf = https://github.com/")
                .is_some()
        {
            lines.next_if(|line| line.trim().is_empty());
        } else {
            result.push_str(line);
        }
    }
    result
}

pub fn check_discovery_environment(port: Option<u16>) -> Result<Option<String>, String> {
    let temp = tempfile::tempdir().map_err(|error| format!("无法创建诊断目录：{error}"))?;
    let output = run_git(
        [
            "config",
            "--includes",
            "--null",
            "--get-regexp",
            r"^http(\..*)?\.(followredirects|extraheader)$",
        ],
        Some(temp.path()),
        Duration::from_secs(5),
    )?;
    if output.status.code() == Some(1) {
        return Ok(None);
    }
    if !output.status.success() {
        return Err("无法检查 Git HTTP 配置，请先检查 Git 环境".into());
    }

    let config = String::from_utf8_lossy(&output.stdout);
    let mut github_headers = std::collections::HashSet::new();
    let mut headers = std::collections::HashSet::new();
    let mut urls = std::collections::HashSet::new();
    for entry in config.split_terminator('\0') {
        let (key, value) = entry.split_once('\n').unwrap_or((entry, "true"));
        let Some((scope, key)) = key.rsplit_once('.') else {
            continue;
        };
        let scope = scope.strip_prefix("http.").unwrap_or("");
        let url = Url::parse(scope).ok();
        let host = url.as_ref().and_then(Url::host_str);
        if host == Some("github.com") && key == "extraheader" {
            if value.is_empty() {
                github_headers.remove(scope);
            } else {
                github_headers.insert(scope);
            }
            continue;
        }
        if !scope.is_empty()
            && !url.as_ref().is_some_and(|u| {
                u.scheme() == "http"
                    && host == Some("127.0.0.1")
                    && u.port_or_known_default() == port
            })
        {
            continue;
        }
        if key == "extraheader" {
            // Each scope can have multiple headers. An empty entry resets its list.
            if value.is_empty() {
                headers.remove(scope);
            } else {
                headers.insert(scope);
            }
        } else if scope.is_empty() {
            urls.insert(
                port.map(|p| format!("http://127.0.0.1:{p}/"))
                    .unwrap_or_default(),
            );
        } else {
            urls.insert(scope.to_owned());
        }
    }
    if !headers.is_empty() {
        return Err(
            "http.extraHeader 可能随重定向发送给其他主机，请移除该请求头或限定到具体的 HTTPS 主机"
                .into(),
        );
    }
    for url in urls {
        // Git handles URL priority, boolean aliases and numeric values. "initial"
        // is the one non-boolean mode supported by git-remote-http.
        let read = |format| {
            if url.is_empty() {
                run_git(
                    [
                        "config",
                        "--includes",
                        format,
                        "--get",
                        "http.followRedirects",
                    ],
                    Some(temp.path()),
                    Duration::from_secs(5),
                )
            } else {
                run_git(
                    [
                        "config",
                        "--includes",
                        format,
                        "--get-urlmatch",
                        "http.followRedirects",
                        &url,
                    ],
                    Some(temp.path()),
                    Duration::from_secs(5),
                )
            }
        };
        let raw = read("--no-type")?;
        if raw.status.code() == Some(1)
            || raw.status.success()
                && String::from_utf8_lossy(&raw.stdout)
                    .trim()
                    .eq_ignore_ascii_case("initial")
        {
            continue;
        }
        let enabled = read("--type=bool")?;
        if !enabled.status.success() || String::from_utf8_lossy(&enabled.stdout).trim() != "true" {
            return Err(
                "自动发现需要 Git 跟随重定向，请将 http.followRedirects 改为 initial 或 true"
                    .into(),
            );
        }
    }
    Ok((!github_headers.is_empty()).then(|| "检测到 GitHub 专属的 http.extraHeader，重定向后可能影响私有仓库认证，建议使用 Git 凭据助手。".into()))
}

pub fn include_registered(config_path: &Path) -> bool {
    global_includes(config_path).is_ok_and(|(_, values)| !values.is_empty())
}

fn global_includes(
    config_path: &Path,
) -> Result<(Option<std::path::PathBuf>, Vec<String>), String> {
    let output = run_git(
        [
            "config",
            "--global",
            "--null",
            "--show-origin",
            "--get-all",
            "include.path",
        ],
        None,
        Duration::from_secs(5),
    )?;
    if output.status.code() == Some(1) {
        return Ok((None, vec![]));
    }
    if !output.status.success() {
        return Err(command_error(&output));
    }
    let mut values = vec![];
    let mut source = None;
    let text = String::from_utf8(output.stdout).map_err(|_| "无法解析 Git 全局配置路径")?;
    let mut fields = text.split_terminator('\0');
    while let Some(origin) = fields.next() {
        let file = origin
            .strip_prefix("file:")
            .ok_or("无法定位 Git 全局配置文件")?;
        let path = fields.next().ok_or("无法读取 include 路径")?;
        source = Some(std::path::PathBuf::from(file));
        if same_config_file(Path::new(path), config_path)? {
            values.push(path.to_owned());
        }
    }
    Ok((source, values))
}

fn same_config_file(left: &Path, right: &Path) -> Result<bool, String> {
    let right = fs::canonicalize(right)
        .map_err(|error| format!("无法解析 GitBoost 配置路径 {}：{error}", right.display()))?;
    Ok(fs::canonicalize(left).is_ok_and(|left| left == right))
}

pub fn register_include(config_path: &Path, replace_trace2: bool) -> Result<(), String> {
    let (source, values) = global_includes(config_path)?;
    if replace_trace2 {
        if let Some(file) = source {
            return edit_include(&file, values, Some(config_path));
        }
    }
    if !values.is_empty() {
        return Ok(());
    }
    let path = config_path.to_string_lossy();
    let output = run_git(
        ["config", "--global", "--add", "include.path", path.as_ref()],
        None,
        Duration::from_secs(8),
    )?;
    if output.status.success() {
        Ok(())
    } else {
        Err(command_error(&output))
    }
}

pub fn unregister_include(config_path: &Path) -> Result<(), String> {
    let (source, values) = global_includes(config_path)?;
    if let Some(file) = source.filter(|_| !values.is_empty()) {
        edit_include(&file, values, None)?;
    }
    Ok(())
}

// Reordering for explicit Trace2 takeover requires removing and adding in
// one commit. Use Git's lock convention so no intermediate order is visible.
fn edit_include(file: &Path, mut values: Vec<String>, append: Option<&Path>) -> Result<(), String> {
    use std::io::Write;
    let path = fs::canonicalize(file).map_err(|e| e.to_string())?;
    let mut lock = path.as_os_str().to_owned();
    lock.push(".lock");
    let owned = fs::File::create_new(&lock).map_err(|e| format!("无法锁定 Git 全局配置：{e}"))?;
    drop(owned);
    let staged = tempfile::TempPath::try_from_path(lock).map_err(|e| e.to_string())?;
    fs::copy(&path, &staged).map_err(|e| e.to_string())?;
    values.sort();
    values.dedup();
    // Git for Windows rejects the verbatim path returned by canonicalize.
    // Keep the resolved path for atomic replacement and give Git a relative name.
    let name = staged
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("无法解析 Git 全局配置文件名")?;
    for value in values {
        let output = run_git(
            [
                "config",
                "--file",
                name,
                "--unset-all",
                "--fixed-value",
                "include.path",
                &value,
            ],
            staged.parent(),
            Duration::from_secs(8),
        )?;
        if !output.status.success() {
            return Err(command_error(&output));
        }
    }
    if let Some(config_path) = append {
        let mut output = fs::OpenOptions::new()
            .append(true)
            .open(&staged)
            .map_err(|e| e.to_string())?;
        writeln!(
            output,
            "\n[include]\n\tpath = \"{}\"",
            escape_subsection(&config_path.to_string_lossy())
        )
        .map_err(|e| e.to_string())?;
        output.sync_all().map_err(|e| e.to_string())?;
    }
    staged
        .persist(&path)
        .map_err(|e| format!("无法更新 Git 全局配置：{e}"))
}

pub fn external_trace2_target(config_path: &Path) -> Result<Option<String>, String> {
    let targets = configured_trace2_targets()?;
    let mut external = None;
    for (origin, target) in targets {
        let managed = origin
            .strip_prefix("file:")
            .map(Path::new)
            .filter(|path| path.is_absolute())
            .is_some_and(|path| same_config_file(path, config_path).unwrap_or(false));
        if !managed {
            external = Some(target);
        }
    }
    Ok(external.filter(|target| trace2_target_enabled(target)))
}

pub fn effective_trace2_target() -> Result<Option<String>, String> {
    Ok(configured_trace2_targets()?
        .pop()
        .map(|(_, target)| target)
        .filter(|target| trace2_target_enabled(target)))
}

fn configured_trace2_targets() -> Result<Vec<(String, String)>, String> {
    let mut targets = trace2_targets("--system")?;
    targets.extend(trace2_targets("--global")?);
    Ok(targets)
}

fn trace2_target_enabled(target: &str) -> bool {
    let target = target.trim();
    !target.is_empty() && target != "0" && !target.eq_ignore_ascii_case("false")
}

fn trace2_targets(scope: &str) -> Result<Vec<(String, String)>, String> {
    let output = run_git(
        [
            "config",
            scope,
            "--includes",
            "--show-origin",
            "--null",
            "--get-all",
            "trace2.eventTarget",
        ],
        None,
        Duration::from_secs(5),
    )?;
    if output.status.code() == Some(1) {
        return Ok(vec![]);
    }
    if !output.status.success() {
        return Err(command_error(&output));
    }
    let fields: Vec<_> = output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|field| !field.is_empty())
        .collect();
    if !fields.len().is_multiple_of(2) {
        return Err("无法解析 Git Trace2 配置来源".into());
    }
    Ok(fields
        .chunks_exact(2)
        .map(|pair| {
            (
                String::from_utf8_lossy(pair[0]).into_owned(),
                String::from_utf8_lossy(pair[1]).into_owned(),
            )
        })
        .collect())
}

pub fn find_conflicts(
    config_path: &Path,
    repository_path: Option<&Path>,
) -> Result<Vec<String>, String> {
    let pattern = r"^url\..*\.(insteadOf|pushInsteadOf)$";
    let temporary = if repository_path.is_none() {
        Some(tempfile::tempdir().map_err(|error| format!("无法创建诊断目录：{error}"))?)
    } else {
        None
    };
    let directory = repository_path
        .or_else(|| temporary.as_ref().map(|value| value.path()))
        .expect("诊断目录始终存在")
        .to_string_lossy();
    let output = run_git(
        [
            "-C",
            directory.as_ref(),
            "config",
            "--includes",
            "--show-origin",
            "--null",
            "--get-regexp",
            pattern,
        ],
        None,
        Duration::from_secs(8),
    )?;
    if output.status.code() == Some(1) {
        return Ok(vec![]);
    }
    if !output.status.success() {
        return Err(command_error(&output));
    }
    parse_conflicts(&output.stdout, config_path)
}

fn parse_conflicts(output: &[u8], config_path: &Path) -> Result<Vec<String>, String> {
    let mut fields = output.split(|byte| *byte == 0);
    let mut conflicts = vec![];
    while let (Some(origin), Some(entry)) = (fields.next(), fields.next()) {
        let origin = String::from_utf8_lossy(origin);
        if let Some(origin_path) = origin.strip_prefix("file:").map(Path::new) {
            if origin_path.is_absolute() && same_config_file(origin_path, config_path)? {
                continue;
            }
        }
        let entry = String::from_utf8_lossy(entry);
        let Some((_, rewrite_prefix)) = entry.split_once('\n') else {
            continue;
        };
        if !affects_github_https(rewrite_prefix.trim()) {
            continue;
        }
        let entry = entry.replace('\n', " ");
        conflicts.push(redact_path(&sanitize_line(&format!("{origin} {entry}"))));
    }
    Ok(conflicts)
}

fn affects_github_https(rewrite_prefix: &str) -> bool {
    const GITHUB_HTTPS: &str = "https://github.com/";
    GITHUB_HTTPS.starts_with(rewrite_prefix) || rewrite_prefix.starts_with(GITHUB_HTTPS)
}

pub fn effective_urls(config_path: &Path, original_url: &str) -> Result<(String, String), String> {
    effective_urls_with_environment(config_path, original_url, GitEnvironment::User)
}

pub fn effective_urls_isolated(
    config_path: &Path,
    original_url: &str,
) -> Result<(String, String), String> {
    effective_urls_with_environment(config_path, original_url, GitEnvironment::AnonymousProbe)
}

fn effective_urls_with_environment(
    config_path: &Path,
    original_url: &str,
    environment: GitEnvironment,
) -> Result<(String, String), String> {
    let temp = tempfile::tempdir().map_err(|error| format!("无法创建诊断目录：{error}"))?;
    let directory = temp.path().to_string_lossy();
    let include = format!("include.path={}", config_path.display());
    let init = run_git_with_environment(
        [
            "-c",
            include.as_str(),
            "-C",
            directory.as_ref(),
            "init",
            "-q",
        ],
        Some(temp.path()),
        Duration::from_secs(8),
        environment,
    )?;
    if !init.status.success() {
        return Err(command_error(&init));
    }
    let add = run_git_with_environment(
        [
            "-c",
            include.as_str(),
            "-C",
            directory.as_ref(),
            "remote",
            "add",
            "origin",
            original_url,
        ],
        Some(temp.path()),
        Duration::from_secs(8),
        environment,
    )?;
    if !add.status.success() {
        return Err(command_error(&add));
    }
    let fetch = run_git_with_environment(
        [
            "-c",
            include.as_str(),
            "-C",
            directory.as_ref(),
            "remote",
            "get-url",
            "origin",
        ],
        Some(temp.path()),
        Duration::from_secs(8),
        environment,
    )?;
    let push = run_git_with_environment(
        [
            "-c",
            include.as_str(),
            "-C",
            directory.as_ref(),
            "remote",
            "get-url",
            "--push",
            "origin",
        ],
        Some(temp.path()),
        Duration::from_secs(8),
        environment,
    )?;
    if !fetch.status.success() || !push.status.success() {
        return Err("无法解析 Git 有效地址".into());
    }
    Ok((
        String::from_utf8_lossy(&fetch.stdout).trim().into(),
        String::from_utf8_lossy(&push.stdout).trim().into(),
    ))
}

// Read the selected repository in place, without injecting our managed file.
// Local config, conditional includes and explicit push URLs all affect Git's answer.
pub fn origin_urls(path: &Path) -> Result<(String, String, String), String> {
    let timeout = Duration::from_secs(5);
    let original = run_git(
        ["config", "--get-all", "remote.origin.url"],
        Some(path),
        timeout,
    )?;
    if !original.status.success() {
        return Err("无法读取该仓库的 origin 地址".into());
    }
    let fetch = run_git(["remote", "get-url", "origin"], Some(path), timeout)?;
    let push = run_git(
        ["remote", "get-url", "--push", "--all", "origin"],
        Some(path),
        timeout,
    )?;
    if !fetch.status.success() || !push.status.success() {
        return Err("无法解析该仓库的 origin 有效地址".into());
    }
    Ok((
        report_urls(&original.stdout),
        report_urls(&fetch.stdout),
        report_urls(&push.stdout),
    ))
}

fn report_urls(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(|line| {
            if line.contains("://") && Url::parse(line).is_err() {
                return "[redacted]".into();
            }
            redact_path(&sanitize_url(line))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn explicit_push_url(repository_path: &Path) -> Result<Option<String>, String> {
    if !repository_path.exists() {
        return Err("仓库路径不存在".into());
    }
    let path = repository_path.to_string_lossy();
    let repository = run_git(
        ["-C", path.as_ref(), "rev-parse", "--git-dir"],
        None,
        Duration::from_secs(5),
    )?;
    if !repository.status.success() {
        return Err("指定路径不是 Git 仓库".into());
    }
    let output = run_git(
        [
            "-C",
            path.as_ref(),
            "config",
            "--get-all",
            "remote.origin.pushurl",
        ],
        None,
        Duration::from_secs(5),
    )?;
    if output.status.success() {
        Ok(Some(report_urls(&output.stdout)))
    } else if output.status.code() == Some(1) {
        Ok(None)
    } else {
        Err("无法读取 origin 的显式推送地址".into())
    }
}

pub fn sanitize_url(raw: &str) -> String {
    let Ok(mut url) = Url::parse(raw.trim()) else {
        return raw.trim().to_string();
    };
    if !url.username().is_empty() {
        let _ = url.set_username("[redacted]");
    }
    if url.password().is_some() {
        let _ = url.set_password(Some("[redacted]"));
    }
    if url.query().is_some() {
        url.set_query(Some("[redacted]"));
    }
    url.set_fragment(None);
    url.to_string()
}

fn sanitize_line(line: &str) -> String {
    line.split_whitespace()
        .map(|part| {
            if part.contains("://") {
                sanitize_url(part)
            } else {
                part.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn redact_path(raw: &str) -> String {
    let home = std::env::var("USERPROFILE")
        .ok()
        .filter(|value| !value.is_empty())
        .or_else(|| std::env::var("HOME").ok().filter(|value| !value.is_empty()));
    match home {
        Some(home) => redact_path_with_home(raw, &home),
        None => raw.to_owned(),
    }
}

fn redact_path_with_home(raw: &str, home: &str) -> String {
    let windows_home = home.contains('\\') || home.as_bytes().get(1) == Some(&b':');
    let replacement = if windows_home { "%USERPROFILE%" } else { "~" };
    let mut redacted = raw.to_owned();
    let mut variants = vec![home.to_owned()];
    if windows_home {
        variants.push(home.replace('\\', "/"));
        variants.push(home.replace('/', "\\"));
    }
    for variant in variants {
        redacted = redacted.replace(&variant, replacement);
    }
    redacted
}

fn command_error(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let message = stderr
        .lines()
        .find(|line| !line.trim().is_empty())
        .map(sanitize_line)
        .unwrap_or_else(|| format!("Git 命令退出：{}", output.status));
    message
}

fn run_git<const N: usize>(
    args: [&str; N],
    current_dir: Option<&Path>,
    timeout: Duration,
) -> Result<Output, String> {
    run_git_with_environment(args, current_dir, timeout, GitEnvironment::User).map_err(Into::into)
}

fn run_git_with_environment<const N: usize>(
    args: [&str; N],
    current_dir: Option<&Path>,
    timeout: Duration,
    environment: GitEnvironment,
) -> Result<Output, GitFailure> {
    let isolation = match environment {
        GitEnvironment::User => None,
        GitEnvironment::AnonymousProbe => {
            let directory =
                tempfile::tempdir().map_err(|error| format!("无法创建 Git 隔离目录：{error}"))?;
            fs::write(directory.path().join("global.gitconfig"), "")
                .map_err(|error| format!("无法创建 Git 隔离配置：{error}"))?;
            Some(directory)
        }
    };
    let path = real_git()?;
    let mut command = Command::new(&path);
    command.env("GITBOOST_ACTIVE", &path);
    command
        .args(args)
        // GitBoost's own probes and configuration checks are operational noise, not user traffic.
        .env("GIT_TRACE2_EVENT", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if let Some(directory) = isolation.as_ref() {
        anonymous_git(&mut command, directory.path());
    }
    if let Some(directory) = current_dir {
        command.current_dir(directory);
    } else if let Some(directory) = isolation.as_ref() {
        command.current_dir(directory.path());
    }
    hide_console(&mut command);
    let mut child = command
        .spawn()
        .map_err(|error| format!("无法启动系统 Git：{error}"))?;
    match child
        .wait_timeout(timeout)
        .map_err(|error| format!("等待 Git 命令失败：{error}"))?
    {
        Some(_) => child
            .wait_with_output()
            .map_err(|error| GitFailure::Other(format!("读取 Git 输出失败：{error}"))),
        None => {
            // A remote helper can keep the pipe open after Git is killed.
            // Draining it here would defeat the anonymous probe timeout.
            let _ = child.kill();
            let _ = child.wait();
            Err(GitFailure::Transport(format!(
                "Git 命令超时（{} 秒）",
                timeout.as_secs()
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::RouteEntry;
    use pretty_assertions::assert_eq;

    fn node() -> NodeDefinition {
        NodeDefinition::fastgit()
    }

    #[test]
    fn distinguishes_transport_failures_from_anonymous_repository_denials() {
        for status in [401, 403, 404, 429, 502, 503] {
            let error = classify_failure(&format!(
                "fatal: unable to access 'https://github.com/ssl/timeout.git/': The requested URL returned error: {status}"
            ));
            assert_eq!(
                matches!(error, GitFailure::Transport(_)),
                status == 429 || status >= 500
            );
        }
    }

    #[test]
    fn discovery_is_the_fallback_only_for_plain_github_https_reads() {
        let settings = Settings {
            acceleration_enabled: true,
            ..Settings::default()
        };
        let route = RouteEntry {
            id: "manual".into(),
            repository_url: "https://github.com/owner/listed.git".into(),
            created_at: Utc::now(),
        };
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("gitboost.gitconfig");
        assert!(build_config(&settings, Some(&node()), &[], None, None).is_err());
        let config = build_config(&settings, Some(&node()), &[route], None, Some(38127)).unwrap();
        fs::write(&path, &config).unwrap();
        for (url, expected) in [
            (
                "https://github.com/owner/listed",
                "https://fastgit.cc/https://github.com/owner/listed",
            ),
            (
                "https://github.com/owner/listed.git",
                "https://fastgit.cc/https://github.com/owner/listed.git",
            ),
            (
                "https://github.com/owner/other",
                "http://127.0.0.1:38127/owner/other",
            ),
            (
                "https://github.com/owner/other.git",
                "http://127.0.0.1:38127/owner/other.git",
            ),
            (
                "git@github.com:owner/repo.git",
                "git@github.com:owner/repo.git",
            ),
            (
                "https://user@github.com/owner/repo.git",
                "https://user@github.com/owner/repo.git",
            ),
        ] {
            let (fetch, push) = effective_urls_isolated(&path, url).unwrap();
            assert_eq!(fetch, expected);
            assert_eq!(push, url);
        }
        let cleaned = without_discovery(&config);
        assert!(!cleaned.contains("127.0.0.1"));
        assert!(cleaned.contains("owner/listed"));
        assert!(cleaned.contains("pushInsteadOf"));
    }

    #[test]
    fn checks_discovery_http_settings_without_disclosing_header_values() {
        const MARKER: &str = "GITBOOST_HTTP_CHECK_CHILD";
        if std::env::var_os(MARKER).is_none() {
            let dir = tempfile::tempdir().unwrap();
            let status = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "git::tests::checks_discovery_http_settings_without_disclosing_header_values",
                ])
                .env(MARKER, "1")
                .env("GIT_CONFIG_GLOBAL", dir.path().join("global"))
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let path = std::env::var_os("GIT_CONFIG_GLOBAL").unwrap();
        let check = |config: &str| {
            fs::write(&path, config).unwrap();
            check_discovery_environment(Some(38127))
        };
        for value in ["false", "OFF", "no", "0", "00", ""] {
            assert!(check(&format!("[http]\nfollowRedirects = {value}\n")).is_err());
        }
        for value in ["yes", "true", "1", "initial"] {
            assert_eq!(
                check(&format!("[http]\nfollowRedirects = {value}\n")),
                Ok(None)
            );
        }
        let local = "[http \"http://127.0.0.1:38127/\"]";
        assert!(check(&format!("{local}\nfollowRedirects = false")).is_err());
        for header in ["[http]", local] {
            let error = check(&format!(
                "{header}\nextraHeader = Authorization: private-value"
            ))
            .unwrap_err();
            assert!(error.contains("extraHeader") && !error.contains("private-value"));
        }
        assert_eq!(check("[http \"http://127.0.0.1:1234/\"]\nextraHeader = X-Test: value\nfollowRedirects = false"),Ok(None));
        assert_eq!(
            check("[http]\nextraHeader = X-Test: value\nextraHeader ="),
            Ok(None)
        );
        assert!(
            check("[http \"https://github.com/\"]\nextraHeader = X-Key: private-value")
                .unwrap()
                .unwrap()
                .contains("私有仓库认证")
        );
    }

    #[test]
    fn builds_allowlist_without_global_fetch_rule() {
        let settings = Settings {
            acceleration_enabled: true,
            auto_discover_public_repos: false,
            ..Settings::default()
        };
        let routes = vec![RouteEntry {
            id: "1".into(),
            repository_url: "https://github.com/openai/codex.git".into(),
            created_at: Utc::now(),
        }];
        let config = build_config(&settings, Some(&node()), &routes, None, None).unwrap();
        assert!(config.contains("[url \"https://fastgit.cc/https://github.com/openai/codex\"]"));
        assert!(config.contains("insteadOf = https://github.com/openai/codex\n"));
        assert!(!config.contains("insteadOf = https://github.com/openai/codex.git"));
        assert!(!config.contains("[url \"https://fastgit.cc/https://github.com/\"]"));
        assert!(config.contains("pushInsteadOf = https://github.com/"));
    }

    #[test]
    fn allowlist_rewrite_preserves_git_and_repository_suffixes() {
        let settings = Settings {
            acceleration_enabled: true,
            auto_discover_public_repos: false,
            ..Settings::default()
        };
        let routes = vec![RouteEntry {
            id: "1".into(),
            repository_url: "https://github.com/foru17/neko-master.git".into(),
            created_at: Utc::now(),
        }];
        let directory = tempfile::tempdir().unwrap();
        let config_path = directory.path().join("gitboost.gitconfig");
        fs::write(
            &config_path,
            build_config(&settings, Some(&node()), &routes, None, None).unwrap(),
        )
        .unwrap();

        for (original, expected_fetch) in [
            (
                "https://github.com/foru17/neko-master",
                "https://fastgit.cc/https://github.com/foru17/neko-master",
            ),
            (
                "https://github.com/foru17/neko-master.git",
                "https://fastgit.cc/https://github.com/foru17/neko-master.git",
            ),
            (
                "https://github.com/foru17/neko-master-private",
                "https://fastgit.cc/https://github.com/foru17/neko-master-private",
            ),
        ] {
            let (fetch, push) = effective_urls(&config_path, original).unwrap();
            assert_eq!(fetch, expected_fetch);
            assert_eq!(push, original);
        }
    }

    #[test]
    fn isolated_effective_urls_ignore_the_registered_live_config() {
        const MARKER: &str = "GITBOOST_ISOLATED_URLS_CHILD";
        if std::env::var_os(MARKER).is_none() {
            let directory = tempfile::tempdir().unwrap();
            let live = directory.path().join("live.gitconfig");
            let global = directory.path().join("global.gitconfig");
            fs::write(
                &live,
                "[url \"https://old.example/https://github.com/openai/codex\"]\n\tinsteadOf = https://github.com/openai/codex\n[credential]\n\thelper = inherited-helper\n",
            )
            .unwrap();
            fs::write(
                &global,
                format!(
                    "[include]\n\tpath = \"{}\"\n",
                    escape_subsection(&live.to_string_lossy())
                ),
            )
            .unwrap();
            let mut child = Command::new(std::env::current_exe().unwrap());
            child
                .args([
                    "--exact",
                    "git::tests::isolated_effective_urls_ignore_the_registered_live_config",
                    "--nocapture",
                ])
                .env("GIT_CONFIG_GLOBAL", &global)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_COUNT", "2")
                .env(
                    "GIT_CONFIG_KEY_0",
                    "url.https://dynamic.example/https://github.com/openai/codex.git.insteadOf",
                )
                .env("GIT_CONFIG_VALUE_0", "https://github.com/openai/codex.git")
                .env("GIT_CONFIG_KEY_1", "credential.helper")
                .env("GIT_CONFIG_VALUE_1", "dynamic-helper")
                .env("GIT_ASKPASS", directory.path().join("missing-askpass"))
                .env("SSH_ASKPASS", directory.path().join("missing-ssh-askpass"));
            let status = child
                .env(MARKER, "isolated")
                .env("GIT_DIR", directory.path().join("missing.git"))
                .env("GIT_WORK_TREE", directory.path())
                .status()
                .unwrap();
            assert!(status.success(), "isolated Git environment test failed");
            assert!(!directory.path().join("missing.git").exists());
            let status = child
                .env(MARKER, "user")
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .status()
                .unwrap();
            assert!(status.success(), "user Git environment test failed");
            return;
        }

        let directory = tempfile::tempdir().unwrap();
        let candidate = directory.path().join("candidate.gitconfig");
        fs::write(
            &candidate,
            "[url \"https://new.example/https://github.com/openai/codex\"]\n\tinsteadOf = https://github.com/openai/codex\n",
        )
        .unwrap();

        let original = "https://github.com/openai/codex.git";
        if std::env::var(MARKER).unwrap() == "user" {
            let (conflicted, _) = effective_urls(&candidate, original).unwrap();
            assert_eq!(
                conflicted,
                "https://dynamic.example/https://github.com/openai/codex.git"
            );
            return;
        }
        let (fetch, _) = effective_urls_isolated(&candidate, original).unwrap();
        assert_eq!(
            fetch,
            "https://new.example/https://github.com/openai/codex.git"
        );

        let helpers = run_git_with_environment(
            ["config", "--get-all", "credential.helper"],
            None,
            Duration::from_secs(5),
            GitEnvironment::AnonymousProbe,
        )
        .unwrap();
        assert!(helpers.status.success());
        assert_eq!(String::from_utf8_lossy(&helpers.stdout).trim(), "");
    }

    #[test]
    fn configures_trace2_with_a_cross_platform_stream_socket() {
        let config = build_config(
            &Settings::default(),
            None,
            &[],
            Some(Path::new("/tmp/gitboost-trace.sock")),
            None,
        )
        .unwrap();
        assert!(config.contains("eventTarget = \"af_unix:stream:/tmp/gitboost-trace.sock\""));
    }

    #[test]
    fn automatic_acceleration_keeps_trace2_when_usage_logging_is_disabled() {
        let settings = Settings {
            acceleration_enabled: true,
            usage_logging_enabled: false,
            route_scope: RouteScope::Global,
            ..Settings::default()
        };

        let config = build_config(
            &settings,
            Some(&node()),
            &[],
            Some(Path::new("/tmp/gitboost-trace.sock")),
            None,
        )
        .unwrap();

        assert!(config.contains("eventTarget = \"af_unix:stream:/tmp/gitboost-trace.sock\""));
    }

    #[test]
    fn direct_config_has_no_rewrite() {
        let settings = Settings {
            usage_logging_enabled: false,
            ..Settings::default()
        };
        assert_eq!(build_config(&settings, Some(&node()), &[], None, None).unwrap(), "# Managed by GitBoost. Do not store credentials in this file.\n# Acceleration is disabled; GitHub remains direct.\n");
    }

    #[test]
    fn global_mode_ignores_repository_routes() {
        let settings = Settings {
            acceleration_enabled: true,
            route_scope: RouteScope::Global,
            ..Settings::default()
        };
        let routes = vec![RouteEntry {
            id: "1".into(),
            repository_url: "https://github.com/openai/codex.git".into(),
            created_at: Utc::now(),
        }];
        let config = build_config(&settings, Some(&node()), &routes, None, None).unwrap();
        assert!(config.contains("insteadOf = https://github.com/"));
        assert!(!config.contains("openai/codex.git"));
    }

    #[test]
    fn redacts_url_secrets() {
        let safe = sanitize_url("https://user:secret@example.com/a?token=abc#x");
        assert!(!safe.contains("secret"));
        assert!(!safe.contains("abc"));
        assert!(!safe.contains("#x"));
    }

    #[test]
    fn conflict_parser_ignores_managed_config_and_unrelated_rules() {
        let directory = tempfile::tempdir().unwrap();
        let managed = directory.path().join("gitboost.gitconfig");
        let other = directory.path().join("user.gitconfig");
        fs::write(&managed, "").unwrap();
        fs::write(&other, "").unwrap();
        let output = format!(
            "file:{}\0url.https://fastgit.cc/.insteadof\nhttps://github.com/\0file:{}\0url.https://proxy.example/.insteadof\nhttps://github.com/\0file:{}\0url.https://gitlab-proxy.example/.insteadof\nhttps://gitlab.com/\0",
            managed.display(),
            other.display(),
            other.display()
        );

        let conflicts = parse_conflicts(output.as_bytes(), &managed).unwrap();

        assert_eq!(conflicts.len(), 1);
        assert!(conflicts[0].contains("url.https://proxy.example/.insteadof"));
        assert!(!conflicts[0].contains("gitlab-proxy"));
    }

    #[test]
    fn conflict_parser_reports_relative_repository_config() {
        let directory = tempfile::tempdir().unwrap();
        let managed = directory.path().join("gitboost.gitconfig");
        fs::write(&managed, "").unwrap();
        let output =
            b"file:.git/config\0url.https://proxy.example/.insteadof\nhttps://github.com/\0";

        let conflicts = parse_conflicts(output, &managed).unwrap();

        assert_eq!(conflicts.len(), 1);
        assert!(conflicts[0].contains("file:.git/config"));
        assert!(conflicts[0].contains("url.https://proxy.example/.insteadof"));
    }

    #[test]
    fn config_file_identity_ignores_unresolvable_candidates() {
        let directory = tempfile::tempdir().unwrap();
        let managed = directory.path().join("gitboost.gitconfig");
        fs::write(&managed, "").unwrap();

        assert!(!same_config_file(&directory.path().join("missing"), &managed).unwrap());
        assert!(!same_config_file(Path::new("~/.gitconfig.local"), &managed).unwrap());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn config_file_identity_accepts_windows_case_aliases() {
        let directory = tempfile::tempdir().unwrap();
        let managed = directory.path().join("GitBoost.GitConfig");
        fs::write(&managed, "").unwrap();
        let case_alias = managed.to_string_lossy().to_ascii_uppercase();

        assert!(same_config_file(Path::new(&case_alias), &managed).unwrap());
    }

    #[test]
    fn only_rewrites_that_can_match_github_https_are_conflicts() {
        assert!(affects_github_https("https://github.com/"));
        assert!(affects_github_https("https://github.com/openai/"));
        assert!(affects_github_https("https://"));
        assert!(!affects_github_https("https://gitlab.com/"));
        assert!(!affects_github_https("git@github.com:"));
    }

    #[test]
    fn redacts_windows_and_unix_home_paths() {
        assert_eq!(
            redact_path_with_home(r#"file:C:\Users\zhaoyun\.gitconfig"#, r#"C:\Users\zhaoyun"#,),
            r#"file:%USERPROFILE%\.gitconfig"#
        );
        assert_eq!(
            redact_path_with_home("file:/Users/zhaoyun/.gitconfig", "/Users/zhaoyun",),
            "file:~/.gitconfig"
        );
    }

    #[test]
    fn repository_pushurl_check_distinguishes_invalid_paths() {
        let plain = tempfile::tempdir().unwrap();
        assert_eq!(
            explicit_push_url(plain.path()).unwrap_err(),
            "指定路径不是 Git 仓库"
        );

        let repository = tempfile::tempdir().unwrap();
        let path = repository.path().to_string_lossy();
        let initialized = run_git(
            ["-C", path.as_ref(), "init", "-q"],
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        assert!(initialized.status.success());
        assert_eq!(explicit_push_url(repository.path()).unwrap(), None);

        let configured = run_git(
            [
                "-C",
                path.as_ref(),
                "config",
                "remote.origin.pushurl",
                "https://user:secret@github.com/openai/codex.git",
            ],
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        assert!(configured.status.success());
        let pushurl = explicit_push_url(repository.path()).unwrap().unwrap();
        assert!(!pushurl.contains("secret"));
    }

    #[test]
    fn median_is_stable() {
        assert_eq!(median(&[30, 10, 20]), Some(20));
        assert_eq!(median(&[10, 20]), Some(15));
    }
}
