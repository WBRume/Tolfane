mod batch;
use super::metrics;
use crate::{
    common::*,
    git::{git, raw},
};
pub(super) use batch::read_blobs;
use rusqlite::{params, Connection};
use std::collections::{BTreeMap, HashMap};

pub fn normalized(bytes: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    if bytes.iter().take(8000).any(|b| *b == 0) || !bytes.contains(&13) {
        return bytes.into();
    }
    let mut data = Vec::with_capacity(bytes.len());
    let mut cr = false;
    for &b in bytes {
        if b != 10 || !cr {
            data.push(if b == 13 { 10 } else { b })
        }
        cr = b == 13
    }
    data.into()
}
pub fn checkout(data: &[u8], crlf: Option<bool>) -> Vec<u8> {
    if crlf.is_none() || data.iter().take(8000).any(|b| *b == 0) {
        return data.to_vec();
    }
    let normal = normalized(data);
    if crlf == Some(false) {
        return normal.into_owned();
    }
    let mut out = Vec::with_capacity(data.len());
    for &b in normal.iter() {
        if b == 10 {
            out.push(13)
        }
        out.push(b)
    }
    out
}
pub fn file(name: &str, mode: &str, data: &[u8]) -> Result<Value> {
    ensure!(
        data.len() <= 64 * 1024 * 1024,
        "COLLABORATION_FILE_TOO_LARGE"
    );
    ensure!(
        !data.starts_with(b"version https://git-lfs.github.com/spec/v1\n"),
        "COLLABORATION_LFS_CONTENT_REQUIRED"
    );
    let digest = sha(data);
    let normal = normalized(data);
    let content = match normal {
        std::borrow::Cow::Borrowed(_) => digest.clone(),
        _ => sha(normal),
    };
    Ok(json!({"path":name,"mode":mode,"sha256":digest,"content_sha256":content,"size":data.len()}))
}
pub fn digest(key: &str) -> Result<()> {
    ensure!(
        key.len() == 64
            && key
                .bytes()
                .all(|x| x.is_ascii_hexdigit() && !x.is_ascii_uppercase()),
        "INVALID_CONTENT_DIGEST"
    );
    Ok(())
}
pub struct Objects {
    db: Connection,
    dir: PathBuf,
    pending: HashMap<String, (Value, Vec<u8>)>,
    size: usize,
}
impl Objects {
    pub fn directory(&self) -> &Path {
        self.dir.parent().unwrap()
    }
    pub fn open(dir: &Path) -> Result<Self> {
        fs::create_dir_all(dir)?;
        let db = Connection::open(child(dir, "git-content.sqlite3")?)?;
        db.execute_batch("PRAGMA busy_timeout=5000;PRAGMA foreign_keys=ON;PRAGMA journal_mode=WAL;
 CREATE TABLE IF NOT EXISTS identities(oid TEXT PRIMARY KEY,sha256 TEXT NOT NULL,size INTEGER NOT NULL,content TEXT NOT NULL);
 CREATE INDEX IF NOT EXISTS identities_digest ON identities(sha256);
 CREATE TABLE IF NOT EXISTS locations(oid TEXT REFERENCES identities(oid),git_dir TEXT,PRIMARY KEY(oid,git_dir));
 CREATE TABLE IF NOT EXISTS commit_locations(prefix TEXT,git_dir TEXT,oids TEXT NOT NULL,PRIMARY KEY(prefix,git_dir));
 CREATE TABLE IF NOT EXISTS migrations(name TEXT PRIMARY KEY);")?;
        let old = dir.join("git-content.json");
        if old.exists()
            && db.query_row(
                "SELECT count(*) FROM migrations WHERE name='git-content.json'",
                [],
                |r| r.get::<_, i64>(0),
            )? == 0
        {
            let tx = db.unchecked_transaction()?;
            if let Some(items) = read(old)?["objects"].as_object() {
                for (hash, v) in items {
                    if v["content"].is_string() {
                        Self::record(
                            &tx,
                            s(&v["oid"]),
                            hash,
                            v["size"].as_u64().unwrap_or_default(),
                            s(&v["content"]),
                            s(&v["git_dir"]),
                        )?
                    }
                }
            }
            tx.execute("INSERT INTO migrations VALUES ('git-content.json')", [])?;
            tx.commit()?;
        }
        Ok(Self {
            db,
            dir: child(dir, "transfer.git")?,
            pending: HashMap::new(),
            size: 0,
        })
    }
    fn record(
        db: &Connection,
        oid: &str,
        key: &str,
        len: u64,
        content: &str,
        dir: &str,
    ) -> Result<()> {
        db.prepare_cached("INSERT OR IGNORE INTO identities VALUES(?,?,?,?)")?
            .execute(params![oid, key, len, content])?;
        ensure!(
            db.prepare_cached(
                "SELECT 1 FROM identities WHERE oid=? AND sha256=? AND size=? AND content=?"
            )?
            .exists(params![oid, key, len, content])?,
            "CORRUPT_LOCAL_CONTENT_OBJECT"
        );
        db.prepare_cached("INSERT OR IGNORE INTO locations VALUES(?,?)")?
            .execute([oid, dir])?;
        Ok(())
    }
    fn lookup(&self, key: &str) -> Result<Option<(PathBuf, String, u64)>> {
        digest(key)?;
        let mut query=self.db.prepare_cached("SELECT git_dir,oid,size FROM identities JOIN locations USING(oid) WHERE sha256=?1 UNION ALL SELECT git_dir,oid,size FROM identities JOIN commit_locations ON prefix=substr(oid,1,2) AND instr(oids,char(10)||oid||char(10))>0 WHERE sha256=?1")?;
        let mut rows = query.query([key])?;
        let mut any = false;
        while let Some(row) = rows.next()? {
            any = true;
            let dir = PathBuf::from(row.get::<_, String>(0)?);
            if dir.join("objects").exists() {
                return Ok(Some((dir, row.get(1)?, row.get(2)?)));
            }
        }
        ensure!(!any, "CORRUPT_LOCAL_CONTENT_OBJECT");
        Ok(None)
    }
    pub fn get(&self, key: &str) -> Result<Vec<u8>> {
        if let Some((_, data)) = self.pending.get(key) {
            return Ok(data.clone());
        }
        let (dir, oid, len) = self.lookup(key)?.context("LOCAL_CONTENT_OBJECT_MISSING")?;
        let bytes = raw(&dir, &["--git-dir=.", "cat-file", "blob", &oid], &[], None)
            .context("CORRUPT_LOCAL_CONTENT_OBJECT")?;
        ensure!(
            sha(&bytes) == key && bytes.len() as u64 == len,
            "CORRUPT_LOCAL_CONTENT_OBJECT"
        );
        Ok(bytes)
    }
    pub fn missing(&self, keys: &[Value]) -> Result<Vec<String>> {
        let _span = metrics::phase("missing");
        metrics::count("n_objects", keys.len() as u64);
        let indexed = self.locations(
            keys.iter()
                .map(|v| v.as_str().unwrap_or_else(|| s(&v["sha256"]))),
        )?;
        let mut missing = vec![];
        let mut groups: BTreeMap<PathBuf, BTreeMap<String, (&str, u64)>> = BTreeMap::new();
        for v in keys {
            let key = v.as_str().unwrap_or_else(|| s(&v["sha256"]));
            if self.pending.contains_key(key) {
                continue;
            }
            if let Some((dir, oid, len)) = indexed.get(key).cloned() {
                ensure!(
                    v.get("size")
                        .and_then(Value::as_u64)
                        .is_none_or(|x| x == len),
                    "CONTENT_OBJECT_SIZE_MISMATCH"
                );
                groups.entry(dir).or_default().insert(oid, (key, len));
            } else {
                missing.push(key.into())
            }
        }
        for (dir, rows) in groups {
            let query = rows.keys().map(|o| format!("{o}\n")).collect::<String>();
            let output = String::from_utf8(raw(
                &dir,
                &["--git-dir=.", "cat-file", "--batch-check"],
                &[],
                Some(query.as_bytes()),
            )?)?;
            ensure!(
                output.lines().count() == rows.len(),
                "CORRUPT_LOCAL_CONTENT_OBJECT"
            );
            for (line, (oid, (key, len))) in output.lines().zip(rows) {
                if line == format!("{oid} missing") {
                    missing.push(key.into())
                } else {
                    ensure!(
                        line == format!("{oid} blob {len}"),
                        "CORRUPT_LOCAL_CONTENT_OBJECT"
                    )
                }
            }
        }
        Ok(missing)
    }
    pub fn put(&mut self, v: &Value, data: Vec<u8>) -> Result<bool> {
        let key = s(&v["sha256"]);
        if self.pending.contains_key(key) {
            return Ok(false);
        }
        if self
            .db
            .prepare_cached(
                "SELECT 1 FROM identities JOIN locations USING(oid) WHERE sha256=? AND git_dir=?",
            )?
            .exists([key, &self.dir.to_string_lossy()])?
            && self.dir.exists()
        {
            return Ok(false);
        }
        self.size += data.len();
        self.pending.insert(key.to_owned(), (v.clone(), data));
        if self.size >= 16 * 1024 * 1024 || self.pending.len() >= 4096 {
            self.flush()?
        }
        Ok(true)
    }
    pub fn flush(&mut self) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        fs::create_dir_all(&self.dir)?;
        if !self.dir.join("HEAD").exists() {
            git(&self.dir, &["init", "--bare", "--quiet"])?;
        }
        let mut input = Vec::new();
        let mut tree = String::new();
        for (i, (key, (_, data))) in self.pending.iter().enumerate() {
            writeln!(input, "blob\nmark :{}\ndata {}", i + 1, data.len())?;
            input.extend(data);
            input.push(10);
            tree.push_str(&format!("M 100644 :{} {key}\n", i + 1));
        }
        writeln!(input,"commit refs/workspace/collaboration/objects/{}\ncommitter Tolfane <local@localhost> 1 +0000\ndata 0\n\n{tree}\ndone",id())?;
        let marks = format!("{}.marks", id());
        let path = self.dir.join(&marks);
        raw(
            &self.dir,
            &[
                "--git-dir=.",
                "-c",
                "core.fsync=committed",
                "fast-import",
                "--quiet",
                "--done",
                &format!("--export-marks={marks}"),
            ],
            &[],
            Some(&input),
        )?;
        let data = fs::read_to_string(&path)?;
        fs::remove_file(path)?;
        let mut oids = vec![""; self.pending.len()];
        for row in data.lines() {
            let (index, oid) = row.split_once(' ').context("Invalid mark")?;
            oids[index[1..].parse::<usize>()? - 1] = oid
        }
        let tx = self.db.transaction()?;
        for ((key, (v, data)), oid) in self.pending.iter().zip(oids) {
            ensure!(crate::git::is_sha(oid), "CORRUPT_LOCAL_CONTENT_OBJECT");
            Self::record(
                &tx,
                oid,
                key,
                data.len() as u64,
                s(&v["content_sha256"]),
                &self.dir.to_string_lossy(),
            )?
        }
        tx.commit()?;
        self.pending.clear();
        self.size = 0;
        Ok(())
    }
    pub fn receive(&mut self, items: &Value) -> Result<Value> {
        let mut batch = vec![];
        for v in arr(items) {
            let data = decode(v).context("CONTENT_OBJECT_DIGEST_MISMATCH")?;
            let meta = file("", "100644", &data)?;
            batch.push((meta, data))
        }
        for (v, data) in batch {
            self.put(&v, data)?;
        }
        self.flush()?;
        Ok(json!({"stored":arr(items).len()}))
    }
}
