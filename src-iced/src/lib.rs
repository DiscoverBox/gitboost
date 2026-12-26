// Compile the same business logic without linking Tauri or running its build script.
#[path = "../../src-tauri/src/core.rs"]
pub mod core;
#[path = "../../src-tauri/src/desktop.rs"]
pub mod desktop;
#[path = "../../src-tauri/src/downloads.rs"]
pub mod downloads;
#[path = "../../src-tauri/src/git.rs"]
pub mod git;
#[path = "../../src-tauri/src/http.rs"]
mod http;
#[path = "../../src-tauri/src/importer.rs"]
pub mod importer;
#[path = "../../src-tauri/src/mcp.rs"]
pub mod mcp;
#[path = "../../src-tauri/src/models.rs"]
pub mod models;
#[path = "../../src-tauri/src/storage.rs"]
mod storage;
#[path = "../../src-tauri/src/usage.rs"]
pub mod usage;
