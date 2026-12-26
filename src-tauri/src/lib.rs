mod core;
mod downloads;
mod git;
mod http;
mod importer;
mod mcp;
mod models;
mod router;
mod storage;
mod usage;

use crate::{core::FailoverOutcome, models::*};
use std::sync::Arc;
type AppCore = Arc<core::AppCore>;
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::{Duration, Instant},
};
use tauri::{
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    Emitter, Manager, Runtime, State,
};
#[cfg(target_os = "macos")]
use tauri_plugin_autostart::MacosLauncher;
use tauri_plugin_autostart::ManagerExt;

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct CommandError {
    message: String,
    detail: Option<String>,
}

impl CommandError {
    fn detailed(message: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            detail: Some(detail.into()),
        }
    }
}

impl From<String> for CommandError {
    fn from(message: String) -> Self {
        Self {
            message,
            detail: None,
        }
    }
}

impl From<&str> for CommandError {
    fn from(message: &str) -> Self {
        message.to_owned().into()
    }
}

type CommandResult<T> = Result<T, CommandError>;

fn project_link(target: &str) -> CommandResult<&'static str> {
    match target {
        "author" => Ok("https://github.com/DiscoverBox"),
        "repository" => Ok("https://github.com/DiscoverBox/gitboost"),
        "mirrorhub" => Ok("https://github.com/mihsian77/MirrorHub"),
        _ => Err(CommandError::from("未知的项目链接")),
    }
}

struct TrayMenu<R: Runtime> {
    status: MenuItem<R>,
    toggle: MenuItem<R>,
    refresh_version: AtomicU64,
}

fn tray_labels(settings: &Settings, nodes: &[NodeEntry], active: bool) -> (String, &'static str) {
    let current = if settings.acceleration_enabled && !active {
        "路由未完全生效"
    } else if settings.acceleration_enabled {
        settings
            .current_node_id
            .as_ref()
            .and_then(|id| nodes.iter().find(|node| &node.node.id == id))
            .map(|node| node.node.name.as_str())
            .unwrap_or("GitHub 加速")
    } else {
        "GitHub 直连"
    };
    let toggle = if settings.acceleration_enabled {
        "关闭加速"
    } else {
        "开启加速"
    };
    (format!("当前线路：{current}"), toggle)
}

fn refresh_tray<R: Runtime>(app: &tauri::AppHandle<R>, snapshot: &AppSnapshot) {
    let Some(menu) = app.try_state::<TrayMenu<R>>() else {
        return;
    };
    let version = menu.refresh_version.fetch_add(1, Ordering::SeqCst) + 1;
    if menu.refresh_version.load(Ordering::SeqCst) != version {
        return;
    }
    let (status, toggle) = tray_labels(
        &snapshot.settings,
        &snapshot.nodes,
        snapshot.environment.routing_active,
    );
    let _ = menu.status.set_text(status);
    if menu.refresh_version.load(Ordering::SeqCst) != version {
        return;
    }
    let _ = menu.toggle.set_text(toggle);
}

fn refresh_tray_from_core<R: Runtime>(app: &tauri::AppHandle<R>) {
    if let Ok(snapshot) = app.state::<AppCore>().snapshot() {
        refresh_tray(app, &snapshot);
    }
}

async fn run_node_test<T, F>(operation: F) -> CommandResult<T>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(operation)
        .await
        .map_err(|error| CommandError::detailed("节点检测任务异常结束", error.to_string()))?
        .map_err(Into::into)
}

fn emit_node_test_progress(app: &tauri::AppHandle, completed: usize, total: usize) {
    let _ = app.emit(
        "node-test-progress",
        NodeTestProgress {
            completed,
            total,
            finished: false,
        },
    );
}

fn emit_node_test_finished(app: &tauri::AppHandle) {
    let _ = app.emit(
        "node-test-progress",
        NodeTestProgress {
            completed: 0,
            total: 0,
            finished: true,
        },
    );
}

#[tauri::command]
fn get_snapshot(core: State<'_, AppCore>) -> CommandResult<AppSnapshot> {
    core.snapshot().map_err(Into::into)
}

#[tauri::command]
fn import_nodes(core: State<'_, AppCore>, text: String) -> CommandResult<ImportResult> {
    core.import_nodes(&text).map_err(Into::into)
}

#[tauri::command]
fn import_node_file(core: State<'_, AppCore>, path: String) -> CommandResult<ImportResult> {
    core.import_node_file(Path::new(&path)).map_err(Into::into)
}

#[tauri::command]
fn export_nodes(core: State<'_, AppCore>, path: String) -> CommandResult<String> {
    core.export_nodes(Path::new(&path)).map_err(Into::into)
}

#[tauri::command]
async fn test_node(app: tauri::AppHandle, node_id: String) -> CommandResult<NodeEntry> {
    let worker_app = app.clone();
    let result = run_node_test(move || worker_app.state::<AppCore>().test_node(&node_id)).await?;
    refresh_tray_from_core(&app);
    Ok(result)
}

#[tauri::command]
async fn test_all_nodes(app: tauri::AppHandle) -> CommandResult<Vec<NodeEntry>> {
    let progress_app = app.clone();
    let worker_app = app.clone();
    let result = run_node_test(move || {
        worker_app
            .state::<AppCore>()
            .test_all_nodes_or_join_with_progress(|completed, total| {
                emit_node_test_progress(&progress_app, completed, total);
            })
    })
    .await;
    emit_node_test_finished(&app);
    let result = result?;
    refresh_tray_from_core(&app);
    Ok(result)
}

#[tauri::command]
async fn refresh_system_nodes(app: tauri::AppHandle) -> CommandResult<bool> {
    let worker_app = app.clone();
    let result =
        run_node_test(move || worker_app.state::<AppCore>().refresh_system_nodes()).await?;
    refresh_tray_from_core(&app);
    Ok(result)
}

async fn start_mcp(app: &tauri::AppHandle) -> Result<(), String> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let core = app.state::<AppCore>().inner().clone();
    let server = app.state::<Arc<mcp::McpServer>>();
    if server
        .start(core, mcp::MCP_BIND_ADDRESS, tx)
        .await?
        .is_some()
    {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            while let Some(event) = rx.recv().await {
                match event {
                    Ok(snapshot) => {
                        let _ = app.emit("snapshot-updated", snapshot);
                    }
                    Err(error) => {
                        let _ = app.emit("operation-error", error);
                    }
                }
            }
        });
    }
    Ok(())
}

#[tauri::command]
async fn set_mcp_enabled(app: tauri::AppHandle, enabled: bool) -> CommandResult<AppSnapshot> {
    if enabled {
        start_mcp(&app).await?;
        match app.state::<AppCore>().set_mcp_enabled(true) {
            Ok(snapshot) => Ok(snapshot),
            Err(error) => {
                app.state::<Arc<mcp::McpServer>>().stop().await;
                Err(error.into())
            }
        }
    } else {
        let snapshot = app.state::<AppCore>().set_mcp_enabled(false)?;
        app.state::<Arc<mcp::McpServer>>().stop().await;
        Ok(snapshot)
    }
}

#[tauri::command]
fn rename_node(
    app: tauri::AppHandle,
    core: State<'_, AppCore>,
    node_id: String,
    name: String,
) -> CommandResult<AppSnapshot> {
    let snapshot = core.rename_node(&node_id, &name)?;
    refresh_tray(&app, &snapshot);
    Ok(snapshot)
}

#[tauri::command]
fn set_node_enabled(
    app: tauri::AppHandle,
    core: State<'_, AppCore>,
    node_id: String,
    enabled: bool,
) -> CommandResult<AppSnapshot> {
    let snapshot = core.set_node_enabled(&node_id, enabled)?;
    refresh_tray(&app, &snapshot);
    Ok(snapshot)
}

#[tauri::command]
fn delete_node(
    app: tauri::AppHandle,
    core: State<'_, AppCore>,
    node_id: String,
) -> CommandResult<AppSnapshot> {
    let snapshot = core.delete_node(&node_id)?;
    refresh_tray(&app, &snapshot);
    Ok(snapshot)
}

#[tauri::command]
fn acknowledge_consent(core: State<'_, AppCore>) -> CommandResult<AppSnapshot> {
    Ok(core.acknowledge_consent()?)
}

#[tauri::command]
fn set_acceleration(
    app: tauri::AppHandle,
    core: State<'_, AppCore>,
    enabled: bool,
    replace_trace2_target: bool,
) -> CommandResult<AppSnapshot> {
    let snapshot = core.set_acceleration(enabled, replace_trace2_target)?;
    refresh_tray(&app, &snapshot);
    Ok(snapshot)
}

#[tauri::command]
fn get_trace2_target_conflict(core: State<'_, AppCore>) -> CommandResult<Option<String>> {
    Ok(core.trace2_target_conflict()?)
}

#[tauri::command]
fn set_route_scope(
    app: tauri::AppHandle,
    core: State<'_, AppCore>,
    scope: RouteScope,
    confirm_discovery: bool,
) -> CommandResult<AppSnapshot> {
    let snapshot = core.set_route_scope(scope, confirm_discovery)?;
    refresh_tray(&app, &snapshot);
    Ok(snapshot)
}

#[tauri::command]
fn set_auto_discover_public_repos(
    app: tauri::AppHandle,
    core: State<'_, AppCore>,
    enabled: bool,
) -> CommandResult<AppSnapshot> {
    let snapshot = core.set_auto_discover_public_repos(enabled)?;
    refresh_tray(&app, &snapshot);
    Ok(snapshot)
}

#[tauri::command]
fn add_route(core: State<'_, AppCore>, repository_url: String) -> CommandResult<AppSnapshot> {
    core.add_route(&repository_url).map_err(Into::into)
}

#[tauri::command]
fn delete_route(core: State<'_, AppCore>, route_id: String) -> CommandResult<AppSnapshot> {
    core.delete_route(&route_id).map_err(Into::into)
}

#[tauri::command]
fn run_diagnostics(
    core: State<'_, AppCore>,
    repository_path: Option<String>,
) -> CommandResult<DiagnosticReport> {
    core.diagnostics(repository_path.as_deref().map(Path::new))
        .map_err(Into::into)
}

#[tauri::command]
fn update_settings(
    core: State<'_, AppCore>,
    health_check_minutes: u32,
    log_level: String,
) -> CommandResult<AppSnapshot> {
    core.update_settings(health_check_minutes, &log_level)
        .map_err(Into::into)
}

#[tauri::command]
fn update_launch_at_login(core: State<'_, AppCore>, enabled: bool) -> CommandResult<AppSnapshot> {
    core.update_launch_at_login(enabled).map_err(Into::into)
}

#[tauri::command]
fn restore_git_config(
    app: tauri::AppHandle,
    core: State<'_, AppCore>,
) -> CommandResult<AppSnapshot> {
    let snapshot = core.restore_git_config()?;
    refresh_tray(&app, &snapshot);
    Ok(snapshot)
}

#[tauri::command]
fn clear_logs(core: State<'_, AppCore>) -> CommandResult<AppSnapshot> {
    core.clear_logs().map_err(Into::into)
}

#[tauri::command]
fn get_usage_log(core: State<'_, AppCore>) -> CommandResult<UsageLogSnapshot> {
    core.usage_log().map_err(Into::into)
}

#[tauri::command]
fn set_usage_logging(core: State<'_, AppCore>, enabled: bool) -> CommandResult<AppSnapshot> {
    core.set_usage_logging(enabled).map_err(Into::into)
}

#[tauri::command]
async fn open_download(
    core: State<'_, AppCore>,
    original_url: String,
    excluded_node_ids: Vec<String>,
) -> CommandResult<DownloadAttempt> {
    let (targets, has_remaining) =
        core.prepare_download_batch(&original_url, &excluded_node_ids)?;
    tauri::async_runtime::spawn_blocking(move || -> CommandResult<DownloadAttempt> {
        let target_count = targets.len();
        let failed_target = targets.last().cloned().expect("下载候选不能为空");
        match downloads::probe_first_available(targets) {
            Ok((target, attempted_node_ids)) => Ok(DownloadAttempt {
                target: downloads::open_target(target)?,
                has_remaining: has_remaining || attempted_node_ids.len() < target_count,
                attempted_node_ids,
                failure: None,
            }),
            Err(failure) => Ok(DownloadAttempt {
                target: failed_target,
                attempted_node_ids: failure.attempted_node_ids,
                has_remaining,
                failure: Some(DownloadFailure {
                    message: format!("无法通过 {} 获取此文件", failure.error.node_name),
                    detail: failure.error.detail,
                }),
            }),
        }
    })
    .await
    .map_err(|error| CommandError::detailed("下载任务异常结束", error.to_string()))?
}

#[tauri::command]
fn open_project_link(target: String) -> CommandResult<()> {
    downloads::open_in_browser(project_link(&target)?).map_err(Into::into)
}

fn reveal_main<R: Runtime>(app: &tauri::AppHandle<R>) -> bool {
    let Some(window) = app.get_webview_window("main") else {
        return false;
    };
    #[cfg(target_os = "macos")]
    let _ = app.set_activation_policy(tauri::ActivationPolicy::Regular);
    let _ = window.show();
    let _ = window.unminimize();
    let _ = window.set_focus();
    true
}

fn should_reveal_main(button: MouseButton, button_state: MouseButtonState) -> bool {
    button == MouseButton::Left && button_state == MouseButtonState::Up
}

fn install_tray(app: &tauri::App) -> tauri::Result<()> {
    let snapshot = app.state::<AppCore>().snapshot().ok();
    let (status_text, toggle_text) = snapshot
        .as_ref()
        .map(|state| {
            tray_labels(
                &state.settings,
                &state.nodes,
                state.environment.routing_active,
            )
        })
        .unwrap_or_else(|| ("当前线路：GitHub 直连".into(), "开启加速"));
    let status = MenuItem::with_id(app, "status", status_text, false, None::<&str>)?;
    let toggle = MenuItem::with_id(app, "toggle", toggle_text, true, None::<&str>)?;
    let retest = MenuItem::with_id(app, "retest", "重新测速并切换", true, None::<&str>)?;
    let open = MenuItem::with_id(app, "open", "打开 GitBoost", true, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&status, &toggle, &retest, &open, &separator, &quit])?;
    app.manage(TrayMenu {
        status: status.clone(),
        toggle: toggle.clone(),
        refresh_version: AtomicU64::new(0),
    });
    let mut tray = TrayIconBuilder::new()
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button,
                button_state,
                ..
            } = event
            {
                if should_reveal_main(button, button_state) {
                    reveal_main(tray.app_handle());
                }
            }
        })
        .on_menu_event(move |app, event| match event.id.as_ref() {
            "open" => {
                reveal_main(app);
            }
            "quit" => app.exit(0),
            "toggle" => {
                let core = app.state::<AppCore>();
                let current_enabled = core
                    .settings()
                    .map(|settings| settings.acceleration_enabled)
                    .unwrap_or(false);
                match core.set_acceleration(!current_enabled, false) {
                    Ok(state) => {
                        refresh_tray(app, &state);
                        let _ = app.emit("snapshot-updated", state);
                    }
                    Err(error) => {
                        reveal_main(app);
                        let _ = app.emit("operation-error", error);
                    }
                }
            }
            "retest" => {
                let handle = app.clone();
                tauri::async_runtime::spawn_blocking(move || {
                    let result = handle
                        .state::<AppCore>()
                        .test_all_nodes_or_join_with_progress(|completed, total| {
                            emit_node_test_progress(&handle, completed, total)
                        });
                    emit_node_test_finished(&handle);
                    match result {
                        Ok(_) => {
                            if let Ok(state) = handle.state::<AppCore>().snapshot() {
                                refresh_tray(&handle, &state);
                                let _ = handle.emit("snapshot-updated", state);
                            }
                        }
                        Err(error) => {
                            let _ = handle.emit("operation-error", error);
                        }
                    }
                });
            }
            _ => {}
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
}

fn start_failed_node_recheck<R: Runtime>(app: tauri::AppHandle<R>, node_id: String) {
    tauri::async_runtime::spawn_blocking(move || {
        let result = app.state::<AppCore>().recheck_failed_node(&node_id);
        match result {
            Ok(FailoverOutcome::Skipped) => {}
            Ok(outcome) => {
                if let Ok(snapshot) = app.state::<AppCore>().snapshot() {
                    crate::refresh_tray(&app, &snapshot);
                    let _ = app.emit("snapshot-updated", snapshot);
                }
                match outcome {
                    FailoverOutcome::Switched { from, to } => {
                        let _ = app.emit(
                            "operation-error",
                            format!(
                                "线路 {from} 检测失败，已切换到 {to}。请重新执行刚才的 Git 命令。"
                            ),
                        );
                    }
                    FailoverOutcome::FellBackToDirect { from } => {
                        let _ = app.emit(
                            "operation-error",
                            format!("线路 {from} 检测失败，暂无其他可用线路，已恢复 GitHub 直连。请重新执行刚才的 Git 命令。"),
                        );
                    }
                    FailoverOutcome::Unconfirmed => {}
                    FailoverOutcome::Skipped => unreachable!(),
                }
            }
            Err(error) => app
                .state::<AppCore>()
                .usage_connection_failed(&format!("automatic failover recheck failed: {error}")),
        }
    });
}

fn start_health_monitor(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut last_check = Instant::now();
        let mut initial_discovery_pending = true;
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            let core = app.state::<AppCore>();
            let Ok(settings) = core.settings() else {
                continue;
            };
            let minutes = settings.health_check_minutes;
            let needs_initial_discovery = minutes != 0
                && initial_discovery_pending
                && core.needs_background_node_discovery().unwrap_or(false);
            if !health_check_due(minutes, last_check.elapsed(), needs_initial_discovery) {
                continue;
            }
            let handle = app.clone();
            let succeeded = tauri::async_runtime::spawn_blocking(move || {
                let started = AtomicBool::new(false);
                let result = handle
                    .state::<AppCore>()
                    .test_background_nodes_with_progress(|completed, total| {
                        started.store(true, Ordering::Relaxed);
                        emit_node_test_progress(&handle, completed, total);
                    });
                if started.load(Ordering::Relaxed) {
                    emit_node_test_finished(&handle);
                }
                if result.is_ok() {
                    if let Ok(state) = handle.state::<AppCore>().snapshot() {
                        refresh_tray(&handle, &state);
                        let _ = handle.emit("snapshot-updated", state);
                    }
                }
                result.is_ok()
            })
            .await
            .unwrap_or(false);
            if succeeded {
                last_check = Instant::now();
                initial_discovery_pending = false;
            }
        }
    });
}

fn start_system_node_monitor(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        loop {
            let handle = app.clone();
            let _ = tauri::async_runtime::spawn_blocking(move || {
                let core = handle.state::<AppCore>();
                if let Err(error) = core.refresh_system_nodes() {
                    core.system_node_refresh_failed(&error);
                }
                if let Ok(state) = core.snapshot() {
                    refresh_tray(&handle, &state);
                    let _ = handle.emit("snapshot-updated", state);
                }
            })
            .await;
            tokio::time::sleep(Duration::from_secs(6 * 60 * 60)).await;
        }
    });
}

fn health_check_due(minutes: u32, elapsed: Duration, needs_initial_discovery: bool) -> bool {
    minutes != 0
        && (needs_initial_discovery || elapsed >= Duration::from_secs(u64::from(minutes) * 60))
}

fn is_background_launch(args: impl IntoIterator<Item = OsString>) -> bool {
    args.into_iter().any(|arg| arg == "--background")
}

pub fn run() {
    let background_launch = is_background_launch(std::env::args_os());
    let autostart = tauri_plugin_autostart::Builder::new().arg("--background");
    #[cfg(target_os = "macos")]
    let autostart = autostart.macos_launcher(MacosLauncher::LaunchAgent);

    let builder = tauri::Builder::default();
    #[cfg(target_os = "windows")]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, args, _| {
        if !is_background_launch(args.into_iter().map(OsString::from)) {
            reveal_main(app);
        }
    }));
    let app = builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(autostart.build())
        .setup(move |app| {
            let data_dir: PathBuf = app
                .path()
                .app_data_dir()
                .map_err(|error| format!("无法定位应用数据目录：{error}"))?;
            let Some(mut core) = core::AppCore::open(data_dir)
                .map_err(|error| format!("GitBoost 初始化失败：{error}"))?
            else {
                app.handle().exit(0);
                return Ok(());
            };
            let handle = app.handle().clone();
            core.on_probe_failure = Some(Arc::new(move |id| {
                start_failed_node_recheck(handle.clone(), id)
            }));
            app.manage(Arc::new(core));
            app.manage(Arc::new(mcp::McpServer::default()));
            let handle = app.handle().clone();
            usage::start_listener(app.state::<AppCore>().inner().clone(), move |node| {
                start_failed_node_recheck(handle.clone(), node);
            });
            if let Err(error) = app.state::<AppCore>().refresh_registered_configuration() {
                app.state::<AppCore>().configuration_refresh_failed(&error);
            }
            install_tray(app)?;
            start_system_node_monitor(app.handle().clone());
            start_health_monitor(app.handle().clone());
            if app.state::<AppCore>().settings()?.mcp_enabled {
                let app = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(error) = start_mcp(&app).await {
                        if let Ok(snapshot) = app.state::<AppCore>().set_mcp_enabled(false) {
                            let _ = app.emit("snapshot-updated", snapshot);
                        }
                        let _ = app.emit("operation-error", format!("MCP 服务启动失败：{error}"));
                    }
                });
            }
            // Existing login items need the new background argument as well.
            if app.autolaunch().is_enabled().unwrap_or(false) {
                let _ = app.autolaunch().enable();
            }
            if !background_launch {
                reveal_main(app.handle());
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
                #[cfg(target_os = "macos")]
                let _ = window
                    .app_handle()
                    .set_activation_policy(tauri::ActivationPolicy::Accessory);
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_snapshot,
            import_nodes,
            import_node_file,
            export_nodes,
            test_node,
            test_all_nodes,
            refresh_system_nodes,
            set_mcp_enabled,
            rename_node,
            set_node_enabled,
            delete_node,
            acknowledge_consent,
            get_trace2_target_conflict,
            set_acceleration,
            set_route_scope,
            set_auto_discover_public_repos,
            add_route,
            delete_route,
            run_diagnostics,
            update_settings,
            update_launch_at_login,
            restore_git_config,
            clear_logs,
            get_usage_log,
            set_usage_logging,
            open_download,
            open_project_link,
        ])
        .build(tauri::generate_context!())
        .expect("error while building GitBoost");

    // macOS applies the initial policy before the event loop starts, earlier than setup.
    #[cfg(target_os = "macos")]
    let mut app = app;
    #[cfg(target_os = "macos")]
    if background_launch {
        app.set_activation_policy(tauri::ActivationPolicy::Accessory);
    }

    app.run(|app, event| {
        if let tauri::RunEvent::Exit = event {
            if let Some(core) = app.try_state::<AppCore>() {
                core.shutdown();
            }
        }
        #[cfg(target_os = "macos")]
        if let tauri::RunEvent::Reopen { .. } = event {
            reveal_main(app);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{
        health_check_due, is_background_launch, project_link, run_node_test, should_reveal_main,
        tray_labels, CommandError,
    };
    use crate::models::{HealthSummary, NodeDefinition, NodeEntry, Settings};
    use std::ffi::OsString;
    use std::time::Duration;
    use tauri::tray::{MouseButton, MouseButtonState};

    #[test]
    fn background_launch_requires_explicit_argument() {
        assert!(is_background_launch([
            OsString::from("GitBoost"),
            OsString::from("--background")
        ]));
        assert!(!is_background_launch([OsString::from("GitBoost")]));
    }

    #[test]
    fn command_errors_serialize_with_a_stable_frontend_contract() {
        assert_eq!(
            serde_json::to_value(CommandError::detailed("下载失败", "connection refused")).unwrap(),
            serde_json::json!({ "message": "下载失败", "detail": "connection refused" })
        );
        assert_eq!(
            serde_json::to_value(CommandError::from("地址无效")).unwrap(),
            serde_json::json!({ "message": "地址无效", "detail": null })
        );
    }

    #[test]
    fn node_tests_run_off_the_calling_thread() {
        let calling_thread = std::thread::current().id();
        let ran_in_background = tauri::async_runtime::block_on(run_node_test(move || {
            Ok(std::thread::current().id() != calling_thread)
        }))
        .unwrap();

        assert!(ran_in_background);
    }

    #[test]
    fn tray_labels_follow_acceleration_and_current_node() {
        let node = NodeEntry {
            node: NodeDefinition::fastgit(),
            health: HealthSummary::default(),
        };
        let enabled = Settings {
            acceleration_enabled: true,
            current_node_id: Some(node.node.id.clone()),
            ..Settings::default()
        };

        assert_eq!(
            tray_labels(&enabled, std::slice::from_ref(&node), true),
            ("当前线路：FastGit".into(), "关闭加速")
        );

        assert_eq!(
            tray_labels(&enabled, std::slice::from_ref(&node), false),
            ("当前线路：路由未完全生效".into(), "关闭加速")
        );
        let disabled = Settings {
            acceleration_enabled: false,
            ..Settings::default()
        };
        assert_eq!(
            tray_labels(&disabled, &[node], false),
            ("当前线路：GitHub 直连".into(), "开启加速")
        );
    }

    #[test]
    fn only_released_left_click_reveals_main_window() {
        assert!(should_reveal_main(MouseButton::Left, MouseButtonState::Up));
        assert!(!should_reveal_main(
            MouseButton::Left,
            MouseButtonState::Down
        ));
        assert!(!should_reveal_main(
            MouseButton::Right,
            MouseButtonState::Up
        ));
    }

    // Tauri mock apps currently make Windows test harnesses fail before startup:
    // https://github.com/tauri-apps/tauri/issues/13419
    #[cfg(not(target_os = "windows"))]
    #[test]
    fn reveal_main_targets_the_main_window() {
        use super::reveal_main;
        let app = tauri::test::mock_app();
        assert!(!reveal_main(app.handle()));

        tauri::WebviewWindowBuilder::new(&app, "main", tauri::WebviewUrl::default())
            .build()
            .unwrap();
        assert!(reveal_main(app.handle()));
    }

    #[test]
    fn project_links_are_limited_to_known_targets() {
        assert_eq!(
            project_link("author").unwrap(),
            "https://github.com/DiscoverBox"
        );
        assert_eq!(
            project_link("repository").unwrap(),
            "https://github.com/DiscoverBox/gitboost"
        );
        assert_eq!(
            project_link("mirrorhub").unwrap(),
            "https://github.com/mihsian77/MirrorHub"
        );
        assert!(project_link("other").is_err());
    }

    #[test]
    fn health_check_schedule_honors_interval_and_disabled_setting() {
        assert!(!health_check_due(0, Duration::from_secs(86_400), true));
        assert!(!health_check_due(
            24 * 60,
            Duration::from_secs(6 * 60 * 60),
            false
        ));
        assert!(health_check_due(
            8 * 60,
            Duration::from_secs(8 * 60 * 60),
            false
        ));
        assert!(health_check_due(24 * 60, Duration::from_secs(60), true));
    }
}
