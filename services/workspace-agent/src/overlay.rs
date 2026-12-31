//! The two network services only join this mount namespace. The broker runs
//! without host capabilities or a network listener. Its protocol cannot select
//! a device, flags, upper directory, mount point outside the task or filesystem.
use crate::Node;
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    ffi::CString,
    fs::{self, File},
    io::{BufRead, BufReader, Read, Write},
    os::unix::{
        fs::{OpenOptionsExt, PermissionsExt},
        io::AsRawFd,
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    time::Duration,
};
use workspace_core::{absolute, child, sha};

mod fresh;
#[allow(unused_imports)]
pub(crate) use fresh::{author_upper, author_upper_chain, untouched, Fresh};

const VIEWS: &str = "overlay";
const PINS: &str = "joint.pins";
/// One base layer, at most four bounded deltas and one dependency layer.
const MAX_LOWERS: usize = 6;
/// Hard bound on delta layers in a single chain (mirrors `chain.rs`).
const MAX_DELTAS: usize = 4;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct View {
    path: String,
    /// Ordered lower layers, highest priority first.
    lowers: Vec<String>,
}

/// Mirror of the persisted `LayerRecord` fields used to validate chains.
#[derive(Deserialize)]
struct LayerDescriptor {
    id: String,
    kind: String,
    scope_key: String,
    parent_root: String,
    logical_root: String,
    seal: String,
}

fn checked(code: i32) -> Result<()> {
    if code == -1 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}
fn mounted(p: &Path) -> Result<bool> {
    let dir = File::open(p)?;
    let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: dir is open and info is read only on success.
    unsafe {
        checked(libc::fstatfs(dir.as_raw_fd(), info.as_mut_ptr()))?;
        Ok(info.assume_init().f_type as u32 == 0x794c7630)
    }
}
fn valid_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit())
}
fn clean(value: &str) -> bool {
    !value.is_empty()
        && !value.contains([':', ',', '\\', '\n', '\r', '\0'])
        && !value.contains("..")
        && !value
            .split('/')
            .any(|part| part.is_empty() || part.starts_with('.'))
}
impl View {
    /// Strict whitelist: 1..=6 unique lowers; templates can only mount as
    /// `tasks/...` checkouts and node layers only as `joint-work/<task>`.
    fn validate(&self) -> Result<()> {
        ensure!(clean(&self.path), "Invalid layer binding");
        ensure!(
            (1..=MAX_LOWERS).contains(&self.lowers.len()),
            "Invalid layer count"
        );
        let kind = if self.path.starts_with("tasks/") {
            1
        } else if self.path.starts_with("joint-work/") && self.path.matches('/').count() == 1 {
            2
        } else {
            bail!("Invalid layer binding")
        };
        let mut seen = BTreeSet::new();
        for lower in &self.lowers {
            ensure!(clean(lower), "Invalid layer binding");
            let parts: Vec<&str> = lower.split('/').collect();
            let valid = match parts.as_slice() {
                ["templates", key, oid, "tree"] => {
                    kind == 1 && valid_hex(key, 64) && (valid_hex(oid, 40) || valid_hex(oid, 64))
                }
                ["node", "layers", hash, "tree"] => kind == 2 && valid_hex(hash, 64),
                _ => false,
            };
            ensure!(valid, "Invalid layer binding");
            ensure!(seen.insert(lower.as_str()), "Duplicate layer lower");
        }
        Ok(())
    }
    fn paths(&self, root: &Path) -> Result<(PathBuf, Vec<PathBuf>, PathBuf)> {
        self.validate()?;
        let target = child(root, &self.path)?;
        let lowers = self
            .lowers
            .iter()
            .map(|lower| child(root, lower))
            .collect::<Result<Vec<_>>>()?;
        let state = child(root, &format!("node/views/{}", sha(&self.path)))?;
        Ok((target, lowers, state))
    }
    fn apply(&self, root: &Path, attach: bool) -> Result<()> {
        let (target, lowers, state) = self.paths(root)?;
        ensure!(target.is_dir(), "Missing layer");
        for lower in &lowers {
            ensure!(lower.is_dir(), "Missing layer");
        }
        let dev = CString::new("overlay")?;
        let dest = CString::new(target.to_str().context("Bad destination")?)?;
        if !attach {
            if mounted(&target)? {
                // No lazy detach: a live tool must prevent reuse of its upper.
                // SAFETY: dest is a validated and terminated pathname.
                checked(unsafe { libc::umount2(dest.as_ptr(), libc::UMOUNT_NOFOLLOW) })?;
            }
            return Ok(());
        }
        ensure!(!mounted(&target)?, "Already mounted");
        ensure!(
            state.join("upper").is_dir() && state.join("work").is_dir(),
            "Missing overlay state"
        );
        let mut pins = Vec::new();
        let mut pin = |p: &Path| -> Result<String> {
            let dir = fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(absolute(p)?)?;
            let name = format!("/proc/self/fd/{}", dir.as_raw_fd());
            pins.push(dir);
            Ok(name)
        };
        let mut lowerdirs = Vec::with_capacity(lowers.len());
        for lower in &lowers {
            lowerdirs.push(pin(lower)?);
        }
        let opts = CString::new(format!(
            "userxattr,redirect_dir=nofollow,metacopy=off,lowerdir={},upperdir={},workdir={}",
            lowerdirs.join(":"),
            pin(&state.join("upper"))?,
            pin(&state.join("work"))?
        ))?;
        let target_fd = CString::new(pin(&target)?)?;
        // SAFETY: all directories are pinned through mount(2); no flags or
        // option strings originate from a command supplied by a tool.
        checked(unsafe {
            libc::mount(
                dev.as_ptr(),
                target_fd.as_ptr(),
                dev.as_ptr(),
                libc::MS_NOSUID | libc::MS_NODEV,
                opts.as_ptr().cast(),
            )
        })?;
        ensure!(mounted(&target)?, "Mount target moved");
        drop(pins);
        Ok(())
    }
}
fn socket() -> Result<PathBuf> {
    Ok(std::env::var_os("WORKSPACE_VIEW_SOCKET")
        .context("Missing WORKSPACE_VIEW_SOCKET")?
        .into())
}
fn deadline(s: &UnixStream) -> Result<()> {
    let limit = Some(Duration::from_secs(10));
    s.set_read_timeout(limit)?;
    s.set_write_timeout(limit)?;
    Ok(())
}
fn namespace_identity() -> Result<String> {
    let ns = fs::read_link("/proc/self/ns/mnt")?;
    let ns = ns.to_str().context("Bad mount namespace")?;
    ensure!(
        ns.starts_with("mnt:[") && ns.ends_with(']') && ns.len() > 6,
        "Bad mount namespace"
    );
    let pid = std::process::id();
    Ok(format!("namespace {pid} {ns}"))
}
fn serve(root: &Path, s: &mut UnixStream) -> Result<String> {
    deadline(s)?;
    let mut peer = std::mem::MaybeUninit::<libc::ucred>::uninit();
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: SO_PEERCRED writes at most len bytes to the supplied buffer.
    unsafe {
        checked(libc::getsockopt(
            s.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            peer.as_mut_ptr().cast(),
            &mut len,
        ))?;
        ensure!(
            len as usize == std::mem::size_of::<libc::ucred>()
                && peer.assume_init().uid == libc::getuid(),
            "Invalid peer"
        )
    }
    let mut msg = String::new();
    BufReader::new(s.take(8192)).read_line(&mut msg)?;
    let raw: serde_json::Value = serde_json::from_str(&msg)?;
    if raw.as_str() == Some("namespace") {
        return namespace_identity();
    }
    let (prefix, v, on): (String, View, bool) = serde_json::from_value(raw)?;
    let root = if prefix.is_empty() {
        root.to_path_buf()
    } else {
        ensure!(
            std::env::var_os("TEST_XFS_ROOT").is_some()
                && prefix.starts_with(".tmp")
                && !prefix.trim_end_matches("/node").contains('/')
                && prefix.matches('/').count() <= 1,
            "Wrong scope"
        );
        child(root, &prefix)?
    };
    v.apply(&root, on)?;
    Ok("ok".to_owned())
}
pub fn views() -> Result<()> {
    let root = absolute(&std::env::current_dir()?)?;
    let path = socket()?;
    // SAFETY: invoked before any runtime/threads. Only this uid and gid are
    // mapped. No process ever receives a capability in the initial namespace.
    unsafe {
        let (uid, gid) = (libc::getuid(), libc::getgid());
        ensure!(uid != 0 && gid != 0, "Run the broker as the node account");
        checked(libc::unshare(libc::CLONE_NEWUSER))?;
        fs::write("/proc/self/setgroups", "deny")?;
        fs::write("/proc/self/uid_map", format!("{uid} {uid} 1\n"))?;
        fs::write("/proc/self/gid_map", format!("{gid} {gid} 1\n"))?;
        checked(libc::unshare(libc::CLONE_NEWNS))?;
        checked(libc::mount(
            std::ptr::null(),
            c"/".as_ptr(),
            std::ptr::null(),
            libc::MS_REC | libc::MS_PRIVATE,
            std::ptr::null(),
        ))?;
    }
    if path.try_exists()? {
        fs::remove_file(&path)?
    }
    let listener = UnixListener::bind(&path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    for conn in listener.incoming() {
        let mut s = conn?;
        let reply = match serve(&root, &mut s) {
            Ok(reply) => reply,
            Err(e) => format!("{e:#}"),
        };
        let _ = s.write_all(reply.as_bytes());
    }
    Ok(())
}
fn request(node: &Node, v: &View, on: bool) -> Result<()> {
    let mut s = UnixStream::connect(socket()?)?;
    deadline(&s)?;
    let mut prefix = Path::new("");
    if let Some(p) = std::env::var_os("TEST_XFS_ROOT") {
        prefix = node.root.strip_prefix(p)?;
    }
    writeln!(s, "{}", serde_json::to_string(&(prefix, v, on))?)?;
    let mut result = String::new();
    s.take(1024).read_to_string(&mut result)?;
    ensure!(result == "ok", "Layer {}: {}", v.path, result);
    ensure!(
        mounted(&child(&node.root, &v.path)?)? == on,
        "Wrong mount namespace"
    );
    Ok(())
}
fn relative(node: &Node, path: &Path) -> Result<String> {
    Ok(path
        .strip_prefix(&node.root)?
        .to_str()
        .context("Invalid path")?
        .to_owned())
}
// The kernel leaves an empty 000 work/work directory after unmount.
// Reclaim only the detached node-owned directory, never the live mount.
fn discard(state: &Path) -> Result<()> {
    let internal = child(state, "work/work")?;
    if internal.try_exists()? {
        ensure!(
            internal.symlink_metadata()?.is_dir(),
            "Unexpected overlay work path"
        );
        fs::set_permissions(&internal, fs::Permissions::from_mode(0o700))?;
    }
    fs::remove_dir_all(state)?;
    Ok(())
}
pub fn attach(node: &Node, path: &Path, source: &Path) -> Result<()> {
    attach_with(node, path, source, |_| Ok(()))
}

pub(crate) fn attach_with(
    node: &Node,
    path: &Path,
    source: &Path,
    seed: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    attach_chain_with(node, path, &[source.to_path_buf()], seed)
}

fn view_for(node: &Node, path: &Path, lowers: &[PathBuf]) -> Result<View> {
    ensure!(!lowers.is_empty(), "Missing layer chain");
    let v = View {
        path: relative(node, path)?,
        lowers: lowers
            .iter()
            .map(|lower| relative(node, lower))
            .collect::<Result<Vec<_>>>()?,
    };
    v.validate()?;
    Ok(v)
}
fn attach_view(
    node: &Node,
    path: &Path,
    v: View,
    seed: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    let (_, _, state) = v.paths(&node.root)?;
    ensure!(
        node.get(VIEWS, &v.path)?.is_none() && !mounted(path)?,
        "View already exists"
    );
    if state.try_exists()? {
        discard(&state)?;
    }
    let upper = state.join("upper");
    fs::create_dir_all(&upper)?;
    fs::create_dir(state.join("work"))?;
    for f in fs::read_dir(path)? {
        let entry = f?;
        ensure!(
            entry.file_name() == ".git" && entry.file_type()?.is_file(),
            "Unexpected mount content"
        );
        fs::copy(entry.path(), upper.join(".git"))?;
    }
    // Seed the private XFS upper before mounting. FICLONE cannot cross
    // the device boundary from XFS into an already mounted overlay.
    seed(&upper)?;
    node.put(VIEWS, &v.path, &serde_json::to_value(&v)?)?;
    request(node, &v, true)?;
    fresh::remember(node, &v);
    Ok(())
}
/// Attach an ordered lower chain (`lowers[0]` highest priority). Every layer
/// is validated by the whitelist before the mount request reaches the broker.
/// Author layer chains use `attach_chain_verified` after `ensure_chain` binds
/// and verifies them for the expected scope and logical root.
pub fn attach_chain_with(
    node: &Node,
    path: &Path,
    lowers: &[PathBuf],
    seed: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    let v = view_for(node, path, lowers)?;
    if v.lowers.iter().all(|l| l.starts_with("node/layers/")) {
        verify_chain_hot(node, lowers)?;
    }
    attach_view(node, path, v, seed)
}
/// Attach a layer chain whose seals were verified by `ensure_chain` at the
/// same stable point; only the descriptor binding is re-checked here.
pub(crate) fn attach_chain_verified(
    node: &Node,
    path: &Path,
    lowers: &[PathBuf],
    scope: &str,
    logical_root: &str,
    seed: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    let v = view_for(node, path, lowers)?;
    let (records, _) = chain_descriptors(node, lowers)?;
    expected_binding(&records, scope, logical_root)?;
    attach_view(node, path, v, seed)
}
pub fn detach(node: &Node, path: &Path) -> Result<()> {
    let key = relative(node, path)?;
    if let Some(raw) = node.get(VIEWS, &key)? {
        let v: View = serde_json::from_value(raw)?;
        ensure!(v.path == key, "View binding mismatch");
        let (_, _, state) = v.paths(&node.root)?;
        if mounted(path)? {
            // A busy mount fails here (EBUSY); the view record and its receipt
            // stay intact so the old mount and upper generation remain valid.
            request(node, &v, false)?;
        }
        fresh::forget(node, &key);
        node.delete(VIEWS, &key)?;
        discard(&state)?;
    } else {
        fresh::forget(node, &key);
        if path.is_dir() {
            ensure!(!mounted(path)?, "Unowned overlay")
        }
    }
    Ok(())
}
/// A layer is pinned when any view lists it in its ordered lowers or when any
/// active holder (pending adoption, compaction, recovery point) pins it.
pub fn pinned(node: &Node, path: &Path) -> Result<bool> {
    let (parent, tree) = if path.file_name().and_then(|v| v.to_str()) == Some("tree") {
        (
            path.parent().context("No layer")?.to_path_buf(),
            relative(node, path)?,
        )
    } else {
        (path.to_path_buf(), relative(node, &path.join("tree"))?)
    };
    let id = parent
        .file_name()
        .and_then(|v| v.to_str())
        .unwrap_or_default();
    for (_, v) in node.list(VIEWS)? {
        if v["lowers"]
            .as_array()
            .is_some_and(|lowers| lowers.iter().any(|l| l.as_str() == Some(tree.as_str())))
        {
            return Ok(true);
        }
    }
    for (_, pin) in node.list(PINS)? {
        let layer = pin["layer"].as_str().unwrap_or_default();
        let pinned_path = pin["path"].as_str().unwrap_or_default();
        if (!id.is_empty() && layer == id)
            || (!tree.is_empty() && (pinned_path == tree || layer == tree))
        {
            return Ok(true);
        }
    }
    Ok(false)
}
fn layer_identity(node: &Node, tree: &Path) -> Result<(String, PathBuf)> {
    let tree = if tree.is_absolute() {
        tree.to_path_buf()
    } else {
        node.root.join(tree)
    };
    let parent = tree.parent().context("No layer")?.to_path_buf();
    let id = parent
        .file_name()
        .and_then(|v| v.to_str())
        .context("Invalid layer")?
        .to_owned();
    ensure!(
        valid_hex(&id, 64)
            && tree.file_name().and_then(|v| v.to_str()) == Some("tree")
            && relative(node, &parent)? == format!("node/layers/{id}"),
        "Invalid layer path"
    );
    Ok((id, parent))
}
fn descriptor(node: &Node, id: &str) -> Result<Option<LayerDescriptor>> {
    node.get("joint.layer_meta", id)?
        .map(serde_json::from_value)
        .transpose()
        .map_err(Into::into)
}
fn expected_seal(node: &Node, id: &str) -> Result<String> {
    node.get("joint.layer", id)?
        .and_then(|v| v.as_str().map(str::to_owned))
        .context("Missing layer seal")
}
fn verify_base(
    node: &Node,
    descriptor: &LayerDescriptor,
    parent: &Path,
    expected: &str,
) -> Result<()> {
    ensure!(
        crate::storage::seal::signature(node, parent, &descriptor.id)? == expected,
        "Layer seal changed"
    );
    Ok(())
}
fn verify_descriptor(
    node: &Node,
    descriptor: &LayerDescriptor,
    parent: &Path,
    expected: &str,
) -> Result<()> {
    ensure!(descriptor.seal == expected, "Layer descriptor changed");
    match descriptor.kind.as_str() {
        "base" => verify_base(node, descriptor, parent, expected),
        "delta" => crate::storage::seal::verify_delta_seal(node, parent, &descriptor.id, expected),
        _ => bail!("Unknown layer kind"),
    }
}
/// Full verification of a single layer tree (descriptor + seal).
#[allow(dead_code)]
pub fn verify_layer(node: &Node, tree: &Path) -> Result<()> {
    let (id, parent) = layer_identity(node, tree)?;
    let expected = expected_seal(node, &id)?;
    match descriptor(node, &id)? {
        Some(descriptor) => {
            ensure!(
                descriptor.id == id && descriptor.seal == expected,
                "Layer descriptor changed"
            );
            verify_descriptor(node, &descriptor, &parent, &expected)
        }
        None => {
            ensure!(
                crate::storage::seal::signature(node, &parent, &id)? == expected,
                "Layer seal changed"
            );
            Ok(())
        }
    }
}
fn chain_descriptors(
    node: &Node,
    lowers: &[PathBuf],
) -> Result<(Vec<LayerDescriptor>, Vec<PathBuf>)> {
    ensure!(
        (1..=MAX_LOWERS).contains(&lowers.len()),
        "Invalid layer chain"
    );
    let mut seen = BTreeSet::new();
    let mut records = Vec::new();
    let mut parents = Vec::new();
    for tree in lowers {
        let (id, parent) = layer_identity(node, tree)?;
        ensure!(seen.insert(id.clone()), "Duplicate layer lower");
        let descriptor: LayerDescriptor =
            descriptor(node, &id)?.context("Missing layer descriptor")?;
        ensure!(descriptor.id == id, "Layer descriptor mismatch");
        records.push(descriptor);
        parents.push(parent);
    }
    // Ordered lineage: highest priority first, ending in a base layer of the
    // same authorization scope, at most four deltas deep.
    ensure!(records.len() - 1 <= MAX_DELTAS, "Chain depth exceeded");
    let base = records.last().context("Empty layer chain")?;
    ensure!(
        base.kind == "base" && base.parent_root.is_empty(),
        "Chain does not end in a base layer"
    );
    ensure!(!base.scope_key.is_empty(), "Missing layer scope");
    for (index, record) in records.iter().enumerate() {
        ensure!(record.scope_key == base.scope_key, "Layer scope mismatch");
        ensure!(!record.logical_root.is_empty(), "Missing layer root");
        if index + 1 == records.len() {
            ensure!(
                record.kind == "base" && record.parent_root.is_empty(),
                "Invalid base layer"
            );
        } else {
            ensure!(record.kind == "delta", "Delta missing below base");
            ensure!(
                record.parent_root == records[index + 1].logical_root,
                "Layer parent mismatch"
            );
        }
    }
    Ok((records, parents))
}
fn expected_binding(records: &[LayerDescriptor], scope: &str, logical_root: &str) -> Result<()> {
    ensure!(
        !scope.is_empty() && !logical_root.is_empty(),
        "Missing expected layer binding"
    );
    let top = records.first().context("Empty layer chain")?;
    ensure!(top.scope_key == scope, "Layer scope mismatch");
    ensure!(top.logical_root == logical_root, "Layer root mismatch");
    Ok(())
}
fn verify_records(node: &Node, records: &[LayerDescriptor], parents: &[PathBuf]) -> Result<()> {
    for (record, parent) in records.iter().zip(parents) {
        let expected = expected_seal(node, &record.id)?;
        ensure!(record.seal == expected, "Layer seal changed");
        verify_descriptor(node, record, parent, &expected)?;
    }
    Ok(())
}
fn verify_chain_bound(
    node: &Node,
    lowers: &[PathBuf],
    expected: Option<(&str, &str)>,
) -> Result<()> {
    let (records, parents) = chain_descriptors(node, lowers)?;
    if let Some((scope, logical_root)) = expected {
        expected_binding(&records, scope, logical_root)?;
    }
    verify_records(node, &records, &parents)
}
/// Full chain verification: every descriptor, ordering, seal and every entry
/// of every layer (base layers are fully re-walked). Used by recovery, audits
/// and callers that have no expected view binding.
pub fn verify_chain(node: &Node, lowers: &[PathBuf]) -> Result<()> {
    verify_chain_bound(node, lowers, None)
}
/// Full physical chain verification bound to the expected authorization scope
/// and logical root, so a valid chain for another scope/root is never accepted.
pub fn verify_chain_for(
    node: &Node,
    lowers: &[PathBuf],
    scope: &str,
    logical_root: &str,
) -> Result<()> {
    verify_chain_bound(node, lowers, Some((scope, logical_root)))
}
/// Hot-path entry point. Owner write bits remain on published base layers, so
/// this keeps the same real physical seal verification as `verify_chain`.
pub fn verify_chain_hot(node: &Node, lowers: &[PathBuf]) -> Result<()> {
    verify_chain_bound(node, lowers, None)
}
/// Ordered lowers configured for the mounted view at `path`.
pub fn view_lowers(node: &Node, path: &Path) -> Result<Vec<String>> {
    let key = relative(node, path)?;
    let view: View = serde_json::from_value(node.get(VIEWS, &key)?.context("Missing view")?)?;
    ensure!(view.path == key, "View binding mismatch");
    view.validate()?;
    Ok(view.lowers)
}
/// Real kernel overlay mount check for a task/author view path.
pub(crate) fn mounted_at(path: &Path) -> Result<bool> {
    match mounted(path) {
        Ok(value) => Ok(value),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}
fn layer_view_lowers(node: &Node, path: &Path) -> Result<Vec<PathBuf>> {
    let key = relative(node, path)?;
    let view: View = serde_json::from_value(node.get(VIEWS, &key)?.context("Missing view")?)?;
    ensure!(view.path == key, "View binding mismatch");
    view.validate()?;
    ensure!(
        view.lowers.iter().all(|l| l.starts_with("node/layers/")),
        "Author mount is not a layer chain"
    );
    view.lowers
        .iter()
        .map(|lower| child(&node.root, lower))
        .collect()
}
/// Prove a persisted author view is a real mounted layer chain bound to the
/// expected scope and logical root, verifying every seal once.
pub(crate) fn verify_mounted_chain(
    node: &Node,
    path: &Path,
    scope: &str,
    logical_root: &str,
) -> Result<Vec<PathBuf>> {
    let lowers = layer_view_lowers(node, path)?;
    verify_chain_for(node, &lowers, scope, logical_root)?;
    ensure!(mounted_at(path)?, "Author view is not mounted");
    Ok(lowers)
}
/// Re-check the mount and descriptor binding after an already verified chain
/// lost its in-process receipt, without repeating the physical base walk.
pub(crate) fn ensure_mounted_binding(
    node: &Node,
    path: &Path,
    lowers: &[PathBuf],
    scope: &str,
    logical_root: &str,
) -> Result<()> {
    let recorded = layer_view_lowers(node, path)?;
    ensure!(recorded.as_slice() == lowers, "Author mount changed");
    let (records, _) = chain_descriptors(node, lowers)?;
    expected_binding(&records, scope, logical_root)?;
    ensure!(mounted_at(path)?, "Author view is not mounted");
    Ok(())
}
pub fn recover(node: &Node) -> Result<()> {
    let mut pending = Vec::new();
    let mut checked = BTreeSet::new();
    for (key, raw) in node.list(VIEWS)? {
        let v: View = serde_json::from_value(raw)?;
        ensure!(key == v.path, "View key mismatch");
        let (path, lowers, _) = v.paths(&node.root)?;
        let templates = v.lowers.iter().all(|l| l.starts_with("templates/"));
        let layers = v.lowers.iter().all(|l| l.starts_with("node/layers/"));
        ensure!(templates || layers, "Mixed layer chain");
        if checked.insert(v.lowers.clone()) {
            if templates {
                for lower in &lowers {
                    crate::storage::seal::verify(
                        node,
                        lower.parent().context("Missing template")?,
                    )?;
                }
            } else {
                // Full verification of every lower before trusting the view.
                verify_chain(node, &lowers)?;
            }
        }
        if !mounted(&path)? {
            pending.push(v);
        }
    }
    // A restarted broker loses its mount namespace. Rebuild every missing
    // view from the persisted ordered chain; an empty mount target is never
    // interpreted as "everything was deleted".
    for v in pending {
        request(node, &v, true)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_task_and_traversal_mounts() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let layer = format!("node/layers/{}/tree", "a".repeat(64));
        let template = format!("templates/{}/40{}/tree", "a".repeat(64), "b".repeat(38));
        for path in [
            "node",
            "joint-work/../x",
            "joint-work/a/b",
            "tasks/a",
            "joint-work/a,b",
            "joint-work/a/.git",
            "joint-work/a:b",
            "joint-work/a\\b",
            "joint-work/a\nb",
        ] {
            assert!(View {
                path: path.into(),
                lowers: vec![layer.clone()]
            }
            .paths(dir.path())
            .is_err());
        }
        // Cross-kind and cross-task lower bindings are rejected.
        for (path, lowers) in [
            ("joint-work/a", vec![template.clone()]),
            ("tasks/a", vec![layer.clone()]),
            ("tasks/a", vec!["tasks/b/x".into()]),
            ("joint-work/a", vec![layer.clone(), layer.clone()]),
            ("joint-work/a", vec!["node/layers/../tree".into()]),
            (
                "joint-work/a",
                vec![format!("node/layers/{}/tree", "a".repeat(63))],
            ),
            (
                "joint-work/a",
                vec![format!("node/layers/{}/tree:", "a".repeat(64))],
            ),
            ("joint-work/a", vec![layer.clone(); 7]),
            ("joint-work/a", vec![]),
        ] {
            assert!(
                View {
                    path: path.into(),
                    lowers
                }
                .paths(dir.path())
                .is_err(),
                "{path}"
            );
        }
        // Valid multi-lower chains resolve to ordered absolute paths.
        let chain = vec![
            format!("node/layers/{}/tree", "b".repeat(64)),
            format!("node/layers/{}/tree", "a".repeat(64)),
        ];
        let (target, lowers, _) = View {
            path: "joint-work/a".into(),
            lowers: chain.clone(),
        }
        .paths(dir.path())?;
        assert!(target.ends_with("joint-work/a"));
        assert!(lowers[0].ends_with(&chain[0]) && lowers[1].ends_with(&chain[1]));
        let (_, lowers, _) = View {
            path: "tasks/a/shop".into(),
            lowers: vec![template],
        }
        .paths(dir.path())?;
        assert_eq!(lowers.len(), 1);
        Ok(())
    }
}
