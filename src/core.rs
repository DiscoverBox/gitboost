use crate::{
    control::{Attempt, Plan},
    downloads, git, http,
    importer::{
        default_node_name, normalize_repository_url, normalize_rewrite_base, parse_import_text,
    },
    models::*,
    router::DiscoveryRouter,
    storage::{
        append_log, append_usage_event, atomic_write, atomic_write_json, backup_file, clear_logs,
        ensure_dir, load_json, load_or_rebuild_json, load_usage_events,
    },
};
use aes_gcm::{aead::Aead, Aes256Gcm, KeyInit, Nonce};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use chrono::Utc;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    time::Duration,
};
use tempfile::NamedTempFile;
use uuid::Uuid;

const SYSTEM_NODE_CATALOG_URLS: [&str; 3] = [
    "https://cdn.jsdelivr.net/gh/DiscoverBox/gitboost@main/nodes.enc.json",
    "https://cdn.bili33.top/gh/DiscoverBox/gitboost@main/nodes.enc.json",
    "https://cdn.jsdmirror.com/gh/DiscoverBox/gitboost@main/nodes.enc.json",
];
const SYSTEM_NODE_CATALOG_KEY: [u8; 32] = [
    0x2d, 0xbf, 0x43, 0xf2, 0x77, 0xa1, 0x09, 0x79, 0xcb, 0x9e, 0x06, 0xe7, 0x2b, 0x0d, 0xdb, 0x71,
    0x0c, 0xb6, 0x0d, 0x23, 0xb1, 0xb7, 0xc4, 0x65, 0x4a, 0xa1, 0xf6, 0x73, 0x46, 0x7b, 0xd9, 0x69,
];
const MAX_SYSTEM_NODES: usize = 100;
const CATALOG_MAX_BYTES: usize = 262_144;
const NODE_TEST_CONCURRENCY: usize = 4;
#[cfg(test)]
const AUTO_POOL_NODE_TARGET: usize = gitboost_core::POOL_SIZE;
#[cfg(test)]
const DOWNLOAD_BATCH_SIZE: usize = gitboost_core::BATCH;
const HEALTH_CHECK_INTERVALS: [u32; 6] = [
    0,
    60,
    8 * 60,
    DEFAULT_HEALTH_CHECK_MINUTES,
    7 * 24 * 60,
    30 * 24 * 60,
];

pub struct AppCore {
    paths: AppPaths,
    instance: fs::File,
    lock: Mutex<()>,
    rechecking: Mutex<HashSet<String>>,
    full_node_test_lock: Mutex<()>,
    full_node_test_result: Mutex<Option<Result<Vec<NodeEntry>, String>>>,
    usage_listening: AtomicBool,
    router: Mutex<Option<DiscoveryRouter>>,
    pub on_probe_failure: std::sync::OnceLock<crate::router::Recheck>,
    exiting: AtomicBool,
}

impl Drop for AppCore {
    fn drop(&mut self) {
        self.router.get_mut().take();
        // A concurrently spawned child can briefly inherit an open file
        // descriptor before exec. Release ownership explicitly on restart.
        let _ = self.instance.unlock();
    }
}

struct CatalogUpdate {
    changed: bool,
    recovery_applied_at: Option<chrono::DateTime<Utc>>,
}

struct NodePoolTestResult {
    tested: Vec<(String, HealthSummary)>,
    pool_ids: HashSet<String>,
}

enum AutomaticPoolUpdate {
    Rebuild,
    Include(String),
    Replace(HashSet<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FailoverOutcome {
    Skipped,
    Unconfirmed,
    Switched { from: String, to: String },
    FellBackToDirect { from: String },
}

#[derive(Deserialize)]
struct EncryptedSystemCatalog {
    version: u8,
    nonce: String,
    ciphertext: String,
}

#[derive(Debug)]
struct AppPaths {
    root: PathBuf,
    settings: PathBuf,
    nodes: PathBuf,
    system_nodes: PathBuf,
    health: PathBuf,
    routes: PathBuf,
    gitconfig: PathBuf,
    backups: PathBuf,
    logs: PathBuf,
    trace_socket: PathBuf,
}

// The final action commits routing. Only the files changed before it need undoing.
fn with_rollback(
    paths: &[&Path],
    apply: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let before = paths
        .iter()
        .map(|path| fs::read(path).map_err(|error| format!("无法读取 {}：{error}", path.display())))
        .collect::<Result<Vec<_>, _>>()?;
    if let Err(mut error) = apply() {
        for (path, original) in paths.iter().zip(before).rev() {
            if fs::read(path).is_ok_and(|current| current == original) {
                continue;
            }
            if let Err(rollback) = atomic_write(path, &original) {
                error.push_str(&format!("，回滚 {} 失败：{rollback}", path.display()));
            }
        }
        return Err(error);
    }
    Ok(())
}

impl AppCore {
    pub fn new(root: PathBuf) -> Result<Self, String> {
        Self::open(root)?.ok_or_else(|| "此数据目录已有运行中的 GitBoost".into())
    }

    pub fn open(root: PathBuf) -> Result<Option<Self>, String> {
        // A missing library must not make valid node files look corrupt.
        gitboost_core::ensure_loaded()?;
        let paths = AppPaths {
            settings: root.join("settings.json"),
            nodes: root.join("nodes.json"),
            system_nodes: root.join("system-nodes.json"),
            health: root.join("health.json"),
            routes: root.join("routes.json"),
            gitconfig: root.join("gitboost.gitconfig"),
            backups: root.join("backups"),
            logs: root.join("logs"),
            trace_socket: root.join(crate::usage::TRACE_SOCKET),
            root,
        };
        ensure_dir(&paths.root)?;
        // One process owns the shared Git rules, listener and Trace2 socket.
        // Closing the handle (including on a crash) releases the OS lock.
        let instance = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(paths.root.join("instance.lock"))
            .map_err(|e| format!("无法打开实例锁：{e}"))?;
        match instance.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => return Ok(None),
            Err(error) => return Err(format!("无法锁定数据目录：{error}")),
        }
        ensure_dir(&paths.backups)?;
        ensure_dir(&paths.logs)?;
        let core = Self {
            paths,
            instance,
            lock: Mutex::new(()),
            rechecking: Default::default(),
            full_node_test_lock: Mutex::new(()),
            full_node_test_result: Mutex::new(None),
            usage_listening: AtomicBool::new(false),
            router: Mutex::new(None),
            on_probe_failure: Default::default(),
            exiting: AtomicBool::new(false),
        };
        core.initialize()?;
        Ok(Some(core))
    }

    fn initialize(&self) -> Result<(), String> {
        let (mut settings, settings_rebuilt) = load_or_rebuild_json::<Settings>(
            &self.paths.settings,
            &self.paths.backups,
            "corrupt-settings.json",
        )?;
        if settings_rebuilt {
            self.log(
                "ERROR",
                "corrupt settings.json quarantined and rebuilt with safe defaults",
            );
        }
        // Stop unapproved routing before Git repair, which may itself fail.
        let missing_consent = settings.acceleration_enabled && !settings.has_consent();
        if missing_consent {
            settings.acceleration_enabled = false;
            settings.current_node_id = None;
        }
        let reset_interval = !HEALTH_CHECK_INTERVALS.contains(&settings.health_check_minutes);
        if reset_interval {
            settings.health_check_minutes = DEFAULT_HEALTH_CHECK_MINUTES;
        }
        if missing_consent || reset_interval {
            atomic_write_json(&self.paths.settings, &settings)?;
        }
        self.initialize_node_files(&mut settings)?;
        let (_, health_rebuilt) = load_or_rebuild_json::<HashMap<String, HealthSummary>>(
            &self.paths.health,
            &self.paths.backups,
            "corrupt-health.json",
        )?;
        if health_rebuilt {
            self.log(
                "ERROR",
                "corrupt or legacy health.json quarantined and rebuilt",
            );
        }
        let (_, routes_rebuilt) = load_or_rebuild_json::<Vec<RouteEntry>>(
            &self.paths.routes,
            &self.paths.backups,
            "corrupt-routes.json",
        )?;
        if routes_rebuilt {
            self.log(
                "ERROR",
                "corrupt routes.json quarantined and rebuilt with an empty allowlist",
            );
        }
        if !self.paths.gitconfig.exists() {
            atomic_write(
                &self.paths.gitconfig,
                b"# Managed by GitBoost. Acceleration is disabled.\n",
            )?;
        }
        Ok(())
    }

    fn initialize_node_files(&self, settings: &mut Settings) -> Result<(), String> {
        let mut custom = load_json::<Vec<NodeDefinition>>(&self.paths.nodes);
        let custom_corrupt = match &mut custom {
            Ok(nodes) => {
                let original_len = nodes.len();
                nodes.retain(Self::valid_custom_node);
                nodes.len() != original_len
            }
            Err(_) => true,
        };
        let system_corrupt = self.paths.system_nodes.exists()
            && load_json::<Vec<String>>(&self.paths.system_nodes)
                .and_then(normalize_system_urls)
                .is_err();
        if let Some(error) = gitboost_core::load_error() {
            return Err(error);
        }
        if custom_corrupt {
            backup_file(&self.paths.nodes, &self.paths.backups, "corrupt-nodes.json")?;
        }
        if system_corrupt {
            backup_file(
                &self.paths.system_nodes,
                &self.paths.backups,
                "corrupt-system-nodes.json",
            )?;
        }
        if custom_corrupt || system_corrupt {
            // Never silently route through a replacement catalog on restart.
            settings.acceleration_enabled = false;
            settings.current_node_id = None;
            atomic_write_json(&self.paths.settings, settings)?;
            self.log(
                "ERROR",
                "corrupt node list backed up, acceleration disabled",
            );
        }
        if custom_corrupt || !self.paths.nodes.exists() {
            atomic_write_json(&self.paths.nodes, &custom.unwrap_or_default())?;
        }
        if system_corrupt || !self.paths.system_nodes.exists() {
            atomic_write_json(
                &self.paths.system_nodes,
                &vec![release_string!(FASTGIT_REWRITE_BASE)],
            )?;
        }
        Ok(())
    }

    pub(crate) fn settings(&self) -> Result<Settings, String> {
        load_json(&self.paths.settings)
    }
    fn valid_custom_node(node: &NodeDefinition) -> bool {
        !node.built_in
            && !node.id.trim().is_empty()
            && normalize_rewrite_base(&node.rewrite_base).as_ref() == Ok(&node.rewrite_base)
    }

    fn custom_nodes(&self) -> Result<Vec<NodeDefinition>, String> {
        let nodes = load_json::<Vec<NodeDefinition>>(&self.paths.nodes)?;
        if !nodes.iter().all(Self::valid_custom_node) {
            if let Some(error) = gitboost_core::load_error() {
                return Err(error);
            }
            return Err("自定义线路文件有无效节点，请重启以备份并修复".into());
        }
        Ok(nodes)
    }
    fn nodes(&self) -> Result<Vec<NodeDefinition>, String> {
        let mut nodes = self.custom_nodes()?;
        let mut known: HashSet<String> =
            nodes.iter().map(|node| node.rewrite_base.clone()).collect();
        let system_urls: Vec<String> = load_json(&self.paths.system_nodes)?;
        for rewrite_base in normalize_system_urls(system_urls)? {
            if known.insert(rewrite_base.clone()) {
                nodes.push(NodeDefinition {
                    id: rewrite_base.clone(),
                    name: default_node_name(&rewrite_base),
                    rewrite_base,
                    enabled: true,
                    built_in: true,
                });
            }
        }
        Ok(nodes)
    }
    fn health(&self) -> Result<HashMap<String, HealthSummary>, String> {
        load_json(&self.paths.health)
    }
    fn routes(&self) -> Result<Vec<RouteEntry>, String> {
        load_json(&self.paths.routes)
    }

    pub fn trace_socket_path(&self) -> PathBuf {
        self.paths.trace_socket.clone()
    }

    pub fn refresh_system_nodes(&self) -> Result<bool, String> {
        let output = fetch_system_catalog()?;
        self.apply_system_catalog_update(&output, git::try_test_node)
    }

    fn apply_system_catalog_update<F>(&self, output: &[u8], test: F) -> Result<bool, String>
    where
        F: Fn(&NodeDefinition, &HealthSummary) -> Result<HealthSummary, String> + Sync,
    {
        let update = self.apply_system_catalog(output)?;
        if let Some(applied_at) = update.recovery_applied_at.as_ref() {
            let _run = self.full_node_test_lock.lock();
            *self.full_node_test_result.lock() = None;
            let nodes = self.nodes()?;
            let old_health = self.health()?;
            let result = test_node_pool(&nodes, &old_health, test, |_, _| {})?;
            self.persist_test_results(
                result.tested,
                AutomaticPoolUpdate::Replace(result.pool_ids),
            )?;
            self.resume_acceleration_after_catalog_refresh(applied_at)?;
        }
        Ok(update.changed)
    }

    fn apply_system_catalog(&self, output: &[u8]) -> Result<CatalogUpdate, String> {
        let urls = parse_system_catalog(output)?;
        let _guard = self.lock.lock();
        let current: Vec<String> = load_json(&self.paths.system_nodes)?;
        if current == urls {
            return Ok(CatalogUpdate {
                changed: false,
                recovery_applied_at: None,
            });
        }
        let mut available_ids: HashSet<String> = self
            .custom_nodes()?
            .into_iter()
            .map(|node| node.id)
            .collect();
        available_ids.extend(urls.iter().cloned());
        let mut settings = self.settings()?;
        let mut health = self.health()?;
        health.retain(|node_id, _| available_ids.contains(node_id));
        let current_removed = settings
            .current_node_id
            .as_ref()
            .is_some_and(|id| !available_ids.contains(id));
        if current_removed {
            settings.current_node_id = None;
        }
        let should_resume = current_removed && settings.acceleration_enabled;
        with_rollback(&[&self.paths.system_nodes, &self.paths.health], || {
            atomic_write_json(&self.paths.system_nodes, &urls)?;
            atomic_write_json(&self.paths.health, &health)?;
            // Commit routing last so a failed catalog update keeps the old listener alive.
            if should_resume {
                settings.acceleration_enabled = false;
                self.write_configuration(&mut settings, &[], &[])?;
            } else if current_removed {
                atomic_write_json(&self.paths.settings, &settings)?;
            }
            Ok(())
        })?;
        self.log(
            "INFO",
            &format!("system node catalog refreshed: nodes={}", urls.len()),
        );
        Ok(CatalogUpdate {
            changed: true,
            recovery_applied_at: if should_resume {
                settings.last_applied_at
            } else {
                None
            },
        })
    }

    pub fn system_node_refresh_failed(&self, message: &str) {
        self.log("ERROR", message);
    }

    pub fn configuration_refresh_failed(&self, message: &str) {
        self.log(
            "ERROR",
            &format!("startup configuration refresh failed: {message}"),
        );
    }

    pub fn set_usage_listening(&self, listening: bool) {
        self.usage_listening.store(listening, Ordering::Relaxed);
    }

    pub fn usage_listener_failed(&self, message: &str) {
        self.set_usage_listening(false);
        self.log("ERROR", message);
    }

    pub fn usage_connection_failed(&self, message: &str) {
        self.log("ERROR", message);
    }

    fn log(&self, level: &str, event: &str) {
        if level != "ERROR" {
            let Ok(settings) = self.settings() else {
                return;
            };
            if settings.log_level == "error" || (level == "DEBUG" && settings.log_level != "debug")
            {
                return;
            }
        }
        let _ = append_log(&self.paths.logs, level, event);
    }

    pub fn snapshot(&self) -> Result<AppSnapshot, String> {
        let settings = self.settings()?;
        let nodes = self.node_entries()?;
        let routes = self.routes()?;
        let (conflicts, conflict_scan_error) =
            match git::find_conflicts(&self.paths.gitconfig, None) {
                Ok(conflicts) => (conflicts.len(), None),
                Err(error) => (0, Some(error)),
            };
        let expected_trace2_target =
            format!("af_unix:stream:{}", self.paths.trace_socket.display());
        let trace2_target_overridden = settings.acceleration_enabled
            && git::effective_trace2_target().ok().flatten().as_deref()
                != Some(expected_trace2_target.as_str());
        let registered = git::include_registered(&self.paths.gitconfig);
        let port = self.router.lock().as_ref().map(|router| router.port);
        // The opt-in dialog needs the header warning before discovery is enabled.
        let check = if settings.route_scope == RouteScope::Allowlist {
            git::check_discovery_environment(port)
        } else {
            Ok(None)
        };
        let selected = nodes
            .iter()
            .find(|entry| {
                entry.node.enabled && Some(&entry.node.id) == settings.current_node_id.as_ref()
            })
            .map(|entry| &entry.node);
        let routing_active = settings.acceleration_enabled
            && settings.has_consent()
            && registered
            && (!settings.requires_routes() || !routes.is_empty())
            && git::build_config(
                &settings,
                selected,
                &routes,
                Some(&self.paths.trace_socket),
                port,
            )
            .is_ok_and(|expected| {
                fs::read_to_string(&self.paths.gitconfig)
                    .is_ok_and(|installed| installed == expected)
            })
            && (!settings.discovery_requested() || (port.is_some() && check.is_ok()));
        let discovery_warning = match check {
            Err(error) => Some(error),
            Ok(_) if settings.discovery_active() && !routing_active => {
                Some("自动发现配置未完全生效，请重新开启加速。".into())
            }
            Ok(warning) => warning,
        };
        let git_version = git::git_version();
        Ok(AppSnapshot {
            environment: EnvironmentSummary {
                git_available: git_version.is_some(),
                git_path: git::git_path(),
                git_version,
                include_registered: registered,
                routing_active,
                config_path: self.paths.gitconfig.display().to_string(),
                conflicts,
                conflict_scan_error,
                trace2_target_overridden,
                discovery_warning,
            },
            settings,
            nodes,
            routes,
        })
    }

    pub(crate) async fn plan_clone(&self, repository: &str) -> Result<Plan, String> {
        if normalize_repository_url(repository)? != repository {
            return Err("仓库地址未规范化".into());
        }
        let (pairs, settings, listed, discovery) = {
            let _guard = self.lock.lock();
            let settings = self.settings()?;
            if !self.retry_enabled(&settings) {
                return Ok(Plan::Passthrough);
            }
            let listed = self
                .routes()?
                .iter()
                .any(|r| r.repository_url.eq_ignore_ascii_case(repository));
            let discovery = self
                .router
                .lock()
                .as_ref()
                .filter(|r| Some(&r.node().id) == settings.current_node_id.as_ref())
                .map(|r| r.state.clone());
            (self.node_pairs()?, settings, listed, discovery)
        };
        let task = Uuid::new_v4().to_string();
        let discovered = settings.route_scope == RouteScope::Allowlist && !listed;
        let now = Utc::now();
        let rows: Vec<_> = pairs
            .iter()
            .map(|(node, h)| {
                let mut row = git::snapshot_node(node, h);
                row.base = &node.rewrite_base;
                row.cooling = h.slow_until.is_some_and(|until| until > now);
                row.current = Some(&node.id) == settings.current_node_id.as_ref();
                row
            })
            .collect();
        let ranked = gitboost_core::rank_nodes(gitboost_core::Purpose::Clone, &rows)?;
        let nodes: Vec<_> = ranked
            .indices
            .into_iter()
            .zip(ranked.bases)
            .map(|(i, base)| {
                let mut node = pairs[i].0.clone();
                node.rewrite_base = base;
                node
            })
            .collect();
        if nodes.is_empty() {
            return Ok(Plan::Direct { task });
        }
        if discovered {
            let Some(cache) = discovery.filter(|_| settings.discovery_active()) else {
                return Ok(Plan::Direct { task });
            };
            let public = cache.readable(repository.to_owned(), false).await?;
            let _guard = self.lock.lock();
            let current = self.settings()?;
            if !self.retry_enabled(&current) {
                return Ok(Plan::Passthrough);
            }
            if !public
                || !current.discovery_active()
                || !self
                    .router
                    .lock()
                    .as_ref()
                    .is_some_and(|router| std::sync::Arc::ptr_eq(&router.state, &cache))
                || !self.node_still_enabled(&nodes[0])?
            {
                return Ok(Plan::Direct { task });
            }
        }
        Ok(Plan::Accelerated {
            task,
            nodes,
            discovered,
            allow_direct: true,
        })
    }

    fn retry_enabled(&self, settings: &Settings) -> bool {
        settings.smart_retry
            && settings.acceleration_enabled
            && settings.has_consent()
            && !self.exiting.load(Ordering::Relaxed)
    }

    // A plan fixes the order, but each new transfer still needs an enabled destination.
    fn node_still_enabled(&self, planned: &NodeDefinition) -> Result<bool, String> {
        Ok(self.nodes()?.iter().any(|n| {
            n.enabled && n.id == planned.id && n.rewrite_base == planned.rewrite_base
        }))
    }

    pub(crate) fn record_attempt(
        &self,
        repository: &str,
        node: Option<&NodeDefinition>,
        next_node: Option<&NodeDefinition>,
        discovered: bool,
        result: &Attempt,
        duration_ms: u64,
        decision: gitboost_core::AttemptDecision,
    ) -> Result<bool, String> {
        let _guard = self.lock.lock();
        let settings = self.settings()?;
        let listed = self
            .routes()?
            .iter()
            .any(|r| r.repository_url.eq_ignore_ascii_case(repository));
        if let Some(node) = node {
            if decision.cooldown && self.node_still_enabled(node)? {
                let mut health = self.health()?;
                if let Some(h) = health.get_mut(&node.id) {
                    h.slow_until = Some(Utc::now() + chrono::Duration::minutes(15));
                    atomic_write_json(&self.paths.health, &health)?;
                }
            }
            if decision.invalidate
                && let Some(router) = self.router.lock().as_ref()
            {
                router.state.invalidate(repository);
            }
        }
        let proceed = decision.next.is_some()
            && !result.finished
            && self.retry_enabled(&settings)
            && (settings.route_scope == RouteScope::Global
                || listed
                || (discovered && settings.discovery_active()))
            && match next_node {
                Some(next) => self.node_still_enabled(next)?,
                None => true,
            };
        if !proceed && settings.usage_logging_enabled {
            let event = UsageEvent {
                id: result.task.clone(),
                attempts: Some(result.number),
                occurred_at: Utc::now(),
                command: "clone".into(),
                repository: if listed && !discovered {
                    repository.into()
                } else {
                    "未列入清单的仓库".into()
                },
                route: if node.is_some() {
                    UsageRoute::Accelerated
                } else {
                    UsageRoute::Direct
                },
                node_name: node.map(|n| n.name.clone()),
                connection_host: node
                    .map(|n| default_node_name(&n.rewrite_base))
                    .unwrap_or_else(|| "github.com".into()),
                succeeded: result.exit_code == 0,
                exit_code: result.exit_code,
                duration_ms,
            };
            if let Err(error) = append_usage_event(&self.paths.logs, &event) {
                self.log("ERROR", &format!("usage audit write failed: {error}"));
            }
        }
        Ok(proceed)
    }

    pub fn prepare_download_batch(
        &self,
        original_url: &str,
        excluded_node_ids: &[String],
    ) -> Result<(Vec<DownloadTarget>, bool), String> {
        let _guard = self.lock.lock();
        let settings = self.settings()?;
        let pairs = self.node_pairs()?;
        let rows: Vec<_> = pairs
            .iter()
            .map(|(node, h)| {
                let mut row = git::snapshot_node(node, h);
                row.current = Some(&node.id) == settings.current_node_id.as_ref();
                row.excluded = excluded_node_ids.contains(&node.id);
                row
            })
            .collect();
        let rank = gitboost_core::rank_nodes(gitboost_core::Purpose::Download, &rows)?;
        let targets = rank
            .indices
            .into_iter()
            .map(|i| downloads::prepare_target(original_url, &pairs[i].0))
            .collect::<Result<Vec<_>, _>>()?;
        if targets.is_empty() {
            return Err(if excluded_node_ids.is_empty() {
                "自动线路池中没有可用的下载节点".to_string()
            } else {
                "自动线路池中没有其他可用的下载线路".to_string()
            });
        }
        Ok((targets, rank.more))
    }

    fn node_entries(&self) -> Result<Vec<NodeEntry>, String> {
        let mut nodes = self.nodes()?;
        let health = self.health()?;
        nodes.sort_by_key(|node| !node.built_in);
        Ok(nodes
            .into_iter()
            .map(|node| NodeEntry {
                health: health.get(&node.id).cloned().unwrap_or_default(),
                node,
            })
            .collect())
    }

    pub fn import_nodes(&self, text: &str) -> Result<ImportResult, String> {
        let _guard = self.lock.lock();
        let items = parse_import_text(text)?;
        if items.len() > 1_000 {
            return Err("单次最多导入 1000 个节点".into());
        }
        let mut nodes = self.custom_nodes()?;
        let mut known: HashSet<String> = self
            .nodes()?
            .iter()
            .map(|node| node.rewrite_base.clone())
            .collect();
        let mut imported = 0;
        let mut duplicates = 0;
        let mut rejected = vec![];
        for item in items {
            match normalize_rewrite_base(&item.rewrite_base) {
                Ok(base) if known.contains(&base) => duplicates += 1,
                Ok(base) => {
                    let name = item
                        .name
                        .filter(|name| !name.trim().is_empty())
                        .unwrap_or_else(|| default_node_name(&base));
                    nodes.push(NodeDefinition {
                        id: Uuid::new_v4().to_string(),
                        name: name.trim().chars().take(80).collect(),
                        rewrite_base: base.clone(),
                        enabled: item.enabled,
                        built_in: false,
                    });
                    known.insert(base);
                    imported += 1;
                }
                Err(reason) => rejected.push(RejectedImport {
                    input: redact_import(&item.rewrite_base),
                    reason,
                }),
            }
        }
        if let Some(error) = gitboost_core::load_error() {
            return Err(error);
        }
        atomic_write_json(&self.paths.nodes, &nodes)?;
        self.log(
            "INFO",
            &format!(
                "node import completed: imported={imported}, duplicates={duplicates}, rejected={}",
                rejected.len()
            ),
        );
        Ok(ImportResult {
            imported,
            duplicates,
            rejected,
            nodes: self.node_entries()?,
        })
    }

    pub fn import_node_file(&self, path: &Path) -> Result<ImportResult, String> {
        let metadata = fs::metadata(path).map_err(|error| format!("无法读取导入文件：{error}"))?;
        if metadata.len() > 2 * 1024 * 1024 {
            return Err("节点文件不能超过 2 MB".into());
        }
        let text =
            fs::read_to_string(path).map_err(|error| format!("节点文件不是有效 UTF-8：{error}"))?;
        self.import_nodes(&text)
    }

    pub fn export_nodes(&self, path: &Path) -> Result<String, String> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Export<'a> {
            schema_version: u32,
            nodes: Vec<ExportNode<'a>>,
        }
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct ExportNode<'a> {
            enabled: bool,
            name: &'a str,
            rewrite_base: &'a str,
        }
        let nodes = self.custom_nodes()?;
        let value = Export {
            schema_version: SCHEMA_VERSION,
            nodes: nodes
                .iter()
                .map(|node| ExportNode {
                    enabled: node.enabled,
                    name: &node.name,
                    rewrite_base: &node.rewrite_base,
                })
                .collect(),
        };
        atomic_write_json(path, &value)?;
        Ok(path.display().to_string())
    }

    pub fn test_node(&self, node_id: &str) -> Result<NodeEntry, String> {
        let _run = self
            .full_node_test_lock
            .try_lock()
            .ok_or_else(|| "线路检测正在进行，请稍后再试".to_string())?;
        *self.full_node_test_result.lock() = None;
        self.test_node_locked(node_id, git::try_test_node)
    }

    fn test_node_locked<F>(&self, node_id: &str, test: F) -> Result<NodeEntry, String>
    where
        F: Fn(&NodeDefinition, &HealthSummary) -> Result<HealthSummary, String>,
    {
        let (node, tested) = self.test_node_health(node_id, test)?;
        self.persist_test_results(
            vec![(node.id.clone(), tested)],
            AutomaticPoolUpdate::Include(node.id.clone()),
        )?
        .into_iter()
        .find(|entry| entry.node.id == node.id)
        .ok_or_else(|| "节点在检测期间已被删除".to_string())
    }

    fn test_node_health<F>(
        &self,
        node_id: &str,
        test: F,
    ) -> Result<(NodeDefinition, HealthSummary), String>
    where
        F: Fn(&NodeDefinition, &HealthSummary) -> Result<HealthSummary, String>,
    {
        let node = self
            .nodes()?
            .into_iter()
            .find(|node| node.id == node_id)
            .ok_or_else(|| "节点不存在".to_string())?;
        let previous = self.health()?.remove(node_id).unwrap_or_default();
        let tested = test(&node, &previous)?;
        self.log(
            "INFO",
            &format!(
                "node test completed: id={}, status={:?}",
                node.id, tested.status
            ),
        );
        Ok((node, tested))
    }

    pub fn recheck_failed_node(&self, node_id: &str) -> Result<FailoverOutcome, String> {
        self.recheck(node_id, false)
    }

    pub(crate) fn recheck(&self, node_id: &str, smart: bool) -> Result<FailoverOutcome, String> {
        if !self.rechecking.lock().insert(node_id.into()) {
            return Ok(FailoverOutcome::Skipped);
        }
        let result = self.recheck_with(node_id, smart, git::try_test_node);
        self.rechecking.lock().remove(node_id);
        result
    }

    #[cfg(test)]
    fn recheck_failed_node_with<F>(&self, node_id: &str, test: F) -> Result<FailoverOutcome, String>
    where
        F: Fn(&NodeDefinition, &HealthSummary) -> HealthSummary,
    {
        self.recheck_with(node_id, false, |n, h| Ok(test(n, h)))
    }

    fn recheck_with<F>(
        &self,
        node_id: &str,
        smart: bool,
        test: F,
    ) -> Result<FailoverOutcome, String>
    where
        F: Fn(&NodeDefinition, &HealthSummary) -> Result<HealthSummary, String>,
    {
        let _run = if smart {
            self.full_node_test_lock.lock()
        } else if let Some(run) = self.full_node_test_lock.try_lock() {
            run
        } else {
            return Ok(FailoverOutcome::Skipped);
        };

        let before = self.settings()?;
        if !before.acceleration_enabled
            || (smart && !self.retry_enabled(&before))
            || (!smart && before.current_node_id.as_deref() != Some(node_id))
            || !self.nodes()?.iter().any(|n| n.id == node_id && n.enabled)
        {
            return Ok(FailoverOutcome::Skipped);
        }
        *self.full_node_test_result.lock() = None;
        let from = self
            .nodes()?
            .into_iter()
            .find(|node| node.id == node_id)
            .map(|node| node.name)
            .ok_or_else(|| "失败线路已不存在".to_string())?;

        let (node, mut tested) = self.test_node_health(node_id, test)?;
        let after = {
            let _guard = self.lock.lock();
            let current = self.settings()?;
            if !current.acceleration_enabled
                || (smart && !self.retry_enabled(&current))
                || !self.node_still_enabled(&node)?
            {
                return Ok(FailoverOutcome::Skipped);
            }
            use gitboost_core::Recheck;
            match gitboost_core::recheck_action(
                smart,
                current.current_node_id.as_deref() == Some(node_id),
                is_usable_health(&tested),
            )? {
                Recheck::HealthOnly => {
                    let mut health = self.health()?;
                    if let Some(previous) = health.get(node_id)
                        && previous.checked_at <= tested.checked_at
                    {
                        tested.slow_until = tested.slow_until.max(previous.slow_until);
                        tested.in_auto_pool = previous.in_auto_pool && is_usable_health(&tested);
                        health.insert(node.id, tested);
                        atomic_write_json(&self.paths.health, &health)?;
                    }
                    return Ok(FailoverOutcome::Unconfirmed);
                }
                Recheck::Skip => return Ok(FailoverOutcome::Skipped),
                Recheck::Keep => None,
                Recheck::Reselect => {
                    self.persist_test_results_locked(
                        vec![(node.id.clone(), tested)],
                        AutomaticPoolUpdate::Include(node.id),
                    )?;
                    Some(self.settings()?)
                }
            }
        };
        let outcome = match after
            .as_ref()
            .and_then(|settings| settings.current_node_id.as_deref())
        {
            Some(current) if current != node_id => {
                let to = self
                    .nodes()?
                    .into_iter()
                    .find(|node| node.id == current)
                    .map(|node| node.name)
                    .unwrap_or_else(|| "其他可用线路".into());
                FailoverOutcome::Switched { from, to }
            }
            None if after
                .as_ref()
                .is_some_and(|settings| !settings.acceleration_enabled) =>
            {
                FailoverOutcome::FellBackToDirect { from }
            }
            _ => FailoverOutcome::Unconfirmed,
        };
        let message = match &outcome {
            FailoverOutcome::Skipped => "automatic failover skipped".to_string(),
            FailoverOutcome::Unconfirmed => {
                format!("Git operation failed but node recheck passed: node={node_id}")
            }
            FailoverOutcome::Switched { .. } => {
                format!("automatic failover selected another node: previous={node_id}")
            }
            FailoverOutcome::FellBackToDirect { .. } => {
                format!("automatic failover restored direct routing: previous={node_id}")
            }
        };
        self.log("INFO", &message);
        Ok(outcome)
    }

    #[cfg(test)]
    pub fn test_all_nodes_with_progress<F>(&self, on_progress: F) -> Result<Vec<NodeEntry>, String>
    where
        F: Fn(usize, usize) + Sync,
    {
        let _run = self
            .full_node_test_lock
            .try_lock()
            .ok_or_else(|| "线路检测正在进行，请稍后再试".to_string())?;
        self.execute_full_node_test_locked(&on_progress)
    }

    pub fn test_all_nodes_or_join_with_progress<F>(
        &self,
        on_progress: F,
    ) -> Result<Vec<NodeEntry>, String>
    where
        F: Fn(usize, usize) + Sync,
    {
        let Some(_run) = self.full_node_test_lock.try_lock() else {
            let _run = self.full_node_test_lock.lock();
            if let Some(result) = self.full_node_test_result.lock().clone() {
                return result;
            }
            return self.execute_full_node_test_locked(&on_progress);
        };
        self.execute_full_node_test_locked(&on_progress)
    }

    pub fn test_background_nodes_with_progress<F>(
        &self,
        on_progress: F,
    ) -> Result<Vec<NodeEntry>, String>
    where
        F: Fn(usize, usize) + Sync,
    {
        let _run = self
            .full_node_test_lock
            .try_lock()
            .ok_or_else(|| "线路检测正在进行，请稍后再试".to_string())?;
        *self.full_node_test_result.lock() = None;
        self.test_background_nodes_locked(&on_progress)
    }

    fn execute_full_node_test_locked<F>(&self, on_progress: &F) -> Result<Vec<NodeEntry>, String>
    where
        F: Fn(usize, usize) + Sync,
    {
        *self.full_node_test_result.lock() = None;
        let result = self.test_all_nodes_locked(on_progress);
        *self.full_node_test_result.lock() = Some(result.clone());
        result
    }

    fn test_all_nodes_locked<F>(&self, on_progress: &F) -> Result<Vec<NodeEntry>, String>
    where
        F: Fn(usize, usize) + Sync,
    {
        let nodes = self.nodes()?;
        let old_health = self.health()?;
        let result = test_node_pool(&nodes, &old_health, git::try_test_node, on_progress)?;
        self.persist_test_results(result.tested, AutomaticPoolUpdate::Rebuild)
    }

    fn test_background_nodes_locked<F>(&self, on_progress: &F) -> Result<Vec<NodeEntry>, String>
    where
        F: Fn(usize, usize) + Sync,
    {
        let nodes = self.nodes()?;
        let old_health = self.health()?;
        let result = test_node_pool(&nodes, &old_health, git::try_test_node, on_progress)?;
        self.persist_test_results(result.tested, AutomaticPoolUpdate::Replace(result.pool_ids))
    }

    fn persist_test_results(
        &self,
        tested: Vec<(String, HealthSummary)>,
        pool_update: AutomaticPoolUpdate,
    ) -> Result<Vec<NodeEntry>, String> {
        let _guard = self.lock.lock();
        self.persist_test_results_locked(tested, pool_update)
    }

    fn persist_test_results_locked(
        &self,
        tested: Vec<(String, HealthSummary)>,
        pool_update: AutomaticPoolUpdate,
    ) -> Result<Vec<NodeEntry>, String> {
        let nodes = self.nodes()?;
        let live_ids: HashSet<&str> = nodes.iter().map(|node| node.id.as_str()).collect();
        self.log("DEBUG", &format!("node probes completed: {}", tested.len()));
        let tested_ids: HashSet<String> =
            tested.iter().map(|(node_id, _)| node_id.clone()).collect();
        let mut next_health = self.health()?;
        for (node_id, mut summary) in tested {
            if let Some(existing) = next_health.get(&node_id) {
                summary.slow_until = summary.slow_until.max(existing.slow_until);
            }
            let is_newer = next_health
                .get(&node_id)
                .is_none_or(|existing| existing.checked_at <= summary.checked_at);
            if is_newer {
                next_health.insert(node_id, summary);
            }
        }
        next_health.retain(|node_id, _| live_ids.contains(node_id.as_str()));
        let (candidate_ids, required_id): (HashSet<String>, Option<String>) = match pool_update {
            AutomaticPoolUpdate::Rebuild => (tested_ids, None),
            AutomaticPoolUpdate::Include(node_id) => (
                next_health
                    .iter()
                    .filter(|(_, summary)| summary.in_auto_pool)
                    .map(|(node_id, _)| node_id.clone())
                    .chain(std::iter::once(node_id.clone()))
                    .collect(),
                Some(node_id),
            ),
            AutomaticPoolUpdate::Replace(pool_ids) => (pool_ids, None),
        };
        let pool_ids =
            select_auto_pool(&nodes, &next_health, &candidate_ids, required_id.as_deref())?;
        for (node_id, summary) in &mut next_health {
            summary.in_auto_pool = pool_ids.contains(node_id);
        }
        with_rollback(&[&self.paths.health], || {
            atomic_write_json(&self.paths.health, &next_health)?;
            self.reselect_after_health_change()
        })?;
        self.node_entries()
    }

    pub fn health_check_due(
        &self,
        elapsed: Duration,
        initial_discovery_pending: bool,
    ) -> Result<bool, String> {
        let minutes = self.settings()?.health_check_minutes;
        if minutes == 0 {
            return Ok(false);
        }
        if elapsed >= Duration::from_secs(u64::from(minutes) * 60) {
            return Ok(true);
        }
        if !initial_discovery_pending {
            return Ok(false);
        }
        let plan = probe_plan(&self.nodes()?, &self.health()?)?;
        Ok(plan.usable < plan.target)
    }

    fn resume_acceleration_after_catalog_refresh(
        &self,
        expected_applied_at: &chrono::DateTime<Utc>,
    ) -> Result<(), String> {
        let _guard = self.lock.lock();
        let mut settings = self.settings()?;
        if settings.acceleration_enabled
            || settings.last_applied_at.as_ref() != Some(expected_applied_at)
        {
            return Ok(());
        }
        let pairs = self.node_pairs()?;
        let Some(node) = git::try_choose_node(&pairs)? else {
            return Ok(());
        };
        settings.current_node_id = Some(node.id.clone());
        settings.acceleration_enabled = true;
        self.write_configuration(&mut settings, &pairs, &self.routes()?)
    }

    fn reselect_after_health_change(&self) -> Result<(), String> {
        let mut settings = self.settings()?;
        if settings.acceleration_enabled {
            let pairs = self.node_pairs()?;
            settings.current_node_id = git::try_choose_node(&pairs)?.map(|node| node.id.clone());
            if settings.current_node_id.is_none() {
                settings.acceleration_enabled = false;
            }
            self.write_configuration(&mut settings, &pairs, &self.routes()?)?;
        }
        Ok(())
    }

    fn node_pairs(&self) -> Result<Vec<(NodeDefinition, HealthSummary)>, String> {
        let health = self.health()?;
        Ok(self
            .nodes()?
            .into_iter()
            .map(|node| {
                let summary = health.get(&node.id).cloned().unwrap_or_default();
                (node, summary)
            })
            .collect())
    }

    pub fn rename_node(&self, node_id: &str, name: &str) -> Result<AppSnapshot, String> {
        let trimmed = name.trim();
        if trimmed.is_empty() || trimmed.chars().count() > 80 {
            return Err("节点名称需为 1–80 个字符".into());
        }
        let _guard = self.lock.lock();
        let mut nodes = self.custom_nodes()?;
        let node = nodes
            .iter_mut()
            .find(|node| node.id == node_id)
            .ok_or_else(|| "节点不存在".to_string())?;
        node.name = trimmed.into();
        atomic_write_json(&self.paths.nodes, &nodes)?;
        self.snapshot()
    }

    pub fn set_node_enabled(&self, node_id: &str, enabled: bool) -> Result<AppSnapshot, String> {
        let _guard = self.lock.lock();
        let mut nodes = self.custom_nodes()?;
        let node = nodes
            .iter_mut()
            .find(|node| node.id == node_id)
            .ok_or_else(|| "节点不存在".to_string())?;
        node.enabled = enabled;
        let mut health = self.health()?;
        if !enabled {
            if let Some(summary) = health.get_mut(node_id) {
                summary.in_auto_pool = false;
            }
        }
        self.commit_custom_nodes(&nodes, &health)
    }

    pub fn delete_node(&self, node_id: &str) -> Result<AppSnapshot, String> {
        let _guard = self.lock.lock();
        let mut nodes = self.custom_nodes()?;
        if !nodes.iter().any(|node| node.id == node_id) {
            return Err("节点不存在".into());
        }
        nodes.retain(|node| node.id != node_id);
        let mut health = self.health()?;
        health.remove(node_id);
        self.commit_custom_nodes(&nodes, &health)
    }

    fn commit_custom_nodes(
        &self,
        nodes: &[NodeDefinition],
        health: &HashMap<String, HealthSummary>,
    ) -> Result<AppSnapshot, String> {
        with_rollback(&[&self.paths.nodes, &self.paths.health], || {
            atomic_write_json(&self.paths.nodes, &nodes)?;
            atomic_write_json(&self.paths.health, health)?;
            self.reselect_after_health_change()
        })?;
        self.snapshot()
    }

    pub fn trace2_target_conflict(&self) -> Result<Option<String>, String> {
        git::external_trace2_target(&self.paths.gitconfig)
    }

    fn check_enable(&self, settings: &Settings, replace_trace2_target: bool) -> Result<(), String> {
        if git::git_version().is_none() {
            return Err("未检测到系统 Git".into());
        }
        if !settings.has_consent() {
            return Err("首次开启加速前，请在 GitBoost 窗口中确认隐私提示".into());
        }
        if settings.requires_routes() && self.routes()?.is_empty() {
            return Err("仅加速清单为空，请先加入公开仓库或开启自动发现".into());
        }
        if !replace_trace2_target && git::external_trace2_target(&self.paths.gitconfig)?.is_some() {
            return Err("检测到其他工具正在使用 Git Trace2，请在 GitBoost 窗口中选择保留现有配置或切换到 GitBoost".into());
        }
        Ok(())
    }

    pub fn enable_with_progress(
        &self,
        replace_trace2_target: bool,
        progress: impl Fn(usize, usize) + Sync,
    ) -> Result<AppSnapshot, String> {
        if git::try_choose_node(&self.node_pairs()?)?.is_none() {
            let settings = self.settings()?;
            self.check_enable(&settings, replace_trace2_target)?;
            if settings.discovery_requested() {
                git::check_discovery_environment(None)?;
            }
            // Network probes run outside the configuration lock. Recheck on commit.
            self.test_all_nodes_or_join_with_progress(progress)?;
        }
        self.set_acceleration(true, replace_trace2_target)
    }

    pub fn set_acceleration(
        &self,
        enabled: bool,
        replace_trace2_target: bool,
    ) -> Result<AppSnapshot, String> {
        let _guard = self.lock.lock();
        let mut settings = self.settings()?;
        if enabled {
            self.check_enable(&settings, replace_trace2_target)?;
            settings.acceleration_enabled = true;
        } else {
            settings.current_node_id = None;
            settings.acceleration_enabled = false;
        }
        let pairs = self.node_pairs()?;
        if enabled {
            self.select_current(&mut settings, &pairs)?;
        }
        self.apply_configuration(
            &mut settings,
            &pairs,
            &self.routes()?,
            replace_trace2_target,
        )?;
        self.snapshot()
    }

    pub fn acknowledge_consent(&self) -> Result<AppSnapshot, String> {
        let _guard = self.lock.lock();
        let mut settings = self.settings()?;
        settings.consent_acknowledged_at = Some(Utc::now());
        settings.discovery_consent |= settings.discovery_requested();
        atomic_write_json(&self.paths.settings, &settings)?;
        self.snapshot()
    }

    fn select_current(
        &self,
        settings: &mut Settings,
        pairs: &[(NodeDefinition, HealthSummary)],
    ) -> Result<(), String> {
        settings.current_node_id = git::try_choose_node(pairs)?.map(|node| node.id.clone());
        if settings.current_node_id.is_none() {
            return Err("没有通过真实 Git 检测的可用节点".into());
        }
        Ok(())
    }

    pub fn set_route_scope(
        &self,
        scope: RouteScope,
        confirm_discovery: bool,
    ) -> Result<AppSnapshot, String> {
        let _guard = self.lock.lock();
        let mut settings = self.settings()?;
        let routes = self.routes()?;
        settings.route_scope = scope;
        settings.discovery_consent |= confirm_discovery && settings.discovery_requested();
        let pairs = self.node_pairs()?;
        self.write_configuration(&mut settings, &pairs, &routes)?;
        self.snapshot()
    }

    pub fn set_auto_discover_public_repos(&self, enabled: bool) -> Result<AppSnapshot, String> {
        let _guard = self.lock.lock();
        let mut settings = self.settings()?;
        if settings.route_scope != RouteScope::Allowlist {
            return Err("仅加速清单模式下可设置自动发现".into());
        }
        settings.auto_discover_public_repos = enabled;
        // Enabling from the switch always follows the discovery confirmation.
        settings.discovery_consent = enabled;
        if settings.acceleration_enabled {
            self.write_configuration(&mut settings, &self.node_pairs()?, &self.routes()?)?;
        } else {
            if enabled {
                git::check_discovery_environment(None)?;
            }
            atomic_write_json(&self.paths.settings, &settings)?;
        }
        self.snapshot()
    }

    pub fn add_route(&self, repository_url: &str) -> Result<AppSnapshot, String> {
        let normalized = normalize_repository_url(repository_url)?;
        let _guard = self.lock.lock();
        let mut routes = self.routes()?;
        let settings = self.settings()?;
        if settings.route_scope == RouteScope::Global {
            return Err("全局加速无需配置项目清单".into());
        }
        if routes
            .iter()
            .any(|route| route.repository_url == normalized)
        {
            return Err("该仓库已在清单中".into());
        }
        routes.push(RouteEntry {
            id: Uuid::new_v4().to_string(),
            repository_url: normalized,
            created_at: Utc::now(),
        });
        let mut settings = settings;
        let pairs = self.node_pairs()?;
        with_rollback(&[&self.paths.routes], || {
            atomic_write_json(&self.paths.routes, &routes)?;
            self.write_configuration(&mut settings, &pairs, &routes)
        })?;
        self.snapshot()
    }

    pub fn validate_route(&self, repository_url: &str) -> Result<String, String> {
        self.validate_route_with(repository_url, git::probe_repository)
    }

    fn validate_route_with<F>(&self, repository_url: &str, mut probe: F) -> Result<String, String>
    where
        F: FnMut(&NodeDefinition, &str) -> Result<git::RepositoryProbeStatus, git::GitFailure>,
    {
        let normalized = normalize_repository_url(repository_url)?;
        {
            let _guard = self.lock.lock();
            if self.settings()?.route_scope == RouteScope::Global {
                return Err("全局加速无需配置项目清单".into());
            }
            if self
                .routes()?
                .iter()
                .any(|route| route.repository_url == normalized)
            {
                return Err("该仓库已在清单中".into());
            }
        }

        let pairs = self.node_pairs()?;
        let candidates = git::default_order(&pairs)?;
        if candidates.is_empty() {
            return Err("没有通过真实 Git 检测的可用节点，请先在线路检测中完成测速".into());
        }

        for i in candidates {
            let node = &pairs[i].0;
            match probe(node, &normalized) {
                Ok(git::RepositoryProbeStatus::Readable) => return Ok(normalized),
                Ok(git::RepositoryProbeStatus::Empty) => {
                    return Err("仓库尚无提交，请完成首次提交后再加入加速清单".into());
                }
                Err(git::GitFailure::Core(e)) => return Err(e),
                Err(_) => {}
            }
        }
        Err("当前可用线路无法匿名读取该仓库，请确认它是公开仓库、检查地址或稍后重试".into())
    }

    pub fn delete_route(&self, route_id: &str) -> Result<AppSnapshot, String> {
        let _guard = self.lock.lock();
        let mut routes = self.routes()?;
        if !routes.iter().any(|route| route.id == route_id) {
            return Err("路由不存在".into());
        }
        routes.retain(|route| route.id != route_id);
        let mut settings = self.settings()?;
        let pairs = self.node_pairs()?;
        with_rollback(&[&self.paths.routes], || {
            atomic_write_json(&self.paths.routes, &routes)?;
            self.write_configuration(&mut settings, &pairs, &routes)
        })?;
        self.snapshot()
    }

    fn backup_configuration(&self, label: &str, accelerating: bool) -> Result<(), String> {
        if let Err(error) = backup_file(&self.paths.gitconfig, &self.paths.backups, label) {
            // Never prevent a return to direct Git access because the backup failed.
            if accelerating {
                return Err(error);
            }
            self.log("ERROR", &format!("配置备份失败：{error}"));
        }
        Ok(())
    }

    fn write_configuration(
        &self,
        settings: &mut Settings,
        pairs: &[(NodeDefinition, HealthSummary)],
        routes: &[RouteEntry],
    ) -> Result<(), String> {
        self.apply_configuration(settings, pairs, routes, false)
    }

    fn apply_configuration(
        &self,
        settings: &mut Settings,
        pairs: &[(NodeDefinition, HealthSummary)],
        routes: &[RouteEntry],
        replace_trace2: bool,
    ) -> Result<(), String> {
        if self.exiting.load(Ordering::Relaxed) {
            return Err("应用正在退出".into());
        }
        if settings.requires_routes() && routes.is_empty() {
            settings.acceleration_enabled = false;
            settings.current_node_id = None;
        }
        if settings.acceleration_enabled && !settings.has_consent() {
            return Err("请在 GitBoost 窗口中确认隐私提示后再开启加速".into());
        }
        let selected = settings.current_node_id.as_ref().and_then(|id| {
            pairs
                .iter()
                .find(|(node, health)| {
                    if &node.id != id || !node.enabled || !is_usable_health(health) {
                        return false;
                    }
                    health.in_auto_pool
                })
                .map(|(node, _)| node)
        });
        // Keep the live listener until both the effective Git rules and settings
        // have committed. Dropping an uncommitted listener rolls it back.
        let mut active = self.router.lock();
        let mut pending = None;
        let discovery_port = if settings.discovery_active() {
            let node = selected.ok_or("没有通过检测的可用节点")?;
            match active.as_ref() {
                Some(router)
                    if router.node().id == node.id
                        && router.node().rewrite_base == node.rewrite_base =>
                {
                    Some(router.port)
                }
                _ => {
                    let router = DiscoveryRouter::start(node, self.on_probe_failure.get().cloned())?;
                    let port = router.port;
                    pending = Some(router);
                    Some(port)
                }
            }
        } else {
            None
        };
        if discovery_port.is_some() {
            git::check_discovery_environment(discovery_port)?;
        }
        let content = git::build_config(
            settings,
            selected,
            routes,
            Some(&self.paths.trace_socket),
            discovery_port,
        )?;
        let preserve_external_trace = !settings.acceleration_enabled
            && git::external_trace2_target(&self.paths.gitconfig)?.is_some();
        if settings.acceleration_enabled {
            let mut candidate = NamedTempFile::new_in(&self.paths.root)
                .map_err(|error| format!("无法创建配置候选文件：{error}"))?;
            std::io::Write::write_all(&mut candidate, content.as_bytes())
                .map_err(|error| format!("无法写入配置候选：{error}"))?;
            candidate
                .as_file()
                .sync_all()
                .map_err(|error| format!("无法同步配置候选：{error}"))?;
            validate_configuration(
                candidate.path(),
                settings,
                selected,
                routes,
                discovery_port,
                ValidationEnvironment::ManagedConfigOnly,
            )?;
        }
        self.backup_configuration("gitboost.gitconfig", settings.acceleration_enabled)?;
        // Effective validation includes the managed file explicitly. Leave the
        // user's include order untouched until all local writes have succeeded.
        with_rollback(&[&self.paths.gitconfig, &self.paths.settings], || {
            atomic_write(&self.paths.gitconfig, content.as_bytes())?;
            if settings.acceleration_enabled {
                validate_configuration(
                    &self.paths.gitconfig,
                    settings,
                    selected,
                    routes,
                    discovery_port,
                    ValidationEnvironment::EffectiveGit,
                )
                .map_err(|error| format!("写入后的 Git 配置验证失败：{error}"))?;
            }
            settings.last_applied_at = Some(Utc::now());
            atomic_write_json(&self.paths.settings, settings)?;
            if preserve_external_trace {
                git::unregister_include(&self.paths.gitconfig)?;
            } else if settings.acceleration_enabled {
                git::register_include(&self.paths.gitconfig, replace_trace2)?;
            }
            Ok(())
        })?;
        if pending.is_some() || discovery_port.is_none() {
            *active = pending;
        }
        self.log(
            "INFO",
            &format!(
                "git configuration applied: enabled={}, scope={:?}",
                settings.acceleration_enabled, settings.route_scope
            ),
        );
        Ok(())
    }

    pub fn update_settings(&self, minutes: u32, log_level: &str) -> Result<AppSnapshot, String> {
        if !HEALTH_CHECK_INTERVALS.contains(&minutes) {
            return Err("不支持的检测周期".into());
        }
        if !["error", "info", "debug"].contains(&log_level) {
            return Err("不支持的日志级别".into());
        }
        let _guard = self.lock.lock();
        let mut settings = self.settings()?;
        settings.health_check_minutes = minutes;
        settings.log_level = log_level.into();
        atomic_write_json(&self.paths.settings, &settings)?;
        self.snapshot()
    }

    pub fn update_launch_at_login(&self, enabled: bool) -> Result<AppSnapshot, String> {
        let _guard = self.lock.lock();
        let mut settings = self.settings()?;
        settings.launch_at_login = enabled;
        atomic_write_json(&self.paths.settings, &settings)?;
        self.snapshot()
    }

    pub fn set_mcp_enabled(&self, enabled: bool) -> Result<AppSnapshot, String> {
        let _guard = self.lock.lock();
        let mut settings = self.settings()?;
        settings.mcp_enabled = enabled;
        atomic_write_json(&self.paths.settings, &settings)?;
        self.snapshot()
    }

    pub fn set_usage_logging(&self, enabled: bool) -> Result<AppSnapshot, String> {
        let _guard = self.lock.lock();
        let mut settings = self.settings()?;
        settings.usage_logging_enabled = enabled;
        let pairs = self.node_pairs()?;
        let routes = self.routes()?;
        self.write_configuration(&mut settings, &pairs, &routes)?;
        self.log(
            "INFO",
            if enabled {
                "sanitized usage audit enabled"
            } else {
                "sanitized usage audit disabled"
            },
        );
        self.snapshot()
    }

    pub fn refresh_registered_configuration(&self) -> Result<(), String> {
        let _guard = self.lock.lock();
        if self.router.lock().is_none() {
            self.remove_discovery_rule()?;
        }
        let registered = git::include_registered(&self.paths.gitconfig);
        let mut settings = self.settings()?;
        let routes = self.routes()?;
        let repaired_missing_consent = settings.acceleration_enabled && !settings.has_consent();
        if repaired_missing_consent {
            settings.acceleration_enabled = false;
            settings.current_node_id = None;
        }
        let repaired_empty_allowlist =
            settings.acceleration_enabled && settings.requires_routes() && routes.is_empty();
        if repaired_empty_allowlist {
            settings.acceleration_enabled = false;
            settings.current_node_id = None;
        }
        let repaired_disabled_state =
            !settings.acceleration_enabled && settings.current_node_id.is_some();
        if repaired_disabled_state {
            settings.current_node_id = None;
        }
        if !registered && !settings.acceleration_enabled {
            if repaired_missing_consent || repaired_empty_allowlist || repaired_disabled_state {
                atomic_write_json(&self.paths.settings, &settings)?;
            }
            return Ok(());
        }
        let pairs = self.node_pairs()?;
        if settings.acceleration_enabled {
            settings.current_node_id = git::try_choose_node(&pairs)?.map(|node| node.id.clone());
            settings.acceleration_enabled = settings.current_node_id.is_some();
        }
        self.write_configuration(&mut settings, &pairs, &routes)?;
        Ok(())
    }

    fn remove_discovery_rule(&self) -> Result<(), String> {
        let config = fs::read_to_string(&self.paths.gitconfig)
            .map_err(|error| format!("无法读取 GitBoost 配置：{error}"))?;
        let static_config = git::without_discovery(&config);
        if config != static_config {
            atomic_write(&self.paths.gitconfig, static_config.as_bytes())?;
        }
        Ok(())
    }

    pub fn shutdown(&self) {
        let _guard = self.lock.lock();
        self.exiting.store(true, Ordering::Relaxed);
        if let Err(error) = self.remove_discovery_rule() {
            self.log("ERROR", &format!("退出时移除本机路由失败：{error}"));
        }
        self.router.lock().take();
    }

    pub fn set_smart_retry(&self, enabled: bool) -> Result<AppSnapshot, String> {
        let _guard = self.lock.lock();
        let mut settings = self.settings()?;
        settings.smart_retry = enabled;
        atomic_write_json(&self.paths.settings, &settings)?;
        self.snapshot()
    }

    pub fn restore_git_config(&self) -> Result<AppSnapshot, String> {
        let _guard = self.lock.lock();
        let mut settings = self.settings()?;
        settings.smart_retry = false;
        settings.acceleration_enabled = false;
        settings.current_node_id = None;
        let content =
            git::build_config(&settings, None, &[], Some(&self.paths.trace_socket), None)?;
        self.backup_configuration("before-restore.gitconfig", false)?;
        with_rollback(&[&self.paths.gitconfig, &self.paths.settings], || {
            atomic_write(&self.paths.gitconfig, content.as_bytes())?;
            settings.last_applied_at = Some(Utc::now());
            atomic_write_json(&self.paths.settings, &settings)?;
            git::unregister_include(&self.paths.gitconfig)
        })?;
        self.router.lock().take();
        self.log(
            "INFO",
            "GitBoost include removed and managed rules restored to direct",
        );
        self.snapshot()
    }

    pub fn clear_logs(&self) -> Result<AppSnapshot, String> {
        let _guard = self.lock.lock();
        clear_logs(&self.paths.logs)?;
        self.snapshot()
    }

    pub fn usage_log(&self) -> Result<UsageLogSnapshot, String> {
        let settings = self.settings()?;
        let events = {
            let _guard = self.lock.lock();
            load_usage_events(&self.paths.logs, 200)?
        };
        Ok(UsageLogSnapshot {
            enabled: settings.usage_logging_enabled,
            listening: self.usage_listening.load(Ordering::Relaxed),
            events,
            storage_path: self.paths.logs.join("usage.jsonl").display().to_string(),
        })
    }

    pub fn observe_git_operation(&self, trace: CompletedTrace) -> Result<Option<String>, String> {
        let _guard = self.lock.lock();
        let settings = self.settings()?;
        let failed_read = trace.exit_code != 0
            && supports_automatic_failover(&trace.command)
            && settings.acceleration_enabled;
        // A loopback URL can represent a private GitHub repository. Never
        // send it to the usage log, even after a failed or stale redirect.
        if trace.effective_url.starts_with("http://") {
            return Ok(if failed_read && settings.discovery_active() {
                self.router
                    .lock()
                    .as_ref()
                    .map(|router| router.failed_read(&trace))
                    .transpose()?
                    .flatten()
            } else {
                None
            });
        }
        let nodes = self.nodes()?;
        let matched_node = match_rewrite_node(&trace.effective_url, &nodes)?;
        let failed_node_id = matched_node
            .filter(|node| {
                failed_read && settings.current_node_id.as_deref() == Some(node.id.as_str())
            })
            .map(|node| node.id.clone());
        let (route, node_name) = if let Some(node) = matched_node {
            (UsageRoute::Accelerated, Some(node.name.clone()))
        } else if url::Url::parse(&trace.effective_url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_owned))
            .is_some_and(|host| host.eq_ignore_ascii_case("github.com"))
        {
            (UsageRoute::Direct, None)
        } else {
            (UsageRoute::Other, None)
        };
        let repository = if let Some(url) = trace.original_url.as_deref() {
            sanitize_repository(url, match_rewrite_node(url, &nodes)?)
        } else {
            None
        }
        .or_else(|| sanitize_repository(&trace.effective_url, matched_node))
        .unwrap_or_else(|| "当前仓库".into());
        let connection_host = url::Url::parse(&trace.effective_url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_owned))
            .unwrap_or_else(|| "未知主机".into());
        if settings.usage_logging_enabled {
            if let Err(error) = append_usage_event(
                &self.paths.logs,
                &UsageEvent {
                    attempts: None,
                    id: Uuid::new_v4().to_string(),
                    occurred_at: trace.occurred_at,
                    command: trace.command,
                    repository,
                    route,
                    node_name,
                    connection_host,
                    succeeded: trace.exit_code == 0,
                    exit_code: trace.exit_code,
                    duration_ms: trace.duration_ms,
                },
            ) {
                self.log("ERROR", &format!("usage audit write failed: {error}"));
            }
        }
        Ok(failed_node_id)
    }

    pub fn diagnostics(&self, repository_path: Option<&Path>) -> Result<DiagnosticReport, String> {
        let settings = self.settings()?;
        let (explicit, repository_error) = match repository_path {
            Some(path) => match git::explicit_push_url(path) {
                Ok(value) => (value, None),
                Err(error) => (None, Some(error)),
            },
            None => (None, None),
        };
        let mut effective_error = None;
        let (original_url, fetch, push) = if let Some(path) = repository_path {
            let urls = if repository_error.is_none() {
                git::origin_urls(path)
                    .map_err(|error| effective_error = Some(error))
                    .ok()
            } else {
                None
            };
            match urls {
                Some((original, fetch, push)) => (original, Some(fetch), Some(push)),
                None => ("无法读取 origin".into(), None, None),
            }
        } else {
            let sample = self
                .routes()?
                .first()
                .map(|route| route.repository_url.clone())
                .unwrap_or_else(|| release_string!(TEST_REPOSITORY));
            match git::effective_urls(&self.paths.gitconfig, &sample) {
                Ok((fetch, push)) => (
                    sample,
                    Some(git::sanitize_url(&fetch)),
                    Some(git::sanitize_url(&push)),
                ),
                Err(error) => {
                    effective_error = Some(error);
                    (sample, None, None)
                }
            }
        };
        let conflict_repository = repository_path.filter(|_| repository_error.is_none());
        let (conflicts, conflict_scan_error) =
            match git::find_conflicts(&self.paths.gitconfig, conflict_repository) {
                Ok(conflicts) => (conflicts, None),
                Err(error) => (vec![], Some(git::redact_path(&error))),
            };
        let repository_error = repository_error.map(|error| git::redact_path(&error));
        let mut warnings = vec![];
        if explicit.is_some() {
            warnings.push(
                "该仓库设置了显式 pushurl，Git 可能忽略 pushInsteadOf；不要将其视为安全直连。"
                    .into(),
            );
        }
        if let Some(error) = repository_error.as_deref() {
            warnings.push(format!("仓库检查失败：{}。无法确认显式 pushurl。", error));
        }
        if let Some(error) = conflict_scan_error.as_deref() {
            warnings.push(format!(
                "URL 重写冲突检查失败：{}。当前不能确认是否存在冲突。",
                error
            ));
        }
        if let Some(error) = effective_error.as_deref() {
            warnings.push(format!(
                "有效 fetch/push 地址解析失败：{}。",
                git::redact_path(error)
            ));
        }
        if !conflicts.is_empty() {
            warnings
                .push("发现其他 URL 重写规则。GitBoost 没有覆盖它们，请按来源逐项检查。".into());
        }
        if settings.acceleration_enabled && settings.route_scope == RouteScope::Global {
            warnings.push(
                "全局加速无法自动识别私有仓库；所有 GitHub HTTPS 读取都会经过当前节点。".into(),
            );
        }
        let generated = Utc::now();
        let source = if repository_path.is_some() {
            "origin 保存值"
        } else {
            "示例 URL"
        };
        let git_path = git::git_path().map(|path| git::redact_path(&path));
        let config_path = git::redact_path(&self.paths.gitconfig.display().to_string());
        let include_registered = git::include_registered(&self.paths.gitconfig);
        let conflict_text = if let Some(error) = conflict_scan_error.as_deref() {
            format!("- 检查失败：{error}")
        } else if conflicts.is_empty() {
            "- 无".into()
        } else {
            conflicts
                .iter()
                .map(|line| format!("- {line}"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let explicit_text = if let Some(error) = repository_error.as_deref() {
            format!("检查失败：{error}")
        } else {
            explicit.as_deref().unwrap_or("未检测到").into()
        };
        let report_text = format!(
            "GitBoost 诊断报告\n生成时间: {generated}\nGit: {}\nGit 路径: {}\n配置: {}\ninclude: {}\n{source}: {}\nfetch: {}\npush: {}\n显式 pushurl: {}\n冲突:\n{}\n警告:\n{}",
            git::git_version().unwrap_or_else(|| "未找到".into()),
            git_path.as_deref().unwrap_or("未找到"),
            config_path,
            include_registered,
            original_url,
            fetch.as_deref().unwrap_or("无法解析"),
            push.as_deref().unwrap_or("无法解析"),
            explicit_text,
            conflict_text,
            if warnings.is_empty() { "- 无".into() } else { warnings.iter().map(|line| format!("- {line}")).collect::<Vec<_>>().join("\n") },
        );
        Ok(DiagnosticReport {
            generated_at: generated,
            git_path,
            git_version: git::git_version(),
            config_path,
            include_registered,
            conflicts,
            conflict_scan_error,
            original_url,
            fetch_url: fetch,
            push_url: push,
            explicit_push_url: explicit,
            repository_error,
            warnings,
            report_text,
        })
    }
}

#[derive(Clone, Copy)]
enum ValidationEnvironment {
    ManagedConfigOnly,
    EffectiveGit,
}

fn validate_configuration(
    config_path: &Path,
    settings: &Settings,
    selected: Option<&NodeDefinition>,
    routes: &[RouteEntry],
    discovery_port: Option<u16>,
    environment: ValidationEnvironment,
) -> Result<(), String> {
    let node = selected.ok_or_else(|| "没有通过检测的可用节点".to_string())?;
    let mut checks = Vec::new();
    match settings.route_scope {
        RouteScope::Global => {
            let repository = release_string!(TEST_REPOSITORY);
            let suffix = repository
                .strip_prefix("https://github.com/")
                .expect("内置测试地址始终是 GitHub HTTPS 地址");
            let expected = format!("{}{suffix}", node.rewrite_base);
            checks.push((repository, expected));
        }
        RouteScope::Allowlist => {
            if settings.requires_routes() && routes.is_empty() {
                return Err("仅加速清单为空".into());
            }
            for route in routes {
                let suffix = route
                    .repository_url
                    .strip_prefix("https://github.com/")
                    .ok_or_else(|| "清单路由不是 GitHub HTTPS 地址".to_string())?;
                checks.push((
                    route.repository_url.clone(),
                    format!("{}{suffix}", node.rewrite_base),
                ));
            }
            // Each normalized route can match at most one of these distinct owners.
            let unlisted = (0..=routes.len())
                .map(|index| {
                    format!("https://github.com/gitboost-validation-{index}/not-in-allowlist.git")
                })
                .find(|candidate| {
                    !routes.iter().any(|route| {
                        route
                            .repository_url
                            .strip_suffix(".git")
                            .is_some_and(|prefix| candidate.starts_with(prefix))
                    })
                })
                .ok_or_else(|| "无法构造清单外验证地址".to_string())?;
            let expected = if settings.discovery_active() {
                let port = discovery_port.ok_or("本机自动发现服务尚未启动")?;
                unlisted.replacen(
                    "https://github.com/",
                    &format!("http://127.0.0.1:{port}/"),
                    1,
                )
            } else {
                unlisted.clone()
            };
            checks.push((unlisted, expected));
        }
    }

    for (original, expected_fetch) in checks {
        let (fetch, push) = match environment {
            ValidationEnvironment::ManagedConfigOnly => {
                git::effective_urls_isolated(config_path, &original)
            }
            ValidationEnvironment::EffectiveGit => git::effective_urls(config_path, &original),
        }?;
        if fetch != expected_fetch {
            return Err(format!("配置未正确处理 fetch：{original}"));
        }
        if push != original {
            return Err(format!("配置未保持 push 直连：{original}"));
        }
    }
    Ok(())
}

fn sanitize_repository(raw: &str, matched: Option<&NodeDefinition>) -> Option<String> {
    let logical = matched
        .and_then(|node| raw.strip_prefix(&node.rewrite_base))
        .map(|suffix| format!("https://github.com/{suffix}"))
        .unwrap_or_else(|| raw.to_owned());
    let mut url = url::Url::parse(&logical).ok()?;
    if !url.host_str()?.eq_ignore_ascii_case("github.com") {
        return None;
    }
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);
    Some(url.to_string())
}

fn match_rewrite_node<'a>(
    raw: &str,
    nodes: &'a [NodeDefinition],
) -> Result<Option<&'a NodeDefinition>, String> {
    let bases: Vec<_> = nodes.iter().map(|n| n.rewrite_base.as_str()).collect();
    Ok(gitboost_core::match_rewrite(raw, &bases)?.map(|i| &nodes[i]))
}

fn redact_import(input: &str) -> String {
    if input.contains("://") {
        git::sanitize_url(input)
    } else {
        "[无法解析的地址]".into()
    }
}

fn is_usable_health(health: &HealthSummary) -> bool {
    matches!(health.status, NodeStatus::Available | NodeStatus::Slow)
}

fn supports_automatic_failover(command: &str) -> bool {
    matches!(command, "clone" | "fetch" | "pull" | "ls-remote")
}

fn select_auto_pool(
    nodes: &[NodeDefinition],
    health: &HashMap<String, HealthSummary>,
    candidate_ids: &HashSet<String>,
    required_id: Option<&str>,
) -> Result<HashSet<String>, String> {
    let rows: Vec<_> = nodes
        .iter()
        .map(|node| {
            let mut row = git::snapshot_node(
                node,
                health.get(&node.id).unwrap_or(&HealthSummary::default()),
            );
            row.candidate = candidate_ids.contains(&node.id);
            row.required = required_id == Some(node.id.as_str());
            row
        })
        .collect();
    let rank = gitboost_core::rank_nodes(gitboost_core::Purpose::Pool, &rows)?;
    Ok(rank
        .indices
        .into_iter()
        .map(|i| nodes[i].id.clone())
        .collect())
}

fn probe_plan(
    nodes: &[NodeDefinition],
    health: &HashMap<String, HealthSummary>,
) -> Result<gitboost_core::Probes, String> {
    let rows: Vec<_> = nodes
        .iter()
        .map(|n| git::snapshot_node(n, health.get(&n.id).unwrap_or(&HealthSummary::default())))
        .collect();
    gitboost_core::plan_probes(&rows)
}

fn test_node_pool<F>(
    nodes: &[NodeDefinition],
    old_health: &HashMap<String, HealthSummary>,
    test: F,
    on_progress: impl Fn(usize, usize) + Sync,
) -> Result<NodePoolTestResult, String>
where
    F: Fn(&NodeDefinition, &HealthSummary) -> Result<HealthSummary, String> + Sync,
{
    let plan = probe_plan(nodes, old_health)?;
    let usable_count = Mutex::new(0usize);
    on_progress(0, plan.target);
    let test_and_report = |node: &NodeDefinition, previous: &HealthSummary| {
        let summary = test(node, previous)?;
        if is_usable_health(&summary) {
            let mut usable = usable_count.lock();
            *usable += 1;
            on_progress(*usable, plan.target);
        }
        Ok(summary)
    };
    let order: Vec<_> = plan.order.into_iter().map(|i| nodes[i].clone()).collect();
    let (maintained, discovery) = order.split_at(plan.maintained);
    let mut tested = test_nodes_bounded(maintained, old_health, &test_and_report, |_, _| {})?;
    let mut usable = *usable_count.lock();
    let mut cursor = 0;
    while usable < plan.target && cursor < discovery.len() {
        let remaining = plan.target - usable;
        let batch_len = plan.batch.min(remaining).min(discovery.len() - cursor);
        let batch = &discovery[cursor..cursor + batch_len];
        let batch_results = test_nodes_bounded(batch, old_health, &test_and_report, |_, _| {})?;
        usable = *usable_count.lock();
        tested.extend(batch_results);
        cursor += batch_len;
    }
    let pool_ids = tested
        .iter()
        .filter(|(_, summary)| is_usable_health(summary))
        .map(|(node_id, _)| node_id.clone())
        .collect();
    Ok(NodePoolTestResult { tested, pool_ids })
}

fn test_nodes_bounded<F>(
    nodes: &[NodeDefinition],
    old_health: &HashMap<String, HealthSummary>,
    test: F,
    on_progress: impl Fn(usize, usize) + Sync,
) -> Result<Vec<(String, HealthSummary)>, String>
where
    F: Fn(&NodeDefinition, &HealthSummary) -> Result<HealthSummary, String> + Sync,
{
    let next = AtomicUsize::new(0);
    let completed = Mutex::new(0usize);
    let tested = Mutex::new(Vec::with_capacity(nodes.len()));
    on_progress(0, nodes.len());
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..NODE_TEST_CONCURRENCY.min(nodes.len()))
            .map(|_| {
                let next = &next;
                let completed = &completed;
                let tested = &tested;
                let test = &test;
                let on_progress = &on_progress;
                scope.spawn(move || {
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(node) = nodes.get(index) else {
                            return Ok::<(), String>(());
                        };
                        let previous = old_health.get(&node.id).cloned().unwrap_or_default();
                        let summary = test(node, &previous)?;
                        tested.lock().push((index, node.id.clone(), summary));
                        let mut completed = completed.lock();
                        *completed += 1;
                        on_progress(*completed, nodes.len());
                    }
                })
            })
            .collect();
        for handle in handles {
            handle
                .join()
                .map_err(|_| "节点检测线程异常结束".to_string())??;
        }
        Ok::<(), String>(())
    })?;
    let mut tested = tested.into_inner();
    tested.sort_by_key(|(index, _, _)| *index);
    let tested = tested
        .into_iter()
        .map(|(_, node_id, summary)| (node_id, summary))
        .collect();
    Ok(tested)
}

fn normalize_system_urls(urls: Vec<String>) -> Result<Vec<String>, String> {
    if urls.is_empty() {
        return Err(release_string!("系统节点目录不能为空"));
    }
    if urls.len() > MAX_SYSTEM_NODES {
        return Err(format!("系统节点目录最多包含 {MAX_SYSTEM_NODES} 个地址"));
    }
    let mut normalized = Vec::with_capacity(urls.len());
    let mut known = HashSet::new();
    for input in urls {
        let url = normalize_rewrite_base(&input)
            .map_err(|reason| format!("系统节点地址无效：{reason}"))?;
        if known.insert(url.clone()) {
            normalized.push(url);
        }
    }
    if normalized.is_empty() {
        return Err(release_string!("系统节点目录没有有效地址"));
    }
    Ok(normalized)
}

fn parse_system_catalog(bytes: &[u8]) -> Result<Vec<String>, String> {
    let catalog: EncryptedSystemCatalog =
        serde_json::from_slice(bytes).map_err(|error| format!("系统节点目录格式错误：{error}"))?;
    if catalog.version != 1 {
        return Err(format!("不支持的系统节点目录版本：{}", catalog.version));
    }
    let nonce = BASE64
        .decode(catalog.nonce)
        .map_err(|_| release_string!("系统节点目录 nonce 无效"))?;
    if nonce.len() != 12 {
        return Err(release_string!("系统节点目录 nonce 长度无效"));
    }
    let ciphertext = BASE64
        .decode(catalog.ciphertext)
        .map_err(|_| release_string!("系统节点目录密文无效"))?;
    let cipher = Aes256Gcm::new_from_slice(&SYSTEM_NODE_CATALOG_KEY)
        .map_err(|_| release_string!("系统节点目录密钥无效"))?;
    let plaintext = cipher
        .decrypt(Nonce::from_slice(&nonce), ciphertext.as_ref())
        .map_err(|_| release_string!("系统节点目录解密失败"))?;
    let urls: Vec<String> = serde_json::from_slice(&plaintext)
        .map_err(|error| format!("系统节点目录内容无效：{error}"))?;
    normalize_system_urls(urls)
}

fn fetch_system_catalog() -> Result<Vec<u8>, String> {
    fetch_system_catalog_from(fetch_system_catalog_url)
}

fn fetch_system_catalog_from<F>(mut fetch: F) -> Result<Vec<u8>, String>
where
    F: FnMut(&str) -> Result<Vec<u8>, String>,
{
    let urls = [
        release_string!(SYSTEM_NODE_CATALOG_URLS[0]),
        release_string!(SYSTEM_NODE_CATALOG_URLS[1]),
        release_string!(SYSTEM_NODE_CATALOG_URLS[2]),
    ];
    let mut errors = Vec::with_capacity(urls.len());
    for url in &urls {
        match fetch(url) {
            Ok(output) => return Ok(output),
            Err(error) => errors.push(error),
        }
    }
    Err(format!("无法更新系统节点：{}", errors.join("；")))
}

fn fetch_system_catalog_url(url: &str) -> Result<Vec<u8>, String> {
    http::fetch_limited(
        url,
        Duration::from_secs(4),
        Duration::from_secs(10),
        CATALOG_MAX_BYTES,
    )
    .map_err(|error| format!("{url}: {error}"))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::control::Outcome;

    pub(crate) fn rerun_with_isolated_git(test_name: &str, marker: &str) -> bool {
        if std::env::var_os(marker).is_some() {
            return false;
        }
        let sandbox = tempfile::tempdir().unwrap();
        let home = sandbox.path().join("home");
        fs::create_dir(&home).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--include-ignored", "--exact", test_name, "--nocapture"])
            .env(marker, "1")
            .env("GIT_CONFIG_GLOBAL", sandbox.path().join("global.gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("XDG_CONFIG_HOME", &home)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_TRACE2_EVENT", "0")
            .env_remove("GIT_CONFIG_PARAMETERS")
            .env_remove("GIT_CONFIG_COUNT")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .status()
            .unwrap();
        assert!(status.success(), "isolated Git test failed: {test_name}");
        true
    }

    fn encrypted_catalog(urls: &[&str]) -> Vec<u8> {
        let nonce = [0u8; 12];
        let cipher = Aes256Gcm::new_from_slice(&SYSTEM_NODE_CATALOG_KEY).unwrap();
        let plaintext = serde_json::to_vec(urls).unwrap();
        let ciphertext = cipher
            .encrypt(Nonce::from_slice(&nonce), plaintext.as_ref())
            .unwrap();
        serde_json::to_vec(&serde_json::json!({
            "version": 1,
            "nonce": BASE64.encode(nonce),
            "ciphertext": BASE64.encode(ciphertext),
        }))
        .unwrap()
    }

    fn configure_automatic_nodes(core: &AppCore, nodes: &[NodeDefinition], current_node_id: &str) {
        let custom: Vec<_> = nodes.iter().filter(|node| !node.built_in).collect();
        atomic_write_json(&core.paths.nodes, &custom).unwrap();
        let health: HashMap<String, HealthSummary> = nodes
            .iter()
            .enumerate()
            .map(|(index, node)| {
                (
                    node.id.clone(),
                    HealthSummary {
                        status: NodeStatus::Available,
                        in_auto_pool: true,
                        success_count: 2,
                        attempt_count: 2,
                        median_latency_ms: Some(20 + index as u64 * 10),
                        checked_at: Some(Utc::now()),
                        ..HealthSummary::default()
                    },
                )
            })
            .collect();
        atomic_write_json(&core.paths.health, &health).unwrap();
        let settings = Settings {
            acceleration_enabled: true,
            route_scope: RouteScope::Global,
            consent_acknowledged_at: Some(Utc::now()),
            discovery_consent: true,
            current_node_id: Some(current_node_id.into()),
            usage_logging_enabled: false,
            ..Settings::default()
        };
        atomic_write_json(&core.paths.settings, &settings).unwrap();
    }

    fn custom_node(id: &str, name: &str, rewrite_base: &str) -> NodeDefinition {
        NodeDefinition {
            id: id.into(),
            name: name.into(),
            rewrite_base: rewrite_base.into(),
            enabled: true,
            built_in: false,
        }
    }

    #[test]
    fn failed_probe_decision_never_commits_partial_health() {
        let dir = tempfile::tempdir().unwrap();
        let app = AppCore::new(dir.path().into()).unwrap();
        let nodes = ["a", "b"]
            .map(|id| custom_node(id, id, &format!("https://{id}.example/https://github.com/")));
        configure_automatic_nodes(&app, &nodes, "a");
        let before = fs::read(&app.paths.health).unwrap();
        let result = test_node_pool(
            &nodes,
            &app.health().unwrap(),
            |n, h| {
                if n.id == "a" {
                    Ok(h.clone())
                } else {
                    Err("core failed".into())
                }
            },
            |_, _| {},
        )
        .and_then(|batch| app.persist_test_results(batch.tested, AutomaticPoolUpdate::Rebuild));
        assert_eq!(result.unwrap_err(), "core failed");
        assert_eq!(fs::read(&app.paths.health).unwrap(), before);
        assert_eq!(
            app.settings().unwrap().current_node_id.as_deref(),
            Some("a")
        );
    }

    #[test]
    fn stable_pool_limits_and_disabled_required_node() {
        let mut nodes: Vec<_> = (0..11)
            .map(|i| {
                custom_node(
                    &format!("{i}"),
                    "n",
                    "https://n.example/https://github.com/",
                )
            })
            .collect();
        let health: HashMap<_, _> = nodes
            .iter()
            .map(|n| {
                (
                    n.id.clone(),
                    HealthSummary {
                        status: NodeStatus::Slow,
                        in_auto_pool: true,
                        ..Default::default()
                    },
                )
            })
            .collect();
        let ids = health.keys().cloned().collect();
        for count in [0, 9, 10, 11] {
            let pool = select_auto_pool(&nodes[..count], &health, &ids, None).unwrap();
            assert_eq!(pool.len(), count.min(10));
            assert!(!pool.contains("10"));
        }
        let pool = select_auto_pool(&nodes, &health, &ids, Some("10")).unwrap();
        assert!(pool.contains("10") && !pool.contains("9"));
        nodes[10].enabled = false;
        let pool = select_auto_pool(&nodes, &health, &ids, Some("10")).unwrap();
        assert!(pool.contains("9") && !pool.contains("10"));
    }

    #[tokio::test]
    async fn same_snapshot_has_distinct_default_clone_download_and_recheck_order() {
        let dir = tempfile::tempdir().unwrap();
        let core = AppCore::new(dir.path().into()).unwrap();
        let nodes = ["a", "b", "c"]
            .map(|id| custom_node(id, id, &format!("https://{id}.example/https://github.com/")));
        configure_automatic_nodes(&core, &nodes, "a");
        let mut settings = core.settings().unwrap();
        settings.smart_retry = true;
        settings.route_scope = RouteScope::Allowlist;
        atomic_write_json(&core.paths.settings, &settings).unwrap();
        let repo = "https://github.com/org/lib.git";
        atomic_write_json(
            &core.paths.routes,
            &[RouteEntry {
                id: "r".into(),
                repository_url: repo.into(),
                created_at: Utc::now(),
            }],
        )
        .unwrap();
        let mut health = core.health().unwrap();
        for (id, ms) in [("a", 100), ("b", 50), ("c", 80)] {
            health.get_mut(id).unwrap().median_latency_ms = Some(ms);
        }
        atomic_write_json(&core.paths.health, &health).unwrap();
        assert_eq!(
            git::choose_node(&core.node_pairs().unwrap()).unwrap().id,
            "b"
        );
        let mut visited = vec![];
        assert!(
            core.validate_route_with("org/other", |n, _| {
                visited.push(n.id.clone());
                Err(git::GitFailure::Other("unreachable".into()))
            })
            .is_err()
        );
        assert_eq!(visited, ["b", "c", "a"]);
        assert_eq!(
            core.recheck_failed_node_with("a", |_, h| h.clone())
                .unwrap(),
            FailoverOutcome::Unconfirmed
        );
        assert_eq!(
            core.settings().unwrap().current_node_id.as_deref(),
            Some("a")
        );
        for (cooling, expected) in [(false, ["a", "b", "c"]), (true, ["b", "c", "a"])] {
            health.get_mut("a").unwrap().slow_until =
                cooling.then(|| Utc::now() + chrono::Duration::minutes(1));
            atomic_write_json(&core.paths.health, &health).unwrap();
            let Plan::Accelerated { nodes, .. } = core.plan_clone(repo).await.unwrap() else {
                panic!()
            };
            assert_eq!(
                nodes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
                expected
            );
            for skip in 0..=1 {
                let (targets, more) = core
                    .prepare_download_batch(repo, &["a".to_string()][..skip])
                    .unwrap();
                assert!(!more);
                assert_eq!(
                    targets
                        .iter()
                        .map(|t| t.node_id.as_str())
                        .collect::<Vec<_>>(),
                    ["a", "b", "c"][skip..]
                );
            }
        }
    }

    #[tokio::test]
    async fn smart_plans_are_exact_authorized_sorted_and_short_lived() {
        let dir = tempfile::tempdir().unwrap();
        let core = AppCore::new(dir.path().into()).unwrap();
        let repo = "https://github.com/org/foo.git";
        let nodes: Vec<_> = ["one", "two", "three", "four"]
            .into_iter()
            .map(|id| custom_node(id, id, &format!("https://{id}.example/https://github.com/")))
            .collect();
        configure_automatic_nodes(&core, &nodes, "four");
        assert!(matches!(
            core.plan_clone(repo).await.unwrap(),
            Plan::Passthrough
        ));
        let mut settings = core.settings().unwrap();
        settings.smart_retry = true;
        settings.route_scope = RouteScope::Allowlist;
        settings.auto_discover_public_repos = false;
        atomic_write_json(&core.paths.settings, &settings).unwrap();
        atomic_write_json(
            &core.paths.routes,
            &vec![RouteEntry {
                id: "listed".into(),
                repository_url: repo.into(),
                created_at: Utc::now(),
            }],
        )
        .unwrap();
        for other in [
            "https://github.com/org/foo-cli.git",
            "https://github.com/org/foobar.git",
        ] {
            assert!(matches!(
                core.plan_clone(other).await.unwrap(),
                Plan::Direct { .. }
            ));
        }
        assert!(core
            .plan_clone("https://user@github.com/org/foo.git")
            .await
            .is_err());
        let ids = |plan| match plan {
            Plan::Accelerated {
                nodes,
                allow_direct: true,
                ..
            } => nodes.into_iter().map(|n| n.id).collect::<Vec<_>>(),
            _ => panic!("expected acceleration"),
        };
        let first = core.plan_clone(repo).await.unwrap();
        let attempt = Attempt {
            task: "private".into(),
            number: 1,
            node_id: Some("four".into()),
            outcome: Outcome::Slow,
            exit_code: 128,
            duration_ms: 30001,
            finished: false,
        };
        assert!(
            core.record_attempt(
                repo,
                Some(&nodes[3]),
                Some(&nodes[0]),
                false,
                &attempt,
                30001,
                gitboost_core::next_attempt(attempt.outcome, 0, 3, false, true).unwrap()
            )
            .unwrap()
        );
        assert!(core.usage_log().unwrap().events.is_empty());
        assert_eq!(ids(first), ["four", "one", "two"]);
        assert_eq!(
            ids(core.plan_clone(repo).await.unwrap()),
            ["one", "two", "three"]
        );
        let until = core.health().unwrap()["four"].slow_until.unwrap();
        assert!((until - Utc::now()).num_seconds() >= 898);
        core.recheck_with("four", true, |_, h| {
            Ok(HealthSummary {
                slow_until: None,
                ..h.clone()
            })
        })
        .unwrap();
        assert_eq!(core.health().unwrap()["four"].slow_until, Some(until));
        let mut health = core.health().unwrap();
        for h in health.values_mut() {
            h.slow_until = Some(until)
        }
        atomic_write_json(&core.paths.health, &health).unwrap();
        assert_eq!(
            ids(core.plan_clone(repo).await.unwrap()),
            ["one", "two", "three"]
        );
        core.recheck_with("two", true, |_, h| {
            Ok(HealthSummary {
                status: NodeStatus::Unavailable,
                ..h.clone()
            })
        })
        .unwrap();
        assert_eq!(
            core.settings().unwrap().current_node_id.as_deref(),
            Some("four")
        );
        assert_eq!(
            core.health().unwrap()["two"].status,
            NodeStatus::Unavailable
        );
        settings.route_scope = RouteScope::Global;
        atomic_write_json(&core.paths.settings, &settings).unwrap();
        assert!(matches!(
            core.plan_clone(TEST_REPOSITORY).await.unwrap(),
            Plan::Accelerated { .. }
        ));
        // Revocation while the recheck runs prevents a health write or a switch.
        let before = fs::read(&core.paths.health).unwrap();
        let outcome = core
            .recheck_with("four", true, |_, h| {
                let mut revoked = settings.clone();
                revoked.consent_acknowledged_at = None;
                atomic_write_json(&core.paths.settings, &revoked)?;
                Ok(HealthSummary {
                    status: NodeStatus::Unavailable,
                    ..h.clone()
                })
            })
            .unwrap();
        assert_eq!(outcome, FailoverOutcome::Skipped);
        assert_eq!(fs::read(&core.paths.health).unwrap(), before);
        assert!(matches!(
            core.plan_clone(repo).await.unwrap(),
            Plan::Passthrough
        ));
        assert!(
            !core
                .record_attempt(
                    repo,
                    Some(&nodes[3]),
                    Some(&nodes[0]),
                    false,
                    &attempt,
                    30001,
                    gitboost_core::next_attempt(attempt.outcome, 0, 3, false, true).unwrap()
                )
                .unwrap()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn control_socket_groups_attempts_and_keeps_unlisted_names_private() {
        let dir = tempfile::tempdir().unwrap();
        let core = std::sync::Arc::new(AppCore::new(dir.path().into()).unwrap());
        let nodes = [
            custom_node("a", "A", "https://a.example/https://github.com/"),
            custom_node("b", "B", "https://b.example/https://github.com/"),
        ];
        configure_automatic_nodes(&core, &nodes, "a");
        let mut settings = core.settings().unwrap();
        settings.smart_retry = true;
        settings.usage_logging_enabled = true;
        atomic_write_json(&core.paths.settings, &settings).unwrap();
        crate::control::start(crate::desktop::tests::TestDesktop(
            core.clone(),
            Default::default(),
        ))
        .unwrap();
        let (socket, plan) =
            crate::control::request_plan(dir.path(), TEST_REPOSITORY.into()).unwrap();
        let Plan::Accelerated { task, .. } = plan else {
            panic!()
        };
        // A later plan can follow a new selection without changing this task.
        settings.current_node_id = Some("b".into());
        atomic_write_json(&core.paths.settings, &settings).unwrap();
        let (other, other_plan) =
            crate::control::request_plan(dir.path(), TEST_REPOSITORY.into()).unwrap();
        let Plan::Accelerated {
            task: other_task,
            nodes,
            ..
        } = other_plan
        else {
            panic!()
        };
        assert_ne!(task, other_task);
        assert_eq!(nodes[0].id, "b");
        let report = |n, id: &str, outcome| Attempt {
            task: task.clone(),
            number: n,
            node_id: Some(id.into()),
            outcome,
            exit_code: if n == 1 { 128 } else { 0 },
            duration_ms: 10,
            finished: n == 2,
        };
        assert!(crate::control::report(&socket, report(1, "a", Outcome::Limited)).unwrap());
        assert!(!crate::control::report(&socket, report(2, "b", Outcome::Success)).unwrap());
        assert!(crate::control::report(&socket, report(2, "b", Outcome::Success)).is_err());
        let log = core.usage_log().unwrap();
        assert_eq!(log.events.len(), 1);
        assert_eq!(log.events[0].attempts, Some(2));
        assert_eq!(log.events[0].duration_ms, 20);
        assert!(!log.events[0].repository.contains("octocat"));
        settings.smart_retry = false;
        atomic_write_json(&core.paths.settings, &settings).unwrap();
        assert!(!crate::control::report(
            &other,
            Attempt {
                task: other_task,
                ..report(1, "b", Outcome::Limited)
            }
        )
        .unwrap());
    }

    #[test]
    fn seeds_fastgit_and_safe_defaults() {
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        let snapshot = core.snapshot().unwrap();
        assert_eq!(
            snapshot.nodes[0].node.rewrite_base,
            "https://fastgit.cc/https://github.com/"
        );
        assert_eq!(snapshot.settings.route_scope, RouteScope::Allowlist);
        assert!(snapshot.settings.auto_discover_public_repos);
        assert!(core.router.lock().is_none());
        assert_eq!(
            snapshot.settings.health_check_minutes,
            DEFAULT_HEALTH_CHECK_MINUTES
        );
        assert!(!snapshot.settings.acceleration_enabled);
        assert!(snapshot.settings.current_node_id.is_none());
        assert!(snapshot.nodes[0].node.built_in);
        assert_eq!(snapshot.nodes[0].node.id, FASTGIT_REWRITE_BASE);
        let cached: Vec<String> = load_json(&directory.path().join("system-nodes.json")).unwrap();
        assert_eq!(cached, vec![FASTGIT_REWRITE_BASE]);
    }

    #[test]
    fn deletes_legacy_health_data_during_initialization() {
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        atomic_write_json(
            &core.paths.health,
            &serde_json::json!({
                FASTGIT_REWRITE_BASE: {
                    "status": "available",
                    "successCount": 2,
                    "attemptCount": 2,
                    "medianLatencyMs": 100,
                    "consecutiveFailures": 0,
                    "checkedAt": null,
                    "failureReason": null
                }
            }),
        )
        .unwrap();
        drop(core);

        let restarted = AppCore::new(directory.path().to_path_buf()).unwrap();

        assert!(restarted.health().unwrap().is_empty());
    }

    #[test]
    fn resets_legacy_health_check_interval_during_initialization() {
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        let mut settings = core.settings().unwrap();
        settings.health_check_minutes = 30;
        settings.log_level = "debug".into();
        atomic_write_json(&core.paths.settings, &settings).unwrap();
        drop(core);

        let restarted = AppCore::new(directory.path().to_path_buf()).unwrap();
        let settings = restarted.settings().unwrap();

        assert_eq!(settings.health_check_minutes, DEFAULT_HEALTH_CHECK_MINUTES);
        assert_eq!(settings.log_level, "debug");
    }

    #[test]
    fn accepts_supported_health_check_intervals() {
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();

        for minutes in [60, 8 * 60, 24 * 60, 7 * 24 * 60, 30 * 24 * 60] {
            let snapshot = core.update_settings(minutes, "info").unwrap();
            assert_eq!(snapshot.settings.health_check_minutes, minutes);
        }
        assert!(core.update_settings(2 * 60, "info").is_err());
    }

    #[test]
    fn quarantines_and_rebuilds_corrupt_state_files() {
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        atomic_write(&core.paths.settings, b"{").unwrap();
        atomic_write(&core.paths.health, b"[]").unwrap();
        atomic_write(&core.paths.routes, b"{}").unwrap();
        drop(core);

        let restarted = AppCore::new(directory.path().to_path_buf()).unwrap();

        assert!(!restarted.settings().unwrap().acceleration_enabled);
        assert!(restarted.health().unwrap().is_empty());
        assert!(restarted.routes().unwrap().is_empty());
        let backup_names = fs::read_dir(&restarted.paths.backups)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert!(backup_names
            .iter()
            .any(|name| name.ends_with("corrupt-settings.json")));
        assert!(backup_names
            .iter()
            .any(|name| name.ends_with("corrupt-health.json")));
        assert!(backup_names
            .iter()
            .any(|name| name.ends_with("corrupt-routes.json")));
    }

    #[test]
    fn corrupt_node_lists_are_backed_up_without_switching_to_another_provider() {
        for (name, damaged) in [
            ("nodes.json", "[{"),
            ("system-nodes.json", "["),
            ("system-nodes.json", "[]"),
            ("system-nodes.json", r#"["invalid"]"#),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path();
            let core = AppCore::new(root.to_owned()).unwrap();
            let custom = custom_node("custom", "Test", "https://example.org/https://github.com/");
            configure_automatic_nodes(&core, &[custom], "custom");
            core.acknowledge_consent().unwrap();
            let other = if name == "nodes.json" {
                core.paths.system_nodes.clone()
            } else {
                core.paths.nodes.clone()
            };
            let original = fs::read(&other).unwrap();
            drop(core);
            fs::write(root.join(name), damaged).unwrap();
            let restarted = AppCore::new(root.to_owned()).unwrap();
            let state = restarted.snapshot().unwrap();
            assert!(!state.settings.acceleration_enabled);
            assert!(state.settings.current_node_id.is_none());
            assert!(state.settings.consent_acknowledged_at.is_some());
            assert!(state
                .nodes
                .iter()
                .any(|n| n.node.rewrite_base == FASTGIT_REWRITE_BASE));
            assert_eq!(fs::read(other).unwrap(), original);
            assert!(fs::read_dir(&restarted.paths.backups)
                .unwrap()
                .flatten()
                .any(|f| {
                    f.file_name()
                        .to_string_lossy()
                        .ends_with(&format!("corrupt-{name}"))
                        && fs::read(f.path()).unwrap() == damaged.as_bytes()
                }));
        }
    }

    #[test]
    fn validates_every_allowlist_route_and_an_unlisted_repository() {
        const MARKER: &str = "GITBOOST_VALIDATE_ALL_ROUTES_CHILD";
        if rerun_with_isolated_git(
            "core::tests::validates_every_allowlist_route_and_an_unlisted_repository",
            MARKER,
        ) {
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        let node = NodeDefinition::fastgit();
        let settings = Settings {
            acceleration_enabled: true,
            route_scope: RouteScope::Allowlist,
            auto_discover_public_repos: false,
            current_node_id: Some(node.id.clone()),
            ..Settings::default()
        };
        let routes = ["openai/codex", "octocat/Hello-World"]
            .into_iter()
            .map(|repository| RouteEntry {
                id: repository.into(),
                repository_url: format!("https://github.com/{repository}.git"),
                created_at: Utc::now(),
            })
            .collect::<Vec<_>>();
        let complete = git::build_config(
            &settings,
            Some(&node),
            &routes,
            Some(&core.paths.trace_socket),
            None,
        )
        .unwrap();
        atomic_write(&core.paths.gitconfig, complete.as_bytes()).unwrap();
        validate_configuration(
            &core.paths.gitconfig,
            &settings,
            Some(&node),
            &routes,
            None,
            ValidationEnvironment::ManagedConfigOnly,
        )
        .unwrap();

        let incomplete = git::build_config(
            &settings,
            Some(&node),
            &routes[..1],
            Some(&core.paths.trace_socket),
            None,
        )
        .unwrap();
        atomic_write(&core.paths.gitconfig, incomplete.as_bytes()).unwrap();
        let error = validate_configuration(
            &core.paths.gitconfig,
            &settings,
            Some(&node),
            &routes,
            None,
            ValidationEnvironment::ManagedConfigOnly,
        )
        .unwrap_err();
        assert!(error.contains("octocat/Hello-World"));
    }

    #[test]
    fn validates_allowlist_with_overlapping_validation_prefixes() {
        let directory = tempfile::tempdir().unwrap();
        let config_path = directory.path().join("candidate.gitconfig");
        let node = NodeDefinition::fastgit();
        let settings = Settings {
            acceleration_enabled: true,
            route_scope: RouteScope::Allowlist,
            auto_discover_public_repos: false,
            current_node_id: Some(node.id.clone()),
            ..Settings::default()
        };
        for (repositories, unlisted_owner) in [
            (vec!["gitboost-validation/not-in-allowlist"], 0),
            (vec!["gitboost-validation/not"], 0),
            (
                vec![
                    "gitboost-validation-0/not",
                    "gitboost-validation-1/not-in-allowlist",
                    "gitboost-validation-2/not-in-allowlist",
                ],
                3,
            ),
        ] {
            let routes = repositories
                .into_iter()
                .map(|repository| RouteEntry {
                    id: repository.into(),
                    repository_url: format!("https://github.com/{repository}.git"),
                    created_at: Utc::now(),
                })
                .collect::<Vec<_>>();
            let content = git::build_config(&settings, Some(&node), &routes, None, None).unwrap();
            atomic_write(&config_path, content.as_bytes()).unwrap();
            validate_configuration(
                &config_path,
                &settings,
                Some(&node),
                &routes,
                None,
                ValidationEnvironment::ManagedConfigOnly,
            )
            .unwrap();

            let unlisted = format!(
                "https://github.com/gitboost-validation-{unlisted_owner}/not-in-allowlist.git"
            );
            assert_eq!(
                git::effective_urls_isolated(&config_path, &unlisted).unwrap(),
                (unlisted.clone(), unlisted.clone())
            );

            // A rewrite of the chosen unlisted URL must still fail validation.
            let invalid = format!(
                "{content}\n[url \"https://unexpected.example/\"]\n\tinsteadOf = {unlisted}\n"
            );
            atomic_write(&config_path, invalid.as_bytes()).unwrap();
            let error = validate_configuration(
                &config_path,
                &settings,
                Some(&node),
                &routes,
                None,
                ValidationEnvironment::ManagedConfigOnly,
            )
            .unwrap_err();
            assert_eq!(error, format!("配置未正确处理 fetch：{unlisted}"));
        }
    }

    #[test]
    fn configuration_update_isolates_the_candidate_but_validates_effective_git_rules() {
        const MARKER: &str = "GITBOOST_VALIDATION_ENVIRONMENT_CHILD";
        if rerun_with_isolated_git(
            "core::tests::configuration_update_isolates_the_candidate_but_validates_effective_git_rules",
            MARKER,
        ) {
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        let route = RouteEntry {
            id: "route".into(),
            repository_url: "https://github.com/openai/codex.git".into(),
            created_at: Utc::now(),
        };
        let replacement = NodeDefinition {
            id: "replacement".into(),
            name: "Replacement".into(),
            rewrite_base: "https://new.example/https://github.com/".into(),
            enabled: true,
            built_in: false,
        };
        let settings = Settings {
            acceleration_enabled: true,
            auto_discover_public_repos: false,
            current_node_id: Some(replacement.id.clone()),
            consent_acknowledged_at: Some(Utc::now()),
            ..Settings::default()
        };
        atomic_write_json(&core.paths.routes, &vec![route.clone()]).unwrap();
        atomic_write_json(&core.paths.nodes, &vec![replacement.clone()]).unwrap();
        atomic_write_json(
            &core.paths.health,
            &HashMap::from([(
                replacement.id.clone(),
                HealthSummary {
                    status: NodeStatus::Available,
                    in_auto_pool: true,
                    success_count: 1,
                    attempt_count: 1,
                    ..HealthSummary::default()
                },
            )]),
        )
        .unwrap();
        atomic_write_json(&core.paths.settings, &settings).unwrap();

        let old_config = git::build_config(
            &Settings {
                acceleration_enabled: true,
                auto_discover_public_repos: false,
                current_node_id: Some(FASTGIT_REWRITE_BASE.into()),
                ..Settings::default()
            },
            Some(&NodeDefinition::fastgit()),
            std::slice::from_ref(&route),
            Some(&core.paths.trace_socket),
            None,
        )
        .unwrap();
        atomic_write(&core.paths.gitconfig, old_config.as_bytes()).unwrap();
        git::register_include(&core.paths.gitconfig, false).unwrap();

        core.refresh_registered_configuration().unwrap();
        let (fetch, push) =
            git::effective_urls(&core.paths.gitconfig, &route.repository_url).unwrap();
        assert_eq!(
            fetch,
            "https://new.example/https://github.com/openai/codex.git"
        );
        assert_eq!(push, route.repository_url);

        let previous_config = fs::read(&core.paths.gitconfig).unwrap();
        let conflict = std::process::Command::new("git")
            .args([
                "config",
                "--global",
                "url.https://push-proxy.example/https://github.com/openai/codex.pushInsteadOf",
                "https://github.com/openai/codex",
            ])
            .output()
            .unwrap();
        assert!(conflict.status.success());
        let error = core.refresh_registered_configuration().unwrap_err();
        assert!(error.contains("配置未保持 push 直连"));
        assert_eq!(fs::read(&core.paths.gitconfig).unwrap(), previous_config);

        git::unregister_include(&core.paths.gitconfig).unwrap();
    }

    #[test]
    fn startup_reconciles_missing_include_and_rolls_back_on_state_write_failure() {
        const MARKER: &str = "GITBOOST_STARTUP_RECONCILE_CHILD";
        if rerun_with_isolated_git(
            "core::tests::startup_reconciles_missing_include_and_rolls_back_on_state_write_failure",
            MARKER,
        ) {
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        let route = RouteEntry {
            id: "route".into(),
            repository_url: "https://github.com/openai/codex.git".into(),
            created_at: Utc::now(),
        };
        atomic_write_json(&core.paths.routes, &vec![route]).unwrap();
        atomic_write_json(
            &core.paths.health,
            &HashMap::from([(
                FASTGIT_REWRITE_BASE.to_string(),
                HealthSummary {
                    status: NodeStatus::Available,
                    in_auto_pool: true,
                    success_count: 1,
                    attempt_count: 1,
                    ..HealthSummary::default()
                },
            )]),
        )
        .unwrap();
        let settings = Settings {
            acceleration_enabled: true,
            current_node_id: Some(FASTGIT_REWRITE_BASE.into()),
            consent_acknowledged_at: Some(Utc::now()),
            discovery_consent: true,
            ..Settings::default()
        };
        atomic_write_json(&core.paths.settings, &settings).unwrap();

        assert!(!git::include_registered(&core.paths.gitconfig));
        core.refresh_registered_configuration().unwrap();
        assert!(git::include_registered(&core.paths.gitconfig));
        let (fetch, push) =
            git::effective_urls(&core.paths.gitconfig, "https://github.com/openai/codex.git")
                .unwrap();
        assert_eq!(fetch, format!("{FASTGIT_REWRITE_BASE}openai/codex.git"));
        assert_eq!(push, "https://github.com/openai/codex.git");

        atomic_write(&core.paths.gitconfig, b"# externally changed\n").unwrap();
        core.refresh_registered_configuration().unwrap();
        assert!(fs::read_to_string(&core.paths.gitconfig)
            .unwrap()
            .contains(FASTGIT_REWRITE_BASE));

        let previous_config = fs::read(&core.paths.gitconfig).unwrap();
        let previous_settings = fs::read(&core.paths.settings).unwrap();
        let mut next_settings = core.settings().unwrap();
        let pairs = core.node_pairs().unwrap();
        let routes = core.routes().unwrap();
        fs::remove_file(&core.paths.settings).unwrap();
        fs::create_dir(&core.paths.settings).unwrap();
        let error = core
            .write_configuration(&mut next_settings, &pairs, &routes)
            .unwrap_err();
        assert!(error.contains("settings.json"));
        assert_eq!(fs::read(&core.paths.gitconfig).unwrap(), previous_config);
        assert!(git::include_registered(&core.paths.gitconfig));
        fs::remove_dir(&core.paths.settings).unwrap();
        atomic_write(&core.paths.settings, &previous_settings).unwrap();
        git::unregister_include(&core.paths.gitconfig).unwrap();
    }

    #[test]
    fn system_catalog_is_encrypted_and_authenticated() {
        let bytes = include_bytes!("../nodes.enc.json");
        let urls = parse_system_catalog(bytes).unwrap();
        assert!(!urls.is_empty());
        assert_eq!(urls[0], FASTGIT_REWRITE_BASE);
        assert!(!String::from_utf8_lossy(bytes).contains("fastgit.cc"));

        let duplicate = encrypted_catalog(&[
            "https://fastgit.cc",
            "https://fastgit.cc/https://github.com/",
        ]);
        assert_eq!(
            parse_system_catalog(&duplicate).unwrap(),
            vec![FASTGIT_REWRITE_BASE]
        );
        assert!(parse_system_catalog(&encrypted_catalog(&[])).is_err());
        assert!(parse_system_catalog(&encrypted_catalog(&["http://proxy.example"])).is_err());

        let mut catalog: serde_json::Value = serde_json::from_slice(bytes).unwrap();
        catalog["ciphertext"] = serde_json::Value::String("AAAA".into());
        assert_eq!(
            parse_system_catalog(&serde_json::to_vec(&catalog).unwrap()).unwrap_err(),
            "系统节点目录解密失败"
        );
        assert!(parse_system_catalog(br#"["https://fastgit.cc"]"#).is_err());
    }

    #[test]
    fn system_catalog_tries_each_fallback_in_order() {
        let mut requested = Vec::new();
        let output = fetch_system_catalog_from(|url| {
            requested.push(url.to_string());
            if url.contains("cdn.jsdmirror.com") {
                Ok(include_bytes!("../nodes.enc.json").to_vec())
            } else {
                Err("catalog unavailable".into())
            }
        })
        .unwrap();

        assert_eq!(output, include_bytes!("../nodes.enc.json"));
        assert_eq!(requested, SYSTEM_NODE_CATALOG_URLS);
    }

    #[test]
    fn removing_current_system_node_immediately_writes_direct_git_config() {
        const MARKER: &str = "GITBOOST_REMOVE_CURRENT_SYSTEM_NODE_CHILD";
        if rerun_with_isolated_git(
            "core::tests::removing_current_system_node_immediately_writes_direct_git_config",
            MARKER,
        ) {
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        let settings = Settings {
            acceleration_enabled: true,
            route_scope: RouteScope::Global,
            consent_acknowledged_at: Some(Utc::now()),
            discovery_consent: true,
            current_node_id: Some(FASTGIT_REWRITE_BASE.into()),
            ..Settings::default()
        };
        atomic_write_json(&core.paths.settings, &settings).unwrap();
        let accelerated = git::build_config(
            &settings,
            Some(&NodeDefinition::fastgit()),
            &[],
            Some(&core.paths.trace_socket),
            None,
        )
        .unwrap();
        atomic_write(&core.paths.gitconfig, accelerated.as_bytes()).unwrap();
        assert!(accelerated.contains(FASTGIT_REWRITE_BASE));

        let catalog = encrypted_catalog(&["https://proxy.example"]);
        let update = core.apply_system_catalog(&catalog).unwrap();
        assert!(update.changed);
        assert!(update.recovery_applied_at.is_some());

        let gitconfig = fs::read_to_string(&core.paths.gitconfig).unwrap();
        assert!(!gitconfig.contains(FASTGIT_REWRITE_BASE));
        assert!(gitconfig.contains("Acceleration is disabled; GitHub remains direct."));
        let (fetch, push) = git::effective_urls(&core.paths.gitconfig, TEST_REPOSITORY).unwrap();
        assert_eq!(fetch, TEST_REPOSITORY);
        assert_eq!(push, TEST_REPOSITORY);
        let persisted = core.settings().unwrap();
        assert!(!persisted.acceleration_enabled);
        assert!(persisted.current_node_id.is_none());

        drop(core);
        let restarted = AppCore::new(directory.path().to_path_buf()).unwrap();
        restarted.refresh_registered_configuration().unwrap();
        assert!(!restarted.settings().unwrap().acceleration_enabled);
    }

    #[test]
    fn catalog_refresh_resumes_acceleration_after_testing_replacement_nodes() {
        const MARKER: &str = "GITBOOST_CATALOG_REFRESH_RESUME_CHILD";
        if rerun_with_isolated_git(
            "core::tests::catalog_refresh_resumes_acceleration_after_testing_replacement_nodes",
            MARKER,
        ) {
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        let settings = Settings {
            acceleration_enabled: true,
            route_scope: RouteScope::Global,
            consent_acknowledged_at: Some(Utc::now()),
            discovery_consent: true,
            current_node_id: Some(FASTGIT_REWRITE_BASE.into()),
            ..Settings::default()
        };
        atomic_write_json(&core.paths.settings, &settings).unwrap();
        let accelerated = git::build_config(
            &settings,
            Some(&NodeDefinition::fastgit()),
            &[],
            Some(&core.paths.trace_socket),
            None,
        )
        .unwrap();
        atomic_write(&core.paths.gitconfig, accelerated.as_bytes()).unwrap();

        let changed = core
            .apply_system_catalog_update(&encrypted_catalog(&["https://proxy.example"]), |_, _| {
                Ok(HealthSummary {
                    status: NodeStatus::Available,
                    success_count: 1,
                    attempt_count: 1,
                    checked_at: Some(Utc::now()),
                    ..HealthSummary::default()
                })
            })
            .unwrap();

        assert!(changed);
        let persisted = core.settings().unwrap();
        assert!(persisted.acceleration_enabled);
        assert_eq!(
            persisted.current_node_id.as_deref(),
            Some("https://proxy.example/https://github.com/")
        );
        let gitconfig = fs::read_to_string(&core.paths.gitconfig).unwrap();
        assert!(gitconfig.contains("https://proxy.example/https://github.com/"));
    }

    #[test]
    fn full_node_tests_allow_only_one_active_run() {
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();

        let active = core.full_node_test_lock.lock();
        assert_eq!(
            core.test_all_nodes_with_progress(|_, _| {})
                .err()
                .as_deref(),
            Some("线路检测正在进行，请稍后再试")
        );
        drop(active);
        assert!(core.full_node_test_lock.try_lock().is_some());
    }

    #[test]
    fn blocked_background_test_does_not_report_progress() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        let active = core.full_node_test_lock.lock();
        let progress_reported = AtomicBool::new(false);

        let result = core.test_background_nodes_with_progress(|_, _| {
            progress_reported.store(true, Ordering::Relaxed);
        });

        assert!(result.is_err());
        assert!(!progress_reported.load(Ordering::Relaxed));
        drop(active);
    }

    #[test]
    fn user_full_node_test_propagates_the_active_run_failure() {
        use std::{sync::mpsc, time::Duration};

        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        let active = core.full_node_test_lock.lock();
        *core.full_node_test_result.lock() = Some(Err("检测结果写入失败".into()));
        let (joined, join_finished) = mpsc::channel();

        std::thread::scope(|scope| {
            scope.spawn(|| {
                joined
                    .send(core.test_all_nodes_or_join_with_progress(|_, _| {}))
                    .unwrap();
            });
            assert!(join_finished
                .recv_timeout(Duration::from_millis(30))
                .is_err());
            drop(active);
            assert_eq!(
                join_finished
                    .recv_timeout(Duration::from_secs(1))
                    .unwrap()
                    .unwrap_err(),
                "检测结果写入失败"
            );
        });
    }

    #[test]
    fn catalog_refresh_prunes_removed_health_without_changing_node_test_state() {
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        let mut health: HashMap<String, HealthSummary> = HashMap::new();
        health.insert(
            FASTGIT_REWRITE_BASE.into(),
            HealthSummary {
                status: NodeStatus::Available,
                ..HealthSummary::default()
            },
        );
        atomic_write_json(&core.paths.health, &health).unwrap();
        *core.full_node_test_result.lock() = Some(Err("existing result".into()));

        let changed = core
            .apply_system_catalog_update(
                &encrypted_catalog(&["https://proxy.example"]),
                |_, previous| Ok(previous.clone()),
            )
            .unwrap();

        assert!(changed);
        assert!(!core.health().unwrap().contains_key(FASTGIT_REWRITE_BASE));
        core.apply_system_catalog_update(
            &encrypted_catalog(&["https://fastgit.cc"]),
            |_, previous| Ok(previous.clone()),
        )
        .unwrap();
        assert!(!core.health().unwrap().contains_key(FASTGIT_REWRITE_BASE));
        assert!(core
            .full_node_test_result
            .lock()
            .as_ref()
            .is_some_and(|result| result.as_ref().unwrap_err() == "existing result"));
    }

    #[test]
    fn catalog_recovery_does_not_override_a_newer_user_choice() {
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        let settings = Settings {
            acceleration_enabled: true,
            route_scope: RouteScope::Global,
            consent_acknowledged_at: Some(Utc::now()),
            discovery_consent: true,
            current_node_id: Some(FASTGIT_REWRITE_BASE.into()),
            ..Settings::default()
        };
        atomic_write_json(&core.paths.settings, &settings).unwrap();
        let accelerated = git::build_config(
            &settings,
            Some(&NodeDefinition::fastgit()),
            &[],
            Some(&core.paths.trace_socket),
            None,
        )
        .unwrap();
        atomic_write(&core.paths.gitconfig, accelerated.as_bytes()).unwrap();
        let catalog = encrypted_catalog(&["https://proxy.example"]);
        let update = core.apply_system_catalog(&catalog).unwrap();
        let recovery_applied_at = update.recovery_applied_at.unwrap();

        let mut user_settings = core.settings().unwrap();
        user_settings.last_applied_at = Some(recovery_applied_at + chrono::Duration::seconds(1));
        atomic_write_json(&core.paths.settings, &user_settings).unwrap();
        let mut health = core.health().unwrap();
        health.insert(
            "https://proxy.example/https://github.com/".into(),
            HealthSummary {
                status: NodeStatus::Available,
                success_count: 1,
                attempt_count: 1,
                ..HealthSummary::default()
            },
        );
        atomic_write_json(&core.paths.health, &health).unwrap();

        core.resume_acceleration_after_catalog_refresh(&recovery_applied_at)
            .unwrap();

        let persisted = core.settings().unwrap();
        assert!(!persisted.acceleration_enabled);
        assert!(persisted.current_node_id.is_none());
    }

    #[test]
    fn node_tests_use_four_workers_at_most() {
        use std::{
            sync::atomic::{AtomicUsize, Ordering},
            time::Duration,
        };

        let nodes: Vec<NodeDefinition> = (0..8)
            .map(|index| NodeDefinition {
                id: format!("node-{index}"),
                name: format!("Node {index}"),
                rewrite_base: format!("https://proxy-{index}.example/https://github.com/"),
                enabled: true,
                built_in: true,
            })
            .collect();
        let active = AtomicUsize::new(0);
        let maximum = AtomicUsize::new(0);

        let progress = Mutex::new(Vec::new());
        let tested = test_nodes_bounded(
            &nodes,
            &HashMap::new(),
            |_, _| {
                let running = active.fetch_add(1, Ordering::SeqCst) + 1;
                maximum.fetch_max(running, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(30));
                active.fetch_sub(1, Ordering::SeqCst);
                Ok(HealthSummary::default())
            },
            |completed, total| {
                if completed == 1 {
                    std::thread::sleep(Duration::from_millis(30));
                }
                progress.lock().push((completed, total));
            },
        )
        .unwrap();

        assert_eq!(tested.len(), 8);
        assert_eq!(maximum.load(Ordering::SeqCst), NODE_TEST_CONCURRENCY);
        assert_eq!(
            progress.into_inner(),
            (0..=8).map(|completed| (completed, 8)).collect::<Vec<_>>()
        );
    }

    #[test]
    fn background_health_check_retests_at_most_ten_usable_nodes() {
        let nodes: Vec<NodeDefinition> = (0..20)
            .map(|index| NodeDefinition {
                id: format!("node-{index}"),
                name: format!("Node {index}"),
                rewrite_base: format!("https://proxy-{index}.example/https://github.com/"),
                enabled: true,
                built_in: true,
            })
            .collect();
        let health = nodes
            .iter()
            .map(|node| {
                (
                    node.id.clone(),
                    HealthSummary {
                        status: NodeStatus::Available,
                        in_auto_pool: true,
                        ..HealthSummary::default()
                    },
                )
            })
            .collect();

        let result = test_node_pool(
            &nodes,
            &health,
            |_, previous| Ok(previous.clone()),
            |_, _| {},
        )
        .unwrap();

        assert_eq!(result.tested.len(), AUTO_POOL_NODE_TARGET);
        assert_eq!(result.pool_ids.len(), AUTO_POOL_NODE_TARGET);
        assert_eq!(
            result
                .tested
                .iter()
                .map(|(node_id, _)| node_id.as_str())
                .collect::<Vec<_>>(),
            (0..10)
                .map(|index| format!("node-{index}"))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn node_pool_detection_discovers_until_ten_from_a_partial_pool() {
        let nodes: Vec<NodeDefinition> = (0..30)
            .map(|index| NodeDefinition {
                id: format!("node-{index}"),
                name: format!("Node {index}"),
                rewrite_base: format!("https://proxy-{index}.example/https://github.com/"),
                enabled: true,
                built_in: true,
            })
            .collect();
        let health = nodes
            .iter()
            .take(4)
            .map(|node| {
                (
                    node.id.clone(),
                    HealthSummary {
                        status: NodeStatus::Available,
                        in_auto_pool: true,
                        ..HealthSummary::default()
                    },
                )
            })
            .collect();

        let result = test_node_pool(
            &nodes,
            &health,
            |_, _| {
                Ok(HealthSummary {
                    status: NodeStatus::Available,
                    ..HealthSummary::default()
                })
            },
            |_, _| {},
        )
        .unwrap();

        assert_eq!(result.tested.len(), AUTO_POOL_NODE_TARGET);
        assert_eq!(result.pool_ids.len(), AUTO_POOL_NODE_TARGET);
        assert_eq!(
            result
                .tested
                .iter()
                .filter(|(_, summary)| is_usable_health(summary))
                .count(),
            AUTO_POOL_NODE_TARGET
        );
    }

    #[test]
    fn node_pool_detection_fills_to_ten_with_custom_nodes() {
        let nodes: Vec<NodeDefinition> = (0..20)
            .map(|index| NodeDefinition {
                id: format!("node-{index}"),
                name: format!("Node {index}"),
                rewrite_base: format!("https://proxy-{index}.example/https://github.com/"),
                enabled: true,
                built_in: false,
            })
            .collect();
        let health = nodes
            .iter()
            .take(5)
            .map(|node| {
                (
                    node.id.clone(),
                    HealthSummary {
                        status: NodeStatus::Available,
                        in_auto_pool: true,
                        ..HealthSummary::default()
                    },
                )
            })
            .collect();

        let result = test_node_pool(
            &nodes,
            &health,
            |_, _| {
                Ok(HealthSummary {
                    status: NodeStatus::Available,
                    ..HealthSummary::default()
                })
            },
            |_, _| {},
        )
        .unwrap();

        assert_eq!(result.tested.len(), AUTO_POOL_NODE_TARGET);
        assert_eq!(result.pool_ids.len(), AUTO_POOL_NODE_TARGET);
    }

    #[test]
    fn node_pool_detection_continues_past_failures_and_stops_at_ten_usable_nodes() {
        let nodes: Vec<NodeDefinition> = (0..30)
            .map(|index| NodeDefinition {
                id: format!("node-{index}"),
                name: format!("Node {index}"),
                rewrite_base: format!("https://proxy-{index}.example/https://github.com/"),
                enabled: true,
                built_in: true,
            })
            .collect();

        let progress = Mutex::new(Vec::new());
        let result = test_node_pool(
            &nodes,
            &HashMap::new(),
            |node, _| {
                Ok(HealthSummary {
                    status: if node
                        .id
                        .strip_prefix("node-")
                        .unwrap()
                        .parse::<usize>()
                        .unwrap()
                        % 2
                        == 0
                    {
                        NodeStatus::Available
                    } else {
                        NodeStatus::Unavailable
                    },
                    ..HealthSummary::default()
                })
            },
            |completed, total| progress.lock().push((completed, total)),
        )
        .unwrap();

        assert_eq!(result.tested.len(), 19);
        assert_eq!(result.pool_ids.len(), AUTO_POOL_NODE_TARGET);
        assert_eq!(result.tested.last().unwrap().0, "node-18");
        assert_eq!(
            progress.into_inner(),
            (0..=AUTO_POOL_NODE_TARGET)
                .map(|completed| (completed, AUTO_POOL_NODE_TARGET))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn full_test_rebuilds_a_ten_node_automatic_pool() {
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        let nodes: Vec<NodeDefinition> = (0..11)
            .map(|index| NodeDefinition {
                id: format!("node-{index}"),
                name: format!("Node {index}"),
                rewrite_base: format!("https://proxy-{index}.example/https://github.com/"),
                enabled: true,
                built_in: false,
            })
            .collect();
        atomic_write_json(&core.paths.nodes, &nodes).unwrap();
        let tested = nodes
            .iter()
            .enumerate()
            .map(|(index, node)| {
                (
                    node.id.clone(),
                    HealthSummary {
                        status: NodeStatus::Available,
                        success_count: 1,
                        attempt_count: 1,
                        median_latency_ms: Some(index as u64 + 1),
                        checked_at: Some(Utc::now()),
                        ..HealthSummary::default()
                    },
                )
            })
            .collect();

        core.persist_test_results(tested, AutomaticPoolUpdate::Rebuild)
            .unwrap();
        let health = core.health().unwrap();
        let pool_ids: HashSet<_> = health
            .iter()
            .filter(|(_, summary)| summary.in_auto_pool)
            .map(|(node_id, _)| node_id.as_str())
            .collect();

        assert_eq!(pool_ids.len(), AUTO_POOL_NODE_TARGET);
        assert!(!pool_ids.contains("node-10"));

        core.persist_test_results(
            vec![("node-10".into(), health["node-10"].clone())],
            AutomaticPoolUpdate::Include("node-10".into()),
        )
        .unwrap();
        let health = core.health().unwrap();
        assert!(health["node-10"].in_auto_pool);
        assert_eq!(
            health
                .values()
                .filter(|summary| summary.in_auto_pool)
                .count(),
            AUTO_POOL_NODE_TARGET
        );
    }

    #[test]
    fn automatic_selection_ignores_available_nodes_outside_the_pool() {
        let pooled = NodeDefinition {
            id: "pooled".into(),
            name: "Pooled".into(),
            rewrite_base: "https://pooled.example/https://github.com/".into(),
            enabled: true,
            built_in: true,
        };
        let outside = NodeDefinition {
            id: "outside".into(),
            name: "Outside".into(),
            rewrite_base: "https://outside.example/https://github.com/".into(),
            enabled: true,
            built_in: true,
        };
        let pairs = vec![
            (
                outside,
                HealthSummary {
                    status: NodeStatus::Available,
                    median_latency_ms: Some(1),
                    ..HealthSummary::default()
                },
            ),
            (
                pooled,
                HealthSummary {
                    status: NodeStatus::Available,
                    in_auto_pool: true,
                    median_latency_ms: Some(100),
                    ..HealthSummary::default()
                },
            ),
        ];

        assert_eq!(git::choose_node(&pairs).unwrap().id, "pooled");
    }

    #[test]
    fn imports_and_deduplicates_nodes() {
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        let result = core
            .import_nodes(
                "https://fastgit.cc\nhttps://proxy.example\nhttps://proxy.example/https://github.com/",
            )
            .unwrap();
        assert_eq!(result.imported, 1);
        assert_eq!(result.duplicates, 2);
        assert_eq!(result.nodes.len(), 2);
        assert_eq!(
            result.nodes[1].node.rewrite_base,
            "https://proxy.example/https://github.com/"
        );
    }

    #[test]
    fn automatic_selection_requires_verified_nodes() {
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        let pairs = vec![(NodeDefinition::fastgit(), HealthSummary::default())];
        let mut settings = Settings::default();
        assert!(core.select_current(&mut settings, &pairs).is_err());
        assert!(settings.current_node_id.is_none());
    }

    #[test]
    fn validated_route_tries_healthy_nodes_in_score_order_before_saving() {
        const MARKER: &str = "GITBOOST_VALIDATED_ROUTE_CHILD";
        if rerun_with_isolated_git(
            "core::tests::validated_route_tries_healthy_nodes_in_score_order_before_saving",
            MARKER,
        ) {
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        let faster = custom_node(
            "faster",
            "Faster",
            "https://faster.example/https://github.com/",
        );
        let slower = custom_node(
            "slower",
            "Slower",
            "https://slower.example/https://github.com/",
        );
        atomic_write_json(&core.paths.nodes, &vec![slower.clone(), faster.clone()]).unwrap();
        atomic_write_json(
            &core.paths.health,
            &HashMap::from([
                (
                    faster.id.clone(),
                    HealthSummary {
                        status: NodeStatus::Available,
                        in_auto_pool: true,
                        success_count: 2,
                        attempt_count: 2,
                        median_latency_ms: Some(10),
                        ..HealthSummary::default()
                    },
                ),
                (
                    slower.id.clone(),
                    HealthSummary {
                        status: NodeStatus::Slow,
                        in_auto_pool: true,
                        success_count: 2,
                        attempt_count: 2,
                        median_latency_ms: Some(100),
                        ..HealthSummary::default()
                    },
                ),
            ]),
        )
        .unwrap();
        let mut attempted = vec![];

        let normalized = core
            .validate_route_with("openai/codex", |node, repository_url| {
                attempted.push((node.id.clone(), repository_url.to_owned()));
                if node.id == faster.id {
                    Err(git::GitFailure::Other("first node failed".into()))
                } else {
                    Ok(git::RepositoryProbeStatus::Readable)
                }
            })
            .unwrap();

        assert_eq!(
            attempted,
            [
                (
                    "faster".into(),
                    "https://github.com/openai/codex.git".into()
                ),
                (
                    "slower".into(),
                    "https://github.com/openai/codex.git".into()
                )
            ]
        );
        assert!(core.routes().unwrap().is_empty());
        let snapshot = core.add_route(&normalized).unwrap();
        assert_eq!(
            snapshot.routes[0].repository_url,
            "https://github.com/openai/codex.git"
        );
    }

    #[test]
    fn validated_route_does_not_save_when_all_mirrors_fail() {
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        let node = custom_node(
            "available",
            "Available",
            "https://available.example/https://github.com/",
        );
        atomic_write_json(&core.paths.nodes, &vec![node.clone()]).unwrap();
        atomic_write_json(
            &core.paths.health,
            &HashMap::from([(
                node.id,
                HealthSummary {
                    status: NodeStatus::Available,
                    in_auto_pool: true,
                    success_count: 2,
                    attempt_count: 2,
                    median_latency_ms: Some(10),
                    ..HealthSummary::default()
                },
            )]),
        )
        .unwrap();

        let error = core
            .validate_route_with("openai/codex", |_, _| {
                Err(git::GitFailure::Other("unreachable".into()))
            })
            .unwrap_err();

        assert!(error.contains("无法匿名读取"));
        assert!(core.routes().unwrap().is_empty());
    }

    #[test]
    fn validated_route_only_short_circuits_typed_core_failures() {
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        let first = custom_node(
            "first",
            "First",
            "https://first.example/https://github.com/",
        );
        let second = custom_node(
            "second",
            "Second",
            "https://second.example/https://github.com/",
        );
        atomic_write_json(&core.paths.nodes, &vec![first.clone(), second.clone()]).unwrap();
        atomic_write_json(
            &core.paths.health,
            &HashMap::from([
                (
                    first.id.clone(),
                    HealthSummary {
                        status: NodeStatus::Available,
                        in_auto_pool: true,
                        success_count: 2,
                        attempt_count: 2,
                        median_latency_ms: Some(10),
                        ..HealthSummary::default()
                    },
                ),
                (
                    second.id.clone(),
                    HealthSummary {
                        status: NodeStatus::Available,
                        in_auto_pool: true,
                        success_count: 2,
                        attempt_count: 2,
                        median_latency_ms: Some(20),
                        ..HealthSummary::default()
                    },
                ),
            ]),
        )
        .unwrap();

        let mut visited = vec![];
        let ok = core
            .validate_route_with("openai/codex", |node, _| {
                visited.push(node.id.clone());
                if node.id == first.id {
                    Err(git::GitFailure::Other(
                        "测试仓库无法访问：remote said GitBoost 核心库 failed".into(),
                    ))
                } else {
                    Ok(git::RepositoryProbeStatus::Readable)
                }
            })
            .unwrap();
        assert_eq!(ok, "https://github.com/openai/codex.git");
        assert_eq!(visited, ["first", "second"]);

        visited.clear();
        let err = core
            .validate_route_with("openai/codex", |node, _| {
                visited.push(node.id.clone());
                Err(git::GitFailure::Core("GitBoost 核心库接口返回异常".into()))
            })
            .unwrap_err();
        assert_eq!(err, "GitBoost 核心库接口返回异常");
        assert_eq!(visited, ["first"]);
    }

    #[test]
    fn validated_route_rejects_an_empty_repository_without_trying_more_nodes() {
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        let first = custom_node(
            "first",
            "First",
            "https://first.example/https://github.com/",
        );
        let second = custom_node(
            "second",
            "Second",
            "https://second.example/https://github.com/",
        );
        atomic_write_json(&core.paths.nodes, &vec![first.clone(), second.clone()]).unwrap();
        atomic_write_json(
            &core.paths.health,
            &HashMap::from([
                (
                    first.id,
                    HealthSummary {
                        status: NodeStatus::Available,
                        in_auto_pool: true,
                        success_count: 2,
                        attempt_count: 2,
                        median_latency_ms: Some(10),
                        ..HealthSummary::default()
                    },
                ),
                (
                    second.id,
                    HealthSummary {
                        status: NodeStatus::Available,
                        in_auto_pool: true,
                        success_count: 2,
                        attempt_count: 2,
                        median_latency_ms: Some(20),
                        ..HealthSummary::default()
                    },
                ),
            ]),
        )
        .unwrap();
        let mut attempts = 0;

        let error = core
            .validate_route_with("owner/empty", |_, _| {
                attempts += 1;
                Ok(git::RepositoryProbeStatus::Empty)
            })
            .unwrap_err();

        assert_eq!(error, "仓库尚无提交，请完成首次提交后再加入加速清单");
        assert_eq!(attempts, 1);
        assert!(core.routes().unwrap().is_empty());
    }

    #[test]
    fn optional_settings_preserve_explicit_choices_and_default_missing_values() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_path_buf();
        let core = AppCore::new(root.clone()).unwrap();

        assert!(core.set_mcp_enabled(true).unwrap().settings.mcp_enabled);
        core.set_auto_discover_public_repos(false).unwrap();
        drop(core);
        let core = AppCore::new(root.clone()).unwrap();
        assert!(core.settings().unwrap().mcp_enabled);
        assert!(!core.settings().unwrap().auto_discover_public_repos);

        let mut stored: serde_json::Value =
            serde_json::from_slice(&fs::read(&core.paths.settings).unwrap()).unwrap();
        stored.as_object_mut().unwrap().remove("mcpEnabled");
        stored
            .as_object_mut()
            .unwrap()
            .remove("autoDiscoverPublicRepos");
        atomic_write_json(&core.paths.settings, &stored).unwrap();
        assert!(!core.settings().unwrap().mcp_enabled);
        assert!(core.settings().unwrap().auto_discover_public_repos);
    }

    #[test]
    fn health_schedule_and_usage_refresh_do_not_spawn_git() {
        if rerun_with_isolated_git(
            "core::tests::health_schedule_and_usage_refresh_do_not_spawn_git",
            "GITBOOST_POLL_CHILD",
        ) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let core = AppCore::new(dir.path().to_owned()).unwrap();
        let perf = dir.path().join("git.perf");
        assert!(std::process::Command::new("git")
            .args(["config", "--global", "trace2.perfTarget"])
            .arg(&perf)
            .status()
            .unwrap()
            .success());
        // Establish that this Git installation records real configuration reads.
        core.snapshot().unwrap();
        let size = || fs::metadata(&perf).unwrap().len();
        let before = size();
        assert!(before > 0);
        let hour = 3600;
        assert!(!core
            .health_check_due(Duration::from_secs(6 * hour), false)
            .unwrap());
        assert!(core
            .health_check_due(Duration::from_secs(24 * hour), false)
            .unwrap());
        assert!(core
            .health_check_due(Duration::from_secs(60), true)
            .unwrap());
        assert!(core.usage_log().unwrap().enabled);
        assert_eq!(size(), before);
        core.update_settings(0, "info").unwrap();
        let before = size();
        assert!(!core
            .health_check_due(Duration::from_secs(24 * hour), true)
            .unwrap());
        assert_eq!(size(), before);
    }

    #[test]
    fn legacy_allowlist_consent_does_not_authorize_discovery() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_owned();
        let mut legacy = serde_json::to_value(Settings {
            acceleration_enabled: true,
            consent_acknowledged_at: Some(Utc::now()),
            ..Settings::default()
        })
        .unwrap();
        for key in ["autoDiscoverPublicRepos", "discoveryConsent"] {
            legacy.as_object_mut().unwrap().remove(key);
        }
        atomic_write_json(&root.join("settings.json"), &legacy).unwrap();

        let core = AppCore::new(root.clone()).unwrap();
        core.refresh_registered_configuration().unwrap();
        let settings = core.settings().unwrap();
        assert!(settings.auto_discover_public_repos);
        assert!(!settings.acceleration_enabled);
        assert!(!settings.has_consent());
        assert!(core.router.lock().is_none());
        drop(core);
        let core = AppCore::new(root.clone()).unwrap();
        assert!(!core.settings().unwrap().acceleration_enabled);
        assert!(core
            .set_acceleration(true, false)
            .unwrap_err()
            .contains("隐私"));
        core.acknowledge_consent().unwrap();
        drop(core);
        let restarted = AppCore::new(root).unwrap();
        assert!(restarted
            .settings()
            .unwrap()
            .consent_acknowledged_at
            .is_some());
    }

    #[test]
    fn legacy_global_consent_does_not_require_discovery_consent() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_owned();
        let mut legacy = serde_json::to_value(Settings {
            acceleration_enabled: true,
            route_scope: RouteScope::Global,
            consent_acknowledged_at: Some(Utc::now()),
            ..Settings::default()
        })
        .unwrap();
        for key in ["autoDiscoverPublicRepos", "discoveryConsent"] {
            legacy.as_object_mut().unwrap().remove(key);
        }
        atomic_write_json(&root.join("settings.json"), &legacy).unwrap();
        let core = AppCore::new(root).unwrap();
        let settings = core.settings().unwrap();
        assert!(settings.has_consent() && settings.acceleration_enabled);
        assert!(!settings.discovery_active());
    }

    #[test]
    fn discovery_lifecycle_preserves_manual_rules_and_preference() {
        if rerun_with_isolated_git(
            "core::tests::discovery_lifecycle_preserves_manual_rules_and_preference",
            "GITBOOST_DISCOVERY_LIFECYCLE_CHILD",
        ) {
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_owned()).unwrap();
        let node = NodeDefinition::fastgit();
        configure_automatic_nodes(&core, std::slice::from_ref(&node), &node.id);
        core.acknowledge_consent().unwrap();
        core.set_acceleration(false, false).unwrap();
        core.set_route_scope(RouteScope::Allowlist, false).unwrap();
        assert!(!core.settings().unwrap().acceleration_enabled);
        assert!(core.settings().unwrap().auto_discover_public_repos);
        assert!(core.router.lock().is_none());
        core.set_acceleration(true, false).unwrap();
        let port = core.router.lock().as_ref().unwrap().port;
        let address = format!("127.0.0.1:{port}");
        assert!(std::net::TcpStream::connect(&address).is_ok());
        let config = || fs::read_to_string(directory.path().join("gitboost.gitconfig")).unwrap();
        assert!(config().contains(&address));
        core.add_route("org/manual").unwrap();
        let id = core.routes().unwrap()[0].id.clone();
        assert!(
            core.delete_route(&id)
                .unwrap()
                .settings
                .acceleration_enabled
        );
        assert_eq!(core.router.lock().as_ref().unwrap().port, port);
        assert!(core.routes().unwrap().is_empty());

        core.set_route_scope(RouteScope::Global, false).unwrap();
        assert!(core.router.lock().is_none());
        assert!(!config().contains("127.0.0.1"));
        assert!(std::net::TcpStream::connect(&address).is_err());
        assert!(
            core.set_route_scope(RouteScope::Allowlist, false)
                .unwrap()
                .settings
                .acceleration_enabled
        );
        assert!(core.router.lock().is_some());
        assert!(
            !core
                .set_auto_discover_public_repos(false)
                .unwrap()
                .settings
                .acceleration_enabled
        );
        assert!(core.router.lock().is_none());
        assert!(!config().contains("insteadOf"));

        core.add_route("org/manual").unwrap();
        core.set_acceleration(true, false).unwrap();
        core.set_auto_discover_public_repos(true).unwrap();
        let manual = format!("{FASTGIT_REWRITE_BASE}org/manual");
        assert!(
            core.set_auto_discover_public_repos(false)
                .unwrap()
                .settings
                .acceleration_enabled
        );
        assert!(config().contains(&manual));
        assert!(!config().contains("127.0.0.1"));
        core.set_auto_discover_public_repos(true).unwrap();
        core.shutdown();
        assert!(core.router.lock().is_none());
        assert!(core.settings().unwrap().discovery_active());
        assert!(!config().contains("127.0.0.1"));
        assert!(config().contains(&manual));
        assert!(config().contains("pushInsteadOf"));
        assert!(config().contains("eventTarget"));

        drop(core);
        let restarted = AppCore::new(directory.path().to_owned()).unwrap();
        restarted.refresh_registered_configuration().unwrap();
        assert!(restarted.router.lock().is_some());
        assert!(config().contains("127.0.0.1"));
        restarted.restore_git_config().unwrap();
        assert!(restarted.router.lock().is_none());
        assert!(!config().contains("127.0.0.1"));
    }

    #[test]
    fn discovery_recovery_removes_stale_rules_before_preflight_and_rolls_back_errors() {
        if rerun_with_isolated_git(
            "core::tests::discovery_recovery_removes_stale_rules_before_preflight_and_rolls_back_errors",
            "GITBOOST_DISCOVERY_RECOVERY_CHILD",
        ) {
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_owned()).unwrap();
        let node = NodeDefinition::fastgit();
        configure_automatic_nodes(&core, std::slice::from_ref(&node), &node.id);
        let mut settings = core.settings().unwrap();
        settings.consent_acknowledged_at = Some(Utc::now());
        settings.route_scope = RouteScope::Allowlist;
        settings.auto_discover_public_repos = true;
        atomic_write_json(&core.paths.settings, &settings).unwrap();
        let config = || fs::read_to_string(&core.paths.gitconfig).unwrap();
        let stale = git::build_config(
            &settings,
            Some(&node),
            &[],
            Some(&core.paths.trace_socket),
            Some(1),
        )
        .unwrap();
        atomic_write(&core.paths.gitconfig, stale.as_bytes()).unwrap();
        let global = PathBuf::from(std::env::var_os("GIT_CONFIG_GLOBAL").unwrap());
        fs::write(&global, "[http]\nfollowRedirects = false\n").unwrap();
        assert!(core
            .refresh_registered_configuration()
            .unwrap_err()
            .contains("followRedirects"));
        assert!(!config().contains("127.0.0.1"));
        assert!(core.router.lock().is_none());
        fs::write(
            &global,
            "[http]\nextraHeader = Authorization: private-value\n",
        )
        .unwrap();
        assert!(core
            .refresh_registered_configuration()
            .unwrap_err()
            .contains("extraHeader"));
        assert!(!config().contains("127.0.0.1"));

        // A conflicting live rewrite fails after binding and installing the candidate.
        fs::write(
            &global,
            "[url \"https://conflict.example/\"]\ninsteadOf = https://github.com/\n",
        )
        .unwrap();
        let before = config();
        assert!(core
            .refresh_registered_configuration()
            .unwrap_err()
            .contains("验证失败"));
        assert_eq!(config(), before);
        assert!(core.router.lock().is_none());
        assert!(!git::include_registered(&core.paths.gitconfig));
        fs::write(
            &global,
            "[http \"https://github.com/\"]\nextraHeader = X-Key: private-value\n",
        )
        .unwrap();
        settings.auto_discover_public_repos = false;
        atomic_write_json(&core.paths.settings, &settings).unwrap();
        assert!(core
            .snapshot()
            .unwrap()
            .environment
            .discovery_warning
            .unwrap()
            .contains("私有仓库认证"));
        settings.auto_discover_public_repos = true;
        atomic_write_json(&core.paths.settings, &settings).unwrap();
        atomic_write(&core.paths.gitconfig, stale.as_bytes()).unwrap();
        core.refresh_registered_configuration().unwrap();
        assert!(core
            .snapshot()
            .unwrap()
            .environment
            .discovery_warning
            .unwrap()
            .contains("私有仓库认证"));
        let port = core.router.lock().as_ref().unwrap().port;
        assert!(config().contains(&format!("127.0.0.1:{port}/")));
        assert!(!config().contains("127.0.0.1:1/"));
        assert!(core.routes().unwrap().is_empty());

        let before = config();
        let next = custom_node(
            "replacement",
            "Next",
            "https://next.example/https://github.com/",
        );
        let pairs = [(next.clone(), core.health().unwrap()[&node.id].clone())];
        settings.current_node_id = Some(next.id);
        fs::remove_file(&core.paths.settings).unwrap();
        fs::create_dir(&core.paths.settings).unwrap();
        assert!(core
            .write_configuration(&mut settings, &pairs, &[])
            .unwrap_err()
            .contains("settings.json"));
        assert_eq!(config(), before);
        assert_eq!(core.router.lock().as_ref().unwrap().port, port);
        assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_ok());
        fs::remove_dir(&core.paths.settings).unwrap();
        atomic_write_json(&core.paths.settings, &settings).unwrap();
        core.write_configuration(&mut settings, &pairs, &[])
            .unwrap();
        assert_ne!(core.router.lock().as_ref().unwrap().port, port);
        assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_err());
        core.set_acceleration(false, false).unwrap();
        assert!(core.router.lock().is_none());
        assert!(!config().contains("127.0.0.1"));
    }

    #[test]
    fn acceleration_control_keeps_selection_in_sync() {
        const MARKER: &str = "GITBOOST_LINE_CONTROL_STATE_CHILD";
        if rerun_with_isolated_git(
            "core::tests::acceleration_control_keeps_selection_in_sync",
            MARKER,
        ) {
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        core.set_auto_discover_public_repos(false).unwrap();
        core.add_route("openai/codex").unwrap();
        core.acknowledge_consent().unwrap();

        assert_eq!(
            core.set_acceleration(true, false).unwrap_err(),
            "没有通过真实 Git 检测的可用节点"
        );
        let unchanged = core.settings().unwrap();
        assert!(!unchanged.acceleration_enabled);
        assert!(unchanged.current_node_id.is_none());

        atomic_write_json(
            &core.paths.health,
            &HashMap::from([(
                FASTGIT_REWRITE_BASE.to_string(),
                HealthSummary {
                    status: NodeStatus::Available,
                    in_auto_pool: true,
                    success_count: 1,
                    attempt_count: 1,
                    ..HealthSummary::default()
                },
            )]),
        )
        .unwrap();

        let automatic = core.set_acceleration(true, false).unwrap();
        assert!(automatic.settings.acceleration_enabled);
        assert_eq!(
            automatic.settings.current_node_id.as_deref(),
            Some(FASTGIT_REWRITE_BASE)
        );

        let direct = core.set_acceleration(false, false).unwrap();
        assert!(!direct.settings.acceleration_enabled);
        assert!(direct.settings.current_node_id.is_none());

        core.set_acceleration(true, false).unwrap();
        let route_id = core.routes().unwrap()[0].id.clone();
        let empty_allowlist = core.delete_route(&route_id).unwrap();
        assert!(!empty_allowlist.settings.acceleration_enabled);
        assert!(empty_allowlist.settings.current_node_id.is_none());

        core.set_route_scope(RouteScope::Global, false).unwrap();
        core.set_acceleration(true, false).unwrap();
        let restored_allowlist = core.set_route_scope(RouteScope::Allowlist, false).unwrap();
        assert!(!restored_allowlist.settings.acceleration_enabled);
        assert!(restored_allowlist.settings.current_node_id.is_none());
    }

    #[test]
    fn trace2_conflict_requires_a_choice_and_restores_the_external_target() {
        const MARKER: &str = "GITBOOST_TRACE2_CONFLICT_CHOICE_CHILD";
        if rerun_with_isolated_git(
            "core::tests::trace2_conflict_requires_a_choice_and_restores_the_external_target",
            MARKER,
        ) {
            return;
        }
        let external_target = "af_unix:stream:/tmp/external-trace2.sock";
        let configured = std::process::Command::new("git")
            .args(["config", "--global", "trace2.eventTarget", external_target])
            .status()
            .unwrap();
        assert!(configured.success());

        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        core.add_route("openai/codex").unwrap();
        core.acknowledge_consent().unwrap();
        atomic_write_json(
            &core.paths.health,
            &HashMap::from([(
                FASTGIT_REWRITE_BASE.to_string(),
                HealthSummary {
                    status: NodeStatus::Available,
                    in_auto_pool: true,
                    success_count: 1,
                    attempt_count: 1,
                    ..HealthSummary::default()
                },
            )]),
        )
        .unwrap();

        assert_eq!(
            core.trace2_target_conflict().unwrap().as_deref(),
            Some(external_target)
        );
        assert!(core
            .set_acceleration(true, false)
            .unwrap_err()
            .contains("Trace2"));
        assert!(!core.settings().unwrap().acceleration_enabled);

        let enabled = core.set_acceleration(true, true).unwrap();
        assert!(enabled.settings.acceleration_enabled);
        assert!(enabled.environment.include_registered);
        assert!(!enabled.environment.trace2_target_overridden);
        let effective = std::process::Command::new("git")
            .args([
                "config",
                "--global",
                "--includes",
                "--get",
                "trace2.eventTarget",
            ])
            .output()
            .unwrap();
        assert!(effective.status.success());
        assert_eq!(
            String::from_utf8_lossy(&effective.stdout).trim(),
            format!("af_unix:stream:{}", core.paths.trace_socket.display())
        );

        let external_config = directory.path().join("external.gitconfig");
        fs::write(
            &external_config,
            format!("[trace2]\n\teventTarget = {external_target}\n"),
        )
        .unwrap();
        let overridden = std::process::Command::new("git")
            .args([
                "config",
                "--global",
                "--add",
                "include.path",
                external_config.to_string_lossy().as_ref(),
            ])
            .status()
            .unwrap();
        assert!(overridden.success());
        assert!(
            core.snapshot()
                .unwrap()
                .environment
                .trace2_target_overridden
        );

        let reclaimed = core.set_acceleration(true, true).unwrap();
        assert!(!reclaimed.environment.trace2_target_overridden);

        let disabled = core.set_acceleration(false, false).unwrap();
        assert!(!disabled.settings.acceleration_enabled);
        assert!(!disabled.environment.include_registered);
        let restored = std::process::Command::new("git")
            .args([
                "config",
                "--global",
                "--includes",
                "--get",
                "trace2.eventTarget",
            ])
            .output()
            .unwrap();
        assert!(restored.status.success());
        assert_eq!(
            String::from_utf8_lossy(&restored.stdout).trim(),
            external_target
        );
    }

    #[test]
    fn acceleration_requires_privacy_consent_once() {
        const MARKER: &str = "GITBOOST_CONSENT_GATE_STATE_CHILD";
        if rerun_with_isolated_git(
            "core::tests::acceleration_requires_privacy_consent_once",
            MARKER,
        ) {
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        // 常规配置操作（添加路由）不能影响同意状态
        core.add_route("openai/codex").unwrap();
        assert!(core.settings().unwrap().consent_acknowledged_at.is_none());

        assert_eq!(
            core.set_acceleration(true, false).unwrap_err(),
            "首次开启加速前，请在 GitBoost 窗口中确认隐私提示"
        );
        assert!(!core.settings().unwrap().acceleration_enabled);

        let acknowledged = core.acknowledge_consent().unwrap();
        assert!(acknowledged.settings.consent_acknowledged_at.is_some());
        assert!(!acknowledged.settings.acceleration_enabled);

        // 同意后不再要求确认，错误回到线路本身
        assert_eq!(
            core.set_acceleration(true, false).unwrap_err(),
            "没有通过真实 Git 检测的可用节点"
        );
    }

    #[test]
    fn startup_clears_a_stale_selection_while_disabled() {
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        let inconsistent = Settings {
            current_node_id: Some(FASTGIT_REWRITE_BASE.into()),
            ..Settings::default()
        };
        atomic_write_json(&core.paths.settings, &inconsistent).unwrap();

        core.refresh_registered_configuration().unwrap();

        let normalized = core.settings().unwrap();
        assert!(!normalized.acceleration_enabled);
        assert!(normalized.current_node_id.is_none());
    }

    #[test]
    fn download_rejects_an_enabled_node_outside_the_automatic_pool() {
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        let error = core
            .prepare_download_batch(
                "https://github.com/ollama/ollama/releases/download/v1/OllamaSetup.exe",
                &[],
            )
            .unwrap_err();
        assert_eq!(error, "自动线路池中没有可用的下载节点");
    }

    #[test]
    fn prepares_download_batch_without_changing_settings() {
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        core.import_nodes("https://one.example\nhttps://two.example")
            .unwrap();
        let nodes = core.custom_nodes().unwrap();
        let first = &nodes[0];
        let second = &nodes[1];
        let mut health = HashMap::new();
        for node in &nodes {
            health.insert(
                node.id.clone(),
                HealthSummary {
                    status: NodeStatus::Available,
                    in_auto_pool: true,
                    success_count: 1,
                    attempt_count: 1,
                    median_latency_ms: Some(if node.id == first.id { 10 } else { 20 }),
                    ..HealthSummary::default()
                },
            );
        }
        atomic_write_json(&core.paths.health, &health).unwrap();
        let settings = Settings {
            acceleration_enabled: true,
            route_scope: RouteScope::Global,
            consent_acknowledged_at: Some(Utc::now()),
            discovery_consent: true,
            current_node_id: Some(first.id.clone()),
            ..Settings::default()
        };
        atomic_write_json(&core.paths.settings, &settings).unwrap();

        let (targets, has_remaining) = core
            .prepare_download_batch(
                "https://github.com/DiscoverBox/gitboost/archive/refs/heads/main.zip",
                &[],
            )
            .unwrap();

        assert_eq!(targets.len(), 2);
        assert_eq!(targets[0].node_id, first.id);
        assert_eq!(targets[1].node_id, second.id);
        assert!(!has_remaining);
        assert_eq!(
            core.settings().unwrap().current_node_id,
            Some(first.id.clone())
        );
        assert_eq!(
            core.prepare_download_batch(
                "https://github.com/DiscoverBox/gitboost/archive/refs/heads/main.zip",
                &[first.id.clone(), second.id.clone()],
            )
            .unwrap_err(),
            "自动线路池中没有其他可用的下载线路"
        );
    }

    #[test]
    fn download_batch_keeps_unattempted_nodes_for_manual_retry() {
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        let nodes = (1..=5)
            .map(|index| {
                custom_node(
                    &format!("node-{index}"),
                    &format!("Node {index}"),
                    &format!("https://{index}.example/https://github.com/"),
                )
            })
            .collect::<Vec<_>>();
        configure_automatic_nodes(&core, &nodes, &nodes[0].id);

        let (first_batch, has_remaining) = core
            .prepare_download_batch(
                "https://raw.githubusercontent.com/iOfficeAI/OfficeCLI/main/install.sh",
                &[],
            )
            .unwrap();
        assert_eq!(first_batch.len(), DOWNLOAD_BATCH_SIZE);
        assert!(has_remaining);

        let excluded = first_batch
            .iter()
            .map(|target| target.node_id.clone())
            .collect::<Vec<_>>();
        let (second_batch, has_remaining) = core
            .prepare_download_batch(
                "https://raw.githubusercontent.com/iOfficeAI/OfficeCLI/main/install.sh",
                &excluded,
            )
            .unwrap();
        assert_eq!(second_batch.len(), 1);
        assert_eq!(second_batch[0].node_id, nodes[4].id);
        assert!(!has_remaining);
    }

    #[test]
    fn usage_audit_records_route_and_removes_credentials() {
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        let recheck = core
            .observe_git_operation(CompletedTrace {
                occurred_at: Utc::now(),
                command: "clone".into(),
                original_url: Some(
                    "https://secret-token@github.com/octocat/Hello-World.git?access=hidden".into(),
                ),
                effective_url: "https://fastgit.cc/https://github.com/octocat/Hello-World.git"
                    .into(),
                exit_code: 0,
                duration_ms: 321,
            })
            .unwrap();
        assert!(recheck.is_none());
        let log = core.usage_log().unwrap();
        assert_eq!(log.events.len(), 1);
        assert_eq!(log.events[0].route, UsageRoute::Accelerated);
        assert_eq!(log.events[0].connection_host, "fastgit.cc");
        assert_eq!(
            log.events[0].repository,
            "https://github.com/octocat/Hello-World.git"
        );
        assert!(
            !std::fs::read_to_string(directory.path().join("logs/usage.jsonl"))
                .unwrap()
                .contains("secret-token")
        );
    }

    #[test]
    fn failed_accelerated_read_requests_recheck_when_usage_logging_is_disabled() {
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        let node = custom_node(
            "current",
            "Current",
            "https://current.example/https://github.com/",
        );
        configure_automatic_nodes(&core, std::slice::from_ref(&node), &node.id);

        let recheck = core
            .observe_git_operation(CompletedTrace {
                occurred_at: Utc::now(),
                command: "clone".into(),
                original_url: Some("https://github.com/openai/codex.git".into()),
                effective_url: format!("{}openai/codex.git", node.rewrite_base),
                exit_code: 128,
                duration_ms: 500,
            })
            .unwrap();

        assert_eq!(recheck.as_deref(), Some("current"));
        assert!(core.usage_log().unwrap().events.is_empty());
    }

    #[test]
    fn failure_observation_ignores_success_push_and_direct_routes() {
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        let node = custom_node(
            "current",
            "Current",
            "https://current.example/https://github.com/",
        );
        configure_automatic_nodes(&core, std::slice::from_ref(&node), &node.id);
        let trace = |command: &str, effective_url: String, exit_code: i32| CompletedTrace {
            occurred_at: Utc::now(),
            command: command.into(),
            original_url: Some("https://github.com/openai/codex.git".into()),
            effective_url,
            exit_code,
            duration_ms: 100,
        };

        assert!(core
            .observe_git_operation(trace(
                "clone",
                format!("{}openai/codex.git", node.rewrite_base),
                0,
            ))
            .unwrap()
            .is_none());
        assert!(core
            .observe_git_operation(trace(
                "push",
                format!("{}openai/codex.git", node.rewrite_base),
                128,
            ))
            .unwrap()
            .is_none());
        assert!(core
            .observe_git_operation(trace(
                "clone",
                "https://github.com/openai/codex.git".into(),
                128,
            ))
            .unwrap()
            .is_none());
    }

    #[test]
    fn failure_observation_uses_the_most_specific_matching_node_prefix() {
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        let shorter = custom_node(
            "shorter",
            "Shorter",
            "https://proxy.example/service/https://github.com/",
        );
        let longer = custom_node(
            "longer",
            "Longer",
            "https://proxy.example/service/https://github.com/nested/https://github.com/",
        );
        assert_eq!(
            normalize_rewrite_base(&longer.rewrite_base).unwrap(),
            longer.rewrite_base
        );
        configure_automatic_nodes(&core, &[shorter, longer.clone()], &longer.id);
        let mut settings = core.settings().unwrap();
        settings.usage_logging_enabled = true;
        atomic_write_json(&core.paths.settings, &settings).unwrap();

        let failed_node = core
            .observe_git_operation(CompletedTrace {
                occurred_at: Utc::now(),
                command: "fetch".into(),
                original_url: None,
                effective_url: format!("{}octocat/Hello-World.git", longer.rewrite_base),
                exit_code: 128,
                duration_ms: 10,
            })
            .unwrap();

        assert_eq!(failed_node.as_deref(), Some("longer"));
        let usage = core.usage_log().unwrap();
        assert_eq!(usage.events[0].node_name.as_deref(), Some("Longer"));
        assert_eq!(usage.events[0].repository, TEST_REPOSITORY);
    }

    #[test]
    fn automatic_failover_only_supports_read_commands() {
        for command in ["clone", "fetch", "pull", "ls-remote"] {
            assert!(supports_automatic_failover(command));
        }
        for command in ["push", "status", "submodule", "git"] {
            assert!(!supports_automatic_failover(command));
        }
    }

    #[test]
    fn failed_node_recheck_switches_to_the_next_usable_node() {
        const MARKER: &str = "GITBOOST_FAILED_NODE_SWITCH_CHILD";
        if rerun_with_isolated_git(
            "core::tests::failed_node_recheck_switches_to_the_next_usable_node",
            MARKER,
        ) {
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        let first = custom_node(
            "first",
            "First",
            "https://first.example/https://github.com/",
        );
        let second = custom_node(
            "second",
            "Second",
            "https://second.example/https://github.com/",
        );
        configure_automatic_nodes(&core, &[first.clone(), second.clone()], &first.id);
        *core.full_node_test_result.lock() = Some(Err("stale result".into()));

        let outcome = core
            .recheck_failed_node_with(&first.id, |_, previous| HealthSummary {
                status: NodeStatus::Unavailable,
                in_auto_pool: previous.in_auto_pool,
                attempt_count: previous.attempt_count + 2,
                consecutive_failures: 2,
                checked_at: Some(Utc::now()),
                failure_reason: Some("连接超时".into()),
                ..previous.clone()
            })
            .unwrap();

        assert_eq!(
            outcome,
            FailoverOutcome::Switched {
                from: "First".into(),
                to: "Second".into()
            }
        );
        assert!(core.full_node_test_result.lock().is_none());
        let settings = core.settings().unwrap();
        assert_eq!(settings.current_node_id.as_deref(), Some("second"));
        assert!(settings.acceleration_enabled);
        assert!(fs::read_to_string(&core.paths.gitconfig)
            .unwrap()
            .contains(&second.rewrite_base));
    }

    #[test]
    fn usable_failed_node_recheck_does_not_reselect_a_faster_node() {
        const MARKER: &str = "GITBOOST_USABLE_RECHECK_CHILD";
        if rerun_with_isolated_git(
            "core::tests::usable_failed_node_recheck_does_not_reselect_a_faster_node",
            MARKER,
        ) {
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        let first = custom_node(
            "first",
            "First",
            "https://first.example/https://github.com/",
        );
        let second = custom_node(
            "second",
            "Second",
            "https://second.example/https://github.com/",
        );
        configure_automatic_nodes(&core, &[first.clone(), second], &first.id);

        let outcome = core
            .recheck_failed_node_with(&first.id, |_, previous| HealthSummary {
                status: NodeStatus::Available,
                in_auto_pool: true,
                success_count: previous.success_count + 2,
                attempt_count: previous.attempt_count + 2,
                median_latency_ms: Some(1_000),
                consecutive_failures: 0,
                checked_at: Some(Utc::now()),
                failure_reason: None,
                slow_until: None,
                recent_latencies_ms: vec![1_000],
            })
            .unwrap();

        assert_eq!(outcome, FailoverOutcome::Unconfirmed);
        assert_eq!(
            core.settings().unwrap().current_node_id.as_deref(),
            Some("first")
        );
        assert_eq!(core.health().unwrap()["first"].median_latency_ms, Some(20));
    }

    #[test]
    fn usage_log_write_failure_does_not_suppress_failover_request() {
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        let node = custom_node(
            "current",
            "Current",
            "https://current.example/https://github.com/",
        );
        configure_automatic_nodes(&core, std::slice::from_ref(&node), &node.id);
        let mut settings = core.settings().unwrap();
        settings.usage_logging_enabled = true;
        atomic_write_json(&core.paths.settings, &settings).unwrap();
        fs::remove_dir_all(&core.paths.logs).unwrap();
        fs::write(&core.paths.logs, b"not a directory").unwrap();

        let failed_node = core
            .observe_git_operation(CompletedTrace {
                occurred_at: Utc::now(),
                command: "fetch".into(),
                original_url: Some(TEST_REPOSITORY.into()),
                effective_url: format!("{}octocat/Hello-World.git", node.rewrite_base),
                exit_code: 128,
                duration_ms: 10,
            })
            .unwrap();

        assert_eq!(failed_node.as_deref(), Some("current"));
    }

    #[test]
    fn stale_failure_does_not_override_a_newer_line_selection() {
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        let first = custom_node(
            "first",
            "First",
            "https://first.example/https://github.com/",
        );
        let second = custom_node(
            "second",
            "Second",
            "https://second.example/https://github.com/",
        );
        configure_automatic_nodes(&core, &[first.clone(), second.clone()], &first.id);

        let outcome = core
            .recheck_failed_node_with(&first.id, |_, previous| {
                let mut settings = core.settings().unwrap();
                settings.current_node_id = Some(second.id.clone());
                atomic_write_json(&core.paths.settings, &settings).unwrap();
                HealthSummary {
                    status: NodeStatus::Unavailable,
                    consecutive_failures: 2,
                    ..previous.clone()
                }
            })
            .unwrap();

        assert_eq!(outcome, FailoverOutcome::Skipped);
        assert_eq!(
            core.settings().unwrap().current_node_id.as_deref(),
            Some("second")
        );
        assert_eq!(
            core.health().unwrap()["first"].status,
            NodeStatus::Available
        );
    }

    #[test]
    fn failed_node_recheck_skips_without_clearing_results_while_a_test_is_running() {
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        let node = custom_node(
            "current",
            "Current",
            "https://current.example/https://github.com/",
        );
        configure_automatic_nodes(&core, std::slice::from_ref(&node), &node.id);
        *core.full_node_test_result.lock() = Some(Err("existing result".into()));
        let active = core.full_node_test_lock.lock();

        let outcome = core
            .recheck_failed_node_with(&node.id, |_, _| {
                panic!("recheck must not probe while another node test is running")
            })
            .unwrap();

        assert_eq!(outcome, FailoverOutcome::Skipped);
        assert!(core
            .full_node_test_result
            .lock()
            .as_ref()
            .is_some_and(|result| result.as_ref().unwrap_err() == "existing result"));
        drop(active);
    }

    #[test]
    fn real_git_recheck_falls_back_to_direct_when_no_node_is_usable() {
        const MARKER: &str = "GITBOOST_REAL_FAILURE_RECHECK_CHILD";
        if rerun_with_isolated_git(
            "core::tests::real_git_recheck_falls_back_to_direct_when_no_node_is_usable",
            MARKER,
        ) {
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();
        let node = custom_node(
            "unreachable",
            "Unreachable",
            "https://127.0.0.1:1/https://github.com/",
        );
        configure_automatic_nodes(&core, std::slice::from_ref(&node), &node.id);

        let failed_node = core
            .observe_git_operation(CompletedTrace {
                occurred_at: Utc::now(),
                command: "clone".into(),
                original_url: Some(TEST_REPOSITORY.into()),
                effective_url: format!("{}octocat/Hello-World.git", node.rewrite_base),
                exit_code: 128,
                duration_ms: 10,
            })
            .unwrap()
            .unwrap();
        let outcome = core.recheck_failed_node(&failed_node).unwrap();

        assert_eq!(
            outcome,
            FailoverOutcome::FellBackToDirect {
                from: "Unreachable".into()
            }
        );
        let settings = core.settings().unwrap();
        assert!(!settings.acceleration_enabled);
        assert_eq!(
            core.health().unwrap()["unreachable"].status,
            NodeStatus::Unavailable
        );
        assert!(fs::read_to_string(&core.paths.gitconfig)
            .unwrap()
            .contains("GitHub remains direct"));
    }

    #[test]
    fn diagnostics_read_origin_with_local_rewrites_and_all_push_destinations() {
        if rerun_with_isolated_git(
            "core::tests::diagnostics_read_origin_with_local_rewrites_and_all_push_destinations",
            "GITBOOST_DIAGNOSTICS_CHILD",
        ) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let core = AppCore::new(dir.path().join("profile")).unwrap();
        core.add_route("octocat/Hello-World").unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "-q"]);
        let missing = core.diagnostics(Some(dir.path())).unwrap();
        assert!(missing.fetch_url.is_none() && missing.push_url.is_none());
        assert!(
            missing.report_text.contains("无法读取")
                && !missing.report_text.contains("Hello-World")
        );
        let origin = "https://github.com/rust-lang/regex.git";
        let push = "https://github.com/rust-lang/cargo.git";
        git(&["remote", "add", "origin", origin]);
        git(&[
            "config",
            "url.https://fastgit.cc/https://github.com/.insteadOf",
            "https://github.com/",
        ]);
        git(&["config", "remote.origin.pushurl", push]);
        git(&[
            "config",
            "--add",
            "remote.origin.pushurl",
            "https://github.com/rust-lang/rust.git",
        ]);
        let report = core.diagnostics(Some(dir.path())).unwrap();
        assert_eq!(report.original_url, origin);
        assert_eq!(
            report.fetch_url.unwrap(),
            git(&["remote", "get-url", "origin"])
        );
        let actual = git(&["remote", "get-url", "--push", "--all", "origin"]);
        assert!(actual.contains("fastgit.cc") && actual.lines().count() == 2);
        assert_eq!(report.push_url.unwrap(), actual);
        assert_eq!(
            report.explicit_push_url.unwrap(),
            git(&["config", "--get-all", "remote.origin.pushurl"])
        );
        git(&[
            "config",
            "--add",
            "remote.origin.pushurl",
            "https://user:secret@github.com/org/repo?token=hidden",
        ]);
        let redacted = core.diagnostics(Some(dir.path())).unwrap().report_text;
        assert!(!redacted.contains("secret") && !redacted.contains("hidden"));
    }

    #[test]
    fn node_files_preserve_disabled_entries_and_recover_valid_siblings() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_owned();
        let core = AppCore::new(root.clone()).unwrap();
        core.update_settings(0, "error").unwrap();
        core.clear_logs().unwrap();
        let log = root.join("logs/gitboost.log");
        let first = core
            .import_nodes("https://ghfast.top\nhttps://ghfast.top\nhttp://invalid")
            .unwrap();
        assert_eq!(
            (first.imported, first.duplicates, first.rejected.len()),
            (1, 1, 1)
        );
        assert!(
            !fs::read_to_string(&log)
                .unwrap_or_default()
                .contains("[INFO]")
        );
        let id = &core.custom_nodes().unwrap()[0].id;
        core.set_node_enabled(id, false).unwrap();
        let export = root.join("export.json");
        core.export_nodes(&export).unwrap();
        core.delete_node(id).unwrap();
        core.import_node_file(&export).unwrap();
        let mut nodes = core.custom_nodes().unwrap();
        assert_eq!(nodes.len(), 1);
        assert!(!nodes[0].enabled);
        nodes.push(custom_node("broken", "Broken", ""));
        atomic_write_json(&core.paths.nodes, &nodes).unwrap();
        let broken = fs::read(&core.paths.nodes).unwrap();
        assert!(core.snapshot().is_err());
        drop(core);
        let core = AppCore::new(root.clone()).unwrap();
        assert!(!core.settings().unwrap().acceleration_enabled);
        let repaired = core.custom_nodes().unwrap();
        assert_eq!(repaired.len(), 1);
        assert!(!repaired[0].enabled);
        assert!(
            fs::read_dir(&core.paths.backups)
                .unwrap()
                .any(|f| fs::read(f.unwrap().path()).unwrap() == broken)
        );
        let errors = fs::read_to_string(&log).unwrap();
        assert!(errors.contains("[ERROR]") && !errors.contains("[INFO]"));
        core.update_settings(0, "info").unwrap();
        core.import_nodes("https://ghfast.top").unwrap();
        assert!(fs::read_to_string(log).unwrap().contains("[INFO]"));
    }

    #[test]
    fn repeated_backups_preserve_each_version() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config");
        let backups = dir.path().join("backups");
        let versions: Vec<_> = (0..16u8)
            .map(|i| {
                fs::write(&path, [i]).unwrap();
                backup_file(&path, &backups, "gitboost.gitconfig")
                    .unwrap()
                    .unwrap()
            })
            .collect();
        for (i, version) in versions.iter().enumerate() {
            assert_eq!(fs::read(version).unwrap(), [i as u8]);
        }
    }

    #[test]
    fn diagnostics_reports_an_invalid_repository_as_a_check_failure() {
        let directory = tempfile::tempdir().unwrap();
        let core = AppCore::new(directory.path().to_path_buf()).unwrap();

        let report = core.diagnostics(Some(directory.path())).unwrap();

        assert_eq!(
            report.repository_error.as_deref(),
            Some("指定路径不是 Git 仓库")
        );
        assert!(report.explicit_push_url.is_none());
        assert!(report.report_text.contains("显式 pushurl: 检查失败"));
    }

    #[test]
    #[ignore = "requires live CDN and GitHub access"]
    fn live_https_client_works_without_external_curl() {
        const CHILD_MARKER: &str = "GITBOOST_HTTP_CLIENT_CHILD";
        if std::env::var_os(CHILD_MARKER).is_none() {
            let empty_path = tempfile::tempdir().unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--ignored",
                    "--exact",
                    "core::tests::live_https_client_works_without_external_curl",
                    "--nocapture",
                ])
                .env(CHILD_MARKER, "1")
                .env("PATH", empty_path.path())
                .status()
                .unwrap();
            assert!(status.success(), "application-owned HTTPS client failed");
            return;
        }

        let catalog = fetch_system_catalog().unwrap();
        assert!(!parse_system_catalog(&catalog).unwrap().is_empty());
        http::probe_range(
            "https://github.com/DiscoverBox/gitboost/archive/refs/heads/main.zip",
            Duration::from_secs(4),
            Duration::from_secs(15),
            65_536,
        )
        .unwrap();
    }

    #[test]
    #[ignore = "requires live HTTPS and GitHub proxy access"]
    fn live_download_batch_falls_back_after_a_real_http_failure() {
        space_mirror_requests();
        let unavailable = custom_node(
            "real-http-failure",
            "Real HTTP failure",
            "https://example.com/https://github.com/",
        );
        let fallback = NodeDefinition::fastgit();
        let url = "https://raw.githubusercontent.com/iOfficeAI/OfficeCLI/main/install.sh";
        let targets = vec![
            downloads::prepare_target(url, &unavailable).unwrap(),
            downloads::prepare_target(url, &fallback).unwrap(),
        ];
        let (winner, attempted_node_ids) = downloads::probe_first_available(targets).unwrap();
        assert_eq!(winner.node_id, fallback.id);
        assert_eq!(
            attempted_node_ids,
            vec![unavailable.id.clone(), fallback.id.clone()]
        );
    }

    // Public mirrors throttle bursts. Space independent live operations without
    // retrying a failed probe or allowing a direct clone to pass as accelerated.
    fn space_mirror_requests() {
        std::thread::sleep(Duration::from_secs(32));
    }

    #[test]
    #[ignore = "requires a live GitHub mirror and installed Git"]
    fn live_discovery_recovers_from_failed_config_changes() {
        if rerun_with_isolated_git(
            "core::tests::live_discovery_recovers_from_failed_config_changes",
            "GITBOOST_DISCOVERY_FAILURE_CHILD",
        ) {
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_owned();
        let global = PathBuf::from(std::env::var_os("GIT_CONFIG_GLOBAL").unwrap());
        let lock = global.with_extension("gitconfig.lock");
        let core = AppCore::new(root.clone()).unwrap();
        // Import the public mirror as a custom node so the real delete and
        // disable paths can run. Health comes exclusively from git ls-remote.
        atomic_write_json(
            &core.paths.system_nodes,
            &["https://ghfast.top/https://github.com/"],
        )
        .unwrap();
        core.import_nodes(FASTGIT_REWRITE_BASE).unwrap();
        let id = core.custom_nodes().unwrap()[0].id.clone();
        space_mirror_requests();
        let entry = core.test_node(&id).unwrap();
        assert!(entry.health.in_auto_pool, "{:?}", entry.health);
        core.set_route_scope(RouteScope::Global, false).unwrap();
        core.acknowledge_consent().unwrap();
        core.set_acceleration(true, false).unwrap();
        assert!(core.set_route_scope(RouteScope::Allowlist, false).is_err());
        assert!(core.router.lock().is_none());
        let state = core.set_route_scope(RouteScope::Allowlist, true).unwrap();
        assert!(state.environment.routing_active && state.routes.is_empty());
        let port = core.router.lock().as_ref().unwrap().port;
        let rules = fs::read(&core.paths.gitconfig).unwrap();
        let original = fs::read(&global).unwrap();
        let external = root.join("external.gitconfig");
        fs::write(&external, "[trace2]\neventTarget = 1\n").unwrap();
        assert!(std::process::Command::new("git")
            .args(["config", "--global", "--add", "include.path"])
            .arg(&external)
            .status()
            .unwrap()
            .success());
        let before = fs::read(&global).unwrap();
        let files = [
            &core.paths.nodes,
            &core.paths.health,
            &core.paths.settings,
            &core.paths.gitconfig,
        ];
        let read = || files.map(|file| fs::read(file).unwrap());
        let initial = read();
        fs::File::create_new(&lock).unwrap();
        for delete in [false, true] {
            let result = if delete {
                core.delete_node(&id)
            } else {
                core.set_node_enabled(&id, false)
            };
            assert!(result.unwrap_err().contains("锁定"));
            assert_eq!(read(), initial);
            assert_eq!(core.router.lock().as_ref().unwrap().port, port);
        }
        fs::remove_file(&lock).unwrap();
        core.add_route("openai/codex").unwrap();
        fs::write(&external, "[trace2]\neventTarget = 1\n[url \"https://example.org/\"]\ninsteadOf = https://github.com/openai/codex.git\n").unwrap();
        let applied = read();
        assert!(core
            .set_auto_discover_public_repos(false)
            .unwrap_err()
            .contains("验证失败"));
        assert_eq!(read(), applied);
        assert_eq!(fs::read(&global).unwrap(), before);
        assert_eq!(
            git::effective_trace2_target().unwrap().as_deref(),
            Some("1")
        );
        fs::write(&global, &original).unwrap();
        let route = core.routes().unwrap().pop().unwrap();
        core.delete_route(&route.id).unwrap();
        assert_eq!(fs::read(&core.paths.gitconfig).unwrap(), rules);
        core.shutdown();
        drop(core);

        // A failed restart must not present the persisted preference as active.
        let core = AppCore::new(root.clone()).unwrap();
        assert!(std::process::Command::new("git")
            .args(["config", "--global", "http.followRedirects", "false"])
            .status()
            .unwrap()
            .success());
        assert!(core.refresh_registered_configuration().is_err());
        let failed = core.snapshot().unwrap();
        assert!(failed.settings.acceleration_enabled && !failed.environment.routing_active);
        assert!(!fs::read_to_string(&core.paths.gitconfig)
            .unwrap()
            .contains("127.0.0.1"));
        fs::write(&global, &original).unwrap();
        core.refresh_registered_configuration().unwrap();
        assert!(core.snapshot().unwrap().environment.routing_active);
        core.add_route("openai/codex").unwrap();
        core.set_auto_discover_public_repos(false).unwrap();
        let repo = "https://github.com/openai/codex.git";
        let resolve = || {
            let result = std::process::Command::new("git")
                .current_dir(&root)
                .args(["ls-remote", "--get-url", repo])
                .output()
                .unwrap();
            assert!(result.status.success());
            String::from_utf8(result.stdout).unwrap().trim().to_owned()
        };
        let routed = resolve();
        assert_ne!(routed, repo);
        // A real I/O error must roll back route changes. Restoring direct access
        // must still work even though the backup directory remains unusable.
        let saved = root.join("saved-backups");
        fs::rename(&core.paths.backups, &saved).unwrap();
        fs::write(&core.paths.backups, b"blocked").unwrap();
        assert!(core.add_route("rust-lang/regex").is_err());
        assert_eq!(core.snapshot().unwrap().routes.len(), 1);
        assert_eq!(resolve(), routed);
        core.restore_git_config().unwrap();
        assert_eq!(resolve(), repo);
        assert!(
            fs::read_to_string(core.paths.logs.join("gitboost.log"))
                .unwrap()
                .contains("配置备份失败")
        );
        fs::remove_file(&core.paths.backups).unwrap();
        fs::rename(&saved, &core.paths.backups).unwrap();
        core.set_acceleration(true, false).unwrap();
        assert_eq!(resolve(), routed);
        let managed = fs::read_to_string(&core.paths.gitconfig).unwrap();
        fs::write(
            &core.paths.gitconfig,
            managed.split_once("[url ").unwrap().0,
        )
        .unwrap();
        let drift = core.snapshot().unwrap();
        assert!(drift.environment.include_registered && !drift.environment.routing_active);
        assert_eq!(resolve(), repo);
        core.refresh_registered_configuration().unwrap();
        assert!(core.snapshot().unwrap().environment.routing_active);
        assert_eq!(resolve(), routed);
        core.shutdown();
        let mut legacy: serde_json::Value = load_json(&core.paths.settings).unwrap();
        for field in ["autoDiscoverPublicRepos", "discoveryConsent"] {
            legacy.as_object_mut().unwrap().remove(field);
        }
        atomic_write_json(&core.paths.settings, &legacy).unwrap();
        drop(core);

        fs::write(&external, "[trace2]\neventTarget = 1\n").unwrap();
        fs::write(&global, &before).unwrap();
        fs::File::create_new(&lock).unwrap();
        let core = AppCore::new(root).unwrap();
        assert!(core.refresh_registered_configuration().is_err());
        fs::remove_file(&lock).unwrap();
        space_mirror_requests();
        core.test_node(&id).unwrap();
        assert!(!core.settings().unwrap().has_consent());
        assert!(!core.settings().unwrap().acceleration_enabled);
        assert!(core.router.lock().is_none());
        assert!(core
            .set_acceleration(true, true)
            .unwrap_err()
            .contains("隐私"));
        core.refresh_registered_configuration().unwrap();
        assert!(!git::include_registered(&core.paths.gitconfig));
    }

    fn probe_system_nodes_with_inherited_git_config(root: PathBuf) {
        let core = AppCore::new(root).unwrap();
        let catalog = fetch_system_catalog().unwrap();
        core.apply_system_catalog(&catalog).unwrap();

        let progress = Mutex::new(Vec::new());
        let started = std::sync::Barrier::new(2);
        let release = std::sync::Barrier::new(2);
        let owner_result = Mutex::new(None);
        let joined_result = std::thread::scope(|scope| {
            scope.spawn(|| {
                *owner_result.lock() =
                    Some(core.test_all_nodes_with_progress(|completed, total| {
                        progress.lock().push((completed, total));
                        if completed == 0 {
                            started.wait();
                            release.wait();
                        }
                    }));
            });
            started.wait();
            scope.spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(30));
                release.wait();
            });
            core.test_all_nodes_or_join_with_progress(|_, _| {})
        })
        .unwrap();

        let owner_result = owner_result.into_inner().unwrap().unwrap();
        assert_eq!(
            owner_result
                .iter()
                .map(|node| (&node.node.id, node.health.status))
                .collect::<Vec<_>>(),
            joined_result
                .iter()
                .map(|node| (&node.node.id, node.health.status))
                .collect::<Vec<_>>()
        );
        let progress = progress.into_inner();
        let usable = owner_result
            .iter()
            .filter(|node| is_usable_health(&node.health))
            .count();
        assert!(usable <= AUTO_POOL_NODE_TARGET);
        assert_eq!(
            progress,
            (0..=usable)
                .map(|completed| (completed, AUTO_POOL_NODE_TARGET))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    #[ignore = "requires live system-node and GitHub access"]
    fn core_workflow_applies_verifies_persists_and_restores_git_routing() {
        const TEST: &str =
            "core::tests::core_workflow_applies_verifies_persists_and_restores_git_routing";
        const PROBE_ROOT: &str = "GITBOOST_CORE_PROBE_ROOT";
        if rerun_with_isolated_git(TEST, "GITBOOST_CORE_WORKFLOW_CHILD") {
            return;
        }
        if let Some(root) = std::env::var_os(PROBE_ROOT) {
            return probe_system_nodes_with_inherited_git_config(root.into());
        }

        fn git(repository: &Path, arguments: &[&str]) -> String {
            let output = std::process::Command::new("git")
                .args(arguments)
                .current_dir(repository)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {arguments:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        }

        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("app-data");

        // Only the probe process should inherit conflicting Git settings.
        let hostile_global = directory.path().join("hostile.gitconfig");
        fs::write(&hostile_global, "[credential]\n\thelper = store\n").unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", TEST, "--nocapture"])
            .env(PROBE_ROOT, &root)
            .env("GIT_CONFIG_GLOBAL", &hostile_global)
            .env("GIT_CONFIG_COUNT", "2")
            .env("GIT_CONFIG_KEY_0", "url.http://127.0.0.1:9/.insteadOf")
            .env("GIT_CONFIG_VALUE_0", TEST_REPOSITORY)
            .env("GIT_CONFIG_KEY_1", "credential.helper")
            .env("GIT_CONFIG_VALUE_1", "store")
            .env("GIT_DIR", directory.path().join("missing.git"))
            .env("GIT_WORK_TREE", directory.path())
            .status()
            .unwrap();
        assert!(
            status.success(),
            "node probes with inherited Git config failed"
        );

        let core = AppCore::new(root.clone()).unwrap();
        let probed_nodes = core.node_entries().unwrap();
        core.add_route("openai/codex").unwrap();
        assert_eq!(
            core.set_acceleration(true, false).unwrap_err(),
            "首次开启加速前，请在 GitBoost 窗口中确认隐私提示"
        );
        core.acknowledge_consent().unwrap();
        drop(core);

        // Fetch only the Git objects of actions/checkout's test-data/v2/lfs
        // fixture before routing starts. Checkout must download the LFS object.
        let lfs_repo = directory.path().join("lfs");
        git(directory.path(), &["init", "-q", "lfs"]);
        git(
            &lfs_repo,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/actions/checkout.git",
            ],
        );
        git(
            &lfs_repo,
            &[
                "fetch",
                "--depth=1",
                "--no-tags",
                "origin",
                "c31ea53e3dcfe10e3cda3764d73db91824e12ab0",
            ],
        );
        git(&lfs_repo, &["lfs", "install", "--local"]);
        let pointer = git(&lfs_repo, &["show", "FETCH_HEAD:lfs-file.bin"]);

        // Confirmation must survive a real reload.
        let core = AppCore::new(root.clone()).unwrap();
        assert!(core.settings().unwrap().consent_acknowledged_at.is_some());
        let enabled = core.set_acceleration(true, false).unwrap();
        assert!(enabled.settings.discovery_active() && enabled.environment.routing_active);
        assert!(enabled.settings.acceleration_enabled);
        let node_id = enabled
            .settings
            .current_node_id
            .clone()
            .expect("live integration requires at least one usable system node");
        let node = probed_nodes
            .iter()
            .find(|node| {
                node.node.id == node_id
                    && matches!(node.health.status, NodeStatus::Available | NodeStatus::Slow)
            })
            .expect("automatic selection must use a verified node");
        let rewrite_base = node.node.rewrite_base.clone();
        assert!(enabled.environment.include_registered);

        let repository = tempfile::tempdir().unwrap();
        git(repository.path(), &["init", "-q"]);
        git(
            repository.path(),
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/openai/codex.git",
            ],
        );
        git(
            repository.path(),
            &[
                "remote",
                "add",
                "unlisted",
                "https://github.com/octocat/Hello-World.git",
            ],
        );
        assert_eq!(
            git(repository.path(), &["remote", "get-url", "origin"]),
            format!("{rewrite_base}openai/codex.git")
        );
        assert_eq!(
            git(
                repository.path(),
                &["remote", "get-url", "--push", "origin"]
            ),
            "https://github.com/openai/codex.git"
        );
        let port = core.router.lock().as_ref().unwrap().port;
        let base = format!("http://127.0.0.1:{port}");
        assert_eq!(
            git(repository.path(), &["remote", "get-url", "unlisted"]),
            format!("{base}/octocat/Hello-World.git")
        );
        assert_eq!(
            git(
                repository.path(),
                &["remote", "get-url", "--push", "unlisted"]
            ),
            TEST_REPOSITORY
        );
        let ssh = "git@github.com:octocat/Hello-World.git";
        assert_eq!(
            git(repository.path(), &["ls-remote", "--get-url", ssh]),
            ssh
        );

        // Use the installed Git and LFS clients and the production HTTP listener.
        git(
            directory.path(),
            &["config", "--global", "credential.helper", "store"],
        );
        space_mirror_requests();
        let started = std::time::Instant::now();
        git(directory.path(), &["clone", TEST_REPOSITORY, "first"]);
        eprintln!("first discovery clone: {:?}", started.elapsed());
        let first = directory.path().join("first");
        assert_eq!(
            git(&first, &["config", "--get", "remote.origin.url"]),
            TEST_REPOSITORY
        );
        assert_eq!(
            git(&first, &["remote", "get-url", "--push", "origin"]),
            TEST_REPOSITORY
        );
        let http = reqwest::blocking::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(8))
            .build()
            .unwrap();
        let refs = "octocat/Hello-World.git/info/refs?service=git-upload-pack";
        let response = http.get(format!("{base}/{refs}")).send().unwrap();
        assert_eq!(response.status(), 302);
        assert_eq!(
            response.headers()["location"],
            format!("{rewrite_base}{refs}")
        );
        assert_eq!(response.headers()["cache-control"], "no-store");

        let lfs = "actions/checkout.git/info/lfs";
        let env = git(&lfs_repo, &["lfs", "env"]);
        assert!(env.contains(&format!("{base}/{lfs}")), "{env}");
        let batch = http
            .post(format!("{base}/{lfs}/objects/batch"))
            .header("Content-Type", "application/vnd.git-lfs+json")
            .body(r#"{"operation":"download","objects":[]}"#)
            .send()
            .unwrap();
        assert_eq!(batch.status(), 307);
        assert_eq!(
            batch.headers()["location"],
            format!("https://github.com/{lfs}/objects/batch")
        );
        git(&lfs_repo, &["checkout", "--detach", "FETCH_HEAD"]);
        git(&lfs_repo, &["lfs", "fsck", "--objects", "HEAD"]);
        assert_eq!(
            git(&lfs_repo, &["lfs", "pointer", "--file=lfs-file.bin"]),
            pointer
        );
        eprintln!("Verified LFS checkout against committed pointer: {pointer}");

        space_mirror_requests();
        let missing = format!(
            "octocat/gitboost-{}.git/info/refs?service=git-upload-pack",
            Uuid::new_v4()
        );
        let direct = http.get(format!("{base}/{missing}")).send().unwrap();
        assert_eq!(direct.status(), 302);
        assert_eq!(
            direct.headers()["location"],
            format!("https://github.com/{missing}")
        );
        let short = TEST_REPOSITORY.strip_suffix(".git").unwrap();
        git(directory.path(), &["clone", short, "second"]);
        assert_eq!(
            git(
                &directory.path().join("second"),
                &["config", "--get", "remote.origin.url"]
            ),
            short
        );
        space_mirror_requests();
        let traced_fetch = |command: &[&str], should_succeed: bool| {
            let trace_file = directory.path().join(format!("{}.trace", Uuid::new_v4()));
            let output = std::process::Command::new("git")
                .args(command)
                .current_dir(&first)
                .env("GIT_TRACE2_EVENT", &trace_file)
                .output()
                .unwrap();
            assert_eq!(
                output.status.success(),
                should_succeed,
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let mut assembler = crate::usage::TraceAssembler::default();
            let trace = fs::read(trace_file)
                .unwrap()
                .split(|byte| *byte == b'\n')
                .find_map(|line| assembler.ingest(line))
                .expect("Git must report the actual remote helper");
            core.observe_git_operation(trace).unwrap()
        };
        assert_eq!(traced_fetch(&["fetch"], true), None);
        // A missing ref makes the actual Git command fail after the redirect.
        // The recheck tests the public fixture independently of that ref.
        space_mirror_requests();
        let missing_ref = format!("refs/heads/gitboost-{}", Uuid::new_v4());
        assert_eq!(
            traced_fetch(&["fetch", "origin", &missing_ref], false),
            Some(node_id.clone())
        );
        space_mirror_requests();
        assert_eq!(
            core.recheck_failed_node(&node_id).unwrap(),
            FailoverOutcome::Unconfirmed
        );
        assert!(core.usage_log().unwrap().events.is_empty());
        let manual = core
            .add_route(TEST_REPOSITORY)
            .unwrap()
            .routes
            .into_iter()
            .find(|route| route.repository_url == TEST_REPOSITORY)
            .unwrap();
        space_mirror_requests();
        assert_eq!(traced_fetch(&["pull", "--ff-only"], true), None);
        let usage = core.usage_log().unwrap();
        assert_eq!(usage.events.len(), 1);
        assert_eq!(usage.events[0].route, UsageRoute::Accelerated);
        assert_eq!(usage.events[0].repository, TEST_REPOSITORY);
        core.delete_route(&manual.id).unwrap();

        // Dropping the running owner without shutdown leaves a real stale rule.
        assert!(AppCore::open(root.clone()).unwrap().is_none());
        drop(core);
        let core = AppCore::new(root.clone()).unwrap();
        core.refresh_registered_configuration().unwrap();
        let restarted = core.snapshot().unwrap();
        assert!(restarted.settings.acceleration_enabled);
        assert!(restarted.environment.include_registered);
        assert!(restarted.environment.routing_active);
        assert!(git(&first, &["remote", "get-url", "origin"]).starts_with("http://127.0.0.1:"));
        assert_eq!(
            git(repository.path(), &["remote", "get-url", "origin"]),
            format!("{rewrite_base}openai/codex.git")
        );

        git(
            repository.path(),
            &[
                "config",
                "remote.origin.pushurl",
                "https://user:secret@github.com/openai/codex.git?token=hidden",
            ],
        );
        let report = core.diagnostics(Some(repository.path())).unwrap();
        assert_eq!(
            report.fetch_url.as_deref(),
            Some(format!("{rewrite_base}openai/codex.git").as_str())
        );
        let explicit_push_url = report.explicit_push_url.as_deref().unwrap();
        assert!(explicit_push_url.contains("redacted"));
        assert!(!report.report_text.contains("secret"));
        assert!(!report.report_text.contains("hidden"));

        let stored_usage =
            fs::read_to_string(directory.path().join("app-data/logs/usage.jsonl")).unwrap();
        assert!(!stored_usage.contains("secret"));
        assert!(!stored_usage.contains("hidden"));

        let route_id = core.snapshot().unwrap().routes[0].id.clone();
        let without_routes = core.delete_route(&route_id).unwrap();
        assert!(without_routes.routes.is_empty());
        assert!(without_routes.settings.discovery_active());
        let stopped = core.set_auto_discover_public_repos(false).unwrap();
        assert!(!stopped.settings.acceleration_enabled);
        assert!(!stopped.environment.routing_active);
        assert_eq!(
            git(repository.path(), &["remote", "get-url", "origin"]),
            "https://github.com/openai/codex.git"
        );

        let mut stale_settings = core.settings().unwrap();
        stale_settings.acceleration_enabled = true;
        atomic_write_json(&core.paths.settings, &stale_settings).unwrap();
        drop(core);
        let core = AppCore::new(root).unwrap();
        core.refresh_registered_configuration().unwrap();
        assert!(!core.snapshot().unwrap().settings.acceleration_enabled);

        let restored = core.restore_git_config().unwrap();
        assert!(!restored.settings.acceleration_enabled);
        assert!(!restored.environment.include_registered);
        assert_eq!(
            git(repository.path(), &["remote", "get-url", "origin"]),
            "https://github.com/openai/codex.git"
        );
    }
}
