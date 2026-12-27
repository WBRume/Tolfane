#[cfg(target_os = "linux")]
mod overlay;
#[cfg(target_os = "linux")]
pub use overlay::views;
// Large inventory builds and independent tool workers allocate concurrently.
#[cfg(all(target_os = "linux", target_env = "musl"))]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;
mod binary;
mod config;
mod disk;
mod joint;
mod protocol;
mod relay;
mod sandbox;
mod state;
#[cfg(target_os = "linux")]
pub use sandbox::isolate;
mod server;
mod storage;

use anyhow::Result;
pub use config::Settings;
use serde_json::{json, Value};
pub use state::Node;

#[derive(Debug)]
struct Fault {
    status: u16,
    code: String,
    message: String,
}
impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for Fault {}
pub fn fault(status: u16, code: &str, message: &str) -> anyhow::Error {
    Fault {
        status,
        code: code.into(),
        message: message.into(),
    }
    .into()
}
fn failure(err: &anyhow::Error) -> Value {
    if let Some(e) = err.downcast_ref::<Fault>() {
        return json!({"status_code":e.status,"code":e.code,"message":e.message});
    }
    let (status, code, message) = match err.downcast_ref::<std::io::Error>().map(|e| e.kind()) {
        Some(std::io::ErrorKind::NotFound) => (404, "NOT_FOUND", "工作区资源不存在。"),
        Some(std::io::ErrorKind::PermissionDenied) => {
            (403, "PERMISSION_DENIED", "工作区资源不可访问。")
        }
        Some(_) => (500, "NODE_IO", "工作区读写失败。"),
        None => (422, "INVALID_OPERATION", "工作区请求未通过校验。"),
    };
    json!({"status_code":status,"code":code,"message":message})
}
fn segment(id: &str) -> Result<()> {
    anyhow::ensure!(workspace_core::valid(id, 160), "invalid identifier");
    Ok(())
}
