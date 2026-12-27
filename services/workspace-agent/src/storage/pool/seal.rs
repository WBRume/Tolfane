//! Once read-tree has extracted a verified commit, seal the XFS identities
//! of the exact tree, including symlinks and the index. Re-stat before reuse;
//! mtime alone is insufficient for restored or same-size writes.
use super::*;
use sha2::{Digest, Sha256};
use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};

pub(crate) fn signature(node: &Node, path: &Path, oid: &str) -> Result<String> {
    let mut hash = Sha256::new();
    hash.update(oid);
    for item in walkdir::WalkDir::new(path)
        .min_depth(1)
        .follow_links(false)
        .sort_by_file_name()
    {
        checkpoint(node)?;
        let entry = item?;
        let name = entry.path().strip_prefix(path)?;
        if name == Path::new(".ready") {
            continue;
        }
        ensure!(
            name == Path::new("index") || name.starts_with("tree"),
            "Unrecognized template file"
        );
        let m = entry.metadata()?;
        ensure!(
            m.is_dir() || ((m.is_file() || m.is_symlink()) && m.nlink() == 1),
            "Unsupported baseline entry"
        );
        hash.update(name.as_os_str().as_bytes());
        hash.update([0]);
        for v in [
            m.dev(),
            m.ino(),
            u64::from(m.mode()),
            m.len(),
            m.mtime() as u64,
            m.mtime_nsec() as u64,
            m.ctime() as u64,
            m.ctime_nsec() as u64,
        ] {
            hash.update(v.to_le_bytes());
        }
    }
    Ok(hex::encode(hash.finalize()))
}

pub(crate) fn verify(node: &Node, path: &Path) -> Result<()> {
    let oid = path
        .file_name()
        .and_then(|id| id.to_str())
        .context("Bad template path")?;
    ensure!(
        git::oid(oid) && fs::read_to_string(child(path, ".ready")?)? == signature(node, path, oid)?,
        "Shared Git template changed"
    );
    Ok(())
}
