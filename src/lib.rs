// Return owned text so the temporary decoded bytes never escape the call.
macro_rules! release_string {
    ($text:expr) => {
        if cfg!(debug_assertions) {
            String::from($text)
        } else {
            obfstr::obfstring!($text)
        }
    };
}

pub mod control;
pub mod core;
pub mod desktop;
pub mod downloads;
pub mod git;
mod http;
pub mod importer;
pub mod mcp;
pub mod models;
mod router;
mod storage;
pub mod usage;
