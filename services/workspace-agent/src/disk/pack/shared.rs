//! One hint per node, no permanent cache or hard links. A hit only replaces
//! a private staging file with an independently verified whole-file reflink.
use super::*;
use std::os::unix::fs::MetadataExt;

impl Writer {
    pub(super) fn reuse_layout(&mut self, dir: &Path, task: &Task) -> Result<bool> {
        let Some(id) = task.node.last_pack.lock().clone() else {
            return Ok(false);
        };
        if id == task.id {
            return Ok(false);
        }
        // A purge, different base or concurrent append simply loses the hint.
        let Ok(Some(reader)) = Reader::open(task.node, &id) else {
            return Ok(false);
        };
        let meta = reader.file.metadata()?;
        if meta.nlink() != 1 || meta.len() != self.end {
            return Ok(false);
        }
        let Ok(Some(layout)) = self.matching_layout(&reader) else {
            return Ok(false);
        };
        let mut clone = tempfile::NamedTempFile::new_in(dir)?;
        if crate::storage::reflink(&reader.file, clone.as_file()).is_err()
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
