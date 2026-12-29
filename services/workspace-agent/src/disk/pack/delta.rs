//! Private, per-task pack. Appends are serialized by the task lock and a
//! SQLite write transaction. Only entries committed after data sync exist
//! to readers. A cancelled append leaves an unreachable suffix, never a
//! visible partial version. The next writer overwrites only that suffix.
use super::*;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

pub(in crate::disk) struct Delta {
    staging: PathBuf,
    writer: parking_lot::Mutex<Option<Writer>>,
}

impl Delta {
    pub fn new(staging: &Path) -> Self {
        Self {
            staging: staging.into(),
            writer: Default::default(),
        }
    }
    pub fn stage(&self, key: &str, bytes: &[u8]) -> Result<()> {
        let mut guard = self.writer.lock();
        if guard.is_none() {
            *guard = Some(Writer::new(&self.staging)?);
        }
        let writer = guard.as_mut().unwrap();
        if !writer.entries.contains_key(key) {
            writer.append(key, bytes)?;
        }
        Ok(())
    }
    pub fn commit(&self, t: &Task) -> Result<()> {
        let Some(mut staged) = self.writer.lock().take() else {
            return Ok(());
        };
        staged.file.flush()?;
        let mut input = blobs::open(&child(&self.staging, "initial.data")?)?;
        ensure!(input.metadata()?.len() == staged.end, "short staged pack");
        let root = blobs::private_root(t)?;
        let path = child(&root, "initial.data")?;
        let mut target = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(absolute(&path)?)?;
        let meta = target.metadata()?;
        ensure!(meta.is_file() && meta.nlink() == 1, "unsafe pack");
        let mut conn = db(&child(&root, "initial.sqlite3")?, true)?;
        conn.execute_batch("PRAGMA synchronous=FULL")?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut end: u64 =
            tx.query_row("SELECT COALESCE(MAX(pos+size),0) FROM files", [], |r| {
                r.get(0)
            })?;
        ensure!(end <= target.metadata()?.len(), "truncated pack");
        let mut appended = Vec::new();
        {
            let mut lookup = tx.prepare("SELECT pos,size FROM files WHERE hash=?1")?;
            let mut insert =
                tx.prepare("INSERT INTO files(hash,pos,size,visible) VALUES(?1,?2,?3,0)")?;
            for (key, (pos, len)) in staged.entries {
                t.check()?;
                blobs::check_hash(&key)?;
                ensure!(len <= LIMIT, "pack entry too large");
                let mut bytes = vec![0; len as usize];
                input.seek(SeekFrom::Start(pos))?;
                input.read_exact(&mut bytes)?;
                ensure!(sha(&bytes) == key, "staged pack mismatch");
                if let Some((old, size)) = lookup
                    .query_row([&key], |r| Ok((r.get::<_, u64>(0)?, r.get::<_, u64>(1)?)))
                    .optional()?
                {
                    ensure!(
                        size == len && old.checked_add(size).is_some_and(|n| n <= end),
                        "invalid existing entry"
                    );
                    target.seek(SeekFrom::Start(old))?;
                    target.read_exact(&mut bytes)?;
                    ensure!(sha(&bytes) == key, "corrupt existing entry");
                    continue;
                }
                target.seek(SeekFrom::Start(end))?;
                target.write_all(&bytes)?;
                insert.execute(rusqlite::params![&key, end, len])?;
                appended.push((key, end, len));
                end = end.checked_add(len).context("pack overflow")?;
            }
        }
        target.set_len(end)?;
        target.sync_all()?;
        for (key, start, len) in appended {
            t.check()?;
            let mut bytes = vec![0; len as usize];
            target.seek(SeekFrom::Start(start))?;
            target.read_exact(&mut bytes)?;
            ensure!(sha(&bytes) == key, "persisted pack mismatch");
        }
        t.check()?;
        tx.commit()?;
        Ok(())
    }
}
