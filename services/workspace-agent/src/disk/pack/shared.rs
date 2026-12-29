//! One donor per node, no permanent payload or hard links. A hit only replaces
//! a private staging file with an independently verified whole-file reflink.
use super::*;
use std::os::unix::fs::MetadataExt;

impl Writer {
    pub(super) fn reuse_layout(&mut self, dir: &Path, task: &Task) -> Result<bool> {
        let Some(id) = task.node.last_pack.lock().clone() else {
            return Ok(false);
        };
        self.clone_verified(dir, task, &id)
    }

    fn clone_verified(&mut self, dir: &Path, task: &Task, id: &str) -> Result<bool> {
        if id == task.id {
            return Ok(false);
        }
        // A purge, different base or concurrent append simply loses the hint.
        let Ok(Some(reader)) = Reader::open(task.node, id) else {
            return Ok(false);
        };
        let meta = reader.file.metadata()?;
        if meta.nlink() != 1 || meta.len() != self.end {
            return Ok(false);
        }
        let Ok(Some(layout)) = self.matching_layout(&reader) else {
            return Ok(false);
        };
        self.install(dir, task, &reader.file, layout)
    }

    fn install(
        &mut self,
        dir: &Path,
        task: &Task,
        source: &fs::File,
        layout: Vec<Layout>,
    ) -> Result<bool> {
        let mut clone = tempfile::NamedTempFile::new_in(dir)?;
        if crate::storage::reflink(source, clone.as_file()).is_err()
            || clone.as_file().metadata()?.len() != self.end
        {
            return Ok(false);
        }

        // The source may have changed after reading its private index. Check
        // every byte of the isolated clone against this capture's own digests.
        let mut stream = std::io::BufReader::with_capacity(512 * 1024, clone.as_file_mut());
        let mut buf = Vec::new();
        for (key, _, size) in &layout {
            task.check()?;
            buf.resize(*size as usize, 0);
            stream.read_exact(&mut buf)?;
            if sha(&buf) != *key {
                return Ok(false);
            }
        }
        drop(stream);
        clone.as_file().sync_all()?;
        clone.persist(dir.join("initial.data"))?;
        self.entries = layout.into_iter().map(|(k, p, s)| (k, (p, s))).collect();
        Ok(true)
    }

    fn matching_layout(&self, reader: &Reader) -> Result<Option<Vec<Layout>>> {
        let mut rows = reader.conn.prepare("SELECT hash,pos,size FROM files")?;
        let mut cursor = rows.query([])?;
        let mut layout: Vec<Layout> = Vec::with_capacity(self.entries.len());
        while let Some(row) = cursor.next()? {
            let (key, pos, len): Layout = (row.get(0)?, row.get(1)?, row.get(2)?);
            if len > LIMIT || self.entries.get(&key).map(|e| e.1) != Some(len) {
                return Ok(None);
            }
            layout.push((key, pos, len));
        }
        if layout.len() != self.entries.len() {
            return Ok(None);
        }
        layout.sort_unstable_by_key(|(_, pos, len)| (*pos, *len));
        let mut end = 0;
        for (_, pos, len) in &layout {
            if *pos != end {
                return Ok(None);
            }
            end = end.checked_add(*len).context("layout overflow")?;
        }
        Ok((end == self.end).then_some(layout))
    }
}
type Layout = (String, u64, u64);

// Keep the immutable prefix alive independently of task deltas and purges.
// The descriptor has no directory entry. Neither the author nor Git can
// acquire a writable alias. Restore always makes a fresh private clone.
pub(in crate::disk) struct Frozen {
    file: fs::File,
    layout: Vec<Layout>,
}
impl Frozen {
    pub(in crate::disk) fn capture(t: &Task, sizes: &BTreeMap<String, u64>) -> Result<Self> {
        Self::prefix(t, t.id, sizes)
    }
    pub(in crate::disk) fn prefix(
        t: &Task,
        id: &str,
        sizes: &BTreeMap<String, u64>,
    ) -> Result<Self> {
        use std::os::fd::AsRawFd;
        let reader = Reader::open(t.node, id)?.context("Missing pack")?;
        let tmp = tempfile::tempfile_in(
            blobs::private_root(t)?
                .parent()
                .context("Missing private store")?,
        )?;
        crate::storage::reflink(&reader.file, &tmp)?;
        // An active donor can append private edits. No bytes beyond its
        // original cut may survive into a seed, even after a torn append.
        let len = sizes
            .values()
            .try_fold(0u64, |acc, v| acc.checked_add(*v))
            .context("Pack too large")?;
        ensure!(tmp.metadata()?.len() >= len, "Truncated original pack");
        tmp.set_len(len)?;
        let file = fs::File::open(format!("/proc/self/fd/{}", tmp.as_raw_fd()))?;
        let mut query = reader
            .conn
            .prepare("SELECT hash,pos,size FROM files ORDER BY pos,size LIMIT ?1")?;
        let layout = query
            .query_map([sizes.len()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<Vec<Layout>>>()?;
        let mut end = 0u64;
        let mut unique = BTreeSet::new();
        for (hash, pos, len) in &layout {
            ensure!(
                unique.insert(hash) && *pos == end && sizes.get(hash) == Some(len) && *len <= LIMIT,
                "Unexpected seed layout"
            );
            end = end.checked_add(*len).context("Layout overflow")?;
        }
        ensure!(
            layout.len() == sizes.len()
                && end == file.metadata()?.len()
                && file.metadata()?.nlink() == 0,
            "Inconsistent seed pack"
        );
        Ok(Self { file, layout })
    }
    pub(super) fn copy_into(&self, writer: &mut Writer, dir: &Path, task: &Task) -> Result<bool> {
        writer.install(dir, task, &self.file, self.layout.clone())
    }
}
