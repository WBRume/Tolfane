//! Build the first private object tree off to the side. The sole atomic
//! directory move replaces thousands of individual publications. No checkout
//! or other task supplies a writable alias for any of these files.
use super::*;
use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};

pub(in crate::disk) struct Initial {
    root: PathBuf,
    pub(super) writer: parking_lot::Mutex<pack::Writer>,
    seen: parking_lot::Mutex<BTreeSet<String>>,
}

impl Initial {
    pub(in crate::disk) fn seed(
        &self,
        t: &Task,
        frozen: &pack::Frozen,
        sizes: &BTreeMap<String, u64>,
    ) -> Result<bool> {
        self.writer.lock().seed(&self.root, t, frozen, sizes)
    }
    fn reserve(&self, hash: &blobs::Hashes) -> Result<Option<PathBuf>> {
        blobs::check_hash(&hash.raw)?;
        if !self.seen.lock().insert(hash.raw.clone()) {
            return Ok(None);
        }
        self.path(&hash.raw).map(Some)
    }
    pub(super) fn path(&self, key: &str) -> Result<PathBuf> {
        blobs::check_hash(key)?;
        child(&self.root, &format!("{}/{key}", &key[..2]))
    }
    pub(super) fn place(&self, file: NamedTempFile, hash: &blobs::Hashes) -> Result<()> {
        if let Some(path) = self.reserve(hash)? {
            fs::create_dir_all(path.parent().context("missing shard")?)?;
            file.as_file().sync_all()?;
            file.persist_noclobber(path)?;
        }
        Ok(())
    }
    fn write(&self, bytes: &[u8], hash: &blobs::Hashes) -> Result<()> {
        if self.seen.lock().insert(hash.raw.clone()) {
            self.writer.lock().append(&hash.raw, bytes)?;
        }
        Ok(())
    }
    pub(super) fn seal(&self, t: &Task) -> Result<()> {
        self.writer.lock().seal(&self.root, t)?;
        // The data file, loose blobs and SQLite transaction have each
        // synced their own file descriptor. Persist only this task's
        // directory entries, even if other tasks are writing to the volume.
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                fs::File::open(absolute(&entry.path())?)?.sync_all()?;
            }
        }
        for path in [&self.root, self.root.parent().context("missing staging")?] {
            fs::File::open(path)?.sync_all()?;
        }
        Ok(())
    }
    pub(super) fn publish(&self, t: &Task) -> Result<()> {
        use std::ffi::CString;
        let from = CString::new(absolute(&self.root)?.as_os_str().as_bytes())?;
        let to = CString::new(blobs::private_root(t)?.as_os_str().as_bytes())?;
        // SAFETY: both absolute names outlive this syscall. A concurrently
        // appeared directory, even an empty one, is never replaced.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                libc::AT_FDCWD,
                from.as_ptr(),
                libc::AT_FDCWD,
                to.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error().into());
        }
        // Both sides of renameat2 must be durable before the manifest.
        let dest = blobs::private_root(t)?;
        fs::File::open(self.root.parent().context("missing staging")?)?.sync_all()?;
        for parent in dest.ancestors().skip(1) {
            fs::File::open(absolute(parent)?)?.sync_all()?;
            if parent == t.node.root {
                break;
            }
        }
        *t.node.last_pack.lock() = Some(t.id.to_owned());
        Ok(())
    }
}
impl Batch {
    pub(in crate::disk) fn builder(&self) -> Option<std::sync::Arc<Initial>> {
        self.initial.clone()
    }
    pub(in crate::disk) fn start_initial(&mut self, t: &Task) -> Result<()> {
        let Some(volume) = &self.volume else {
            return Ok(());
        };
        if !matches!(self.store, Store::Private) || blobs::private_root(t)?.try_exists()? {
            return Ok(());
        }
        let dest = blobs::private_root(t)?;
        let parent = dest.parent().context("No private store")?;
        fs::create_dir_all(parent)?;
        ensure!(
            volume.metadata()?.dev() == parent.metadata()?.dev(),
            "cross-device object store"
        );
        let root = child(&self.staging, "initial")?;
        fs::create_dir(&root)?;
        self.initial = Some(std::sync::Arc::new(Initial {
            writer: parking_lot::Mutex::new(pack::Writer::new(&root)?),
            root,
            seen: Default::default(),
        }));
        Ok(())
    }
    pub(in crate::disk) fn small(
        &self,
        mut file: &fs::File,
        len: u64,
    ) -> Result<(Option<NamedTempFile>, blobs::Hashes)> {
        if self.initial.is_some() || self.delta.is_some() {
            // A worker holds at most one small payload. If a writer fails,
            // the entire batch is dropped, including any duplicate reservations.
            ensure!(len <= pack::LIMIT, "object too large");
            let mut bytes = vec![0; len as usize];
            file.read_exact(&mut bytes)?;
            ensure!(file.read(&mut [0])? == 0, "file grew during capture");
            let hash = blobs::small_hash(&bytes)?;
            if let Some(tree) = &self.initial {
                tree.write(&bytes, &hash)?;
            } else if let Some(delta) = &self.delta {
                delta.stage(&hash.raw, &bytes)?;
            }
            Ok((None, hash))
        } else {
            let mut tmp = NamedTempFile::new_in(&self.staging)?;
            let hash = blobs::process(file, &mut tmp, "", pack::LIMIT)?;
            Ok((Some(tmp), hash))
        }
    }
}
