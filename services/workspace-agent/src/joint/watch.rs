//! Linux change journal for the private tool view. An invalid watch, lost
//! event, directory replacement or kernel watch limit forces a physical scan.
//! Final checkpoints always walk the tree independently of this optimization.
use super::*;
use parking_lot::Mutex;
use std::{
    ffi::CString,
    io::{ErrorKind, Read},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::ffi::OsStrExt,
    },
    time::Instant,
};

#[derive(Default)]
pub(super) struct Watches(Mutex<Map<String, Watcher>>);
struct Watcher {
    events: fs::File,
    dirs: Map<i32, PathBuf>,
    known: Inventory,
    last: Instant,
}

pub(super) fn forget(node: &Node, task: &str) {
    node.checks.watches.0.lock().remove(task);
}

impl Watcher {
    fn start(root: &Path) -> Result<Self> {
        // SAFETY: this process exclusively owns the returned descriptor.
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        ensure!(fd >= 0, "No change journal available");
        let events = unsafe { fs::File::from_raw_fd(fd) };
        let mut dirs = Map::new();
        for entry in walkdir::WalkDir::new(root).follow_links(false) {
            let entry = entry?;
            if !entry.file_type().is_dir() {
                continue;
            }
            let path = entry.path();
            let target = CString::new(path.as_os_str().as_bytes())?;
            let flags = libc::IN_ONLYDIR
                | libc::IN_DONT_FOLLOW
                | libc::IN_CREATE
                | libc::IN_DELETE
                | libc::IN_MOVE_SELF
                | libc::IN_DELETE_SELF
                | libc::IN_MODIFY
                | libc::IN_CLOSE_WRITE
                | libc::IN_MOVED_FROM
                | libc::IN_MOVED_TO
                | libc::IN_ATTRIB;
            // SAFETY: the file and nul-terminated directory name remain live.
            let wd = unsafe { libc::inotify_add_watch(events.as_raw_fd(), target.as_ptr(), flags) };
            ensure!(
                wd >= 0
                    && dirs
                        .insert(wd, path.strip_prefix(root)?.to_owned())
                        .is_none(),
                "Incomplete journal"
            );
        }
        ensure!(!dirs.is_empty(), "Missing watched root");
        Ok(Self {
            events,
            dirs,
            known: Inventory::new(),
            last: Instant::now(),
        })
    }
    fn dirty(&mut self) -> Result<Set<String>> {
        let mut names = Set::new();
        let mut bytes = [0u8; 16384];
        for _ in 0..128 {
            let count = match self.events.read(&mut bytes) {
                Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(names),
                result => result?,
            };
            let mut raw = &bytes[..count];
            while !raw.is_empty() {
                // Linux inotify_event has four native-endian 32-bit header
                // fields followed by the padded, nul-terminated filename.
                let header = raw.get(..16).context("Truncated journal")?;
                let id = i32::from_ne_bytes(header[..4].try_into()?);
                let mask = u32::from_ne_bytes(header[4..8].try_into()?);
                let len = u32::from_ne_bytes(header[12..16].try_into()?) as usize;
                ensure!(
                    len > 0
                        && mask
                            & (libc::IN_ISDIR
                                | libc::IN_IGNORED
                                | libc::IN_Q_OVERFLOW
                                | libc::IN_UNMOUNT)
                            == 0,
                    "Journal invalidated"
                );
                let name = raw
                    .get(16..16 + len)
                    .context("Invalid journal record")?
                    .split(|v| *v == 0)
                    .next()
                    .unwrap_or_default();
                let path = self
                    .dirs
                    .get(&id)
                    .context("Unknown journal directory")?
                    .join(std::str::from_utf8(name)?);
                let key = path.to_str().context("Invalid journal path")?;
                trees::check(key)?;
                names.insert(key.to_owned());
                raw = &raw[16 + len..];
            }
        }
        bail!("Journal busy")
    }

    fn refresh(
        &mut self,
        node: &Node,
        a: &Author,
        root: &Path,
        before: Option<&Inventory>,
    ) -> Result<()> {
        let names = self.dirty()?;
        let mut budget = 0;
        for name in names {
            let path = child(root, &name)?;
            if !path.try_exists()? {
                self.known.remove(&name);
                continue;
            }
            let meta = path.symlink_metadata()?;
            trees::safe(&meta)?;
            let blob = Blob(trees::fingerprint(&path, &meta)?, trees::mode(&meta));
            if before.is_some_and(|rows| rows.get(&name) != Some(&blob)) {
                budget += meta.len();
                ensure!(
                    budget <= 32 << 20 && meta.len() <= MAX_WRITE as u64,
                    "Tool write limit exceeded"
                );
                ensure!(
                    trees::read_blob(node, &a.id, root, &name)?.as_ref() == Some(&blob),
                    "Unstable tool output"
                );
            }
            self.known.insert(name, blob);
        }
        ensure!(self.dirty()?.is_empty(), "Concurrent journal edits");
        self.last = Instant::now();
        Ok(())
    }
}

pub(super) fn inventory(node: &Node, a: &Author, before: Option<&Inventory>) -> Result<Inventory> {
    let store = &node.checks.watches.0;
    let root = a.work(node)?;
    let current = store.lock().remove(&a.id);
    let watcher = if let Some(mut w) = current {
        if w.refresh(node, a, &root, before).is_err() {
            return trees::full_scan(node, a, before);
        }
        w
    } else {
        let Ok(mut w) = Watcher::start(&root) else {
            return trees::full_scan(node, a, before);
        };
        // Install the journal first. A new, still untouched mount exposes
        // exactly the signed, sanitised layer. Its private view has no edits.
        // Never infer tool outputs or final checkpoints from this shortcut.
        let layer = child(&node.root, &format!("node/layers/{}/tree", a.base))?;
        w.known = if before.is_none()
            && a.document.is_none()
            && a.view.is_empty()
            && node.strategy == "xfs_reflink"
            && crate::overlay::untouched(node, &root, &layer)
        {
            crate::overlay::verify_layer(node, &layer)?;
            let base = sessions::anchor(node, a)?;
            ensure!(
                crate::overlay::untouched(node, &root, &layer),
                "Concurrent copy-up"
            );
            (*base).clone()
        } else {
            trees::full_scan(node, a, before)?
        };
        if !w.dirty().is_ok_and(|s| s.is_empty()) {
            return trees::full_scan(node, a, before);
        }
        w
    };
    let result = watcher.known.clone();
    let mut cache = store.lock();
    if cache.len() >= 8 {
        if let Some(key) = cache
            .iter()
            .min_by_key(|(_, entry)| entry.last)
            .map(|(id, _)| id.clone())
        {
            cache.remove(&key);
        }
    }
    cache.insert(a.id.clone(), watcher);
    Ok(result)
}
