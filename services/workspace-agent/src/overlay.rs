//! The two network services only join this mount namespace. The broker runs
//! without host capabilities or a network listener. Its protocol cannot select
//! a device, flags, upper directory, mount point outside the task or filesystem.
use crate::Node;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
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
pub(crate) use fresh::{author_upper, untouched, Fresh};

const VIEWS: &str = "overlay";
#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct View {
    path: String,
    lower: String,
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
impl View {
    fn paths(&self, root: &Path) -> Result<(PathBuf, PathBuf, PathBuf)> {
        let valid = |s: &str| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
        let parts: Vec<_> = self.lower.split('/').collect();
        let parts_ok = match parts.as_slice() {
            ["templates", key, oid, "tree"] => {
                self.path.starts_with("tasks/")
                    && valid(key)
                    && matches!(oid.len(), 40 | 64)
                    && oid.bytes().all(|b| b.is_ascii_hexdigit())
            }
            ["node", "layers", hash, "tree"] => {
                self.path.starts_with("joint-work/")
                    && self.path.matches('/').count() == 1
                    && valid(hash)
            }
            _ => false,
        };
        ensure!(
            parts_ok
                && !self.path.contains([':', ',', '\\', '\n'])
                && !self
                    .path
                    .split('/')
                    .any(|s| s.is_empty() || s.starts_with('.')),
            "Invalid layer binding"
        );
        Ok((
            child(root, &self.path)?,
            child(root, &self.lower)?,
            child(root, &format!("node/views/{}", sha(&self.path)))?,
        ))
    }
    fn apply(&self, root: &Path, attach: bool) -> Result<()> {
        let (target, base, state) = self.paths(root)?;
        ensure!(target.is_dir() && base.is_dir(), "Missing layer");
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
        let opts = CString::new(format!(
            "userxattr,redirect_dir=nofollow,metacopy=off,lowerdir={},upperdir={},workdir={}",
            pin(&base)?,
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
fn serve(root: &Path, s: &mut UnixStream) -> Result<()> {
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
    let (prefix, v, on): (String, View, bool) = serde_json::from_str(&msg)?;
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
    v.apply(&root, on)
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
            Ok(()) => "ok".to_owned(),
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
    let v = View {
        path: relative(node, path)?,
        lower: relative(node, source)?,
    };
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
pub fn detach(node: &Node, path: &Path) -> Result<()> {
    let key = relative(node, path)?;
    fresh::forget(node, &key);
    if let Some(raw) = node.get(VIEWS, &key)? {
        let v: View = serde_json::from_value(raw)?;
        ensure!(v.path == key, "View binding mismatch");
        let (_, _, state) = v.paths(&node.root)?;
        if mounted(path)? {
            request(node, &v, false)?;
        }
        node.delete(VIEWS, &key)?;
        discard(&state)?;
    } else if path.is_dir() {
        ensure!(!mounted(path)?, "Unowned overlay")
    }
    Ok(())
}
pub fn pinned(node: &Node, path: &Path) -> Result<bool> {
    let lower = relative(node, &path.join("tree"))?;
    Ok(node.list(VIEWS)?.iter().any(|(_, v)| v["lower"] == lower))
}
pub fn verify_layer(node: &Node, tree: &Path) -> Result<()> {
    let parent = tree.parent().context("No layer")?;
    let hash = parent
        .file_name()
        .and_then(|v| v.to_str())
        .context("Invalid layer")?;
    let signature = crate::storage::seal::signature(node, parent, hash)?;
    ensure!(
        node.get("joint.layer", hash)?
            .as_ref()
            .and_then(serde_json::Value::as_str)
            == Some(signature.as_str()),
        "Layer seal changed"
    );
    Ok(())
}
pub fn recover(node: &Node) -> Result<()> {
    let mut pending = Vec::new();
    let mut checked = std::collections::BTreeSet::new();
    for (key, raw) in node.list(VIEWS)? {
        let v: View = serde_json::from_value(raw)?;
        let (path, lower, _) = v.paths(&node.root)?;
        if checked.insert(v.lower.clone()) {
            if v.lower.starts_with("templates/") {
                crate::storage::seal::verify(node, lower.parent().context("Missing template")?)?;
            } else {
                verify_layer(node, &lower)?;
            }
        }
        ensure!(key == v.path, "View key mismatch");
        if !mounted(&path)? {
            pending.push(v);
        }
    }
    for v in pending {
        request(node, &v, true)?;
    }
    Ok(())
}

#[test]
fn rejects_non_task_and_traversal_mounts() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let layer = format!("node/layers/{}/tree", "a".repeat(64));
    for path in [
        "node",
        "joint-work/../x",
        "tasks/a",
        "joint-work/a,b",
        "joint-work/a/.git",
    ] {
        assert!(View {
            path: path.into(),
            lower: layer.clone()
        }
        .paths(dir.path())
        .is_err());
    }
    assert!(View {
        path: "joint-work/a".into(),
        lower: "tasks/b".into()
    }
    .paths(dir.path())
    .is_err());
    Ok(())
}
