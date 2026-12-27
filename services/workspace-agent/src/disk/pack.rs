//! One task owns a pack of immutable small files. Its index starts private.
//! Only a validated public projection may publish a digest for download.
use super::*;
#[cfg(target_os = "linux")]
pub(super) mod delta;
#[cfg(target_os = "linux")]
mod shared;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
#[cfg(target_os = "linux")]
pub(super) use shared::Frozen;
use std::io::{Seek, SeekFrom};
// Keep the common source and generated metadata files in one bounded
// batch. Larger payloads continue to use independent XFS extents.
pub(crate) const LIMIT: u64 = 256 * 1024;

fn db(path: &Path, write: bool) -> Result<Connection> {
    let flags = if write {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    Ok(Connection::open_with_flags(
        absolute(path)?,
        flags | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?)
}

#[cfg(target_os = "linux")]
pub(super) struct Writer {
    file: std::io::BufWriter<fs::File>,
    entries: BTreeMap<String, (u64, u64)>,
    end: u64,
    cloned: bool,
}

#[cfg(target_os = "linux")]
impl Writer {
    pub fn new(dir: &Path) -> Result<Self> {
        use std::os::unix::fs::OpenOptionsExt;
        let file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(dir.join("initial.data"))?;
        Ok(Self {
            file: std::io::BufWriter::with_capacity(256 * 1024, file),
            entries: BTreeMap::new(),
            end: 0,
            cloned: false,
        })
    }
    pub fn append(&mut self, key: &str, bytes: &[u8]) -> Result<()> {
        let len = bytes.len() as u64;
        ensure!(!self.cloned && len <= LIMIT, "invalid pack append");
        self.file.write_all(bytes)?;
        self.entries.insert(key.to_owned(), (self.end, len));
        self.end = self.end.checked_add(len).context("snapshot offset")?;
        Ok(())
    }
    // Only the expected hashes come from the verified layer. The donor
    // supplies no index, visibility, file names or Git administration data.
    pub(super) fn seed(
        &mut self,
        dir: &Path,
        t: &Task,
        frozen: &Frozen,
        sizes: &BTreeMap<String, u64>,
    ) -> Result<bool> {
        ensure!(
            self.entries.is_empty() && self.end == 0,
            "Pack already started"
        );
        for (hash, size) in sizes {
            blobs::check_hash(hash)?;
            ensure!(*size <= LIMIT, "Oversized entry");
            self.entries.insert(hash.clone(), (0, *size));
            self.end = self.end.checked_add(*size).context("Pack size overflow")?;
        }
        if !frozen.copy_into(self, dir, t)? {
            self.entries.clear();
            self.end = 0;
            return Ok(false);
        }
        self.cloned = true;
        Ok(true)
    }
    pub fn seal(&mut self, dir: &Path, t: &Task) -> Result<()> {
        self.file.flush()?;
        let path = dir.join("initial.sqlite3");
        ensure!(
            blobs::open(&dir.join("initial.data"))?.metadata()?.len() == self.end
                && !path.try_exists()?,
            "invalid initial payload"
        );
        // The candidate has not been published. Only sync the exact
        // verified object that will become this task's private pack.
        if !(self.cloned
            || t.node.strategy == "xfs_reflink" && self.end > 0 && self.reuse_layout(dir, t)?)
        {
            self.file.get_ref().sync_all()?;
        }
        let mut conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        conn.execute_batch("PRAGMA synchronous=FULL; CREATE TABLE files(hash TEXT PRIMARY KEY, pos INTEGER NOT NULL, size INTEGER NOT NULL, visible INTEGER NOT NULL DEFAULT 0) WITHOUT ROWID;")?;
        let tx = conn.transaction()?;
        {
            let mut put = tx.prepare("INSERT INTO files(hash,pos,size) VALUES (?1,?2,?3)")?;
            for (hash, (pos, size)) in &self.entries {
                t.check()?;
                put.execute(rusqlite::params![hash, pos, size])?;
            }
        }
        tx.commit()?;
        Ok(())
    }
}
pub(crate) struct Reader {
    conn: Connection,
    file: fs::File,
}
impl Reader {
    pub fn open(node: &Node, task: &str) -> Result<Option<Self>> {
        segment(task)?;
        let root = child(&node.root, &format!("snapshots/blobs/{task}"))?;
        let path = child(&root, "initial.sqlite3")?;
        if !path.try_exists()? {
            return Ok(None);
        }
        let file = blobs::open(&child(&root, "initial.data")?)?;
        Ok(Some(Self {
            conn: db(&path, false)?,
            file,
        }))
    }
    // Hold one consistent read view during bulk extraction. Use only
    // inside the task lock, and drop before the next publication.
    pub(crate) fn begin_read(&self) -> Result<()> {
        self.conn.execute_batch("BEGIN DEFERRED")?;
        Ok(())
    }
    pub fn read(&mut self, key: &str, public: bool) -> Result<Option<Vec<u8>>> {
        blobs::check_hash(key)?;
        let row = self
            .conn
            .prepare_cached("SELECT pos,size FROM files WHERE hash=?1 AND (visible=1 OR ?2=0)")?
            .query_row((key, public), |r| {
                Ok((r.get::<_, u64>(0)?, r.get::<_, u64>(1)?))
            })
            .optional()?;
        let Some((pos, len)) = row else {
            return Ok(None);
        };
        let size = self.file.metadata()?.len();
        ensure!(
            len <= LIMIT && pos.checked_add(len).is_some_and(|end| end <= size),
            "invalid pack bounds"
        );
        let mut bytes = vec![0; len as usize];
        self.file.seek(SeekFrom::Start(pos))?;
        self.file.read_exact(&mut bytes)?;
        ensure!(sha(&bytes) == key, "snapshot checksum mismatch");
        Ok(Some(bytes))
    }
}

pub(super) fn publish<'a>(t: &Task, files: &'a [Value]) -> Result<Vec<&'a Value>> {
    let path = child(&blobs::private_root(t)?, "initial.sqlite3")?;
    if !path.try_exists()? {
        return Ok(files.iter().collect());
    }
    let mut conn = db(&path, true)?;
    let tx = conn.transaction()?;
    let mut loose = Vec::new();
    {
        let mut lookup = tx.prepare("SELECT size,visible FROM files WHERE hash=?1")?;
        let mut allow = tx.prepare("UPDATE files SET visible=1 WHERE hash=?1")?;
        for item in files {
            t.check()?;
            let key = required(item, "sha256")?;
            blobs::check_hash(key)?;
            let row = lookup
                .query_row([key], |r| Ok((r.get::<_, u64>(0)?, r.get::<_, bool>(1)?)))
                .optional()?;
            match row {
                None => loose.push(item),
                Some((len, visible)) => {
                    ensure!(item["size"] == len && len <= LIMIT, "object size differs");
                    if !visible {
                        allow.execute([key])?;
                    }
                }
            }
        }
    }
    t.check()?;
    tx.commit()?;
    Ok(loose)
}

pub(crate) fn catalog(node: &Node, task: &str) -> Result<BTreeMap<String, (u64, bool)>> {
    let mut files = BTreeMap::new();
    let Some(reader) = Reader::open(node, task)? else {
        return Ok(files);
    };
    let size = reader.file.metadata()?.len();
    let mut query = reader
        .conn
        .prepare("SELECT hash,pos,size,visible FROM files")?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let pos: u64 = row.get(1)?;
        let len: u64 = row.get(2)?;
        ensure!(
            len <= LIMIT && pos.checked_add(len).is_some_and(|x| x <= size),
            "bad snapshot index"
        );
        files.insert(row.get(0)?, (len, row.get(3)?));
    }
    Ok(files)
}

// Materialize only for consumers that require a path. Both the task lock
// and the non-overwriting publish protect a concurrent existing object.
pub(crate) fn materialize(
    node: &Node,
    task: &str,
    key: &str,
    path: &Path,
    public: bool,
) -> Result<()> {
    if path.try_exists()? {
        return Ok(());
    }
    if let Some(mut reader) = Reader::open(node, task)? {
        if let Some(bytes) = reader.read(key, public)? {
            let dir = path.parent().context("object parent")?;
            fs::create_dir_all(dir)?;
            let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
            tmp.write_all(&bytes)?;
            tmp.as_file().sync_all()?;
            tmp.persist_noclobber(path)?;
        }
    }
    Ok(())
}
