mod advance;
mod binding;
pub use binding::task_path;
mod delivery;
mod gix_ops;
mod merge;
mod metadata;
pub(crate) mod metrics;
mod objects;
pub(crate) mod precheckout;
mod projection;
mod scan;
mod storage;
mod transport;
mod write;
use crate::{common::*, resources};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

const REPO_FIELDS: [&str; 7] = [
    "task_repository_id",
    "repository_id",
    "repo_url",
    "repo_slug",
    "rel_path",
    "branch_name",
    "base_commit_sha",
];
fn rid(r: &Value) -> &str {
    s(&r["task_repository_id"])
}
fn path(r: &Value) -> &Path {
    Path::new(s(&r["local_worktree_path"]))
}
fn url(r: &Value) -> &str {
    r["configured_git_url"]
        .as_str()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| s(&r["repo_url"]))
}
fn repo<'a>(m: &'a Value, key: &str) -> &'a Value {
    arr(&m["repositories"])
        .iter()
        .find(|r| rid(r) == key)
        .unwrap_or(&Value::Null)
}
fn files_of(r: &Value) -> BTreeMap<&str, &Value> {
    arr(&r["files"])
        .iter()
        .map(|v| (s(&v["path"]), v))
        .collect()
}
/// Compact fingerprint of everything in a binding that changes what a scan
/// would produce. Avoids hashing large manifests: baseline/delivery file
/// arrays only change through commands that clear the operation context.
fn scan_binding_key(b: &Value) -> String {
    let repos: Vec<_> = arr(&b["repositories"])
        .iter()
        .map(|r| {
            json!([
                r["task_repository_id"],
                r["repository_id"],
                r["rel_path"],
                r["branch_name"],
                r["repo_url"],
                r["configured_git_url"],
                r["local_worktree_path"],
                r["mapped_repo_root"],
                r["git_dir"],
                r["common_git_dir"],
                r["task_branch"],
                r["generation"],
                r["base_commit_sha"],
                r["installed_head"],
                r["owner_tree"],
                r["files"].as_array().map(|f| f.len()),
            ])
        })
        .collect::<Vec<_>>();
    let deliveries: Vec<_> = b["deliveries"]
        .as_object()
        .map(|m| {
            m.iter()
                .map(|(k, v)| {
                    json!([
                        k,
                        v["target"],
                        v["tree"],
                        v["files"].as_array().map(|f| f.len()),
                    ])
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let meta = &b["metadata"];
    let target = if b["target"].is_object() {
        json!([
            b["target"]["snapshot_id"],
            b["target"]["session_generation"],
            b["target"]["workspace_revision"],
        ])
    } else {
        Value::Null
    };
    let baseline = if b["baseline"].is_object() {
        json!([
            b["baseline"]["snapshot_id"],
            b["baseline"]["session_generation"],
            b["baseline"]["session_revision"],
            b["baseline"]["workspace_revision"],
            arr(&b["baseline"]["repositories"])
                .iter()
                .map(|r| json!([
                    r["task_repository_id"],
                    r["files"].as_array().map(|f| f.len()),
                ]))
                .collect::<Vec<_>>(),
        ])
    } else {
        Value::Null
    };
    let applied: Vec<_> = b["applied"]
        .as_object()
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    sha(json!([
        b["task_id"],
        b["binding_id"],
        b["large_manifest"],
        meta["snapshot_id"],
        meta["session_generation"],
        meta["session_revision"],
        meta["workspace_revision"],
        meta["source"],
        target,
        baseline,
        deliveries,
        applied,
        repos,
    ])
    .to_string())
}
fn identifier(id: &str) -> Result<&str> {
    ensure!(valid(id, 128), "INVALID_COLLABORATION_ID");
    Ok(id)
}
/// Deterministic digest of repository file inventories. Metadata such as
/// snapshot ids is excluded so an empty snapshot bump keeps the sequence
/// stable; any path, mode, digest or size change advances it.
fn sequence_digest(m: &Value) -> Result<String> {
    Ok(storage::repos_files_digest(arr(&m["repositories"])))
}

/// True when projecting current deliveries onto the baseline is a no-op:
/// every overlay entry equals the existing file or removes an absent path.
/// Ordering of the baseline array is not a content change.
fn received_equals_baseline(b: &Value) -> bool {
    !projection::overlay_changes(&b["baseline"], &b["deliveries"])
}

/// Native delta transport applies only when the web request asks for it.
fn transport_request(p: &Value) -> Option<&Value> {
    (p["delta_transport"] == true).then_some(p)
}

fn idle(b: &Value) -> bool {
    b["target"].is_null() && arr(&b["errors"]).is_empty() && arr(&b["conflicts"]).is_empty()
}
// Occupancy must be checked against every live or suspended binding.
// Deserialize just the ownership fields, never cache a stale list of roots.
#[derive(Clone, serde::Deserialize)]
struct DirectoryOwner {
    task_id: String,
    task_root: PathBuf,
    directory_mode: Option<String>,
    #[serde(default)]
    released: bool,
    #[serde(default)]
    suspended: bool,
    repositories: Vec<DirectoryRepo>,
}
#[derive(Clone, serde::Deserialize)]
struct DirectoryRepo {
    local_worktree_path: PathBuf,
}
impl DirectoryOwner {
    fn from_binding(b: &Value) -> Self {
        Self {
            task_id: s(&b["task_id"]).to_owned(),
            task_root: PathBuf::from(s(&b["task_root"])),
            directory_mode: b["directory_mode"].as_str().map(str::to_owned),
            released: b["released"].as_bool().unwrap_or(false),
            suspended: b["suspended"].as_bool().unwrap_or(false),
            repositories: arr(&b["repositories"])
                .iter()
                .map(|r| DirectoryRepo {
                    local_worktree_path: PathBuf::from(s(&r["local_worktree_path"])),
                })
                .collect(),
        }
    }
}
struct BindingCache {
    task_id: String,
    stamp: metadata::Stamp,
    roots_digest: String,
    sidecar: Option<(PathBuf, metadata::Stamp)>,
    value: Value,
}
#[derive(Default)]
struct BindingMemo {
    cache: Option<BindingCache>,
    loaded: Option<(String, metadata::Stamp)>,
    loaded_sidecar: Option<(PathBuf, metadata::Stamp)>,
    uncacheable: Option<String>,
}
struct StagingMemo {
    stamp: Option<metadata::Stamp>,
    sha: String,
    key: String,
    staging: String,
}

struct CachedRepoScan {
    key: String,
    epoch: u64,
    head: String,
}
struct CachedScan {
    binding_key: String,
    manifest: Value,
    metrics: Vec<Value>,
    repos: Vec<CachedRepoScan>,
    sequence_digest: Option<String>,
}
type ScanIdentity = Vec<(String, PathBuf, String)>;
/// Short-lived context for one user operation spanning `prepare ->
/// stage_delivery -> reconcile`. Cleared on task switch, cancel, suspend,
/// binding changes or process restart (a new `Collaboration`).
struct OperationContext {
    task_id: String,
    binding_id: String,
    scan: Option<CachedScan>,
}

pub struct Collaboration {
    home: PathBuf,
    dir: PathBuf,
    instance: String,
    objects: objects::Objects,
    index: scan::Index,
    transports: HashMap<String, transport::CacheEntry>,
    overlay: Option<(String, Value)>,
    owners: std::sync::Mutex<HashMap<PathBuf, (metadata::Stamp, DirectoryOwner)>>,
    binding: Mutex<BindingMemo>,
    staging: Mutex<HashMap<String, StagingMemo>>,
    validated_paths: Mutex<HashSet<String>>,
    candidates: HashMap<String, precheckout::Candidate>,
    cuts: HashMap<String, (Value, Value, Value)>,
    op: Option<OperationContext>,
    pending_sequence_digest: Option<String>,
    pending_sequence_context: bool,
    proof_cache: delivery::ProofCache,
}
impl Collaboration {
    pub fn new(home: &Path, app: Option<tauri::AppHandle>) -> Result<Self> {
        let dir = child(&resources::state(home, "collaboration"), "collaboration")?;
        let mut index = scan::Index::default();
        index.app = app;
        Ok(Self {
            objects: objects::Objects::open(&dir)?,
            home: home.into(),
            dir,
            instance: id(),
            index,
            transports: HashMap::new(),
            overlay: None,
            owners: Default::default(),
            binding: Mutex::new(BindingMemo::default()),
            staging: Mutex::new(HashMap::new()),
            validated_paths: Mutex::new(HashSet::new()),
            candidates: HashMap::new(),
            cuts: HashMap::new(),
            op: None,
            pending_sequence_digest: None,
            pending_sequence_context: false,
            proof_cache: delivery::ProofCache::default(),
        })
    }
    fn clear_operation(&mut self) {
        self.op = None;
        self.pending_sequence_digest = None;
        self.pending_sequence_context = false;
        self.proof_cache.clear();
    }
    fn detach(&mut self, t: &str, keep: bool) {
        self.index.close(t, keep);
        self.cuts.remove(t);
        if keep {
            // Suspend only releases local occupancy. Content-addressed proofs
            // and the delta-transport status base for this task stay valid
            // until leave/explicit cleanup/capacity eviction.
            self.transports.retain(|task, _| task == t);
            self.op = None;
            self.pending_sequence_digest = None;
            self.pending_sequence_context = false;
        } else {
            self.transports.remove(t);
            self.overlay = None;
            self.clear_operation();
        }
    }
    fn roots(&self) -> Result<Vec<PathBuf>> {
        resources::roots(&read(self.dir.parent().unwrap().join("host.json"))?)
    }
    fn file(&self, t: &str) -> Result<PathBuf> {
        Ok(self
            .dir
            .join("bindings")
            .join(format!("{}.json", identifier(t)?)))
    }
    fn persist(&self, b: &Value) -> Result<()> {
        let _span = metrics::phase("persist");
        let task = s(&b["task_id"]);
        let file = self.file(task)?;
        let sidecar = storage::save_binding(&self.dir, &file, b)?;
        let stamp = metadata::file_stamp(&file).filter(|s| s.reliable());
        let sidecar_stamp = sidecar
            .as_ref()
            .and_then(|path| metadata::file_stamp(path).filter(|s| s.reliable()))
            .map(|stamp| (sidecar.clone().unwrap(), stamp));
        {
            let mut memo = self.binding.lock();
            memo.cache = None;
            memo.loaded = None;
            memo.loaded_sidecar = None;
            if let Some(stamp) = &stamp {
                memo.loaded = Some((task.to_owned(), stamp.clone()));
                memo.loaded_sidecar = sidecar_stamp;
                if memo.uncacheable.as_deref() == Some(task) {
                    memo.uncacheable = None;
                }
            }
        }
        let mut owners = self.owners.lock().map_err(|_| anyhow!("目录索引已失效"))?;
        if let Some(stamp) = stamp {
            owners.insert(file, (stamp, DirectoryOwner::from_binding(b)));
        } else {
            owners.remove(&file);
        }
        Ok(())
    }
    fn bindings(&self) -> Result<Vec<DirectoryOwner>> {
        let _span = metrics::phase("ownership");
        let dir = self.dir.join("bindings");
        let mut paths = vec![];
        if dir.exists() {
            for e in fs::read_dir(&dir)? {
                let path = e?.path();
                if path.extension().is_some_and(|x| x == "json") {
                    paths.push(path);
                }
            }
        }
        metrics::count("n_owner_files", paths.len() as u64);
        // Cache only the ownership projection, never directory membership.
        // Re-enumerate the binding directory and check NTFS identity on every call.
        let mut cached = vec![];
        let mut fresh = HashMap::new();
        #[cfg(windows)]
        if !paths.is_empty() {
            let names: Vec<_> = paths
                .iter()
                .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
                .collect();
            let stamps = metadata::inventory(&dir, names.iter())?;
            let previous = self.owners.lock().map_err(|_| anyhow!("目录索引已失效"))?;
            paths.retain(|path| {
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    return true;
                };
                let Some(stamp) = stamps.get(name).filter(|s| s.reliable()) else {
                    return true;
                };
                if let Some((_, v)) = previous.get(path).filter(|(s, _)| s == stamp) {
                    cached.push(v.clone());
                    fresh.insert(path.clone(), (stamp.clone(), v.clone()));
                    false
                } else {
                    true
                }
            });
            metrics::count("n_owner_reused", cached.len() as u64);
        }
        #[cfg(windows)]
        let before = metadata::inventory(
            &dir,
            paths
                .iter()
                .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .iter(),
        )?;

        let read_owners = |batch: &[PathBuf]| -> Result<Vec<DirectoryOwner>> {
            batch
                .iter()
                .map(|path| {
                    let data = fs::read(absolute(path)?)?;
                    Ok(serde_json::from_slice(
                        data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&data),
                    )?)
                })
                .collect()
        };
        let rows = if paths.len() < 6 {
            read_owners(&paths)?
        } else {
            let size = paths.len().div_ceil(3);
            let (a, rest) = paths.split_at(size);
            let (b, c) = rest.split_at(size);
            let (mut rows, (second, third)) = metrics::parallel(
                || read_owners(a),
                || metrics::parallel(|| read_owners(b), || read_owners(c)),
            )?;
            rows.extend(second);
            rows.extend(third);
            rows
        };
        #[cfg(windows)]
        if !paths.is_empty() {
            let names: Vec<_> = paths
                .iter()
                .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
                .collect();
            let after = metadata::inventory(&dir, names.iter())?;
            ensure!(
                before == after && after.len() == paths.len(),
                "目录绑定已变化，请重新核验"
            );
            for ((key, row), name) in paths.iter().zip(&rows).zip(names) {
                fresh.insert(key.clone(), (after[&name].clone(), row.clone()));
            }
        }
        *self.owners.lock().map_err(|_| anyhow!("目录索引已失效"))? = fresh;
        cached.extend(rows);
        Ok(cached)
    }
    fn managed(&self) -> Result<Value> {
        let mut roots = BTreeSet::new();
        for v in self.bindings()? {
            if v.released {
                continue;
            }
            if v.directory_mode.as_deref() == Some("MAPPED") {
                roots.extend(v.repositories.into_iter().map(|r| r.local_worktree_path))
            } else {
                roots.insert(v.task_root);
            }
        }
        let file = registry(&self.home);
        let next = json!(roots);
        if load(&file, Value::Null)? != next {
            save(&file, &next)?;
        }
        Ok(json!({"managed_roots":roots}))
    }
    fn validate_loaded(&self, b: &mut Value, t: &str) -> Result<bool> {
        ensure!(
            b["task_id"] == t && b["repositories"].is_array(),
            "COLLABORATION_DIRECTORY_IDENTITY_CHANGED"
        );
        let roots = self.roots()?;
        let mapped = b["directory_mode"] == "MAPPED";
        let task = inside(
            s(&b["task_root"]),
            if mapped {
                std::slice::from_ref(&self.dir)
            } else {
                &roots
            },
        )?;
        for r in arr(&b["repositories"]) {
            inside(
                path(r),
                if mapped {
                    &roots
                } else {
                    std::slice::from_ref(&task)
                },
            )?;
            ensure!(
                !mapped || r["local_worktree_path"] == r["mapped_repo_root"],
                "COLLABORATION_DIRECTORY_IDENTITY_CHANGED"
            )
        }
        let writing = b.get("writing").is_some_and(|v| !v.is_null());
        write::recover(&self.dir, b)?;
        Ok(writing)
    }
    fn load(&self, t: &str) -> Result<Value> {
        let _span = metrics::phase("binding");
        let file = self.file(t)?;
        let current = metadata::file_stamp(&file);
        let roots_file = self.dir.parent().unwrap().join("host.json");
        let roots_digest = fs::read(&roots_file).ok().map(|bytes| sha(&bytes));
        let cached = {
            let mut memo = self.binding.lock();
            memo.loaded = None;
            memo.loaded_sidecar = None;
            memo.uncacheable = None;
            let hit = memo.cache.as_ref().is_some_and(|entry| {
                let sidecar_ok = match &entry.sidecar {
                    Some((path, expected)) => {
                        metadata::file_stamp(path).filter(|s| s.reliable())
                            == Some(expected.clone())
                    }
                    None => true,
                };
                entry.task_id == t
                    && current
                        .as_ref()
                        .is_some_and(|stamp| stamp.reliable() && *stamp == entry.stamp)
                    && roots_digest.as_deref() == Some(entry.roots_digest.as_str())
                    && sidecar_ok
            });
            if hit {
                metrics::count("n_binding_cache_hit", 1);
                let entry = memo.cache.take().expect("checked cache");
                memo.loaded = Some((t.to_owned(), entry.stamp));
                memo.loaded_sidecar = entry.sidecar;
                Some(entry.value)
            } else {
                if memo.cache.as_ref().is_some_and(|entry| entry.task_id == t) {
                    memo.cache = None;
                }
                None
            }
        };
        if let Some(b) = cached {
            return Ok(b);
        }
        if !file.try_exists()? {
            return Ok(Value::Null);
        }
        let (mut b, sidecar_path) = storage::read_binding(&self.dir, &file)?;
        let sidecar_stamp = sidecar_path
            .as_ref()
            .and_then(|path| metadata::file_stamp(path).filter(|s| s.reliable()))
            .map(|stamp| (sidecar_path.clone().unwrap(), stamp));
        let special = self.validate_loaded(&mut b, t)?;
        if let Some(stamp) = current.filter(|stamp| stamp.reliable()) {
            let mut memo = self.binding.lock();
            memo.loaded = Some((t.to_owned(), stamp));
            memo.loaded_sidecar = sidecar_stamp;
            if special {
                memo.uncacheable = Some(t.to_owned());
            }
        }
        Ok(b)
    }
    fn store_binding(&self, t: &str, b: Value) {
        if b.is_null() {
            return;
        }
        let Ok(file) = self.file(t) else {
            return;
        };
        let current = metadata::file_stamp(&file);
        let roots_digest = fs::read(self.dir.parent().unwrap().join("host.json"))
            .ok()
            .map(|bytes| sha(&bytes));
        let mut memo = self.binding.lock();
        let special = memo.uncacheable.as_deref() == Some(t);
        let expected = memo
            .loaded
            .take()
            .filter(|(task, _)| task == t)
            .map(|(_, stamp)| stamp);
        let loaded_sidecar = memo.loaded_sidecar.take();
        if memo.uncacheable.as_deref() == Some(t) {
            memo.uncacheable = None;
        }
        if special {
            return;
        }
        let sidecar = match loaded_sidecar {
            Some((path, expected)) => {
                if metadata::file_stamp(&path).filter(|s| s.reliable()) != Some(expected.clone()) {
                    return;
                }
                Some((path, expected))
            }
            None => None,
        };
        if let (Some(stamp), Some(expected), Some(roots_digest)) = (current, expected, roots_digest)
        {
            if stamp.reliable() && stamp == expected {
                memo.cache = Some(BindingCache {
                    task_id: t.to_owned(),
                    stamp,
                    roots_digest,
                    sidecar,
                    value: b,
                });
            }
        }
    }
    fn binding_summary(b: &Value) -> Value {
        json!({
            "task_id": b["task_id"],
            "binding_id": b["binding_id"],
            "directory_mode": b["directory_mode"],
            "released": b["released"],
            "suspended": b["suspended"],
            "baseline": if b["baseline"].is_object() { transport::metadata(&b["baseline"]) } else { Value::Null },
            "repositories": arr(&b["repositories"]).iter().map(|r| json!({
                "task_repository_id": r["task_repository_id"],
                "local_worktree_path": r["local_worktree_path"],
                "mapped_repo_root": r["mapped_repo_root"],
                "repo_url": r["repo_url"],
                "generation": r["generation"],
            })).collect::<Vec<_>>(),
        })
    }
    fn describe(&self, p: &Value) -> Result<Value> {
        let client = self.home.join("collaboration-client.json");
        if !client.exists() {
            save(&client, &json!({"client_id":id()}))?
        }
        let t = p.get("task_id").map(|x| identifier(s(x))).transpose()?;
        let mapped = p["directory_mode"] == "MAPPED";
        let root = (!mapped).then(|| self.home.join("collaboration-workspaces"));
        let task = root.as_ref().and_then(|r| t.map(|t| r.join(t)));
        let mut repos = vec![];
        for r in arr(&p["repositories"]) {
            let path = if mapped {
                r["local_path"].clone()
            } else if let Some(task) = &task {
                json!(child(task, scan::safe(s(&r["rel_path"]))?)?)
            } else {
                Value::Null
            };
            repos.push(json!({"task_repository_id":rid(r),"local_worktree_path":path}))
        }
        Ok(
            json!({"client_id":read(client)?["client_id"],"instance_id":self.instance,"mapped_repositories":1,"workspace_root":root,"task_root":task,"repositories":repos}),
        )
    }
    pub fn execute(&mut self, command: &Value) -> Result<Value> {
        let p = &command["payload"];
        let field = |key: &str| {
            p.get(key)
                .and_then(Value::as_str)
                .or_else(|| command.get(key).and_then(Value::as_str))
                .map(str::to_owned)
        };
        let meta = metrics::TraceMeta {
            trace_id: field("trace_id"),
            operation_id: field("operation_id"),
            parent_op_id: field("parent_op_id"),
            task_id: field("task_id"),
        };
        // Mutable facts (digest memoization, remote probes and permit checks)
        // are scoped to this top-level command only; immutable patch proofs
        // stay in `Collaboration::proof_cache` across commands.
        let _operation = delivery::begin_operation();
        metrics::measure_with_meta(&self.dir.clone(), s(&command["kind"]), meta, || {
            self.execute_inner(command)
        })
    }
    fn execute_inner(&mut self, command: &Value) -> Result<Value> {
        let kind = s(&command["kind"]);
        let _t_payload = metrics::phase("payload_clone");
        let mut p = command["payload"].clone();
        drop(_t_payload);
        if kind == "describe" {
            return self.describe(&p);
        }
        let _lock = matches!(
            kind,
            "claim_precheckout" | "dedicate" | "prepare" | "initialize" | "release" | "suspend"
        )
        .then(|| resources::REGISTRATION.lock());
        if matches!(
            kind,
            "dedicate" | "prepare" | "stage_mappings" | "inspect_mappings"
        ) {
            identifier(s(&p["task_id"]))?;
            let mut list = vec![];
            if kind == "prepare" && p["directory_mode"] != "MAPPED" {
                if s(&p["workspace_root"]).is_empty() {
                    p["workspace_root"] = json!(self.home.join("collaboration-workspaces"))
                }
                let root = absolute(Path::new(s(&p["workspace_root"])))?;
                ensure!(root.parent().is_some(), "INVALID_ALLOWED_ROOTS");
                fs::create_dir_all(&root)?;
                list.push(root.to_string_lossy().into_owned())
            }
            list.extend(
                binding::inputs(&p)?
                    .iter()
                    .map(|r| s(&r["local_path"]).to_owned()),
            );
            resources::grant(self.dir.parent().unwrap(), &list, false)?;
        }
        self.index.metrics.clear();
        self.pending_sequence_digest = None;
        self.pending_sequence_context = false;
        let mut result = self.dispatch(kind, &mut p);
        let _transport = metrics::phase("encode");
        if matches!(kind, "prepare" | "initialize") {
            let _t = metrics::phase("managed");
            let sync = self.managed();
            if result.is_ok() {
                sync?;
            }
        }
        if result.is_err() {
            self.objects.flush()?;
            return result;
        }
        let value = result.as_mut().unwrap();
        if p["json_transport"] == true {
            Ok(Value::String(value.to_string()))
        } else {
            result
        }
    }
    fn dispatch(&mut self, kind: &str, p: &mut Value) -> Result<Value> {
        if kind == "prepare" {
            // A new prepare starts a fresh operation context; proofs stay.
            self.op = None;
        }
        match kind {
            "cache_objects" => return self.objects.receive(&p["objects"]),
            "read_object" => {
                let key = s(&p["sha256"]);
                return match self.objects.get(key) {
                    Ok(data) => Ok(json!({"sha256":key,"content":B64.encode(data)})),
                    Err(e)
                        if p["optional"] == true
                            && e.to_string() == "LOCAL_CONTENT_OBJECT_MISSING" =>
                    {
                        Ok(Value::Null)
                    }
                    Err(e) => Err(e),
                };
            }
            "missing_objects" => {
                return Ok(json!({"missing":self.objects.missing(arr(&p["sha256"]))?}))
            }
            "claim_precheckout" => return self.claim_precheckout(p),
            "discard_precheckout" => return self.discard_precheckout(p),
            "dedicate" => return self.dedicate(p),
            "stage_mappings" | "inspect_mappings" => {
                return self.mapping(p, kind == "stage_mappings")
            }
            _ => {}
        }
        let t = identifier(s(&p["task_id"]))?.to_owned();
        let mut b = self.load(&t)?;
        // A different task, a new binding or a missing binding starts a new
        // operation: drop cached scan reuse and immutable proof proofs.
        if self
            .op
            .as_ref()
            .is_some_and(|o| o.task_id != t || b.is_null() || o.binding_id != s(&b["binding_id"]))
        {
            self.clear_operation();
        }
        self.recover_advance(&mut b)?;
        if kind == "backups" {
            let out = write::history(&self.dir.join("operations"), &b)?;
            self.store_binding(&t, b);
            return Ok(out);
        }
        if kind == "task_path" {
            let out = json!(binding::resolve(&b, p)?);
            self.store_binding(&t, b);
            return Ok(out);
        }
        if kind == "cancel_checkout" {
            self.clear_operation();
            self.cuts.remove(&t);
            if b.is_null() {
                self.index.close(&t, false)
            }
            self.store_binding(&t, b);
            return Ok(Value::Null);
        }
        if kind == "binding" {
            if p["optional"] == true && b.is_null() {
                return Ok(Value::Null);
            }
            ensure!(!b.is_null(), "COLLABORATION_BINDING_MISSING");
            let out = if p["summary"] == true {
                Self::binding_summary(&b)
            } else {
                b.clone()
            };
            self.store_binding(&t, b);
            return Ok(out);
        }
        if kind != "prepare" {
            ensure!(!b.is_null(), "COLLABORATION_BINDING_MISSING")
        }
        if p["target"]["delta"].is_object() {
            let _t = metrics::phase("expand_target");
            let signed = matches!(kind, "stage_delivery" | "reconcile") && p["permit"].is_object();
            let patch = std::mem::replace(&mut p["target"], Value::Null);
            p["target"] = transport::expand_patch(&b["baseline"], patch, signed)?
        }
        if matches!(
            kind,
            "prepare" | "capture" | "stage_delivery" | "reconcile" | "restore" | "accept_input"
        ) {
            ensure!(
                b["initialization"].is_null() || !b["initialization"]["receipt"].is_null(),
                "COLLABORATION_INITIALIZATION_PENDING"
            );
            for source in [&*p, &p["target"]] {
                if source["session_generation"].is_number() {
                    ensure!(
                        source["session_generation"].as_u64()
                            >= b["metadata"]["session_generation"].as_u64(),
                        "COLLABORATION_SESSION_CHANGED"
                    )
                }
            }
        }
        if kind == "prepare" {
            return self.prepare(p, b);
        }
        let result = self.dispatch_bound(kind, p, &t, &mut b);
        if result.is_ok() {
            self.store_binding(&t, b);
        }
        result
    }
    fn dispatch_bound(
        &mut self,
        kind: &str,
        p: &mut Value,
        t: &str,
        b: &mut Value,
    ) -> Result<Value> {
        match kind {
            "initialize" => return self.initialize(b, p),
            "release" | "suspend" => {
                ensure!(
                    p["binding_id"] == b["binding_id"],
                    "COLLABORATION_BINDING_CONFLICT"
                );
                ensure!(
                    kind == "suspend" || idle(b),
                    "COLLABORATION_DELIVERY_REQUIRED"
                );
                b["released"] = json!(true);
                b["suspended"] = json!(kind == "suspend");
                self.persist(&*b)?;
                self.detach(t, kind == "suspend");
                return self.managed();
            }
            _ => {}
        }
        ensure!(
            b["released"] != true,
            "COLLABORATION_BINDING_MISSING: binding released"
        );
        match kind {
            "status" => self.status_for(&*b, None, p["verify_raw"] == true, p),
            "capture" => self.capture(&*b, p),
            "stage_delivery" => {
                let m = &p["target"];
                let g = &p["permit"];
                delivery::authorize(&*b, m, g, "stage")?;
                self.validate(&*b, m, &b["baseline"], Some(g))?;
                let stage = delivery::stage(self, &*b, m, g)?;
                b["stagedDelivery"] = stage;
                self.persist(&*b)?;
                Ok(json!({"version":g["version"]}))
            }
            "reconcile" => {
                // Re-verify the fresh apply permit and staged evidence before
                // handing the staged scan to reconcile; it still repeats
                // every live check around the write itself.
                self.prepare_reconcile(&*b, p)?;
                let result = self.reconcile(b, p, None);
                self.op = None;
                result
            }
            "restore" => {
                let result = if b["target"].is_object() {
                    // restore uses its own request; status encoding happens inside reconcile.
                    let mut request = p.clone();
                    request["target"] = b["target"].clone();
                    self.prepare_reconcile(&*b, &request)?;
                    self.restore(b, p)
                } else {
                    self.restore(b, p)
                };
                self.op = None;
                result
            }
            "accept_input" => {
                let result = (|| -> Result<Value> {
                    ensure!(idle(b), "COLLABORATION_DELIVERY_REQUIRED");
                    let saved = read(self.capture_path(t, s(&p["operation_id"])))?;
                    let captured = saved.get("manifest").unwrap_or(&saved);
                    let m = &p["target"];
                    delivery::authorize(&*b, m, &p["permit"], "input")?;
                    ensure!(
                        m["source"] == "HUMAN_HANDOFF",
                        "COLLABORATION_INPUT_RECEIPT_MISMATCH"
                    );
                    self.validate(&*b, m, captured, None)?;
                    ensure!(
                        arr(&captured["repositories"]).len() == arr(&m["repositories"]).len()
                            && transport::changes(captured, m).is_empty()
                            && transport::changes(m, captured).is_empty(),
                        "COLLABORATION_INPUT_RECEIPT_MISMATCH"
                    );
                    b["baseline"] = m.clone();
                    b["metadata"] = transport::metadata(m);
                    storage::set_baseline_ref(b)?;
                    self.persist(&*b)?;
                    self.status_for(&*b, None, false, p)
                })();
                self.op = None;
                result
            }
            _ => bail!("UNSUPPORTED_COLLABORATION_OPERATION"),
        }
    }
    fn scan_identity(b: &Value) -> Result<(String, String, ScanIdentity)> {
        let t = s(&b["task_id"]).to_owned();
        let binding = s(&b["binding_id"]).to_owned();
        let mut identity = Vec::new();
        for r in arr(&b["repositories"]) {
            identity.push((
                format!("{t}:{}:{}", rid(r), path(r).display()),
                path(r).to_path_buf(),
                gix_ops::head_oid(path(r))?,
            ));
        }
        Ok((t, binding, identity))
    }
    fn scan_reuse_ready(
        &self,
        binding_key: &str,
        identity: &[(String, PathBuf, String)],
    ) -> Result<bool> {
        if let Some(cached) = self.op.as_ref().and_then(|op| op.scan.as_ref()) {
            if cached.binding_key == binding_key
                && cached.manifest.is_object()
                && cached.repos.len() == identity.len()
            {
                for (key, root, head) in identity {
                    let Some(entry) = cached.repos.iter().find(|e| &e.key == key) else {
                        return Ok(false);
                    };
                    if entry.head != *head
                        || !self.index.scan_fresh(key, entry.epoch, head, root)?
                    {
                        return Ok(false);
                    }
                }
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn remember_scan_owned(
        &mut self,
        t: &str,
        binding: &str,
        binding_key: &str,
        identity: &[(String, PathBuf, String)],
        manifest: Value,
    ) {
        let mut repos = Vec::new();
        for (key, _, head) in identity {
            repos.push(CachedRepoScan {
                key: key.clone(),
                epoch: self.index.scan_epoch(key),
                head: head.clone(),
            });
        }
        let metrics = self.index.metrics.clone();
        self.pending_sequence_digest = None;
        self.pending_sequence_context = false;
        self.op = Some(OperationContext {
            task_id: t.to_owned(),
            binding_id: binding.to_owned(),
            scan: Some(CachedScan {
                binding_key: binding_key.to_owned(),
                manifest,
                metrics,
                repos,
                sequence_digest: None,
            }),
        });
    }
    fn remember_scan(
        &mut self,
        t: &str,
        binding: &str,
        binding_key: &str,
        identity: &[(String, PathBuf, String)],
        manifest: &Value,
    ) {
        self.remember_scan_owned(t, binding, binding_key, identity, manifest.clone());
    }
    /// Scan and retain the manifest in the operation context without cloning
    /// it; status consumes the retained value through `status_cached`.
    fn scan_into_context(&mut self, b: &Value, force: bool) -> Result<()> {
        let (t, binding, identity) = Self::scan_identity(b)?;
        let binding_key = scan_binding_key(b);
        self.pending_sequence_digest = None;
        let manifest = self.index.scan(b, &mut self.objects, false, force)?;
        self.remember_scan_owned(&t, &binding, &binding_key, &identity, manifest);
        self.pending_sequence_context = true;
        Ok(())
    }
    fn status_cached(&mut self, b: &Value, force: bool, request: &Value) -> Result<Value> {
        let local = self
            .op
            .as_mut()
            .and_then(|op| op.scan.as_mut())
            .and_then(|scan| {
                scan.manifest
                    .is_object()
                    .then(|| std::mem::take(&mut scan.manifest))
            });
        self.status_with_preview(b, local, force, transport_request(request), None)
    }
    /// Reuse the scan verified earlier in this operation (prepare or
    /// stage_delivery) only while the cached snapshot guards, cached path set,
    /// HEAD and binding fingerprint still describe the live repository.
    /// Metadata verification only: no file content is re-read and no Git runs.
    fn scan(&mut self, b: &Value, force: bool) -> Result<Value> {
        let (t, binding, identity) = Self::scan_identity(b)?;
        let binding_key = scan_binding_key(b);
        if !force && self.scan_reuse_ready(&binding_key, &identity)? {
            metrics::count("n_scan_reused", 1);
            let cached = self.op.as_ref().and_then(|op| op.scan.as_ref()).unwrap();
            self.index.metrics = cached.metrics.clone();
            self.pending_sequence_digest = cached.sequence_digest.clone();
            self.pending_sequence_context = true;
            return Ok(cached.manifest.clone());
        }
        self.pending_sequence_digest = None;
        let manifest = self.index.scan(b, &mut self.objects, false, force)?;
        self.remember_scan(&t, &binding, &binding_key, &identity, &manifest);
        self.pending_sequence_context = true;
        Ok(manifest)
    }
    /// Like `scan`, but when the operation cache is fresh consumes the cached
    /// manifest instead of cloning it for a reconciliation that will clear the
    /// operation context immediately afterwards.
    fn take_scan(&mut self, b: &Value) -> Result<Value> {
        let (t, binding, identity) = Self::scan_identity(b)?;
        let binding_key = scan_binding_key(b);
        if self.scan_reuse_ready(&binding_key, &identity)? {
            metrics::count("n_scan_reused", 1);
            let cached = self.op.as_mut().and_then(|op| op.scan.as_mut()).unwrap();
            self.index.metrics = cached.metrics.clone();
            let manifest = std::mem::take(&mut cached.manifest);
            if manifest.is_object() {
                self.pending_sequence_digest = cached.sequence_digest.take();
                self.pending_sequence_context = true;
                return Ok(manifest);
            }
        }
        self.pending_sequence_digest = None;
        let manifest = self.index.scan(b, &mut self.objects, false, false)?;
        self.remember_scan(&t, &binding, &binding_key, &identity, &manifest);
        self.pending_sequence_context = true;
        Ok(manifest)
    }
    /// Digest of the live local manifest for durable stage comparison without
    /// cloning a fresh manifest when a verified scan is already cached.
    fn scan_digest(&mut self, b: &Value) -> Result<String> {
        let (t, binding, identity) = Self::scan_identity(b)?;
        let binding_key = scan_binding_key(b);
        if self.scan_reuse_ready(&binding_key, &identity)? {
            metrics::count("n_scan_reused", 1);
            let cached = self.op.as_ref().and_then(|op| op.scan.as_ref()).unwrap();
            self.index.metrics = cached.metrics.clone();
            return delivery::manifest_digest(&cached.manifest);
        }
        let manifest = self.index.scan(b, &mut self.objects, false, false)?;
        self.remember_scan(&t, &binding, &binding_key, &identity, &manifest);
        delivery::manifest_digest(&manifest)
    }
    /// Called before reconcile/restore writes. Requires a fresh apply permit
    /// (verify re-authorizes and probes the remote + live repository identity)
    /// and proves that the staged local observation still matches HEAD, the
    /// scan epoch, the cached path set and every live stamp. A concurrent IDE
    /// write between stage and apply is rejected here.
    fn prepare_reconcile(&mut self, b: &Value, p: &Value) -> Result<()> {
        if !b["stagedDelivery"].is_object() {
            return Ok(());
        }
        let writing = p["preview"] != true || p["progressive"] == true;
        if !writing {
            return Ok(());
        }
        let Some(stage) = delivery::verify(b, &p["target"], &p["permit"])? else {
            return Ok(());
        };
        let t = s(&b["task_id"]);
        let keys: Vec<(String, String, PathBuf, u64)> = arr(&b["repositories"])
            .iter()
            .map(|r| {
                let id = rid(r).to_owned();
                let key = format!("{t}:{id}:{}", path(r).display());
                let epoch = stage["epochs"][rid(r)].as_u64().unwrap_or(0);
                (id, key, path(r).to_path_buf(), epoch)
            })
            .collect();
        let reusable = keys.iter().all(|(_, key, _, epoch)| {
            *epoch != 0 && self.index.scan_epoch(key) == *epoch && self.index.scan_cached(key)
        });
        let fresh_epochs = if reusable {
            None
        } else {
            // A fresh runtime has no in-memory stage cache: re-scan and require
            // the persisted stage observation to match the live checkout.
            let local = self.scan(b, false)?;
            if stage["local"].is_object() {
                ensure!(
                    local == stage["local"],
                    "本地文件在核对后发生变化，请重新接收"
                );
            } else {
                ensure!(
                    !s(&stage["local_digest"]).is_empty()
                        && delivery::manifest_digest(&local)? == s(&stage["local_digest"]),
                    "本地文件在核对后发生变化，请重新接收"
                );
            }
            let mut epochs = BTreeMap::new();
            for (_, key, _, _) in &keys {
                let epoch = self.index.scan_epoch(key);
                ensure!(
                    epoch != 0 && self.index.scan_cached(key),
                    "交付版本已变化，请重新核验"
                );
                epochs.insert(key.clone(), epoch);
            }
            Some(epochs)
        };
        let mut epochs = Vec::new();
        for (id, key, root, staged_epoch) in keys {
            let head = gix_ops::head_oid(&root)?;
            ensure!(
                stage["heads"][&id] == json!(head),
                "交付版本已变化，请重新核验"
            );
            let index_path = absolute(&scan::repository_paths(repo(b, &id), &root)?.0)?;
            ensure!(
                stage["indexes"][&id] == json!(sha(fs::read(&index_path)?)),
                "暂存区在核对后发生了变化，请重新接收"
            );
            ensure!(
                self.index.cache_stamps_match(&key, &root, Some(&head))?,
                "本地文件在核对后发生变化，请重新接收"
            );
            let epoch = fresh_epochs
                .as_ref()
                .map_or(staged_epoch, |epochs| epochs[&key]);
            ensure!(
                epoch != 0 && self.index.scan_epoch(&key) == epoch && self.index.scan_cached(&key),
                "交付版本已变化，请重新核验"
            );
            epochs.push((key, epoch));
        }
        // Surface the metrics of the scan whose verified result reconcile is
        // about to reuse, without running another scan.
        if let Some(cached) = self.op.as_ref().and_then(|op| op.scan.as_ref()) {
            if epochs.iter().all(|(key, epoch)| {
                cached
                    .repos
                    .iter()
                    .any(|repo| &repo.key == key && repo.epoch == *epoch)
            }) {
                self.index.metrics = cached.metrics.clone();
            }
        }
        Ok(())
    }
    fn sequence(&self, b: &Value, m: &Value, precomputed: Option<&str>) -> Result<(Value, String)> {
        let file = self
            .dir
            .join("indexes")
            .join(format!("{}-sequence.json", s(&b["task_id"])));
        let mut prior = load(&file, json!({"digest":"","sequence":0}))?;
        let digest = match precomputed {
            Some(digest) => digest.to_owned(),
            None => sequence_digest(m)?,
        };
        if prior["digest"] != digest {
            prior["digest"] = json!(digest);
            prior["sequence"] = json!(prior["sequence"].as_u64().unwrap_or_default() + 1);
            save(file, &prior)?
        }
        Ok((prior["sequence"].clone(), digest))
    }
    fn status_for(
        &mut self,
        b: &Value,
        local: Option<Value>,
        force: bool,
        request: &Value,
    ) -> Result<Value> {
        self.status_with_preview(b, local, force, transport_request(request), None)
    }
    fn status_with_preview(
        &mut self,
        b: &Value,
        local: Option<Value>,
        force: bool,
        request: Option<&Value>,
        preview: Option<&Value>,
    ) -> Result<Value> {
        let _t = metrics::phase("status_fields");
        let mut v = if request.is_some() {
            transport::status_fields_delta(b)
        } else {
            transport::status_fields(b)
        };
        let local = match local.map(Ok).unwrap_or_else(|| self.scan(b, force)) {
            Ok(x) => x,
            Err(e) => {
                v["state"] = json!("RECOVERY_REQUIRED");
                v["errors"] = json!([e.to_string()]);
                v["local_changes"] = json!([]);
                if let Some(request) = request {
                    let _transport = metrics::phase("transport_status");
                    let current = transport::StatusCurrent::new(b, None, None, None);
                    return Ok(transport::encode_status(
                        &mut self.transports,
                        request,
                        v,
                        &current,
                    ));
                }
                return Ok(v);
            }
        };
        let _span = metrics::phase("status");
        let applied_empty = b["applied"].as_object().is_none_or(|rows| rows.is_empty());
        let equal_received = applied_empty && received_equals_baseline(b);
        let mut received_owned: Option<Value> = None;
        let received: &Value = if equal_received {
            &b["baseline"]
        } else {
            let _t = metrics::phase("status_received");
            received_owned = Some(projection::materialize_owned(
                transport::received(b),
                &b["deliveries"],
            ));
            received_owned.as_ref().expect("assigned above")
        };
        v["state"] = json!(if !arr(&b["errors"]).is_empty() {
            "RECOVERY_REQUIRED"
        } else if !arr(&b["conflicts"]).is_empty() {
            "CONFLICT_PENDING"
        } else if !s(&b["baseline"]["snapshot_id"]).is_empty() {
            "READY"
        } else {
            "PREPARED"
        });
        {
            let _t = metrics::phase("status_changes");
            v["local_changes"] = json!(transport::changes(received, &local));
        }
        {
            let _t = metrics::phase("status_sequence");
            let context_ready = self.pending_sequence_context;
            self.pending_sequence_context = false;
            let precomputed = self.pending_sequence_digest.take();
            let (sequence, digest) = self.sequence(b, &local, precomputed.as_deref())?;
            v["local_scan_seq"] = sequence;
            if context_ready {
                if let Some(scan) = self.op.as_mut().and_then(|op| op.scan.as_mut()) {
                    scan.sequence_digest = Some(digest);
                }
            }
        }
        {
            let _t = metrics::phase("status_staging");
            for r in v["repositories"].as_array_mut().into_iter().flatten() {
                if r["generation"].is_string() {
                    let tip = gix_ops::head_oid(path(r))?;
                    let key = rid(r).to_owned();
                    let staging = {
                        let _t = metrics::phase("staging_check");
                        let entry = &b["deliveries"][&key];
                        self.cached_staging(s(&b["task_id"]), &key, r, entry, &tip)?
                    };
                    r["staging"] = json!(staging);
                    r["local_head"] = json!(tip);
                }
            }
        }
        v["scan_metrics"] = json!(self.index.metrics);
        v.as_object_mut()
            .unwrap()
            .extend(write::directories(b)?.as_object().unwrap().clone());
        if let Some(request) = request {
            let encoded = {
                let _transport = metrics::phase("transport_status");
                let current = transport::StatusCurrent::new(
                    b,
                    Some(&local),
                    received_owned.as_ref(),
                    preview,
                );
                transport::encode_status(&mut self.transports, request, v, &current)
            };
            if let Some(scan) = self.op.as_mut().and_then(|op| op.scan.as_mut()) {
                if scan.manifest.is_null() {
                    scan.manifest = local;
                }
            }
            return Ok(encoded);
        }
        v["manifest"] = local;
        if let Some(received) = received_owned {
            v["received"] = received;
        }
        if let Some(preview) = preview {
            v["preview"] = preview.clone();
        }
        Ok(v)
    }
    fn cached_staging(
        &self,
        task: &str,
        repo_id: &str,
        r: &Value,
        entry: &Value,
        tip: &str,
    ) -> Result<String> {
        let root = path(r);
        let (index_path, _) = scan::repository_paths(r, root)?;
        let index_path = absolute(&index_path)?;
        let stamp = metadata::file_stamp(&index_path).filter(|s| s.reliable());
        let memo_key = format!("{task}:{repo_id}:{}", root.display());
        let mut cache = self.staging.lock();
        let sha = match cache.get(&memo_key) {
            Some(m) if stamp.is_some() && stamp == m.stamp => m.sha.clone(),
            _ => sha(fs::read(&index_path)?),
        };
        let key = format!(
            "{}|{}|{}|{}|{}|{}|{}|{}",
            task,
            repo_id,
            root.display(),
            sha,
            tip,
            s(&r["owner_tree"]),
            projection::head(r),
            s(&entry["tree"]),
        );
        if let Some(m) = cache.get(&memo_key) {
            if m.key == key && m.sha == sha {
                return Ok(m.staging.clone());
            }
        }
        let staging = advance::staging(r, entry, tip)?.to_owned();
        cache.insert(
            memo_key,
            StagingMemo {
                stamp,
                sha,
                key,
                staging: staging.clone(),
            },
        );
        Ok(staging)
    }
    fn capture_path(&self, t: &str, key: &str) -> PathBuf {
        self.dir
            .join("captures")
            .join(t)
            .join(format!("{}.json", sha(key)))
    }
    fn capture(&mut self, b: &Value, p: &Value) -> Result<Value> {
        ensure!(idle(b), "COLLABORATION_DELIVERY_REQUIRED");
        let key = s(&p["operation_id"]);
        ensure!(key.len() <= 256, "INVALID_COLLABORATION_ID");
        let file = self.capture_path(s(&p["task_id"]), key);
        let reused = !key.is_empty() && file.exists();
        let saved = if reused { read(&file)? } else { Value::Null };
        let mut m = if reused {
            saved.get("manifest").unwrap_or(&saved).clone()
        } else {
            self.scan(b, false)?
        };
        ensure!(
            m["session_generation"].as_u64() >= b["metadata"]["session_generation"].as_u64(),
            "COLLABORATION_CAPTURE_IDENTITY_CHANGED"
        );
        for field in ["session_generation", "session_revision"] {
            if let Some(value) = p.get(field) {
                ensure!(
                    !reused || *value == m[field],
                    "COLLABORATION_CAPTURE_IDENTITY_CHANGED"
                );
                m[field] = value.clone()
            }
        }
        if !reused && b["deliveries"].is_object() {
            projection::capture(b, &mut m, &mut self.objects, p["include_drafts"] == true)?;
        }
        let delta = if saved["transfer_manifest"].is_object() {
            saved["transfer_manifest"].clone()
        } else if !s(&b["baseline"]["snapshot_id"]).is_empty() {
            transport::delta(&b["baseline"], &m)
        } else {
            m.clone()
        };
        if reused {
            for v in [&m, &delta] {
                for r in arr(&v["repositories"]) {
                    scan::safe(s(&r["rel_path"]))?;
                    for f in arr(&r["files"]) {
                        scan::safe(s(&f["path"]))?;
                    }
                }
            }
        }
        let seq = if reused && saved["input_cut_seq"].is_number() {
            saved["input_cut_seq"].clone()
        } else {
            self.sequence(b, &m, None)?.0
        };
        if !key.is_empty() && !reused {
            save(
                file,
                &json!({"manifest":m,"input_cut_seq":seq,"transfer_manifest":delta}),
            )?
        }
        let mut objects = vec![];
        if p["include_objects"] != false {
            let mut seen = BTreeSet::new();
            for r in arr(&m["repositories"]) {
                for f in arr(&r["files"]) {
                    let digest = s(&f["sha256"]);
                    if seen.insert(digest) {
                        objects.push(json!({"sha256":digest,"content":B64.encode(self.objects.get(digest)?)}))
                    }
                }
            }
        }
        let status = self.status_for(
            b,
            (!reused && !b["deliveries"].is_object()).then(|| m.clone()),
            false,
            p,
        )?;
        Ok(
            json!({"manifest":if p["delta_transport"]==true{delta}else{m},"objects":objects,"input_cut_seq":seq,"status":status}),
        )
    }
}

#[cfg(test)]
mod tests;
