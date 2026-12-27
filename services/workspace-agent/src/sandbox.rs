#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::{isolate, run};

#[cfg(not(target_os = "linux"))]
pub fn run(
    _: &crate::Node,
    _: &std::path::Path,
    _: &str,
    _: &str,
    _: Option<std::path::PathBuf>,
) -> anyhow::Result<serde_json::Value> {
    Err(crate::fault(
        409,
        "OVERLAY_REQUIRED",
        "命令协同需要 Linux OverlayFS。",
    ))
}
