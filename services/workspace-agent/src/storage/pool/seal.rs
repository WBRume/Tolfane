//! Once read-tree has extracted a verified commit, seal the XFS identities
//! of the exact tree, including symlinks and the index. Re-stat before reuse;
//! mtime alone is insufficient for restored or same-size writes. Overlay
//! whiteout and opaque markers are encoded only in xattrs, so they are bound
//! into the same digest; stripping or altering them changes the seal.
use super::*;
use anyhow::bail;
use sha2::{Digest, Sha256};
use std::{
    ffi::CString,
    os::unix::{
        ffi::OsStrExt,
        fs::{FileTypeExt, MetadataExt, PermissionsExt},
    },
};

/// Every `user.overlay.*` attribute on `path` (never following symlinks),
/// sorted by name. Other user attributes are intentionally not part of the
/// layer seal.
pub(crate) fn overlay_attributes(path: &Path) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
    let raw = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: raw is a terminated pathname and the null buffer with length 0
    // asks the kernel for the required size only.
    let size = unsafe { libc::llistxattr(raw.as_ptr(), std::ptr::null_mut(), 0) };
    if size < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    if size == 0 {
        return Ok(Vec::new());
    }
    let mut names = vec![0u8; size as usize];
    // SAFETY: names has the exact capacity reported above.
    let read = unsafe { libc::llistxattr(raw.as_ptr(), names.as_mut_ptr().cast(), names.len()) };
    if read < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    names.truncate(read as usize);
    let mut out = Vec::new();
    for name in names.split(|b| *b == 0).filter(|n| !n.is_empty()) {
        if !name.starts_with(b"user.overlay.") {
            continue;
        }
        let key = CString::new(name)?;
        // SAFETY: key is terminated and the null buffer with length 0 asks for
        // the exact attribute size.
        let len = unsafe { libc::lgetxattr(raw.as_ptr(), key.as_ptr(), std::ptr::null_mut(), 0) };
        if len < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let mut value = vec![0u8; len as usize];
        if len > 0 {
            // SAFETY: value has the exact capacity reported above.
            let got = unsafe {
                libc::lgetxattr(
                    raw.as_ptr(),
                    key.as_ptr(),
                    value.as_mut_ptr().cast(),
                    value.len(),
                )
            };
            if got < 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            value.truncate(got as usize);
        }
        out.push((name.to_vec(), value));
    }
    out.sort();
    Ok(out)
}

fn hash_entry(hash: &mut Sha256, name: &Path, path: &Path, m: &fs::Metadata) -> Result<()> {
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
    let attrs = overlay_attributes(path)?;
    // Templates without overlay markers keep their historical digest
    // byte-for-byte. Any marker present is bound with its name and value.
    if !attrs.is_empty() {
        hash.update(b"\x01overlay");
        hash.update((attrs.len() as u64).to_le_bytes());
        for (key, value) in attrs {
            hash.update((key.len() as u64).to_le_bytes());
            hash.update(&key);
            hash.update((value.len() as u64).to_le_bytes());
            hash.update(&value);
        }
    }
    Ok(())
}

pub(crate) fn signature(node: &Node, path: &Path, oid: &str) -> Result<String> {
    let mut hash = Sha256::new();
    hash.update(oid);
    let mut walk_entries = 0u64;
    for item in walkdir::WalkDir::new(path)
        .min_depth(1)
        .follow_links(false)
        .sort_by_file_name()
    {
        walk_entries = walk_entries.saturating_add(1);
        let step = (|| -> Result<()> {
            checkpoint(node)?;
            let entry = item?;
            let name = entry.path().strip_prefix(path)?;
            if name == Path::new(".ready") {
                return Ok(());
            }
            ensure!(
                name == Path::new("index") || name.starts_with("tree"),
                "Unrecognized template file"
            );
            let m = entry.metadata()?;
            ensure!(
                m.is_dir()
                    || ((m.is_file() || m.is_symlink() || m.file_type().is_char_device())
                        && m.nlink() == 1),
                "Unsupported baseline entry"
            );
            hash_entry(&mut hash, name, entry.path(), &m)?;
            Ok(())
        })();
        if let Err(error) = step {
            crate::trace::add_counter("walk_entries", walk_entries);
            return Err(error);
        }
    }
    crate::trace::add_counter("walk_entries", walk_entries);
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

/// Normalize published layer permissions before sealing: strip group/other
/// write bits while preserving owner write bits (`0755` dirs, `0644`/`0755`
/// files) so unprivileged Linux OverlayFS `ovl_permission` allows non-root
/// copy-up writes into `upperdir` without modifying any lower layer. Lower
/// immutability is enforced by OverlayFS read-only lowerdir semantics plus
/// cryptographic sealing (`signature` / `verify_delta_seal`).
pub(crate) fn seal_layer_readonly(root: &Path) -> Result<()> {
    let meta = root.symlink_metadata()?;
    ensure!(
        meta.is_dir() && !meta.file_type().is_symlink(),
        "Invalid layer root"
    );
    for item in walkdir::WalkDir::new(root)
        .follow_links(false)
        .contents_first(true)
    {
        let entry = item?;
        let m = entry.metadata()?;
        if m.file_type().is_symlink() || m.file_type().is_char_device() {
            continue;
        }
        let mode = if m.is_dir() || m.permissions().mode() & 0o111 != 0 {
            0o755
        } else {
            0o644
        };
        fs::set_permissions(entry.path(), fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}

fn delta_markers(name: &Path, m: &fs::Metadata, attrs: &[(Vec<u8>, Vec<u8>)]) -> Result<()> {
    let root = name == Path::new("tree");
    ensure!(
        name == Path::new("tree") || name.starts_with("tree/"),
        "Unrecognized delta entry"
    );
    if m.is_dir() {
        match attrs {
            [] => Ok(()),
            [(key, value)] if key == b"user.overlay.opaque" && value == b"y" => {
                ensure!(!root, "Opaque layer root");
                Ok(())
            }
            _ => bail!("Invalid delta directory markers"),
        }
    } else {
        ensure!(!root, "Invalid delta root");
        ensure!(m.nlink() == 1, "Unsupported delta entry");
        // A whiteout is either a 0/0 character device (the canonical overlay
        // marker filtered by readdir and lookup) or an empty regular file that
        // carries the marker xattr (the unprivileged fallback).
        let device_whiteout = m.file_type().is_char_device() && m.rdev() == 0;
        ensure!(device_whiteout || m.is_file(), "Unsupported delta entry");
        match attrs {
            [] => Ok(()),
            [(key, value)] if key == b"user.overlay.whiteout" && value.is_empty() => {
                ensure!(
                    m.is_file() && m.len() == 0,
                    "Whiteout must be an empty regular file"
                );
                Ok(())
            }
            _ => bail!("Invalid delta file markers"),
        }
    }
}

/// `O(k)` verification of a bounded delta layer. Every entry must be a plain
/// directory, a regular file, an empty whiteout or an opaque directory; the
/// digest covers metadata and overlay xattrs, so a forged marker or a
/// same-size/same-mtime rewrite is rejected without walking the base layer.
pub(crate) fn verify_delta_seal(
    node: &Node,
    layer_parent: &Path,
    hash: &str,
    expected_seal: &str,
) -> Result<()> {
    let mut hash_state = Sha256::new();
    hash_state.update(hash);
    let tree = child(layer_parent, "tree")?;
    ensure!(
        tree.symlink_metadata()
            .is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink()),
        "Invalid delta root"
    );
    for item in walkdir::WalkDir::new(layer_parent)
        .min_depth(1)
        .follow_links(false)
        .sort_by_file_name()
    {
        checkpoint(node)?;
        let entry = item?;
        let name = entry.path().strip_prefix(layer_parent)?;
        let m = entry.metadata()?;
        let attrs = overlay_attributes(entry.path())?;
        delta_markers(name, &m, &attrs)?;
        hash_entry(&mut hash_state, name, entry.path(), &m)?;
    }
    ensure!(
        hex::encode(hash_state.finalize()) == expected_seal,
        "Delta layer seal changed"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trace::{self, TraceContext};

    #[test]
    fn signature_reports_real_walk_entries_per_call() -> Result<()> {
        let scan = tempfile::tempdir()?;
        fs::create_dir_all(scan.path().join("tree/sub"))?;
        fs::write(scan.path().join("tree/a.txt"), b"a")?;
        fs::write(scan.path().join("tree/sub/b.txt"), b"b")?;
        let state = tempfile::tempdir()?;
        let node = crate::Node::open(crate::Settings::testing(
            state.path().join("node"),
            "worktree",
        ))?;
        let ctx = TraceContext {
            trace_id: "trace".into(),
            op_id: "op".into(),
            parent_op_id: None,
            request_id: "req".into(),
        };
        let (result, counters) = trace::with_scope(ctx, || -> Result<()> {
            signature(&node, scan.path(), &"a".repeat(64))?;
            signature(&node, scan.path(), &"b".repeat(64))?;
            Ok(())
        });
        result?;
        // tree, tree/a.txt, tree/sub, tree/sub/b.txt on each of two calls.
        assert_eq!(counters.walk_entries, 8);
        Ok(())
    }
}
