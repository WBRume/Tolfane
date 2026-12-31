use super::gix_ops;
use super::*;
use crate::git::{git, is_sha, raw};
use ed25519_dalek::{pkcs8::DecodePublicKey, Signature, VerifyingKey};
use parking_lot::Mutex;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

/// Process-lifetime cap for immutable patch proofs on one `Collaboration`.
pub const MAX_PROOF_CACHE: usize = 64;
const PROOF_POLICY: &str = "reject-links-submodules-v1";

/// Operation-scoped caches: file digest memoization (one top-level command
/// only) and `ls-remote` suppression shared by commands that carry the same
/// valid trace id (or operation id fallback). A fresh operation gets a fresh
/// remote cache, so every new apply phase still probes the remote live.
#[derive(Default)]
struct OperationCache {
    /// Keyed by (snapshot_id, repository_id, files array address, length).
    /// The address pins the exact immutable JSON array that was measured, so a
    /// different manifest object reusing a snapshot id is never served a
    /// digest of other bytes. Cleared at every top-level command.
    digests: HashMap<(String, String, usize, usize), String>,
    remotes: HashMap<(String, String, String), ()>,
    permits: HashMap<(String, String, String), ()>,
}

#[derive(Default)]
pub(super) struct SharedOperation {
    cache: Mutex<OperationCache>,
}

#[derive(Default)]
struct OperationRegistry {
    states: HashMap<String, (Arc<SharedOperation>, u64)>,
    tick: u64,
}

const MAX_OPERATION_STATES: usize = 256;

static OPERATION_REGISTRY: LazyLock<Mutex<OperationRegistry>> =
    LazyLock::new(|| Mutex::new(OperationRegistry::default()));
static ROOT_OPERATIONS: LazyLock<Mutex<HashMap<PathBuf, Arc<SharedOperation>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

thread_local! {
    static CURRENT_OPERATION: RefCell<Option<Arc<SharedOperation>>> = const { RefCell::new(None) };
    static REGISTERED_ROOTS: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
}

pub struct OperationGuard {
    previous: Option<Arc<SharedOperation>>,
    active: Option<Arc<SharedOperation>>,
}

impl Drop for OperationGuard {
    fn drop(&mut self) {
        if let Some(active) = self.active.take() {
            let roots = REGISTERED_ROOTS.with(|roots| std::mem::take(&mut *roots.borrow_mut()));
            if !roots.is_empty() {
                let mut map = ROOT_OPERATIONS.lock();
                for root in roots {
                    if map
                        .get(&root)
                        .is_some_and(|entry| Arc::ptr_eq(entry, &active))
                    {
                        map.remove(&root);
                    }
                }
            }
        }
        CURRENT_OPERATION.with(|cache| *cache.borrow_mut() = self.previous.take());
    }
}

fn valid_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 96
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}

/// Effective association key: a valid trace id is preferred so all commands
/// of one user operation (`prepare -> stage_delivery -> reconcile`) share the
/// remote probe cache; otherwise fall back to a valid operation id.
pub fn operation_key(trace_id: Option<&str>, operation_id: Option<&str>) -> Option<String> {
    if let Some(trace) = trace_id.filter(|value| valid_token(value)) {
        return Some(format!("trace:{trace}"));
    }
    operation_id
        .filter(|value| valid_token(value))
        .map(|value| format!("operation:{value}"))
}

/// Isolated per-command scope (used by direct tests).
#[cfg(test)]
pub fn begin_operation() -> OperationGuard {
    begin_with(Arc::new(SharedOperation::default()))
}

pub fn begin_operation_key(key: Option<String>) -> OperationGuard {
    let shared = match key {
        None => Arc::new(SharedOperation::default()),
        Some(key) => {
            let mut registry = OPERATION_REGISTRY.lock();
            registry.tick += 1;
            let tick = registry.tick;
            if let Some((state, used)) = registry.states.get_mut(&key) {
                *used = tick;
                state.clone()
            } else {
                if registry.states.len() >= MAX_OPERATION_STATES {
                    if let Some(oldest) = registry
                        .states
                        .iter()
                        .min_by_key(|(_, (_, used))| *used)
                        .map(|(name, _)| name.clone())
                    {
                        registry.states.remove(&oldest);
                    }
                }
                let state = Arc::new(SharedOperation::default());
                registry.states.insert(key, (state.clone(), tick));
                state
            }
        }
    };
    shared.cache.lock().digests.clear();
    shared.cache.lock().permits.clear();
    begin_with(shared)
}

fn begin_with(shared: Arc<SharedOperation>) -> OperationGuard {
    let previous = CURRENT_OPERATION.with(|current| current.borrow_mut().replace(shared.clone()));
    REGISTERED_ROOTS.with(|roots| roots.borrow_mut().clear());
    OperationGuard {
        previous,
        active: Some(shared),
    }
}

fn current_operation() -> Option<Arc<SharedOperation>> {
    CURRENT_OPERATION.with(|current| current.borrow().clone())
}

/// Carry the active command's shared operation state into a worker thread
/// spawned by `metrics::parallel` so digest/proof memoization is shared.
pub(super) fn operation_context_for_worker() -> Option<Arc<SharedOperation>> {
    current_operation()
}

pub(super) fn enter_operation_context(
    context: Option<Arc<SharedOperation>>,
) -> Option<Arc<SharedOperation>> {
    let previous = current_operation();
    CURRENT_OPERATION.with(|cell| *cell.borrow_mut() = context);
    previous
}

pub(super) fn restore_operation_thread(previous: Option<Arc<SharedOperation>>) {
    CURRENT_OPERATION.with(|cell| *cell.borrow_mut() = previous);
}

fn normalized_root(root: &Path) -> PathBuf {
    if root.as_os_str().is_empty() {
        return PathBuf::new();
    }
    dunce::canonicalize(root).unwrap_or_else(|_| root.to_path_buf())
}

/// Bind the repositories of the active command to its operation state so
/// worker threads spawned by `metrics::parallel` resolve the same cache.
pub fn bind_repository_roots(b: &Value) {
    let Some(op) = current_operation() else {
        return;
    };
    let roots: Vec<PathBuf> = arr(&b["repositories"])
        .iter()
        .map(path)
        .filter(|root| !root.as_os_str().is_empty())
        .map(normalized_root)
        .collect();
    if roots.is_empty() {
        return;
    }
    {
        let mut map = ROOT_OPERATIONS.lock();
        for root in &roots {
            map.insert(root.clone(), op.clone());
        }
    }
    REGISTERED_ROOTS.with(|registered| registered.borrow_mut().extend(roots));
}

fn operation_for_root(root: &Path) -> Option<Arc<SharedOperation>> {
    if let Some(op) = current_operation() {
        return Some(op);
    }
    let root = normalized_root(root);
    if root.as_os_str().is_empty() {
        return None;
    }
    ROOT_OPERATIONS.lock().get(&root).cloned()
}

fn fallback_operation() -> Arc<SharedOperation> {
    current_operation().unwrap_or_else(|| Arc::new(SharedOperation::default()))
}

pub(super) fn json_digest<T: serde::Serialize>(value: &T) -> Result<String> {
    struct Sink(Sha256);
    impl std::io::Write for Sink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.update(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut sink = Sink(Sha256::new());
    serde_json::to_writer(&mut sink, value)?;
    Ok(hex::encode(sink.0.finalize()))
}

/// Deterministic digest of a complete scan manifest, covering metadata,
/// repository identity fields and every file field. Used only for native
/// durable stage comparison; iterates fields directly without building a
/// second multi-megabyte JSON serialization tree.
pub fn manifest_digest(m: &Value) -> Result<String> {
    struct Sink(Sha256);
    impl std::io::Write for Sink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.update(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut sink = Sink(Sha256::new());
    let meta = transport::without(m, &["repositories"]);
    serde_json::to_writer(&mut sink, &meta)?;
    for r in arr(&m["repositories"]) {
        let repo = transport::without(r, &["files"]);
        serde_json::to_writer(&mut sink, &repo)?;
        let files = arr(&r["files"]);
        sink.0.update((files.len() as u64).to_le_bytes());
        for f in files {
            for key in ["path", "mode", "sha256", "content_sha256"] {
                let value = s(&f[key]);
                sink.0.update((value.len() as u64).to_le_bytes());
                sink.0.update(value.as_bytes());
            }
            sink.0.update(f["size"].as_u64().unwrap_or(0).to_le_bytes());
        }
    }
    Ok(hex::encode(sink.0.finalize()))
}

pub fn digest(files: &Value) -> String {
    let mut rows = arr(files)
        .iter()
        .map(|v| {
            [
                &v["path"],
                &v["sha256"],
                &v["content_sha256"],
                &v["size"],
                &v["mode"],
            ]
        })
        .collect::<Vec<_>>();
    rows.sort_by(|a, b| s(a[0]).cmp(s(b[0])));
    // Same canonical JSON as the server; stream straight into SHA-256
    // instead of allocating a second multi-megabyte serialization buffer.
    json_digest(&rows).expect("JSON value rows are serializable")
}

/// Digest of one immutable `(snapshot_id, repository)` pair. During a single
/// operation the same files array is authenticated several times (dispatch,
/// verify, apply); memoizing avoids sorting/serializing huge manifests four
/// times while every signature check still covers every file.
fn cached_digest(m: &Value, r: &Value) -> String {
    let snapshot = m["snapshot_id"].as_str().filter(|v| !v.is_empty());
    let files = &r["files"];
    let key = snapshot.filter(|_| files.is_array()).map(|s| {
        let rows = files.as_array().expect("checked array");
        (
            s.to_owned(),
            rid(r).to_owned(),
            rows.as_ptr() as usize,
            rows.len(),
        )
    });
    let op = operation_for_root(path(r));
    if let (Some(key), Some(op)) = (&key, &op) {
        let hit = op.cache.lock().digests.get(key).cloned();
        if let Some(digest) = hit {
            metrics::count("n_digest_cache_hit", 1);
            return digest;
        }
    }
    let value = digest(&r["files"]);
    if let (Some(key), Some(op)) = (key, op) {
        op.cache.lock().digests.insert(key, value.clone());
        metrics::count("n_digest_cache_miss", 1);
    }
    value
}

pub fn message(m: &Value, g: &Value) -> Vec<u8> {
    let mut repos = vec![];
    for r in arr(&m["repositories"]) {
        repos.push(json!([
            rid(r),
            r["repository_id"],
            r["branch_name"],
            r["rel_path"],
            r["base_commit_sha"],
            cached_digest(m, r)
        ]));
    }
    repos.sort_by(|a, b| s(&a[0]).cmp(s(&b[0])));
    json!([
        "delivery",
        g["purpose"],
        g["binding_id"],
        g["expires"],
        g["version"],
        m["task_id"],
        m["snapshot_id"],
        m["source"],
        m["session_generation"],
        m["session_revision"],
        m["workspace_revision"],
        m["repository_set_digest"],
        repos,
        g["projections"]
    ])
    .to_string()
    .into_bytes()
}

pub fn authorize(b: &Value, m: &Value, g: &Value, purpose: &str) -> Result<()> {
    let _span = metrics::phase("authorize");
    let now = chrono::Utc::now().timestamp_millis();
    // The short TTL window is never extended here: an expired or far-future
    // grant is rejected exactly as before, independent of digest caching.
    ensure!(
        !s(&b["delivery_key"]).is_empty()
            && g["binding_id"] == b["binding_id"]
            && g["purpose"] == purpose
            && g["expires"]
                .as_i64()
                .is_some_and(|x| x > now && x <= now + 60000)
            && g["projections"].is_array(),
        "COLLABORATION_PERMIT_REQUIRED"
    );
    let msg = message(m, g);
    let op = arr(&b["repositories"])
        .first()
        .and_then(|r| operation_for_root(path(r)));
    let key = (
        s(&b["delivery_key"]).to_owned(),
        s(&g["signature"]).to_owned(),
        sha(&msg),
    );
    if let Some(op) = &op {
        if op.cache.lock().permits.contains_key(&key) {
            metrics::count("n_permit_cache_hit", 1);
            return Ok(());
        }
    }
    let check = || -> Result<()> {
        let key = VerifyingKey::from_public_key_der(&B64.decode(s(&b["delivery_key"]))?)?;
        let sig = Signature::from_slice(&B64.decode(s(&g["signature"]))?)?;
        key.verify_strict(&msg, &sig)?;
        Ok(())
    };
    check().context("COLLABORATION_INVALID_PERMIT")?;
    if let Some(op) = op {
        op.cache.lock().permits.insert(key, ());
        metrics::count("n_permit_cache_miss", 1);
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ProofKey {
    repo_key: String,
    base_oid: String,
    target_tree: String,
    patch_sha256: String,
    policy: String,
}

#[derive(Default)]
struct ProofState {
    entries: HashMap<ProofKey, ()>,
    order: VecDeque<ProofKey>,
}

/// Immutable, content-addressed patch proofs cached for the lifetime of this
/// `Collaboration` (bounded to `MAX_PROOF_CACHE`). Suspend keeps them; leave,
/// task/binding change, cancel, explicit clear or restart drops them.
#[derive(Clone, Default)]
pub struct ProofCache(Arc<Mutex<ProofState>>);

impl ProofCache {
    pub fn clear(&self) -> usize {
        let mut state = self.0.lock();
        let removed = state.entries.len();
        state.entries.clear();
        state.order.clear();
        removed
    }

    fn contains(&self, key: &ProofKey) -> bool {
        self.0.lock().entries.contains_key(key)
    }

    fn insert(&self, key: ProofKey) {
        let mut state = self.0.lock();
        if state.entries.contains_key(&key) {
            return;
        }
        while state.entries.len() >= MAX_PROOF_CACHE {
            let Some(oldest) = state.order.pop_front() else {
                break;
            };
            state.entries.remove(&oldest);
        }
        state.entries.insert(key.clone(), ());
        state.order.push_back(key);
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.0.lock().entries.len()
    }
}

/// Independently prove that `patch` applies to the `target` commit tree and
/// produces exactly `tree` without symlinks or submodules. Cached by the
/// immutable `(repo_key, base_oid, target_tree, patch_sha256, policy)` key;
/// a miss or any parameter change performs the full temporary-index proof.
fn prove(
    root: &Path,
    repo_key: &str,
    target: &str,
    tree: &str,
    patch: &[u8],
    cache: &ProofCache,
) -> Result<()> {
    let _span = metrics::phase("prove");
    let key = ProofKey {
        repo_key: repo_key.to_owned(),
        base_oid: target.to_owned(),
        target_tree: tree.to_owned(),
        patch_sha256: sha(patch),
        policy: PROOF_POLICY.to_owned(),
    };
    if cache.contains(&key) {
        metrics::count("n_proof_cache_hit", 1);
        return Ok(());
    }
    metrics::count("n_proof_cache_miss", 1);
    let tmp = tempfile::tempdir()?;
    let index = tmp.path().join("index");
    let index = index.to_string_lossy();
    let env = [("GIT_INDEX_FILE", index.as_ref())];
    raw(root, &["read-tree", target], &env, None)?;
    raw(
        root,
        &["apply", "--cached", "--whitespace=nowarn", "-"],
        &env,
        Some(patch),
    )?;
    ensure!(
        String::from_utf8(raw(root, &["write-tree"], &env, None)?)?.trim() == tree,
        "独立补丁与验收版本不一致"
    );
    let modes = raw(
        root,
        &["diff", "--cached", "--raw", "--no-renames", target],
        &env,
        None,
    )?;
    ensure!(
        !String::from_utf8_lossy(&modes)
            .lines()
            .any(|v| matches!(v.split_whitespace().nth(1), Some("120000" | "160000"))),
        "交付包含链接或子模块，请人工核查"
    );
    cache.insert(key);
    Ok(())
}

fn remote(op: &SharedOperation, r: &Value, tip: &str) -> Result<String> {
    let _span = metrics::phase("remote");
    let name = format!("refs/heads/{}", s(&r["branch_name"]));
    gix_ops::validate_ref_name(&name)?;
    let key = (url(r).to_owned(), name.clone(), tip.to_owned());
    if op.cache.lock().remotes.contains_key(&key) {
        metrics::count("n_remote_cache_hit", 1);
        return Ok(name);
    }
    let cwd = path(r);
    ensure!(
        git(
            cwd,
            &["ls-remote", "--refs", "--exit-code", "--", url(r), &name]
        )?
        .split_whitespace()
        .next()
            == Some(tip),
        "目标分支已更新，请等待重新核验"
    );
    op.cache.lock().remotes.insert(key, ());
    Ok(name)
}
// A moving target may fetch and create an advance journal. Keep that
// path serialized. For a stable baseline proof uses a private Git index.
fn preflight(
    b: &Value,
    g: &Value,
    dir: &Path,
    cache: &ProofCache,
    op: &Arc<SharedOperation>,
) -> Result<Value> {
    let _span = metrics::phase("preflight");
    let mut plans = json!({});
    for projection in arr(&g["projections"]) {
        let (key, tip, tree) = (s(&projection[0]), s(&projection[1]), s(&projection[2]));
        let r = repo(b, key);
        ensure!(
            r.is_object() && is_sha(tip) && is_sha(tree),
            "交付仓库或版本已改变"
        );
        let cwd = path(r);
        let repo_key = format!("{}:{}:{}", rid(r), cwd.display(), s(&r["common_git_dir"]));
        let patch = B64.decode(s(&projection[3]))?;
        ensure!(
            !patch.is_empty()
                && !url(r).is_empty()
                && gix_ops::repo_identity(cwd)?.common_git_dir
                    == Path::new(s(&r["common_git_dir"])),
            "本机仓库与交付版本不匹配"
        );
        if tip == projection::head(r) {
            let remote_op = op.clone();
            metrics::parallel(
                || remote(&remote_op, r, tip),
                || prove(cwd, &repo_key, tip, tree, &patch, cache),
            )?;
        } else {
            let reference = remote(op, r, tip)?;
            git(
                cwd,
                &[
                    "-c",
                    projection::hooks(),
                    "fetch",
                    "--no-tags",
                    "--no-write-fetch-head",
                    "--",
                    url(r),
                    &reference,
                ],
            )?;
            prove(cwd, &repo_key, tip, tree, &patch, cache)?;
        }
        let plan = advance::prepare(r, tip, tree, dir)?;
        plans[key] = plan;
    }
    Ok(plans)
}

pub fn stage(client: &mut Collaboration, b: &Value, m: &Value, g: &Value) -> Result<Value> {
    let _span = metrics::phase("stage");
    let dir = client.dir.clone();
    let cache = client.proof_cache.clone();
    let op = fallback_operation();
    let (plans, local_digest) = if !arr(&g["projections"]).is_empty()
        && arr(&g["projections"])
            .iter()
            .all(|row| row[1] == projection::head(repo(b, s(&row[0]))))
    {
        let preflight_op = op.clone();
        metrics::parallel(
            || preflight(b, g, &dir, &cache, &preflight_op),
            || {
                let _t = metrics::phase("stage_scan");
                client.scan_digest(b)
            },
        )?
    } else {
        let local_digest = {
            let _t = metrics::phase("stage_scan");
            client.scan_digest(b)?
        };
        (preflight(b, g, &dir, &cache, &op)?, local_digest)
    };
    let _t_heads = metrics::phase("stage_heads");
    // Bind the staged observation to the live HEAD and scan epoch so the
    // reconcile phase can detect concurrent IDE writes/commits between stage
    // and apply without re-reading the whole tree.
    let mut heads = json!({});
    let mut epochs = json!({});
    let mut indexes = json!({});
    for r in arr(&b["repositories"]) {
        let key = format!("{}:{}:{}", s(&b["task_id"]), rid(r), path(r).display());
        heads[rid(r)] = json!(gix_ops::head_oid(path(r))?);
        epochs[rid(r)] = json!(client.index.scan_epoch(&key));
        let index_path = absolute(&scan::repository_paths(r, path(r))?.0)?;
        indexes[rid(r)] = json!(sha(fs::read(&index_path)?));
    }
    drop(_t_heads);
    let _span = metrics::phase("overlays");
    let objects = &mut client.objects;
    let mut entries = json!({});
    for projection in arr(&g["projections"]) {
        let (key, tip, tree) = (s(&projection[0]), s(&projection[1]), s(&projection[2]));
        let r = repo(b, key);
        let cwd = path(r);
        let plan = &plans[key];
        // Reuse only our own process's immutable Git projection, never a
        // permit or a plan. Recheck the patch, remote and index on every use.
        let cache_key = sha(serde_json::to_vec(&(
            rid(r),
            cwd,
            &r["generation"],
            &repo(m, key)["base_commit_sha"],
            tip,
            tree,
        ))?);
        if let Some((_, projection)) = client.overlay.as_ref().filter(|(k, _)| k == &cache_key) {
            entries[key] = projection.clone();
            entries[key]["plan"] = plan.clone();
            entries[key]["snapshot"] = m["snapshot_id"].clone();
            metrics::count("n_cached_projections", 1);
            continue;
        }
        // All three views use immutable object ids. Avoid a second diff and
        // blob read when the task still rests on its creation commit.
        let owner = projection::overlay(cwd, tip, tree, objects)?;
        let author_base = &repo(m, key)["base_commit_sha"];
        let files = if author_base == tip {
            owner.clone()
        } else {
            projection::overlay(cwd, s(author_base), tree, objects)?
        };
        let parent = projection::overlay(cwd, tree, tip, objects)?;
        entries[key] = json!({"owner":owner,"parent":parent,"plan":plan,"files":files,"target":tip,"tree":tree,"path":cwd,"branch":r["task_branch"],"generation":r["generation"],"snapshot":m["snapshot_id"]});
        if files.as_object().is_some_and(|m| m.len() <= 4096) {
            let mut cache = entries[key].clone();
            cache.as_object_mut().unwrap().remove("plan");
            client.overlay = Some((cache_key, cache));
        }
    }
    Ok(
        json!({"local_digest":local_digest,"version":g["version"],"snapshot":m["snapshot_id"],"binding":g["binding_id"],"proof":sha(g["projections"].to_string()),"entries":entries,"heads":heads,"epochs":epochs,"indexes":indexes}),
    )
}
pub fn verify(b: &Value, m: &Value, g: &Value) -> Result<Option<Value>> {
    authorize(b, m, g, "apply")?;
    let stage = &b["stagedDelivery"];
    if arr(&g["projections"]).is_empty() && stage["snapshot"] != m["snapshot_id"] {
        return Ok(None);
    }
    ensure!(
        stage.is_object()
            && stage["snapshot"] == m["snapshot_id"]
            && stage["binding"] == g["binding_id"]
            && stage["version"] == g["version"]
            && stage["proof"] == sha(g["projections"].to_string()),
        "交付版本已变化，请重新核验"
    );
    for row in arr(&g["projections"]) {
        let key = s(&row[0]);
        let tip = s(&row[1]);
        let r = repo(b, key);
        let entry = &stage["entries"][key];
        ensure!(
            entry["target"] == tip
                && entry["tree"] == row[2]
                && entry["generation"] == r["generation"]
                && entry["path"] == r["local_worktree_path"],
            "交付目录或版本发生变化"
        );
        // A fresh operation/trace probes the remote freshly; commands of the
        // same traced operation share the probe result, and duplicate probes
        // inside this verification (pre-check + reconcile) are suppressed.
        // The repository identity is always re-read live from disk.
        let op =
            operation_for_root(path(r)).unwrap_or_else(|| Arc::new(SharedOperation::default()));
        metrics::parallel(|| remote(&op, r, tip), || scan::identity(r))?;
    }
    authorize(b, m, g, "apply")?;
    Ok(Some(stage.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(i: usize) -> ProofKey {
        ProofKey {
            repo_key: "api".to_owned(),
            base_oid: format!("{:040x}", i),
            target_tree: format!("{:040x}", i + 1),
            patch_sha256: format!("{:064x}", i + 2),
            policy: PROOF_POLICY.to_owned(),
        }
    }

    #[test]
    fn proof_cache_is_bounded_to_64_entries_and_evicts_oldest() {
        assert_eq!(MAX_PROOF_CACHE, 64);
        let cache = ProofCache::default();
        for i in 0..MAX_PROOF_CACHE {
            assert!(!cache.contains(&key(i)));
            cache.insert(key(i));
        }
        assert_eq!(cache.len(), MAX_PROOF_CACHE);
        // Re-inserting an existing key never grows or reorders the cache.
        cache.insert(key(0));
        assert_eq!(cache.len(), MAX_PROOF_CACHE);
        assert!(cache.contains(&key(0)));
        // The 65th distinct proof evicts the oldest entry only.
        cache.insert(key(MAX_PROOF_CACHE));
        assert_eq!(cache.len(), MAX_PROOF_CACHE);
        assert!(!cache.contains(&key(0)));
        assert!(cache.contains(&key(1)));
        assert!(cache.contains(&key(MAX_PROOF_CACHE)));
        assert_eq!(cache.clear(), MAX_PROOF_CACHE);
        assert_eq!(cache.len(), 0);
        assert!(!cache.contains(&key(MAX_PROOF_CACHE)));
    }
}
