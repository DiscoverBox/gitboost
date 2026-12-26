use crate::{core::AppCore, mcp::McpServer, models::AppSnapshot};
use std::{fs::File, path::Path};

// Both desktop shells use the same MCP and Trace2 workers.
pub trait Desktop: Clone + Send + Sync + 'static {
    fn core(&self) -> &AppCore;
    fn server(&self) -> &McpServer;
    fn mcp_port(&self) -> u16 {
        38476
    }
    fn snapshot_updated(&self, snapshot: AppSnapshot);
    fn error(&self, message: String);
    fn usage_changed(&self) {}
}

// Keep the handle alive until process exit. A stale lock file is harmless.
pub fn lock_profile(root: &Path) -> Result<File, String> {
    std::fs::create_dir_all(root).map_err(|e| format!("无法创建配置目录：{e}"))?;
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join("desktop.lock"))
        .map_err(|e| format!("无法打开配置锁：{e}"))?;
    file.try_lock()
        .map_err(|e| format!("无法独占 GitBoost 配置，请先退出使用同一配置的托盘应用：{e}"))?;
    crate::usage::prepare_socket(&root.join(crate::usage::TRACE_SOCKET))?;
    Ok(file)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    #[cfg(not(windows))]
    use std::sync::Arc;

    #[cfg(not(windows))]
    #[derive(Clone)]
    pub struct TestDesktop(pub Arc<AppCore>, pub Arc<McpServer>);

    #[cfg(not(windows))]
    impl Desktop for TestDesktop {
        fn core(&self) -> &AppCore {
            &self.0
        }
        fn server(&self) -> &McpServer {
            &self.1
        }
        fn snapshot_updated(&self, _: AppSnapshot) {}
        fn error(&self, message: String) {
            panic!("{message}");
        }
    }

    #[test]
    fn profile_lock_excludes_other_shells_until_exit() {
        let dir = tempfile::tempdir().unwrap();
        let first = lock_profile(dir.path()).unwrap();
        assert!(lock_profile(dir.path()).is_err());
        drop(first);
        lock_profile(dir.path()).unwrap();
    }
}
