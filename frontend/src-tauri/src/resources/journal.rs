use super::*;
use crate::git;
use rusqlite::{params, Connection, OptionalExtension};
include!(concat!(env!("OUT_DIR"), "/contracts.rs"));
fn validate(name: &str, v: &Value) -> Result<()> {
    static CACHE: LazyLock<Mutex<HashMap<String, jsonschema::Validator>>> =
        LazyLock::new(Default::default);
    let mut validators = CACHE.lock();
    if !validators.contains_key(name) {
        let spec: Value = serde_json::from_str(schema(name).context("UNKNOWN_RESOURCE_RESULT")?)?;
        let validator = jsonschema::options()
            .should_validate_formats(true)
            .build(&spec)
            .map_err(|e| anyhow!("{e}"))?;
        validators.insert(name.into(), validator);
    }
    validators[name]
        .validate(v)
        .map_err(|e| anyhow!("CONTRACT_INVALID:{name}:{e}"))
}
fn receipt(mut identity: Value, state: &str, result: Value) -> Result<Value> {
    let action = identity
        .as_object_mut()
        .unwrap()
        .remove("action")
        .unwrap_or_default();
    if state == "SUCCEEDED" {
        let mut key = format!("resourceResult_{}", s(&identity["kind"]));
        if let Some(a) = action.as_str() {
            key.push('_');
            key.push_str(a)
        }
        validate(&key, &result)?;
    }
    identity["state"] = json!(state);
    identity["result"] = result;
    validate("operationReceipt", &identity)?;
    Ok(identity)
}
pub fn canonical(v: &Value) -> String {
    match v {
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(canonical).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(map) => {
            let mut keys = map.keys().collect::<Vec<_>>();
            keys.sort();
            format!(
                "{{{}}}",
                keys.iter()
                    .map(|k| format!("{}: {}", json!(k), canonical(&map[*k])))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
        _ => v.to_string(),
    }
}
#[derive(Default)]
struct Locks(Mutex<HashMap<String, std::sync::Weak<Mutex<()>>>>);
impl Locks {
    fn key(&self, id: &str) -> Arc<Mutex<()>> {
        let mut m = self.0.lock();
        m.retain(|_, v| v.strong_count() > 0);
        let lock = m.entry(id.into()).or_default();
        if let Some(l) = lock.upgrade() {
            return l;
        }
        let l = Arc::new(Mutex::new(()));
        *lock = Arc::downgrade(&l);
        l
    }
}
pub struct Journal {
    pub dir: PathBuf,
    tasks: Locks,
    operations: Locks,
}
impl Journal {
    pub fn open(dir: &Path) -> Result<Self> {
        let host = Self {
            dir: dir.into(),
            tasks: Locks::default(),
            operations: Locks::default(),
        };
        let db = host.connect()?;
        db.execute_batch("PRAGMA journal_mode=WAL;BEGIN IMMEDIATE;")?;
        let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        match version {
            0 => {
                for name in ["operations", "operations_v2"] {
                    if db.table_exists(None, name)? {
                        db.execute_batch(&format!(
                            "ALTER TABLE {name} RENAME TO archived_{name}_v0;"
                        ))?
                    }
                }
                db.execute_batch("CREATE TABLE operations(id TEXT PRIMARY KEY, hash TEXT NOT NULL,state TEXT NOT NULL,result TEXT,request TEXT NOT NULL);
 CREATE TABLE IF NOT EXISTS tasks(id TEXT PRIMARY KEY,resource TEXT NOT NULL,root TEXT NOT NULL);PRAGMA user_version=2;")?
            }
            2 => {}
            _ => bail!("Unsupported local resource journal schema: {version}"),
        }
        db.execute_batch("COMMIT")?;
        Ok(host)
    }
    fn connect(&self) -> Result<Connection> {
        let db = Connection::open(child(&self.dir, "journal.sqlite3")?)?;
        db.busy_timeout(Duration::from_secs(5))?;
        Ok(db)
    }
    pub fn lookup(&self, id: &str, task: Option<&str>, res: Option<&str>) -> Result<Option<Value>> {
        let db = self.connect()?;
        let Some((state, result, request)) = db
            .query_row(
                "SELECT state,result,request FROM operations WHERE id=?",
                [id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?
        else {
            return Ok(None);
        };
        let v: Value = serde_json::from_str(&request)?;
        if task != v["task_id"].as_str() || res != v["resource_id"].as_str() {
            return Ok(None);
        }
        Ok(Some(receipt(
            v,
            &state,
            serde_json::from_str(result.as_deref().unwrap_or("null"))?,
        )?))
    }
    pub fn inspect(&self, p: &Value) -> Result<Value> {
        let roots = roots(&read(self.dir.join("host.json"))?)?;
        inside(s(&p["workspace_root"]), &roots)?;
        let mut repositories = vec![];
        for mut r in arr(&p["repositories"]).iter().cloned() {
            let v = git::inspect(
                Path::new(s(&r["local_path"])),
                s(&r["configured_git_url"]),
                &roots,
            )?;
            r.as_object_mut()
                .unwrap()
                .extend(v.as_object().unwrap().clone());
            repositories.push(r)
        }
        Ok(json!({"repositories":repositories}))
    }
    pub fn execute(&self, mut v: Value) -> Result<Value> {
        validate("resourceCommand", &v)?;
        let hash = v
            .as_object_mut()
            .unwrap()
            .remove("payload_hash")
            .context("OPERATION_HASH_MISMATCH")?;
        let digest = sha(canonical(&v));
        ensure!(hash == digest, "OPERATION_HASH_MISMATCH");
        let p = v.as_object_mut().unwrap().remove("payload").unwrap();
        v["action"] = p["action"].clone();
        let (t, r, op, kind) = (
            s(&v["task_id"]),
            s(&v["resource_id"]),
            s(&v["operation_id"]),
            s(&v["kind"]),
        );
        ensure!(
            [t, r, op].iter().all(|v| valid(v, 64)),
            "INVALID_OPERATION_ID"
        );
        let op_lock = self.operations.key(op);
        let _op = op_lock.lock();
        let task_lock = self.tasks.key(t);
        let _task = task_lock.lock();
        active()?;
        let db = self.connect()?;
        let row = db
            .query_row(
                "SELECT hash,state,result FROM operations WHERE id=?",
                [op],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .optional()?;
        if let Some((d, state, result)) = row {
            ensure!(d == digest, "OPERATION_ID_CONFLICT");
            if state == "SUCCEEDED" {
                return receipt(
                    v,
                    "SUCCEEDED",
                    serde_json::from_str(result.as_deref().context("INVALID_RECEIPT")?)?,
                );
            }
            ensure!(
                kind == "release" || (kind == "provision" && state == "FAILED"),
                "EXECUTION_UNKNOWN: 操作结果未知，请按原操作标识查询"
            );
            db.execute("UPDATE operations SET state='RUNNING' WHERE id=?", [op])?;
        } else {
            db.execute(
                "INSERT INTO operations VALUES(?,?,'RUNNING',NULL,?)",
                params![op, digest, v.to_string()],
            )?;
        }
        let mut failure = if kind == "provision" {
            "FAILED"
        } else {
            "UNKNOWN"
        };
        let result = (|| {
            let registration = matches!(kind, "release" | "apply_patch" | "provision")
                || kind == "initialize" && p["action"] == "fetch";
            let lock = registration.then(|| REGISTRATION.lock());
            let cfg = read(self.dir.join("host.json"))?;
            let roots = roots(&cfg)?;
            let registry = Path::new(s(&cfg["collaboration_registry_path"]));
            let binding = db
                .query_row("SELECT resource,root FROM tasks WHERE id=?", [t], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        PathBuf::from(r.get::<_, String>(1)?),
                    ))
                })
                .optional()?;
            if let Some((_, root)) = &binding {
                if !matches!(kind, "repository_details" | "generate_patch") {
                    guard(registry, root)?
                }
            }
            let file = self.dir.join("tasks").join(format!("{t}.json"));
            if matches!(kind, "provision" | "apply_patch") {
                let parent = inside(s(&p["workspace_root"]), &roots)?;
                let root = child(
                    &parent,
                    &format!(
                        "{}/{t}",
                        if kind == "provision" {
                            "tasks"
                        } else {
                            "patches"
                        }
                    ),
                )?;
                guard(registry, &root)?;
                if kind == "apply_patch" {
                    return tasks::apply(&root, t, &p, &roots);
                }
                ensure!(
                    binding.is_none_or(|(x, y)| x == r && y == root),
                    "TASK_BINDING_CONFLICT"
                );
                db.execute(
                    "INSERT OR IGNORE INTO tasks VALUES(?,?,?)",
                    params![t, r, root.to_string_lossy()],
                )?;
                let manifest = tasks::register(&root, t, &p["repositories"], &roots, &file)?;
                drop(lock);
                failure = "UNKNOWN";
                return tasks::checkout(&root, manifest, &file, &roots);
            }
            if kind == "release" && binding.is_none() {
                return Ok(json!({"released":true}));
            }
            let (_, root) = binding
                .filter(|(res, _)| res == r)
                .context("TASK_RESOURCE_BINDING_REQUIRED")?;
            let root = inside(root, &roots)?;
            let owner = child(&self.dir, &format!("snapshots/{r}_resource/{t}_task"))?;
            if kind == "release" {
                tasks::release(&root, t, &roots, &file, &owner)?;
                db.execute("DELETE FROM tasks WHERE id=?", [t])?;
                return Ok(json!({"released":true}));
            }
            let m = read(file)?;
            ensure!(
                s(&m["task_root"]) == root.to_string_lossy() && m["task_id"] == t,
                "TASK_BINDING_CONFLICT"
            );
            let sessions = provider::root(&cfg);
            match kind {
                "repository_details" => tasks::details(&root, &m),
                "initialize" => tasks::initialize(&root, &m, &p),
                "materialize" => write_files(&root, &p["files"]),
                "documents" => files::documents(&root, t, &p, &owner),
                "skills" => files::skills(&root, &p),
                "generate_patch" => tasks::generate(&root, &m),
                "snapshot" => snapshot::execute(&root, &owner, &p, &sessions, &roots),
                "provider_fork" => {
                    let next = provider::fork(&sessions, s(&p["session_id"]), &root)?;
                    if p["drill"] == true {
                        provider::cleanup(&sessions, &next)?
                    }
                    Ok(json!({"session_id":next}))
                }
                _ => bail!("UNSUPPORTED_RESOURCE_OPERATION"),
            }
        })()
        .and_then(|result| receipt(v.clone(), "SUCCEEDED", result));
        match &result {
            Ok(reply) => db.execute(
                "UPDATE operations SET state='SUCCEEDED',result=? WHERE id=?",
                params![reply["result"].to_string(), op],
            )?,
            Err(_) => db.execute(
                "UPDATE operations SET state=?,result=NULL WHERE id=?",
                [failure, op],
            )?,
        };
        result
    }
}
