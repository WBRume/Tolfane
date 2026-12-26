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
pub fn valid(v: &str, n: usize) -> bool {
    (1..=n).contains(&v.len())
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}
// Previously materialized task-private files must never be exported.
pub const METADATA_DIRS: [&str; 2] = [".workspace-meta", ".sdd"];

pub fn sha(bytes: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(bytes))
}
pub fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}
pub fn read(path: impl AsRef<Path>) -> Result<Value> {
    let b = fs::read(path)?;
    Ok(serde_json::from_slice(
        b.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&b),
    )?)
}
pub fn load(path: impl AsRef<Path>, default: Value) -> Result<Value> {
    if path.as_ref().try_exists()? {
        read(path)
    } else {
        Ok(default)
    }
}
pub fn atomic(file: impl AsRef<Path>, bytes: impl AsRef<[u8]>) -> Result<()> {
    let checked = absolute(file.as_ref())?;
    let file = checked.as_path();
    let dir = file.parent().context("INVALID_PATH")?;
    fs::create_dir_all(dir)?;
    let mut f = tempfile::Builder::new()
        .prefix(".workspace-write-")
        .tempfile_in(dir)?;
    f.write_all(bytes.as_ref())?;
    if let Ok(m) = file.symlink_metadata() {
        ensure!(!link(&m), "DANGLING_LINK");
        f.as_file().set_permissions(m.permissions())?
    }
    f.as_file().sync_all()?;
    fs::rename(f.path(), file).with_context(|| format!("Atomic rename to {}", file.display()))?;
    Ok(())
}
pub fn save(path: impl AsRef<Path>, v: &Value) -> Result<()> {
    atomic(path, serde_json::to_vec(v)?)
}
pub fn link(m: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        m.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        m.file_type().is_symlink()
    }
}
pub fn absolute(p: &Path) -> Result<PathBuf> {
    ensure!(p.is_absolute(), "ABSOLUTE_PATH_REQUIRED");
    let mut out = PathBuf::new();
    for part in p.components() {
        use std::path::Component::*;
        ensure!(!matches!(part, ParentDir | CurDir), "INVALID_RELATIVE_PATH");
        out.push(part);
        if let Normal(name) = part {
            #[cfg(windows)]
            ensure!(
                !name.to_string_lossy().contains(':')
                    && !name.to_string_lossy().ends_with([' ', '.']),
                "INVALID_RELATIVE_PATH"
            );
            match out.symlink_metadata() {
                Ok(m) => ensure!(
                    !link(&m),
                    "PATH_OUTSIDE_RESOURCE_ROOT: DANGLING_LINK / REPARSE_POINT"
                ),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
    }
    Ok(out)
}
pub fn overlaps(a: &Path, b: &Path) -> bool {
    within(a, b) || within(b, a)
}
pub fn within(a: &Path, b: &Path) -> bool {
    if cfg!(windows) {
        Path::new(&a.to_string_lossy().to_lowercase())
            .starts_with(b.to_string_lossy().to_lowercase())
    } else {
        a.starts_with(b)
    }
}
pub fn inside(p: impl AsRef<Path>, roots: &[PathBuf]) -> Result<PathBuf> {
    let p = absolute(p.as_ref())?;
    ensure!(
        roots.iter().any(|r| within(&p, r)),
        "PATH_OUTSIDE_RESOURCE_ROOT: {} (allowed_roots) {:?}",
        p.display(),
        roots
    );
    Ok(p)
}
pub fn rel(input: &str) -> Result<String> {
    let v = input.replace('\\', "/");
    ensure!(
        !v.contains(['\0', ':']) && v.split('/').all(|x| !matches!(x, "" | "." | "..")),
        "INVALID_RELATIVE_PATH"
    );
    Ok(v)
}
pub fn child(root: &Path, r: &str) -> Result<PathBuf> {
    absolute(&root.join(rel(r)?))
}
pub fn data_path(root: &Path, r: &str) -> Result<PathBuf> {
    ensure!(
        !r.split(['\\', '/'])
            .any(|x| x.eq_ignore_ascii_case(".git") || x.eq_ignore_ascii_case("git~1")),
        "GIT_CONTROL_PATH_FORBIDDEN"
    );
    child(root, r)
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
