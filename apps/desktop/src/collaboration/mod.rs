mod advance;
mod binding;
pub use binding::task_path;
mod delivery;
mod merge;
mod metadata;
mod metrics;
mod objects;
pub(crate) mod precheckout;
mod projection;
mod scan;
mod transport;
mod write;
use crate::{common::*, resources};
use std::collections::{BTreeMap, BTreeSet, HashMap};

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
fn identifier(id: &str) -> Result<&str> {
    ensure!(valid(id, 128), "INVALID_COLLABORATION_ID");
    Ok(id)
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

pub struct Collaboration {
    home: PathBuf,
    dir: PathBuf,
    instance: String,
    objects: objects::Objects,
    index: scan::Index,
    transports: HashMap<String, Value>,
    overlay: Option<(String, Value)>,
    owners: std::sync::Mutex<HashMap<PathBuf, (metadata::Stamp, DirectoryOwner)>>,
    candidates: HashMap<String, precheckout::Candidate>,
    cuts: HashMap<String, (Value, Value, Value)>,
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
            candidates: HashMap::new(),
            cuts: HashMap::new(),
        })
    }
    fn detach(&mut self, t: &str, keep: bool) {
        self.index.close(t, keep);
        if !keep {
            self.overlay = None;
        }
        self.transports.remove(t);
        self.cuts.remove(t);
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
        save(self.file(s(&b["task_id"]))?, b)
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
        save(registry(&self.home), &json!(roots))?;
        Ok(json!({"managed_roots":roots}))
    }
    fn load(&self, t: &str) -> Result<Value> {
        let _span = metrics::phase("binding");
        let file = self.file(t)?;
        if !file.try_exists()? {
            return Ok(Value::Null);
        }
        let mut b = read(file)?;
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
        write::recover(&self.dir, &mut b)?;
        Ok(b)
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
        metrics::measure(&self.dir.clone(), s(&command["kind"]), || {
            self.execute_inner(command)
        })
    }
    fn execute_inner(&mut self, command: &Value) -> Result<Value> {
        let kind = s(&command["kind"]);
        let mut p = command["payload"].clone();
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
        let mut result = self.dispatch(kind, &mut p);
        let _transport = metrics::phase("encode");
        if matches!(kind, "prepare" | "initialize") {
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
        if p["delta_transport"] == true {
            if kind == "capture" {
                transport::status(&mut self.transports, &p, &mut value["status"])
            } else {
                transport::status(&mut self.transports, &p, value)
            }
        }
        if p["json_transport"] == true {
            Ok(Value::String(value.to_string()))
        } else {
            result
        }
    }
    fn dispatch(&mut self, kind: &str, p: &mut Value) -> Result<Value> {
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
        self.recover_advance(&mut b)?;
        if kind == "task_path" {
            return Ok(json!(binding::resolve(&b, p)?));
        }
        if kind == "cancel_checkout" {
            self.cuts.remove(&t);
            if b.is_null() {
                self.index.close(&t, false)
            }
            return Ok(Value::Null);
        }
        if kind == "backups" {
            return write::history(&self.dir.join("operations"), &b);
        }
        if kind == "binding" && p["optional"] == true {
            return Ok(b);
        }
        if kind != "prepare" {
            ensure!(!b.is_null(), "COLLABORATION_BINDING_MISSING")
        }
        if p["target"]["delta"].is_object() {
            let signed = matches!(kind, "stage_delivery" | "reconcile") && p["permit"].is_object();
            p["target"] = transport::expand_patch(&b["baseline"], p["target"].clone(), signed)?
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
        match kind {
            "prepare" => return self.prepare(p, b),
            "binding" => return Ok(b),
            "initialize" => return self.initialize(&mut b, p),
            "release" | "suspend" => {
                ensure!(
                    p["binding_id"] == b["binding_id"],
                    "COLLABORATION_BINDING_CONFLICT"
                );
                ensure!(
                    kind == "suspend" || idle(&b),
                    "COLLABORATION_DELIVERY_REQUIRED"
                );
                b["released"] = json!(true);
                b["suspended"] = json!(kind == "suspend");
                self.persist(&b)?;
                self.detach(&t, kind == "suspend");
                return self.managed();
            }
            _ => {}
        }
        ensure!(
            b["released"] != true,
            "COLLABORATION_BINDING_MISSING: binding released"
        );
        match kind {
            "status" => self.status(&b, None, p["verify_raw"] == true),
            "capture" => self.capture(&b, p),
            "stage_delivery" => {
                let m = &p["target"];
                let g = &p["permit"];
                delivery::authorize(&b, m, g, "stage")?;
                self.validate(&b, m, &b["baseline"], Some(g))?;
                let stage = delivery::stage(self, &b, m, g)?;
                b["stagedDelivery"] = stage;
                self.persist(&b)?;
                Ok(json!({"version":g["version"]}))
            }
            "reconcile" => self.reconcile(&mut b, p, None),
            "restore" => self.restore(&mut b, p),
            "accept_input" => {
                ensure!(idle(&b), "COLLABORATION_DELIVERY_REQUIRED");
                let saved = read(self.capture_path(&t, s(&p["operation_id"])))?;
                let captured = saved.get("manifest").unwrap_or(&saved);
                let m = &p["target"];
                delivery::authorize(&b, m, &p["permit"], "input")?;
                ensure!(
                    m["source"] == "HUMAN_HANDOFF",
                    "COLLABORATION_INPUT_RECEIPT_MISMATCH"
                );
                self.validate(&b, m, captured, None)?;
                ensure!(
                    arr(&captured["repositories"]).len() == arr(&m["repositories"]).len()
                        && transport::changes(captured, m).is_empty()
                        && transport::changes(m, captured).is_empty(),
                    "COLLABORATION_INPUT_RECEIPT_MISMATCH"
                );
                b["baseline"] = m.clone();
                b["metadata"] = transport::metadata(m);
                self.persist(&b)?;
                self.status(&b, None, false)
            }
            _ => bail!("UNSUPPORTED_COLLABORATION_OPERATION"),
        }
    }
    fn scan(&mut self, b: &Value, force: bool) -> Result<Value> {
        self.index.scan(b, &mut self.objects, false, force)
    }
    fn sequence(&self, b: &Value, m: &Value) -> Result<Value> {
        let file = self
            .dir
            .join("indexes")
            .join(format!("{}-sequence.json", s(&b["task_id"])));
        let mut prior = load(&file, json!({"digest":"","sequence":0}))?;
        let digest = sha(serde_json::to_vec(
            &arr(&m["repositories"])
                .iter()
                .map(|r| (rid(r), &r["files"]))
                .collect::<Vec<_>>(),
        )?);
        if prior["digest"] != digest {
            prior["digest"] = json!(digest);
            prior["sequence"] = json!(prior["sequence"].as_u64().unwrap_or_default() + 1);
            save(file, &prior)?
        }
        Ok(prior["sequence"].clone())
    }
    fn status(&mut self, b: &Value, local: Option<Value>, force: bool) -> Result<Value> {
        let mut v = transport::status_fields(b);
        let local = match local.map(Ok).unwrap_or_else(|| self.scan(b, force)) {
            Ok(x) => x,
            Err(e) => {
                v["state"] = json!("RECOVERY_REQUIRED");
                v["errors"] = json!([e.to_string()]);
                v["local_changes"] = json!([]);
                return Ok(v);
            }
        };
        let _span = metrics::phase("status");
        let received = projection::materialize_owned(transport::received(b), &b["deliveries"]);
        v["state"] = json!(if !arr(&b["errors"]).is_empty() {
            "RECOVERY_REQUIRED"
        } else if !arr(&b["conflicts"]).is_empty() {
            "CONFLICT_PENDING"
        } else if !s(&b["baseline"]["snapshot_id"]).is_empty() {
            "READY"
        } else {
            "PREPARED"
        });
        v["local_changes"] = json!(transport::changes(&received, &local));
        v["local_scan_seq"] = self.sequence(b, &local)?;
        for r in v["repositories"].as_array_mut().into_iter().flatten() {
            if r["generation"].is_string() {
                let tip = crate::git::git(path(r), &["rev-parse", "HEAD"])?;
                r["staging"] = json!(advance::staging(r, &b["deliveries"][rid(r)], &tip)?);
                r["local_head"] = json!(tip);
            }
        }
        v["manifest"] = local;
        v["received"] = received;
        v["scan_metrics"] = json!(self.index.metrics);
        v.as_object_mut()
            .unwrap()
            .extend(write::directories(b)?.as_object().unwrap().clone());
        Ok(v)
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
            self.sequence(b, &m)?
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
        let status = self.status(
            b,
            (!reused && !b["deliveries"].is_object()).then(|| m.clone()),
            false,
        )?;
        Ok(
            json!({"manifest":if p["delta_transport"]==true{delta}else{m},"objects":objects,"input_cut_seq":seq,"status":status}),
        )
    }
}

#[cfg(test)]
mod tests;
