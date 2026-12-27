//! Build the first private object tree off to the side. The sole atomic
//! directory move replaces thousands of individual publications. No checkout
//! or other task supplies a writable alias for any of these files.
use super::*;
use std::os::unix::{
    ffi::OsStrExt,
    fs::{MetadataExt, OpenOptionsExt},
};

pub(super) struct Initial {
    root: PathBuf,
    seen: parking_lot::Mutex<BTreeSet<String>>,
}

impl Initial {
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
            file.persist_noclobber(path)?;
        }
        Ok(())
    }
    fn write(&self, bytes: &[u8], hash: &blobs::Hashes) -> Result<()> {
        if let Some(path) = self.reserve(hash)? {
            let mut out = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(path)?;
            std::io::Write::write_all(&mut out, bytes)?;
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
        Ok(())
    }
}
impl Batch {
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
        for i in 0..256 {
            fs::create_dir(root.join(format!("{i:02x}")))?;
        }
        self.initial = Some(Initial {
            root,
            seen: Default::default(),
        });
        Ok(())
    }
    pub(in crate::disk) fn small(
        &self,
        file: &fs::File,
    ) -> Result<(Option<NamedTempFile>, blobs::Hashes)> {
        if let Some(tree) = &self.initial {
            // A worker holds at most one small payload. If a writer fails,
            // the entire batch is dropped, including any duplicate reservations.
            let mut bytes = Vec::new();
            let hash = blobs::process(file, &mut bytes, "", 65536)?;
            tree.write(&bytes, &hash)?;
            Ok((None, hash))
        } else {
            let mut tmp = NamedTempFile::new_in(&self.staging)?;
            let hash = blobs::process(file, &mut tmp, "", 65536)?;
            Ok((Some(tmp), hash))
        }
    }
}
