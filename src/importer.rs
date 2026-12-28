use crate::models::{NodeImportFile, NodeImportItem};
use url::Url;

pub use gitboost_core::{normalize_repository_url, normalize_rewrite_base};

pub fn default_node_name(base: &str) -> String {
    Url::parse(base)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_else(|| "未命名节点".into())
}

pub fn parse_import_text(text: &str) -> Result<Vec<NodeImportItem>, String> {
    let trimmed = text.trim();
    if trimmed.starts_with('{') {
        let file: NodeImportFile =
            serde_json::from_str(trimmed).map_err(|error| format!("JSON 格式错误：{error}"))?;
        if file.schema_version != 1 {
            return Err(format!("不支持 schemaVersion {}", file.schema_version));
        }
        return Ok(file.nodes);
    }
    Ok(trimmed
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| NodeImportItem {
            enabled: true,
            name: None,
            rewrite_base: line.trim().into(),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_fixed_prefix() {
        assert_eq!(
            normalize_rewrite_base(" https://fastgit.cc/https://github.com/ ").unwrap(),
            "https://fastgit.cc/https://github.com/"
        );
    }

    #[test]
    fn expands_proxy_addresses_to_fixed_prefixes() {
        assert_eq!(
            normalize_rewrite_base("https://fastgit.cc").unwrap(),
            "https://fastgit.cc/https://github.com/"
        );
        assert_eq!(
            normalize_rewrite_base("https://proxy.example/service/").unwrap(),
            "https://proxy.example/service/https://github.com/"
        );
        assert_eq!(
            normalize_rewrite_base("https://fastgit.cc/https://github.com").unwrap(),
            "https://fastgit.cc/https://github.com/"
        );
    }

    #[test]
    fn rejects_credentials_queries_and_wrong_shape() {
        assert_eq!(
            normalize_rewrite_base("https://token@fastgit.cc/https://github.com/").unwrap_err(),
            "地址中不能包含用户名、密码或 Token"
        );
        assert!(normalize_rewrite_base("https://fastgit.cc/https://github.com/?token=x").is_err());
        for token in ['{', '}', '<', '>', '$', '*'] {
            let input = format!("https://fastgit.cc/路径{token}");
            assert_eq!(
                normalize_rewrite_base(&input).unwrap_err(),
                "不接受占位符或通配符"
            );
        }
        assert!(normalize_rewrite_base("http://fastgit.cc").is_err());
    }

    #[test]
    fn normalizes_repository() {
        assert_eq!(
            normalize_repository_url("https://github.com/openai/codex/").unwrap(),
            "https://github.com/openai/codex.git"
        );
        assert_eq!(
            normalize_repository_url("anthropics/skills.git").unwrap(),
            "https://github.com/anthropics/skills.git"
        );
        assert_eq!(
            normalize_repository_url("anthropics/skills").unwrap(),
            "https://github.com/anthropics/skills.git"
        );
        assert_eq!(
            normalize_repository_url("github.com/anthropics/skills").unwrap(),
            "https://github.com/anthropics/skills.git"
        );
        assert_eq!(
            normalize_repository_url("https://github.com/openai/codex/issues").unwrap_err(),
            "仓库地址必须是 github.com/owner/repository"
        );
        assert_eq!(
            normalize_repository_url("https://github.com:443/owner/repo.name").unwrap(),
            "https://github.com/owner/repo.name.git"
        );
        assert_eq!(
            normalize_repository_url("  org-1/repo_1/  ").unwrap(),
            "https://github.com/org-1/repo_1.git"
        );
    }

    #[test]
    fn rejects_invalid_repository_addresses() {
        for input in [
            "",
            "   ",
            "\0",
            "owner",
            "owner/repo/extra",
            "owner/",
            "http://github.com/owner/repo",
            "other.example/anthropics/skills.git",
            "https://other.example/owner/repo",
            "https://github.com:8443/owner/repo",
            "https://user:token@github.com/owner/repo",
            "https://github.com/owner/repo?token=x",
            "https://github.com/owner/repo#fragment",
            "https://github.com/所有者/repo",
            "https://github.com/org/仓库",
            "org_name/repo",
            "org.name/repo",
            "org/repo+name",
            "https://github.com/owner/re po",
            "ssh://git@github.com/owner/repo",
            "git@github.com:owner/repo.git",
        ] {
            assert!(
                normalize_repository_url(input).is_err(),
                "unexpectedly accepted {input:?}"
            );
        }
    }
}
