use crate::{core::AppCore, models::AppSnapshot};
use rmcp::{
    handler::server::wrapper::Parameters,
    model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerInfo},
    schemars, tool, tool_handler, tool_router,
    transport::streamable_http_server::{
        session::local::LocalSessionManager, StreamableHttpServerConfig, StreamableHttpService,
    },
    ErrorData as McpError, ServerHandler,
};
use serde::Deserialize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::{oneshot, Mutex};
use tokio_util::sync::CancellationToken;

pub const MCP_ENDPOINT: &str = "http://127.0.0.1:38476/mcp";
pub const MCP_BIND_ADDRESS: &str = "127.0.0.1:38476";

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct AddRepositoryRequest {
    /// Non-empty public GitHub repository in owner/repository or HTTPS URL form.
    repository_url: String,
}

#[derive(Clone)]
struct GitBoostMcp {
    core: Arc<AppCore>,
    updates: UnboundedSender<Result<AppSnapshot, String>>,
    server_cancellation: CancellationToken,
}

#[tool_router]
impl GitBoostMcp {
    #[tool(
        name = "add_accelerated_repository",
        description = "Add a repository to GitBoost's local acceleration allowlist after validating that it can be read anonymously through a healthy GitBoost mirror. Use only when the user explicitly asks to add or accelerate a specific public GitHub repository. This changes the local GitBoost configuration. Do not call it merely to inspect, explain, clone, or troubleshoot a repository. Accepts owner/repository or a GitHub HTTPS URL; never use it for private, empty, or non-GitHub repositories."
    )]
    async fn add_accelerated_repository(
        &self,
        Parameters(request): Parameters<AddRepositoryRequest>,
        request_cancellation: CancellationToken,
    ) -> Result<CallToolResult, McpError> {
        let core = self.core.clone();
        let repository_url = request.repository_url.clone();
        let validation =
            tokio::task::spawn_blocking(move || core.validate_route(&repository_url)).await;
        let repository = match validation {
            Ok(Ok(repository)) => repository,
            Ok(Err(error)) => {
                return Ok(CallToolResult::error(vec![ContentBlock::text(error)]));
            }
            Err(error) => {
                return Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                    "仓库验证任务异常结束：{error}"
                ))]));
            }
        };
        self.commit_repository(repository, request_cancellation)
            .await
    }

    async fn commit_repository(
        &self,
        repository: String,
        request_cancellation: CancellationToken,
    ) -> Result<CallToolResult, McpError> {
        if self.server_cancellation.is_cancelled() || request_cancellation.is_cancelled() {
            return Ok(CallToolResult::error(vec![ContentBlock::text(
                "MCP 调用已取消，仓库未加入加速清单",
            )]));
        }

        let core = self.core.clone();
        let repository_to_add = repository.clone();
        let result = tokio::task::spawn_blocking(move || core.add_route(&repository_to_add)).await;
        match result {
            Ok(Ok(snapshot)) => {
                let _ = self.updates.send(Ok(snapshot));
                Ok(CallToolResult::success(vec![ContentBlock::text(format!(
                    "已加入 GitBoost 加速清单：{repository}"
                ))]))
            }
            Ok(Err(error)) => Ok(CallToolResult::error(vec![ContentBlock::text(error)])),
            Err(error) => Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "仓库添加任务异常结束：{error}"
            ))])),
        }
    }
}

#[tool_handler]
impl ServerHandler for GitBoostMcp {
    fn get_info(&self) -> ServerInfo {
        ServerInfo::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::from_build_env())
            .with_instructions(
                "GitBoost MCP 仅管理本机 GitBoost 的公开 GitHub 仓库加速清单。\
                 只有当用户明确要求把某个仓库加入 GitBoost 加速或允许列表时，才调用工具；\
                 仅查看、分析、克隆、排查或泛泛提及仓库时不要调用。工具会修改本地清单。\
                 仅接受公开、非空的 GitHub 仓库，禁止私有仓库和非 GitHub 地址。",
            )
    }
}

struct ActiveServer {
    id: u64,
    cancellation: CancellationToken,
    stopped: oneshot::Receiver<()>,
}

#[derive(Default)]
pub struct McpServer {
    active: Mutex<Option<ActiveServer>>,
    next_id: AtomicU64,
}

impl McpServer {
    pub async fn start(
        self: &Arc<Self>,
        core: Arc<AppCore>,
        address: &str,
        updates: UnboundedSender<Result<AppSnapshot, String>>,
    ) -> Result<Option<std::net::SocketAddr>, String> {
        let mut active = self.active.lock().await;
        if active.is_some() {
            return Ok(None);
        }
        let listener = tokio::net::TcpListener::bind(address)
            .await
            .map_err(|error| format!("无法监听 {MCP_ENDPOINT}：{error}"))?;
        let bound = listener.local_addr().map_err(|error| error.to_string())?;
        let cancellation = CancellationToken::new();
        let handler_cancellation = cancellation.child_token();
        let service_cancellation = cancellation.child_token();
        let (stopped_sender, stopped) = oneshot::channel();
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let handler = GitBoostMcp {
            core: core.clone(),
            updates: updates.clone(),
            server_cancellation: handler_cancellation,
        };
        let service = StreamableHttpService::new(
            move || Ok(handler.clone()),
            LocalSessionManager::default().into(),
            StreamableHttpServerConfig::default()
                .with_allowed_origins(["http://127.0.0.1:38476", "http://localhost:38476"])
                .with_cancellation_token(service_cancellation),
        );
        let router = axum::Router::new().nest_service("/mcp", service);
        *active = Some(ActiveServer {
            id,
            cancellation: cancellation.clone(),
            stopped,
        });
        drop(active);

        let server = self.clone();
        tokio::task::spawn(async move {
            let result = tokio::select! {
                result = axum::serve(listener, router) => result,
                _ = cancellation.cancelled_owned() => Ok(()),
            };
            if server.clear_if_active(id).await {
                let _ = updates.send(core.set_mcp_enabled(false));
                if let Err(error) = result {
                    let _ = updates.send(Err(format!("MCP 服务异常停止：{error}")));
                }
            }
            let _ = stopped_sender.send(());
        });
        Ok(Some(bound))
    }

    pub async fn stop(&self) {
        let active = self.active.lock().await.take();
        if let Some(active) = active {
            active.cancellation.cancel();
            let _ = active.stopped.await;
        }
    }

    async fn clear_if_active(&self, id: u64) -> bool {
        let mut active = self.active.lock().await;
        if active.as_ref().is_some_and(|server| server.id == id) {
            active.take();
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::{
        model::{CallToolRequestParams, ClientInfo},
        transport::{
            streamable_http_client::StreamableHttpClientTransportConfig,
            StreamableHttpClientTransport,
        },
        ServiceExt,
    };

    async fn start_test_server(
        core: &Arc<AppCore>,
    ) -> (
        Arc<McpServer>,
        String,
        tokio::sync::mpsc::UnboundedReceiver<Result<AppSnapshot, String>>,
    ) {
        let server = Arc::new(McpServer::default());
        let (updates, rx) = tokio::sync::mpsc::unbounded_channel();
        let address = server
            .start(core.clone(), "127.0.0.1:0", updates)
            .await
            .unwrap()
            .unwrap();
        (server, format!("http://{address}/mcp"), rx)
    }

    async fn connect(
        endpoint: String,
    ) -> rmcp::service::RunningService<rmcp::RoleClient, ClientInfo> {
        let transport = StreamableHttpClientTransport::from_config(
            StreamableHttpClientTransportConfig::with_uri(endpoint),
        );
        ClientInfo::default().serve(transport).await.unwrap()
    }

    #[test]
    fn streamable_http_lists_and_calls_the_real_tool_without_saving_on_failure() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let directory = tempfile::tempdir().unwrap();
                let core = Arc::new(AppCore::new(directory.path().to_path_buf()).unwrap());
                let (server, endpoint, mut updates) = start_test_server(&core).await;
                let client = connect(endpoint).await;

                let tools = client.list_tools(None).await.unwrap();
                assert_eq!(tools.tools.len(), 1);
                assert_eq!(tools.tools[0].name.as_ref(), "add_accelerated_repository");
                let description = tools.tools[0].description.as_deref().unwrap();
                assert!(description.contains("explicitly asks to add or accelerate"));
                assert!(description.contains("Do not call it merely to inspect"));
                assert!(description.contains("changes the local GitBoost configuration"));

                let server_info = client.peer_info().unwrap();
                let instructions = server_info.instructions.as_deref().unwrap();
                assert!(instructions.contains("只有当用户明确要求"));
                assert!(instructions.contains("仅查看、分析、克隆、排查或泛泛提及仓库时不要调用"));
                assert!(instructions.contains("工具会修改本地清单"));

                let arguments = serde_json::from_value(serde_json::json!({
                    "repositoryUrl": "openai/codex"
                }))
                .unwrap();
                let result = client
                    .call_tool(
                        CallToolRequestParams::new("add_accelerated_repository")
                            .with_arguments(arguments),
                    )
                    .await
                    .unwrap();

                assert_eq!(result.is_error, Some(true));
                assert!(core.snapshot().unwrap().routes.is_empty());
                assert!(updates.try_recv().is_err());

                client.cancel().await.unwrap();
                server.stop().await;
            });
    }

    #[test]
    fn stop_waits_until_the_listener_is_released() {
        // Keep the immediate rebind independent of concurrent Git process creation.
        if crate::core::tests::rerun_with_isolated_git(
            "mcp::tests::stop_waits_until_the_listener_is_released",
            "GITBOOST_MCP_STOP_CHILD",
        ) {
            return;
        }
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let directory = tempfile::tempdir().unwrap();
                let core = Arc::new(AppCore::new(directory.path().to_path_buf()).unwrap());
                let server = Arc::new(McpServer::default());
                let (updates, _rx) = tokio::sync::mpsc::unbounded_channel();
                let address = server
                    .start(core, "127.0.0.1:0", updates)
                    .await
                    .unwrap()
                    .unwrap();
                server.stop().await;

                let rebound = tokio::net::TcpListener::bind(address).await.unwrap();
                drop(rebound);
            });
    }

    #[test]
    fn cancelled_or_stopped_call_does_not_commit_after_validation() {
        let directory = tempfile::tempdir().unwrap();
        let core = Arc::new(AppCore::new(directory.path().to_path_buf()).unwrap());
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                for stop_server in [true, false] {
                    let (updates, mut events) = tokio::sync::mpsc::unbounded_channel();
                    let handler = GitBoostMcp {
                        core: core.clone(),
                        updates,
                        server_cancellation: CancellationToken::new(),
                    };
                    let request = CancellationToken::new();
                    if stop_server {
                        handler.server_cancellation.cancel();
                    } else {
                        request.cancel();
                    }
                    let result = handler
                        .commit_repository("https://github.com/openai/codex.git".into(), request)
                        .await
                        .unwrap();
                    assert_eq!(result.is_error, Some(true));
                    assert!(core.snapshot().unwrap().routes.is_empty());
                    assert!(events.try_recv().is_err());
                }
            });
    }

    #[test]
    #[ignore = "requires live system-node and GitHub access"]
    fn live_streamable_http_call_adds_a_public_repository() {
        let directory = tempfile::tempdir().unwrap();
        let core = Arc::new(AppCore::new(directory.path().to_path_buf()).unwrap());
        core.refresh_system_nodes().unwrap();
        core.test_all_nodes_with_progress(|_, _| {}).unwrap();

        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let (server, endpoint, mut updates) = start_test_server(&core).await;
                let client = connect(endpoint).await;
                let arguments = serde_json::from_value(serde_json::json!({
                    "repositoryUrl": "octocat/Hello-World"
                }))
                .unwrap();

                let result = client
                    .call_tool(
                        CallToolRequestParams::new("add_accelerated_repository")
                            .with_arguments(arguments),
                    )
                    .await
                    .unwrap();

                assert_ne!(result.is_error, Some(true));
                assert_eq!(updates.try_recv().unwrap().unwrap().routes.len(), 1);
                assert_eq!(
                    core.snapshot().unwrap().routes[0].repository_url,
                    "https://github.com/octocat/Hello-World.git"
                );

                client.cancel().await.unwrap();
                server.stop().await;
            });
    }
}
