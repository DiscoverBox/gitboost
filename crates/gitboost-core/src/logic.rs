use url::Url;

macro_rules! rejection {
    ($message:literal) => {
        if cfg!(debug_assertions) {
            String::from($message)
        } else {
            obfstr::obfstring!($message)
        }
    };
}

// Keep linear scans out of the virtualized instruction loop. The caller
// supplies the character policy and decides whether to reject the URL.
#[cfg_attr(feature = "ffi", inline(never))]
fn contains_any(text: &str, tokens: &[char]) -> bool {
    text.contains(tokens)
}

#[cfg_attr(feature = "ffi", inline(never))]
fn ascii_identifier(text: &str, punctuation: &[u8]) -> bool {
    text.bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || punctuation.contains(&byte))
}

#[cfg_attr(feature = "ffi", inline(always))]
pub fn normalize_rewrite_base(input: &str) -> Result<String, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(rejection!("地址为空"));
    }
    if contains_any(trimmed, &['{', '}', '<', '>', '$', '*']) {
        return Err(rejection!("不接受占位符或通配符"));
    }
    let mut url = Url::parse(trimmed).map_err(|_| rejection!("不是有效 URL"))?;
    if url.scheme() != "https" {
        return Err(rejection!("仅接受 HTTPS"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(rejection!("地址中不能包含用户名、密码或 Token"));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(rejection!("地址中不能包含查询参数或片段"));
    }
    if url.host_str().is_none() {
        return Err(rejection!("地址缺少主机名"));
    }
    if url.port() == Some(443) {
        url.set_port(None)
            .map_err(|_| rejection!("无法规范化端口"))?;
    }
    let required_suffix = "/https://github.com/";
    if !url.path().ends_with(required_suffix) {
        let base_path = url.path().trim_end_matches('/');
        let normalized_path = if base_path.ends_with("/https://github.com") {
            format!("{base_path}/")
        } else {
            format!("{base_path}{required_suffix}")
        };
        url.set_path(&normalized_path);
    }
    url.set_query(None);
    url.set_fragment(None);
    Ok(url.to_string())
}

#[cfg_attr(feature = "ffi", inline(never))]
fn contains_separator(input: &str, separator: &str) -> bool {
    input.contains(separator)
}

#[cfg_attr(feature = "ffi", inline(always))]
pub fn normalize_repository_url(input: &str) -> Result<String, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(rejection!("仓库地址为空"));
    }
    let expanded;
    let address = if contains_separator(trimmed, "://") {
        trimmed
    } else {
        let path = trimmed.strip_prefix("github.com/").unwrap_or(trimmed);
        expanded = format!("https://github.com/{path}");
        &expanded
    };
    let url = Url::parse(address)
        .map_err(|_| rejection!("请输入 owner/repository 或完整的 GitHub HTTPS 地址"))?;
    if url.scheme() != "https" || url.host_str() != Some("github.com") {
        return Err(rejection!("仅接受 https://github.com/ 下的仓库"));
    }
    if url.port().is_some_and(|port| port != 443) {
        return Err(rejection!("GitHub 仓库地址不能指定自定义端口"));
    }
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(rejection!("仓库地址不能包含凭据、查询参数或片段"));
    }
    let mut segments = url.path().split('/').filter(|part| !part.is_empty());
    let (Some(owner), Some(repository), None) = (segments.next(), segments.next(), segments.next())
    else {
        return Err(rejection!("仓库地址必须是 github.com/owner/repository"));
    };
    let repository = repository.trim_end_matches(".git");
    if owner.is_empty() || repository.is_empty() {
        return Err(rejection!("仓库 owner 和名称不能为空"));
    }
    if !ascii_identifier(owner, b"-") || !ascii_identifier(repository, b"-_.") {
        return Err(rejection!("仓库简写必须是 owner/repository 格式"));
    }
    Ok(format!("https://github.com/{owner}/{repository}.git"))
}

#[cfg_attr(feature = "ffi", inline(always))]
pub fn health_score(
    consecutive_failures: u32,
    attempt_count: u32,
    success_count: u32,
    median_latency_ms: Option<u64>,
) -> u64 {
    let failure_penalty = u64::from(consecutive_failures) * 100_000;
    let success_rate_penalty = if attempt_count == 0 {
        100_000
    } else {
        100_000u64.saturating_sub(u64::from(success_count) * 100_000 / u64::from(attempt_count))
    };
    (failure_penalty + success_rate_penalty)
        .saturating_add(median_latency_ms.unwrap_or(u64::MAX / 4))
}

use super::{
    BATCH, Counts, Health, Node, NodeStatus, POOL_SIZE, PROTOCOL, Probes, Purpose, Ranking, Sample,
};
use std::collections::HashSet;

pub fn update_health(
    mut counts: Counts,
    window: &[u64],
    samples: [Sample<'_>; 2],
) -> Result<Health, String> {
    if counts.successes > counts.attempts {
        return Err(PROTOCOL.into());
    }
    let mut latencies = window[window.len().saturating_sub(7)..].to_vec();
    let mut failed = None;
    for (i, sample) in samples.into_iter().enumerate() {
        counts.attempts = counts.attempts.saturating_add(1);
        match sample {
            Ok(ms) => {
                counts.successes = counts.successes.saturating_add(1);
                counts.failures = 0;
                failed = None;
                if latencies.len() == 7 {
                    latencies.remove(0);
                }
                latencies.push(ms);
            }
            Err(_) => {
                counts.failures = counts.failures.saturating_add(1);
                failed = Some(i);
            }
        }
    }
    let mut sorted = latencies.clone();
    sorted.sort_unstable();
    let n = sorted.len();
    let median = (n > 0).then(|| sorted[(n - 1) / 2].midpoint(sorted[n / 2]));
    let status = if counts.failures >= 2 {
        match samples[1] {
            Err(reason) if reason.contains("Smart HTTP") || reason.contains("网页内容") => {
                NodeStatus::Incompatible
            }
            _ => NodeStatus::Unavailable,
        }
    } else {
        match median {
            Some(ms) if ms > 2500 => NodeStatus::Slow,
            Some(_) => NodeStatus::Available,
            None => NodeStatus::Unavailable,
        }
    };
    Ok(Health {
        counts,
        latencies,
        median,
        status,
        failed,
    })
}

fn usable(n: &Node<'_>) -> bool {
    n.enabled && matches!(n.status, NodeStatus::Available | NodeStatus::Slow)
}

#[cfg_attr(feature = "ffi", inline(never))]
fn collect_probe_order(nodes: &[Node<'_>], limit: usize) -> (Vec<usize>, usize, usize) {
    let mut order: Vec<_> = nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| n.enabled && n.pooled)
        .map(|(i, _)| i)
        .take(limit)
        .collect();
    let maintained = order.len();
    let selected: HashSet<_> = order.iter().map(|&i| nodes[i].id).collect();
    order.extend(
        nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| n.enabled && !selected.contains(n.id))
            .map(|(i, _)| i),
    );
    let usable = nodes.iter().filter(|n| n.pooled && usable(n)).count();
    (order, maintained, usable)
}

pub fn plan_probes(nodes: &[Node<'_>]) -> Result<Probes, String> {
    let (order, maintained, usable) = collect_probe_order(nodes, POOL_SIZE);
    Ok(Probes {
        order,
        maintained,
        usable,
        target: POOL_SIZE,
        batch: BATCH,
    })
}

#[cfg_attr(feature = "ffi", inline(never))]
fn rank_nodes_inner(purpose: Purpose, nodes: &[Node<'_>], limit: usize) -> Result<Ranking, String> {
    let mut sorted = Vec::with_capacity(nodes.len());
    for (i, n) in nodes.iter().enumerate() {
        if !usable(n)
            || !(if purpose == Purpose::Pool {
                n.candidate
            } else {
                n.pooled
            })
        {
            continue;
        }
        if purpose == Purpose::Download && n.excluded {
            continue;
        }
        if n.counts.successes > n.counts.attempts {
            return Err(PROTOCOL.into());
        }
        let score = health_score(
            n.counts.failures,
            n.counts.attempts,
            n.counts.successes,
            n.median,
        );
        let group = match purpose {
            Purpose::Pool => u8::from(!n.required),
            Purpose::Default => 0,
            Purpose::Clone => {
                if n.cooling {
                    2
                } else {
                    u8::from(!n.current)
                }
            }
            Purpose::Download => u8::from(!n.current),
        };
        sorted.push((group, score, i));
    }
    // The original index is the tie breaker.
    sorted.sort_unstable();
    let mut result = Ranking::default();
    let mut ids = HashSet::new();
    let mut bases = HashSet::new();
    for (_, _, i) in sorted {
        let n = &nodes[i];
        match purpose {
            Purpose::Pool => {
                if !ids.insert(n.id) {
                    continue;
                }
                result.indices.push(i);
                if result.indices.len() == limit {
                    break;
                }
            }
            Purpose::Default => result.indices.push(i),
            Purpose::Clone => {
                let Ok(base) = normalize_rewrite_base(n.base) else {
                    continue;
                };
                if ids.insert(n.id) && bases.insert(base.clone()) {
                    result.indices.push(i);
                    result.bases.push(base);
                    if result.indices.len() == limit {
                        break;
                    }
                }
            }
            Purpose::Download => {
                if !ids.insert(n.id) {
                    continue;
                }
                if result.indices.len() == limit {
                    result.more = true;
                    break;
                }
                result.indices.push(i)
            }
        }
    }
    Ok(result)
}

pub fn rank_nodes(purpose: Purpose, nodes: &[Node<'_>]) -> Result<Ranking, String> {
    let limit = match purpose {
        Purpose::Pool => POOL_SIZE,
        Purpose::Default => nodes.len(),
        Purpose::Clone => super::MAX_MIRRORS,
        Purpose::Download => BATCH,
    };
    rank_nodes_inner(purpose, nodes, limit)
}

use super::{AttemptDecision, Outcome, Recheck};
pub fn next_attempt(
    outcome: Outcome,
    index: usize,
    count: usize,
    discovered: bool,
    direct: bool,
) -> Result<AttemptDecision, String> {
    if index > count || count > super::MAX_MIRRORS {
        return Err(PROTOCOL.into());
    }
    if index == count {
        return Ok(AttemptDecision::default());
    }
    let recheck = matches!(outcome, Outcome::Slow | Outcome::Transport | Outcome::Tls);
    let invalidate = discovered && outcome == Outcome::Denied;
    let next = if invalidate {
        direct.then_some(count)
    } else if recheck || outcome == Outcome::Limited {
        (index + 1 < count || direct).then_some(index + 1)
    } else {
        None
    };
    Ok(AttemptDecision {
        next,
        recheck,
        cooldown: outcome == Outcome::Slow,
        invalidate,
    })
}

pub fn recheck_action(smart: bool, current: bool, usable: bool) -> Result<Recheck, String> {
    Ok(if smart && (!current || usable) {
        Recheck::HealthOnly
    } else if !current {
        Recheck::Skip
    } else if usable {
        Recheck::Keep
    } else {
        Recheck::Reselect
    })
}
fn normalize_github_url(input: &str) -> Result<(String, String), String> {
    let trimmed = input.trim();
    if trimmed.len() > 4_096 {
        return Err("下载地址过长".into());
    }
    let mut url = Url::parse(trimmed).map_err(|_| "请输入完整的 GitHub 地址")?;
    if url.scheme() != "https"
        || !matches!(
            url.host_str(),
            Some("github.com" | "raw.githubusercontent.com")
        )
    {
        return Err(
            "仅支持 https://github.com/ 或 https://raw.githubusercontent.com/ 下的地址".into(),
        );
    }
    if url.port().is_some_and(|port| port != 443) {
        return Err("GitHub 下载地址不能指定自定义端口".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("下载地址不能包含用户名、密码或 Token".into());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("下载地址不能包含查询参数或片段".into());
    }
    let file_name = url
        .path_segments()
        .and_then(|parts| parts.filter(|part| !part.is_empty()).next_back())
        .unwrap_or("github.com")
        .to_owned();
    if url.port() == Some(443) {
        url.set_port(None).map_err(|_| "无法规范化下载地址")?;
    }
    Ok((url.to_string(), file_name))
}

pub fn download_target(original_url: &str, base: &str) -> Result<[String; 3], String> {
    let (original_url, file_name) = normalize_github_url(original_url)?;
    let accelerated_url = if let Some(suffix) = original_url.strip_prefix("https://github.com/") {
        format!("{}{suffix}", base)
    } else if original_url.starts_with("https://raw.githubusercontent.com/") {
        let proxy_base = base
            .strip_suffix("https://github.com/")
            .ok_or_else(|| "下载线路格式无效".to_string())?;
        format!("{proxy_base}{original_url}")
    } else {
        return Err("下载地址不是受支持的 GitHub HTTPS 地址".into());
    };
    Ok([original_url, accelerated_url, file_name])
}

pub fn classify_clone(tail: &[u8]) -> Result<Outcome, String> {
    Ok(classify(tail))
}
#[cfg_attr(feature = "ffi", inline(never))]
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

use super::ProbeReason;
pub fn classify_probe(raw: &str) -> Result<(ProbeReason, bool), String> {
    let lower = raw.to_ascii_lowercase();
    // Do not classify a repository name such as "org/timeout" as an outage.
    let reason = lower
        .rsplit_once("': ")
        .map_or(lower.as_str(), |(_, reason)| reason);
    Ok(
        if reason.contains("authentication") || reason.contains("terminal prompts disabled") {
            (ProbeReason::Auth, false)
        } else if reason.contains("returned error: 429") {
            (ProbeReason::Limited, true)
        } else if reason.contains("not found") || reason.contains("returned error: 4") {
            (ProbeReason::NotFound, false)
        } else if reason.contains("timed out") || reason.contains("timeout") {
            (ProbeReason::Timeout, true)
        } else if reason.contains("could not resolve host")
            || reason.contains("name or service not known")
        {
            (ProbeReason::Dns, true)
        } else if reason.contains("ssl") || reason.contains("tls") || reason.contains("certificate")
        {
            (ProbeReason::Tls, true)
        } else if reason.contains("failed to connect")
            || reason.contains("connection refused")
            || reason.contains("connection reset")
            || reason.contains("returned error: 5")
        {
            (ProbeReason::Connect, true)
        } else if reason.contains("redirect") {
            (ProbeReason::Redirect, false)
        } else if reason.contains("html") || reason.contains("content-type") {
            (ProbeReason::Html, false)
        } else {
            (ProbeReason::Unknown, false)
        },
    )
}

fn repository_path(path: &str) -> Option<String> {
    let original = format!("https://github.com/{path}");
    let repository = normalize_repository_url(&original).ok()?;
    // Keep Git's original spelling, but reject paths changed by URL normalization.
    (original == repository || Some(original.as_str()) == repository.strip_suffix(".git"))
        .then_some(repository)
}

use super::Route;
pub fn route_request(
    get: bool,
    path: &str,
    query: Option<&str>,
) -> Result<(Route, String), String> {
    let Some(path) = path.strip_prefix('/') else {
        return Ok((Route::NotFound, String::new()));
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
            return Ok((Route::Invalid, String::new()));
        }
        return Ok((Route::Lfs, String::new()));
    }
    if !get {
        return Ok((Route::Method, String::new()));
    }
    let Some(path) = path.strip_suffix("/info/refs") else {
        return Ok((Route::NotFound, String::new()));
    };
    let Some(query @ ("service=git-upload-pack" | "service=git-receive-pack")) = query else {
        return Ok((Route::Invalid, String::new()));
    };
    let Some(repository) = repository_path(path) else {
        return Ok((Route::Invalid, String::new()));
    };
    Ok(if query == "service=git-upload-pack" {
        (Route::Read, repository)
    } else {
        (Route::Write, String::new())
    })
}
#[cfg_attr(feature = "ffi", inline(never))]
fn longest_prefix(raw: &str, bases: &[&str]) -> Option<usize> {
    bases
        .iter()
        .enumerate()
        .filter(|(_, base)| raw.starts_with(**base))
        .max_by_key(|(_, base)| base.len())
        .map(|(i, _)| i)
}
pub fn match_rewrite(raw: &str, bases: &[&str]) -> Result<Option<usize>, String> {
    Ok(longest_prefix(raw, bases))
}
