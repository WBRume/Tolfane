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

/// Per-top-level-command caches: file digest memoization and duplicate
/// `ls-remote` suppression. Dropped when the command finishes, so every new
/// operation (and every fresh apply phase) re-verifies remote state.
#[derive(Default)]
struct OperationCache {
    /// Keyed by (snapshot_id, repository_id, files array address, length).
    /// The address pins the exact immutable JSON array that was measured, so a
    /// different manifest object reusing a snapshot id is never served a
    /// digest of other bytes.
    digests: HashMap<(String, String, usize, usize), String>,
    remotes: HashMap<(String, String, String), ()>,
}

thread_local! {
    static OP_CACHE: RefCell<Option<OperationCache>> = const { RefCell::new(None) };
}

pub struct OperationGuard {
    previous: Option<OperationCache>,
}

impl Drop for OperationGuard {
    fn drop(&mut self) {
        OP_CACHE.with(|cache| *cache.borrow_mut() = self.previous.take());
    }
}

/// Scope the short-lived digest/remote caches to one top-level command.
pub fn begin_operation() -> OperationGuard {
    let previous = OP_CACHE.with(|cache| cache.borrow_mut().replace(OperationCache::default()));
    OperationGuard { previous }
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
    // Same canonical JSON as the server. Borrow cells instead of allocating
    // a second inventory for each signature verification.
    sha(serde_json::to_vec(&rows).expect("JSON value rows are serializable"))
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
    if let Some(key) = &key {
        let hit = OP_CACHE.with(|cache| {
            cache
                .borrow()
                .as_ref()
                .and_then(|c| c.digests.get(key).cloned())
        });
        if let Some(digest) = hit {
            metrics::count("n_digest_cache_hit", 1);
            return digest;
        }
    }
    let value = digest(&r["files"]);
    if let Some(key) = key {
        let stored = OP_CACHE.with(|cache| {
            cache
                .borrow_mut()
                .as_mut()
                .map(|c| c.digests.insert(key, value.clone()))
                .is_some()
        });
        if stored {
            metrics::count("n_digest_cache_miss", 1);
        }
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
    let check = || -> Result<()> {
        let key = VerifyingKey::from_public_key_der(&B64.decode(s(&b["delivery_key"]))?)?;
        let sig = Signature::from_slice(&B64.decode(s(&g["signature"]))?)?;
        key.verify_strict(&message(m, g), &sig)?;
        Ok(())
    };
    check().context("COLLABORATION_INVALID_PERMIT")
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ProofKey {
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

/// Immutable patch proofs cached for the lifetime of this `Collaboration`.
/// Cleared on task switch, cancel, suspend, binding change or restart.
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
/// immutable `(base_oid, target_tree, patch_sha256, policy)` key; a miss or
/// any parameter change performs the full temporary-index verification.
fn prove(root: &Path, target: &str, tree: &str, patch: &[u8], cache: &ProofCache) -> Result<()> {
    let _span = metrics::phase("prove");
    let key = ProofKey {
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

fn remote(r: &Value, tip: &str) -> Result<String> {
    let _span = metrics::phase("remote");
    let name = format!("refs/heads/{}", s(&r["branch_name"]));
    gix_ops::validate_ref_name(&name)?;
    let key = (url(r).to_owned(), name.clone(), tip.to_owned());
    if OP_CACHE.with(|cache| {
        cache
            .borrow()
            .as_ref()
            .is_some_and(|c| c.remotes.contains_key(&key))
    }) {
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
    OP_CACHE.with(|cache| {
        if let Some(c) = cache.borrow_mut().as_mut() {
            c.remotes.insert(key, ());
        }
    });
    Ok(name)
}
// A moving target may fetch and create an advance journal. Keep that
// path serialized. For a stable baseline proof uses a private Git index.
fn preflight(b: &Value, g: &Value, dir: &Path, cache: &ProofCache) -> Result<Value> {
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
        let patch = B64.decode(s(&projection[3]))?;
        ensure!(
            !patch.is_empty()
                && !url(r).is_empty()
                && gix_ops::repo_identity(cwd)?.common_git_dir
                    == Path::new(s(&r["common_git_dir"])),
            "本机仓库与交付版本不匹配"
        );
        if tip == projection::head(r) {
            metrics::parallel(|| remote(r, tip), || prove(cwd, tip, tree, &patch, cache))?;
        } else {
            let reference = remote(r, tip)?;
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
            prove(cwd, tip, tree, &patch, cache)?;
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
    let (plans, local) = if !arr(&g["projections"]).is_empty()
        && arr(&g["projections"])
            .iter()
            .all(|row| row[1] == projection::head(repo(b, s(&row[0]))))
    {
        metrics::parallel(|| preflight(b, g, &dir, &cache), || client.scan(b, false))?
    } else {
        let local = client.scan(b, false)?;
        (preflight(b, g, &dir, &cache)?, local)
    };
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
        let index_path = absolute(Path::new(s(&r["git_index_path"])))?;
        indexes[rid(r)] = json!(sha(fs::read(&index_path)?));
    }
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
        json!({"local":local,"version":g["version"],"snapshot":m["snapshot_id"],"binding":g["binding_id"],"proof":sha(g["projections"].to_string()),"entries":entries,"heads":heads,"epochs":epochs,"indexes":indexes}),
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
        // A new apply command probes the remote freshly; the per-command
        // cache only suppresses duplicate identical probes inside this
        // synchronous verification (e.g. pre-check + reconcile), and the
        // repository identity is always re-read live from disk.
        metrics::parallel(|| remote(r, tip), || scan::identity(r))?;
    }
    authorize(b, m, g, "apply")?;
    Ok(Some(stage.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(i: usize) -> ProofKey {
        ProofKey {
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
