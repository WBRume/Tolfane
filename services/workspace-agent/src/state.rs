use crate::Settings;
use anyhow::{ensure, Result};
use parking_lot::{Mutex, RwLock};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs,
    ops::Deref,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Weak,
    },
};
use tokio::sync::{watch, Semaphore};

#[derive(Clone)]
pub struct Node {
    shared: Arc<Inner>,
    pub(crate) job: Option<Arc<Job>>,
}
/// Destructive repository operations require exclusive maintenance access.
/// Each task already serializes its own checkout. Inventory can pin task-local
/// refs while another task rebases in a distinct worktree. Only one update at
/// a time may manipulate the shared fetch state and linked checkout registry.
#[derive(Default)]
pub(crate) struct RepositoryGate {
    pub maintenance: RwLock<()>,
    pub update: Mutex<()>,
}

type Gates<T> = Mutex<HashMap<String, Weak<T>>>;

fn gate<T: Default>(table: &Gates<T>, key: &str) -> Arc<T> {
    let mut gates = table.lock();
    if gates.len() > 2048 {
        gates.retain(|_, v| v.strong_count() > 0);
    }
    if let Some(gate) = gates.get(key).and_then(Weak::upgrade) {
        return gate;
    }
    let gate = Arc::new(T::default());
    gates.insert(key.to_owned(), Arc::downgrade(&gate));
    gate
}

pub struct Inner {
    pub root: PathBuf,
    pub strategy: String,
    pub id: String,
    pub template_limit: usize,
    pub(crate) cfg: Settings,
    pub(crate) db: Mutex<Connection>,
    pub(crate) jobs: Mutex<HashMap<String, Arc<Job>>>,
    pub(crate) checks: crate::joint::Checks,
    pub(crate) relays: crate::relay::Registry,
    pub(crate) workers: Arc<Semaphore>,
    pub(crate) shutdown: watch::Sender<bool>,
    #[cfg(target_os = "linux")]
    pub(crate) last_pack: Mutex<Option<String>>,
    #[cfg(target_os = "linux")]
    pub(crate) fresh: crate::overlay::Fresh,
    #[cfg(target_os = "linux")]
    pub(crate) seed: crate::disk::SeedCache,
    gates: Gates<Mutex<()>>,
    repositories: Gates<RepositoryGate>,
    joint_scopes: Gates<RwLock<()>>,
    // Fields drop in declaration order. Keep ownership through SQLite close.
    _owner: Owner,
}
pub(crate) struct Job {
    pub cancel: AtomicBool,
    pub events: watch::Sender<Value>,
}
struct Owner(fs::File);
impl Drop for Owner {
    fn drop(&mut self) {
        // Explicitly release the open file description lock before close(),
        // avoiding transient EAGAIN on Linux if a concurrent child fork still
        // holds an inherited fd prior to execve().
        let _ = fs2::FileExt::unlock(&self.0);
    }
}
impl Deref for Node {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.shared
    }
}
impl Node {
    pub fn open(cfg: Settings) -> Result<Self> {
        let root = workspace_core::absolute(&cfg.root)?;
        fs::create_dir_all(&root)?;
        let meta = workspace_core::child(&root, "node")?;
        fs::create_dir_all(&meta)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&meta, fs::Permissions::from_mode(0o700))?;
        }
        let owner = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(workspace_core::child(&meta, "owner")?)?;
        fs2::FileExt::try_lock_exclusive(&owner)?;
        let owner = Owner(owner);
        let db = Connection::open(workspace_core::child(&meta, "store.sqlite3")?)?;
        db.execute_batch("PRAGMA journal_mode=WAL;PRAGMA synchronous=FULL;PRAGMA foreign_keys=ON;
    CREATE TABLE IF NOT EXISTS state(ns TEXT NOT NULL,k TEXT NOT NULL,v TEXT NOT NULL,PRIMARY KEY(ns,k)) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS operations(id TEXT PRIMARY KEY,digest BLOB NOT NULL,body TEXT NOT NULL,updated INTEGER DEFAULT(unixepoch()));
    CREATE TABLE IF NOT EXISTS receipts(hash TEXT PRIMARY KEY,data BLOB NOT NULL) WITHOUT ROWID;
    CREATE INDEX IF NOT EXISTS receipt_ref ON operations(json_extract(body,'$.receipt'));
    CREATE INDEX IF NOT EXISTS expiry ON operations(updated);
    UPDATE operations SET body='{\"status\":\"FAILED\",\"failure\":{\"status_code\":409,\"code\":\"WORKSPACE_OPERATION_UNCONFIRMED\",\"message\":\"执行节点重启，需核对上次操作结果。\"}}', updated=unixepoch() WHERE json_extract(body,'$.status')='ACTIVE';")?;
        let node = Self {
            shared: Arc::new(Inner {
                root,
                strategy: cfg.strategy.clone(),
                id: cfg.id.clone(),
                template_limit: cfg.template_limit,
                db: Mutex::new(db),
                jobs: Mutex::default(),
                #[cfg(target_os = "linux")]
                last_pack: Mutex::default(),
                #[cfg(target_os = "linux")]
                fresh: Default::default(),
                #[cfg(target_os = "linux")]
                seed: Default::default(),
                gates: Mutex::default(),
                repositories: Mutex::default(),
                joint_scopes: Mutex::default(),
                workers: Arc::new(Semaphore::new(cfg.workers)),
                shutdown: watch::channel(false).0,
                relays: Default::default(),
                checks: Default::default(),
                cfg,
                _owner: owner,
            }),
            job: None,
        };
        let identity = node.identity();
        if let Some(previous) = node.get("node", "identity")? {
            ensure!(previous == identity, "node identity mismatch");
        }
        crate::storage::init(&node)?;
        node.put("node", "identity", &identity)?;
        Ok(node)
    }
    pub fn identity(&self) -> Value {
        json!({"data_root":self.root.to_string_lossy().replace('\\',"/"),"node_id":self.id,"strategy":self.strategy,"path_style":if cfg!(windows){"windows"}else{"posix"}})
    }
    pub fn get(&self, ns: &str, key: &str) -> Result<Option<Value>> {
        let data: Option<String> = self
            .db
            .lock()
            .query_row(
                "SELECT v FROM state WHERE ns=?1 AND k=?2",
                [ns, key],
                |row| row.get(0),
            )
            .optional()?;
        Ok(data.map(|s| serde_json::from_str(&s)).transpose()?)
    }
    pub fn put(&self, ns: &str, key: &str, value: &Value) -> Result<()> {
        let s = serde_json::to_string(value)?;
        self.db.lock().execute("INSERT INTO state(ns,k,v) VALUES (?1,?2,?3) ON CONFLICT(ns,k) DO UPDATE SET v=excluded.v",params![ns,key,s])?;
        Ok(())
    }
    pub fn delete(&self, ns: &str, key: &str) -> Result<()> {
        self.db
            .lock()
            .execute("DELETE FROM state WHERE ns=?1 AND k=?2", [ns, key])?;
        Ok(())
    }
    pub fn list(&self, ns: &str) -> Result<Vec<(String, Value)>> {
        let conn = self.db.lock();
        let mut query = conn.prepare("SELECT k,v FROM state WHERE ns=?1 ORDER BY k")?;
        let rows = query.query_map([ns], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        rows.map(|r| {
            let (k, v) = r?;
            Ok((k, serde_json::from_str(&v)?))
        })
        .collect()
    }
    pub fn lock(&self, key: &str) -> Arc<Mutex<()>> {
        gate(&self.gates, key)
    }
    pub(crate) fn repository(&self, key: &str) -> Arc<RepositoryGate> {
        gate(&self.repositories, key)
    }
    pub(crate) fn joint_scope(&self, scope: &str) -> Arc<RwLock<()>> {
        gate(&self.joint_scopes, scope)
    }
    pub fn cancelled(&self) -> bool {
        *self.shutdown.borrow()
            || self
                .job
                .as_ref()
                .is_some_and(|j| j.cancel.load(Ordering::Acquire))
    }
    pub fn progress(&self, current: usize, total: usize, name: &str) {
        if let Some(j) = &self.job {
            j.events
                .send_replace(json!({"status":"ACTIVE","repository":[current,total,name,""]}));
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn owner_lock_released_even_with_inherited_descriptor() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("owner");
    let file = fs::File::create(&path)?;
    fs2::FileExt::try_lock_exclusive(&file)?;
    let guard = Owner(file);
    let inherited = guard.0.try_clone()?;
    let contender = fs::OpenOptions::new().write(true).open(path)?;
    assert!(fs2::FileExt::try_lock_exclusive(&contender).is_err());
    drop(guard);
    fs2::FileExt::try_lock_exclusive(&contender)?;
    drop(inherited);
    Ok(())
}
