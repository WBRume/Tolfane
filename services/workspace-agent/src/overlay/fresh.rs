//! A proof lives only in the broker client's process. A restart, copy-up,
//! whiteout, opaque directory, changed chain, changed mount or lost proof
//! forces inspection.
use super::*;
use parking_lot::Mutex;
use std::collections::HashMap;

#[derive(Default)]
pub(crate) struct Fresh(Mutex<HashMap<String, Receipt>>);

/// Bound to the complete ordered lower list, the real kernel mount ID and the
/// private upper directory stamp. Nothing parsed from user input is trusted.
#[derive(PartialEq, Eq)]
struct Receipt {
    lowers: Vec<String>,
    mount: String,
    upper: serde_json::Value,
}

fn receipt(node: &Node, v: &View) -> Result<Receipt> {
    let (path, _, state) = v.paths(&node.root)?;
    let upper = child(&state, "upper")?;
    let root = upper.symlink_metadata()?;
    ensure!(root.is_dir() && mounted(&path)?, "Missing overlay root");
    // The mount options use /proc/self/fd pins. Bind to the actual kernel
    // mount ID, not to a parsed lowerdir string or a user-supplied path.
    let dir = File::open(path)?;
    let info = fs::read_to_string(format!("/proc/self/fdinfo/{}", dir.as_raw_fd()))?;
    let mount = info
        .lines()
        .find_map(|l| l.strip_prefix("mnt_id:"))
        .context("No mount ID")?;
    // Task checkouts must be pristine. Author views have their own private
    // Git directory before mount and are verified by a separate upper walk.
    if !v.path.starts_with("joint-work/") {
        for item in fs::read_dir(&upper)? {
            let e = item?;
            ensure!(
                v.path.starts_with("tasks/") && e.file_name() == ".git" && e.file_type()?.is_file(),
                "Overlay already written"
            );
        }
    }
    Ok(Receipt {
        lowers: v.lowers.clone(),
        mount: mount.trim().to_owned(),
        upper: crate::disk::stamp(&root),
    })
}

pub(super) fn remember(node: &Node, v: &View) {
    if let Ok(proof) = receipt(node, v) {
        node.fresh.0.lock().insert(v.path.clone(), proof);
    }
}
pub(super) fn forget(node: &Node, key: &str) {
    node.fresh.0.lock().remove(key);
}

/// Only an in-process receipt for this exact mounted author view authorizes
/// sparse verification. A recovered mount has to take the physical scan path.
/// The receipt must match the complete ordered lower chain.
pub(crate) fn author_upper_chain(node: &Node, root: &Path, lowers: &[PathBuf]) -> Result<PathBuf> {
    let key = relative(node, root)?;
    let v: View = serde_json::from_value(node.get(VIEWS, &key)?.context("Missing author mount")?)?;
    let expected = lowers
        .iter()
        .map(|lower| relative(node, lower))
        .collect::<Result<Vec<_>>>()?;
    ensure!(
        key.starts_with("joint-work/") && v.path == key && v.lowers == expected,
        "Author mount changed"
    );
    let actual = receipt(node, &v)?;
    {
        let cache = node.fresh.0.lock();
        let original = cache.get(&key).context("Lost author mount receipt")?;
        ensure!(
            actual.mount == original.mount && actual.lowers == original.lowers,
            "Author remounted"
        );
    }
    let (_, _, state) = v.paths(&node.root)?;
    child(&state, "upper")
}

/// Single-lower convenience wrapper for older callers.
#[allow(dead_code)]
pub(crate) fn author_upper(node: &Node, root: &Path, layer: &Path) -> Result<PathBuf> {
    author_upper_chain(node, root, &[layer.to_path_buf()])
}

pub(crate) fn untouched(node: &Node, path: &Path, lower: &Path) -> bool {
    let check = || -> Result<bool> {
        let key = relative(node, path)?;
        let Some(raw) = node.get(VIEWS, &key)? else {
            return Ok(false);
        };
        let v: View = serde_json::from_value(raw)?;
        let expected = relative(node, lower)?;
        if !key.starts_with("tasks/")
            || v.path != key
            || v.lowers.len() != 1
            || v.lowers[0] != expected
        {
            return Ok(false);
        }
        let actual = receipt(node, &v)?;
        Ok(node.fresh.0.lock().get(&key) == Some(&actual))
    };
    check().unwrap_or(false)
}
