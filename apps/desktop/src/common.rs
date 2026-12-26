pub use anyhow::{anyhow, bail, ensure, Context, Result};
pub use base64::{engine::general_purpose::STANDARD as B64, Engine};
pub use parking_lot::Mutex;
pub use serde_json::{json, Value};
pub use sha2::{Digest, Sha256};
pub use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, LazyLock,
    },
    time::{Duration, Instant},
};
pub fn s(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
pub fn arr(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}
pub fn id() -> String {
    uuid::Uuid::new_v4().to_string()
}
pub use workspace_core::{
    absolute, atomic, child, data_path, inside, link, load, overlaps, read, rel, save, sha, valid,
    METADATA_DIR,
};
pub fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}
pub fn decode(v: &Value) -> Result<Vec<u8>> {
    let bytes = B64.decode(s(&v["content"])).context("INVALID_BASE64")?;
    ensure!(sha(&bytes) == v["sha256"], "FILE_HASH_MISMATCH");
    Ok(bytes)
}
pub fn write_files(root: &Path, entries: &Value) -> Result<Value> {
    let files = arr(entries)
        .iter()
        .map(|e| Ok((data_path(root, s(&e["path"]))?, decode(e)?)))
        .collect::<Result<Vec<_>>>()?;
    for (p, b) in &files {
        atomic(p, b)?
    }
    Ok(json!({"written":files.len(),"paths":files.into_iter().map(|(p,_)|p).collect::<Vec<_>>()}))
}
pub fn walk(root: &Path) -> Result<Vec<String>> {
    fn list(dir: &Path, root: &Path, files: &mut Vec<String>) -> Result<()> {
        for e in fs::read_dir(dir)? {
            let p = e?.path();
            let m = p.symlink_metadata()?;
            ensure!(!link(&m), "SYMLINK_NOT_ALLOWED");
            if m.is_dir() {
                list(&p, root, files)?
            } else if m.is_file() {
                files.push(p.strip_prefix(root)?.to_string_lossy().replace('\\', "/"))
            }
        }
        Ok(())
    }
    let mut files = vec![];
    if absolute(root)?.try_exists()? {
        list(root, root, &mut files)?
    }
    files.sort();
    Ok(files)
}
pub fn registry(home: &Path) -> PathBuf {
    home.join("local-resources/collaboration-managed-roots.json")
}
pub fn guard(file: &Path, target: &Path) -> Result<()> {
    let p = absolute(target)?;
    for root in arr(&load(file, json!([]))?) {
        ensure!(!overlaps(&p,Path::new(s(root))),"COLLABORATION_MANAGED_DIRECTORY: 此目录由本地协同管理，请在代码协同抽屉处理，旧补丁操作不能写入")
    }
    Ok(())
}
pub fn emit(w: &tauri::WebviewWindow, channel: &str, payload: Value) {
    use tauri::Emitter;
    let _ = w.emit_to(
        w.label(),
        "desktop-event",
        json!({"channel":channel,"payload":payload}),
    );
}
