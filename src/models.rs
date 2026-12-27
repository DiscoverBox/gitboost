use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const SCHEMA_VERSION: u32 = 1;
pub const FASTGIT_REWRITE_BASE: &str = "https://fastgit.cc/https://github.com/";
pub const TEST_REPOSITORY: &str = "https://github.com/octocat/Hello-World.git";
pub const DEFAULT_HEALTH_CHECK_MINUTES: u32 = 24 * 60;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub schema_version: u32,
    #[serde(default)]
    pub smart_retry: bool,
    pub acceleration_enabled: bool,
    pub route_scope: RouteScope,
    #[serde(default = "default_true")]
    pub auto_discover_public_repos: bool,
    pub current_node_id: Option<String>,
    pub health_check_minutes: u32,
    pub launch_at_login: bool,
    pub log_level: String,
    #[serde(default)]
    pub mcp_enabled: bool,
    #[serde(default = "default_true")]
    pub usage_logging_enabled: bool,
    pub last_applied_at: Option<DateTime<Utc>>,
    // 用户是否已确认“读取流量经过第三方节点”的隐私提示；与 last_applied_at（配置写入时间）语义独立
    #[serde(default)]
    pub consent_acknowledged_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub discovery_consent: bool,
}

fn default_true() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            smart_retry: false,
            acceleration_enabled: false,
            route_scope: RouteScope::Allowlist,
            auto_discover_public_repos: true,
            current_node_id: None,
            health_check_minutes: DEFAULT_HEALTH_CHECK_MINUTES,
            launch_at_login: false,
            log_level: "info".into(),
            mcp_enabled: false,
            usage_logging_enabled: true,
            last_applied_at: None,
            consent_acknowledged_at: None,
            discovery_consent: false,
        }
    }
}

impl Settings {
    pub fn requires_routes(&self) -> bool {
        self.route_scope == RouteScope::Allowlist && !self.auto_discover_public_repos
    }

    pub fn discovery_requested(&self) -> bool {
        self.route_scope == RouteScope::Allowlist && self.auto_discover_public_repos
    }

    pub fn has_consent(&self) -> bool {
        self.consent_acknowledged_at.is_some()
            && (!self.discovery_requested() || self.discovery_consent)
    }

    pub fn discovery_active(&self) -> bool {
        self.acceleration_enabled && self.discovery_requested()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RouteScope {
    Allowlist,
    Global,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NodeStatus {
    Untested,
    Available,
    Slow,
    Incompatible,
    Unavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeDefinition {
    pub id: String,
    pub name: String,
    pub rewrite_base: String,
    pub enabled: bool,
    pub built_in: bool,
}

#[cfg(test)]
impl NodeDefinition {
    pub fn fastgit() -> Self {
        Self {
            id: FASTGIT_REWRITE_BASE.into(),
            name: "FastGit".into(),
            rewrite_base: FASTGIT_REWRITE_BASE.into(),
            enabled: true,
            built_in: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthSummary {
    pub status: NodeStatus,
    pub in_auto_pool: bool,
    pub success_count: u32,
    pub attempt_count: u32,
    pub median_latency_ms: Option<u64>,
    pub consecutive_failures: u32,
    pub checked_at: Option<DateTime<Utc>>,
    pub failure_reason: Option<String>,
    #[serde(default)]
    pub slow_until: Option<DateTime<Utc>>,
    #[serde(default)]
    pub recent_latencies_ms: Vec<u64>,
}

impl Default for HealthSummary {
    fn default() -> Self {
        Self {
            status: NodeStatus::Untested,
            in_auto_pool: false,
            success_count: 0,
            attempt_count: 0,
            median_latency_ms: None,
            consecutive_failures: 0,
            checked_at: None,
            failure_reason: None,
            slow_until: None,
            recent_latencies_ms: vec![],
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeEntry {
    #[serde(flatten)]
    pub node: NodeDefinition,
    pub health: HealthSummary,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeTestProgress {
    pub completed: usize,
    pub total: usize,
    pub finished: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteEntry {
    pub id: String,
    pub repository_url: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentSummary {
    pub git_available: bool,
    pub git_path: Option<String>,
    pub git_version: Option<String>,
    pub include_registered: bool,
    pub config_path: String,
    pub conflicts: usize,
    pub conflict_scan_error: Option<String>,
    pub trace2_target_overridden: bool,
    pub discovery_warning: Option<String>,
    pub routing_active: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSnapshot {
    pub settings: Settings,
    pub nodes: Vec<NodeEntry>,
    pub routes: Vec<RouteEntry>,
    pub environment: EnvironmentSummary,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RejectedImport {
    pub input: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportResult {
    pub imported: usize,
    pub duplicates: usize,
    pub rejected: Vec<RejectedImport>,
    pub nodes: Vec<NodeEntry>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadTarget {
    pub original_url: String,
    pub accelerated_url: String,
    pub file_name: String,
    pub node_id: String,
    pub node_name: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadFailure {
    pub message: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadAttempt {
    pub target: DownloadTarget,
    pub attempted_node_ids: Vec<String>,
    pub has_remaining: bool,
    pub failure: Option<DownloadFailure>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticReport {
    pub generated_at: DateTime<Utc>,
    pub git_path: Option<String>,
    pub git_version: Option<String>,
    pub config_path: String,
    pub include_registered: bool,
    pub conflicts: Vec<String>,
    pub conflict_scan_error: Option<String>,
    pub original_url: String,
    pub fetch_url: Option<String>,
    pub push_url: Option<String>,
    pub explicit_push_url: Option<String>,
    pub repository_error: Option<String>,
    pub warnings: Vec<String>,
    pub report_text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UsageRoute {
    Accelerated,
    Direct,
    Other,
}

#[derive(Debug)]
pub struct CompletedTrace {
    pub occurred_at: DateTime<Utc>,
    pub command: String,
    pub original_url: Option<String>,
    pub effective_url: String,
    pub exit_code: i32,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageEvent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempts: Option<u8>,
    pub id: String,
    pub occurred_at: DateTime<Utc>,
    pub command: String,
    pub repository: String,
    pub route: UsageRoute,
    pub node_name: Option<String>,
    pub connection_host: String,
    pub succeeded: bool,
    pub exit_code: i32,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageLogSnapshot {
    pub enabled: bool,
    pub listening: bool,
    pub events: Vec<UsageEvent>,
    pub storage_path: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeImportFile {
    pub schema_version: u32,
    pub nodes: Vec<NodeImportItem>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeImportItem {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub name: Option<String>,
    pub rewrite_base: String,
}
