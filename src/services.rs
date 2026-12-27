use super::{Job, Message};
use gitboost::{core::AppCore, desktop::Desktop, mcp::McpServer, models::AppSnapshot, usage};
use iced::futures::channel::mpsc::UnboundedSender;
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone)]
pub struct Services {
    pub core: Arc<AppCore>,
    pub system_git: bool,
    server: Arc<McpServer>,
    events: UnboundedSender<Message>,
}

impl Desktop for Services {
    fn core(&self) -> &AppCore {
        &self.core
    }
    fn server(&self) -> &McpServer {
        &self.server
    }
    fn mcp_port(&self) -> u16 {
        if self.system_git {
            38476
        } else {
            38477
        }
    }
    fn snapshot_updated(&self, snapshot: AppSnapshot) {
        let _ = self
            .events
            .unbounded_send(Message::External(Box::new(snapshot)));
    }
    fn error(&self, message: String) {
        let _ = self.events.unbounded_send(Message::Error(message));
    }
    fn usage_changed(&self) {
        let _ = self.events.unbounded_send(Message::UsageChanged);
    }
}

impl Services {
    pub fn new(core: Arc<AppCore>, system_git: bool, events: UnboundedSender<Message>) -> Self {
        Self {
            core,
            system_git,
            events,
            server: Arc::default(),
        }
    }

    // Called on the blocking worker after Iced has created its Tokio runtime.
    pub fn start(&self) -> Result<AppSnapshot, String> {
        // Keep only the event sender in the router so it cannot keep AppCore alive.
        let events = self.events.clone();
        let _ = self.core.on_probe_failure.set(Arc::new(move |id, smart| {
            let _ = events.unbounded_send(Message::ProbeFailed(id, smart));
        }));
        if let Err(e) = usage::start_listener(self.clone()) {
            self.core.usage_listener_failed(&e);
            self.error(e);
        }
        if let Err(e) = gitboost::control::start(self.clone()) {
            self.error(e);
        }
        if let Err(e) = self.core.refresh_registered_configuration() {
            self.core.configuration_refresh_failed(&e);
            self.error(e);
        }
        // Existing login items may still point to the previous installation path.
        #[cfg(any(windows, target_os = "macos"))]
        if self.system_git && self.autostart().unwrap_or(false) {
            if let Err(error) = self
                .launcher()
                .and_then(|item| item.enable().map_err(|e| e.to_string()))
            {
                self.error(format!("无法更新已有登录启动项：{error}"));
            }
        }
        let snapshot = self.core.snapshot()?;
        let snapshot = if snapshot.settings.mcp_enabled
            && let Err(e) = self.start_mcp()
        {
            self.error(e);
            self.core.set_mcp_enabled(false)?
        } else {
            snapshot
        };
        if self.system_git {
            self.start_catalog_monitor();
            if snapshot.settings.health_check_minutes > 0 {
                let host = self.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(60)).await;
                    let core = host.core.clone();
                    if matches!(
                        tokio::task::spawn_blocking(
                            move || core.health_check_due(Duration::from_secs(60), true)
                        )
                        .await,
                        Ok(Ok(true))
                    ) {
                        let _ = host.events.unbounded_send(Message::Run(Job::CheckPool));
                    }
                });
            }
        }
        Ok(snapshot)
    }

    fn start_catalog_monitor(&self) {
        let host = self.clone();
        tokio::spawn(async move {
            loop {
                let service = host.clone();
                let result = tokio::task::spawn_blocking(move || {
                    let core = &service.core;
                    match core.refresh_system_nodes() {
                        Ok(true) => {
                            if let Ok(snapshot) = core.snapshot() {
                                service.snapshot_updated(snapshot);
                            }
                        }
                        Ok(false) => {}
                        Err(error) => core.system_node_refresh_failed(&error),
                    }
                })
                .await;
                if result.is_err() || host.events.is_closed() {
                    break;
                }
                tokio::time::sleep(Duration::from_secs(6 * 60 * 60)).await;
            }
        });
    }

    fn start_mcp(&self) -> Result<(), String> {
        let address = format!("127.0.0.1:{}", self.mcp_port());
        let (updates, mut incoming) = tokio::sync::mpsc::unbounded_channel();
        let runtime = tokio::runtime::Handle::current();
        runtime.block_on(self.server.start(self.core.clone(), &address, updates))?;
        let host = self.clone();
        runtime.spawn(async move {
            while let Some(update) = incoming.recv().await {
                match update {
                    Ok(snapshot) => host.snapshot_updated(snapshot),
                    Err(error) => host.error(error),
                }
            }
        });
        Ok(())
    }

    pub fn toggle_mcp(&self, enabled: bool) -> Result<AppSnapshot, String> {
        let runtime = tokio::runtime::Handle::current();
        if enabled {
            self.start_mcp()?;
        }
        let updated = self.core.set_mcp_enabled(enabled);
        if (enabled && updated.is_err()) || (!enabled && updated.is_ok()) {
            runtime.block_on(self.server.stop());
        }
        updated
    }

    #[cfg(any(test, windows, target_os = "macos"))]
    pub fn login_item(&self) -> (&'static str, &'static [&'static str]) {
        if self.system_git {
            ("GitBoost", &["--background"])
        } else {
            ("GitBoostIsolated", &["--background", "--isolated"])
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn launcher(&self) -> Result<auto_launch::AutoLaunch, String> {
        let path = std::env::current_exe().map_err(|e| e.to_string())?;
        let path = path.to_str().ok_or("应用路径不是有效的 Unicode")?;
        // auto-launch 0.5 joins the Windows command line without quoting the executable.
        #[cfg(windows)]
        let path = &format!("\"{path}\"");
        let (name, args) = self.login_item();
        auto_launch::AutoLaunchBuilder::new()
            .set_app_name(name)
            .set_app_path(path)
            .set_args(args)
            .set_use_launch_agent(true)
            .build()
            .map_err(|e| e.to_string())
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub fn autostart(&self) -> Result<bool, String> {
        match self.launcher()?.is_enabled() {
            // On a fresh Windows account even the Run key may not exist yet.
            #[cfg(windows)]
            Err(auto_launch::Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(format!("无法读取登录启动项：{e}")),
            Ok(enabled) => Ok(enabled),
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub fn toggle_autostart(&self, enabled: bool) -> Result<bool, String> {
        let launcher = self.launcher()?;
        if enabled {
            // auto-launch opens the parent key without creating it. Only create
            // it on explicit opt-in, never when reading the switch at startup.
            #[cfg(windows)]
            winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
                .create_subkey(r"Software\Microsoft\Windows\CurrentVersion\Run")
                .map_err(|e| format!("无法准备登录启动项：{e}"))?;
            launcher.enable()
        } else {
            launcher.disable()
        }
        .map_err(|e| format!("登录启动项更新失败：{e}"))?;
        let actual = self.autostart()?;
        if actual != enabled {
            return Err("系统未应用登录启动项，请检查系统设置".into());
        }
        self.core.update_launch_at_login(actual)?;
        Ok(actual)
    }
}
