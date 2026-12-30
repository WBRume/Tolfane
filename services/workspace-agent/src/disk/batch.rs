//! Immutable objects are staged under the task lock. No manifest or stat
//! cache may refer to staged names. A crash leaves at most unreferenced blobs
//! and a staging directory reclaimed by the next scan or archive.
use super::*;
#[cfg(target_os = "linux")]
pub(super) mod initial;
use std::io;
use tempfile::{NamedTempFile, TempPath};

#[derive(Clone, Copy)]
pub enum Store {
    Private,
    Public,
}

pub struct Batch {
    store: Store,
    staging: PathBuf,
    pending: BTreeMap<String, (TempPath, u64)>,
    shards: BTreeSet<PathBuf>,
    #[cfg(target_os = "linux")]
    volume: Option<fs::File>,
    #[cfg(target_os = "linux")]
    initial: Option<std::sync::Arc<initial::Initial>>,
    #[cfg(target_os = "linux")]
    delta: Option<pack::delta::Delta>,
}

impl Batch {
    pub fn new(t: &Task, store: Store) -> Result<Self> {
        let staging = child(&t.snapshots()?, &format!("pending/{}", t.id))?;
        remove(&staging)?;
        fs::create_dir_all(&staging)?;
        // Keep the descriptor across writes so syncfs also reports delayed
        // writeback errors encountered while filling this transaction.
        #[cfg(target_os = "linux")]
        let volume = (t.node.strategy == "xfs_reflink")
            .then(|| fs::File::open(&staging))
            .transpose()?;
        #[cfg(target_os = "linux")]
        let delta = if volume.is_some()
            && matches!(store, Store::Private)
            && child(&blobs::private_root(t)?, "initial.sqlite3")?.try_exists()?
        {
            Some(pack::delta::Delta::new(&staging))
        } else {
            None
        };
        Ok(Self {
            #[cfg(target_os = "linux")]
            delta,
            store,
            staging,
            pending: BTreeMap::new(),
            shards: BTreeSet::new(),
            #[cfg(target_os = "linux")]
            volume,
            #[cfg(target_os = "linux")]
            initial: None,
        })
    }
    #[cfg(target_os = "linux")]
    pub(super) fn index_delta(&mut self, t: &Task) -> Result<()> {
        if let Some(delta) = &mut self.delta {
            delta.index(t)?;
        }
        Ok(())
    }
    pub fn capture(&mut self, t: &Task, path: &Path) -> Result<blobs::Hashes> {
        let mut tmp = NamedTempFile::new_in(&self.staging)?;
        let hash = blobs::copy(t, path, &mut tmp, "")?;
        self.stage(t, tmp, hash)
    }
    pub fn ingest(&mut self, t: &Task, data: impl Read) -> Result<blobs::Hashes> {
        let mut tmp = NamedTempFile::new_in(&self.staging)?;
        let hash = blobs::process(data, &mut tmp, "", blobs::MAX)?;
        self.stage(t, tmp, hash)
    }
    fn destination(&self, t: &Task, digest: &str) -> Result<PathBuf> {
        match self.store {
            Store::Private => blobs::loose(t, digest),
            Store::Public => binary::object(t.node, t.id, digest),
        }
    }
    // Git reads its index before the rest of the cut can be staged.
    pub fn staged(&self, t: &Task, digest: &str) -> Result<PathBuf> {
        #[cfg(target_os = "linux")]
        if let Some(tree) = &self.initial {
            return tree.path(digest);
        }
        match self.pending.get(digest) {
            Some((path, _)) => absolute(path),
            None if matches!(self.store, Store::Private) => blobs::private(t, digest),
            None => self.destination(t, digest),
        }
    }
    pub(super) fn stage(
        &mut self,
        t: &Task,
        tmp: NamedTempFile,
        hash: blobs::Hashes,
    ) -> Result<blobs::Hashes> {
        #[cfg(target_os = "linux")]
        if let Some(tree) = &self.initial {
            tree.place(tmp, &hash)?;
            return Ok(hash);
        }
        if self.pending.contains_key(&hash.raw) {
            return Ok(hash);
        }
        let dest = self.destination(t, &hash.raw)?;
        let shard = dest.parent().context("object parent")?;
        if self.shards.insert(shard.to_owned()) {
            fs::create_dir_all(shard)?;
            #[cfg(target_os = "linux")]
            if let Some(volume) = &self.volume {
                use std::os::unix::fs::MetadataExt;
                ensure!(
                    volume.metadata()?.dev() == shard.metadata()?.dev(),
                    "cross-device object store"
                );
            }
        }
        match dest.symlink_metadata() {
            Ok(m) => {
                ensure!(
                    m.is_file() && !link(&m) && m.len() == hash.size,
                    "invalid existing object"
                );
                return Ok(hash);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
        #[cfg(target_os = "linux")]
        let sync_file = self.volume.is_none() || self.delta.is_some();
        #[cfg(not(target_os = "linux"))]
        let sync_file = true;
        if sync_file {
            tmp.as_file().sync_all()?;
        }
        // Close each file immediately. Large trees must not consume one
        // file descriptor per dirty entry.
        self.pending
            .insert(hash.raw.clone(), (tmp.into_temp_path(), hash.size));
        Ok(hash)
    }
    pub fn finish(mut self, t: &Task) -> Result<()> {
        t.check()?;
        #[cfg(target_os = "linux")]
        if let Some(tree) = &self.initial {
            tree.seal(t)?;
            t.check()?;
            return tree.publish(t);
        }
        #[cfg(target_os = "linux")]
        if let Some(delta) = &self.delta {
            delta.commit(t)?;
        }
        if self.shards.is_empty() {
            return Ok(());
        }
        // First persist the actual bytes. No content-addressed name can
        // become visible with missing bytes, even across a power failure.
        #[cfg(target_os = "linux")]
        if self.delta.is_none() && !self.pending.is_empty() {
            self.barrier()?;
        }
        let pending = std::mem::take(&mut self.pending);
        let publish = |(digest, (tmp, size)): (String, (TempPath, u64))| -> Result<()> {
            t.check()?;
            let dest = self.destination(t, &digest)?;
            if let Err(e) = tmp.persist_noclobber(&dest) {
                if e.error.kind() != io::ErrorKind::AlreadyExists {
                    return Err(e.error.into());
                }
                ensure!(
                    blobs::open(&dest)?.metadata()?.len() == size,
                    "object size differs"
                );
            }
            Ok(())
        };
        // Disjoint names under the task lock. Join every publisher before
        // the directory durability barrier or manifest publication.
        if t.node.strategy == "xfs_reflink" && pending.len() >= 512 {
            let mut shards = std::array::from_fn::<_, 4, _>(|_| Vec::new());
            for (i, obj) in pending.into_iter().enumerate() {
                shards[i % 4].push(obj);
            }
            std::thread::scope(|scope| -> Result<()> {
                let jobs = shards
                    .map(|shard| scope.spawn(move || shard.into_iter().try_for_each(publish)));
                for job in jobs {
                    job.join()
                        .map_err(|_| anyhow::anyhow!("snapshot publisher stopped"))??;
                }
                Ok(())
            })?;
        } else {
            pending.into_iter().try_for_each(publish)?;
        }
        // Then persist the final directory entries, including objects
        // reused after an interrupted previous publication.
        #[cfg(target_os = "linux")]
        if self.delta.is_some() {
            // Private deltas fsync each new loose blob before closing its
            // writer. Persist both sides of each rename and the shard chain,
            // without flushing unrelated Git worktrees on the entire XFS.
            fs::File::open(absolute(&self.staging)?)?.sync_all()?;
            let root = blobs::private_root(t)?;
            for shard in &self.shards {
                ensure!(shard.parent() == Some(root.as_path()), "foreign shard");
                fs::File::open(absolute(shard)?)?.sync_all()?;
            }
            fs::File::open(absolute(&root)?)?.sync_all()?;
            return Ok(());
        }
        #[cfg(target_os = "linux")]
        if self.volume.is_some() {
            return self.barrier();
        }
        #[cfg(unix)]
        for shard in &self.shards {
            fs::File::open(absolute(shard)?)?.sync_all()?;
        }
        Ok(())
    }
    #[cfg(target_os = "linux")]
    fn barrier(&self) -> Result<()> {
        use std::os::fd::AsRawFd;
        if let Some(volume) = &self.volume {
            // SAFETY: the directory File belongs to this batch and stays
            // open for both calls. This syncs only the node's XFS volume.
            if unsafe { libc::syncfs(volume.as_raw_fd()) } != 0 {
                return Err(io::Error::last_os_error().into());
            }
        }
        Ok(())
    }
}
impl Drop for Batch {
    fn drop(&mut self) {
        self.pending.clear();
        #[cfg(target_os = "linux")]
        if self.initial.is_some() || self.delta.is_some() {
            let _ = remove(&self.staging);
            return;
        }
        let _ = fs::remove_dir(&self.staging);
    }
}
