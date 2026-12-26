//! Path and integrity rules shared by the desktop and the workspace agent.
pub mod dsh;
pub mod skills;
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

pub fn valid(v: &str, n: usize) -> bool {
    (1..=n).contains(&v.len())
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}
/// Task-private files excluded from delivery.
pub const METADATA_DIR: &str = ".workspace-meta";

pub fn sha(bytes: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(bytes))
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
        if let Normal(_name) = part {
            #[cfg(windows)]
            ensure!(
                !_name.to_string_lossy().contains(':')
                    && !_name.to_string_lossy().ends_with([' ', '.']),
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
