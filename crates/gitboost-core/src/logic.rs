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
        100_000 - (u64::from(success_count) * 100_000 / u64::from(attempt_count))
    };
    failure_penalty + success_rate_penalty + median_latency_ms.unwrap_or(u64::MAX / 4)
}
