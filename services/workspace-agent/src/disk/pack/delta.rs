//! Private, per-task pack. Appends are serialized by the task lock and a
//! SQLite write transaction. Only entries committed after data sync exist
//! to readers. A cancelled append leaves an unreachable suffix, never a
//! visible partial version. The next writer overwrites only that suffix.
use super::*;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

pub(in crate::disk) struct Delta {
    staging: PathBuf,
    // Recreated checkouts can invalidate every stat without changing a
    // single byte. Membership is only a hint. Re-read and hash each reused
    // object in pack order under the task lock before publishing the cut.
    known: Option<BTreeMap<String, (u64, bool)>>,
    reused: parking_lot::Mutex<BTreeSet<String>>,
    writer: parking_lot::Mutex<Option<Writer>>,
}

impl Delta {
    pub fn new(staging: &Path) -> Self {
        Self {
            staging: staging.into(),
            known: None,
            reused: Default::default(),
            writer: Default::default(),
        }
    }
    pub fn index(&mut self, t: &Task) -> Result<()> {
        if self.known.is_none() {
            self.known = Some(catalog(t.node, t.id)?);
        }
        Ok(())
    }
    pub fn stage(&self, key: &str, bytes: &[u8]) -> Result<()> {
        if let Some((len, _)) = self.known.as_ref().and_then(|idx| idx.get(key)) {
            ensure!(*len == bytes.len() as u64, "packed object size differs");
            self.reused.lock().insert(key.to_owned());
            return Ok(());
        }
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
    fn verify_existing(&self, t: &Task) -> Result<()> {
        let keys = self.reused.lock();
        if keys.is_empty() {
            return Ok(());
        }
        let known = self.known.as_ref().context("missing digest index")?;
        let mut reader = Reader::open(t.node, t.id)?.context("missing pack")?;
        reader.begin_read()?;
        let mut lookup = reader
            .conn
            .prepare("SELECT pos,size FROM files WHERE hash=?1")?;
        let mut ranges = Vec::with_capacity(keys.len());
        let end = reader.file.metadata()?.len();
        for key in keys.iter() {
            t.check()?;
            let (pos, len) =
                lookup.query_row([key], |r| Ok((r.get::<_, u64>(0)?, r.get::<_, u64>(1)?)))?;
            ensure!(
                known.get(key).is_some_and(|item| item.0 == len)
                    && len <= LIMIT
                    && pos.checked_add(len).is_some_and(|n| n <= end),
                "invalid reused entry"
            );
            ranges.push((pos, len, key));
        }
        ranges.sort_unstable();
        let mut data = Vec::new();
        for (pos, len, key) in ranges {
            t.check()?;
            data.resize(len as usize, 0);
            reader.file.seek(SeekFrom::Start(pos))?;
            reader.file.read_exact(&mut data)?;
            ensure!(sha(&data) == *key, "corrupt reused entry");
        }
        Ok(())
    }
    pub fn commit(&self, t: &Task) -> Result<()> {
        self.verify_existing(t)?;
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
