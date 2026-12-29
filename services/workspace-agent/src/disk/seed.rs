//! Reuse a small-file pack only for a pristine, verified Git lower.
//! A hint contains no permission bits for publication and cannot make
//! a file visible. Current Git metadata, symlinks, large files and each
//! task's private Git index are captured independently.
use super::*;
use parking_lot::Mutex;
use std::sync::Arc;

#[derive(Default)]
pub(crate) struct SeedCache {
    current: Mutex<Option<Arc<Seed>>>,
    pending: Mutex<BTreeMap<String, Value>>,
    issued: Mutex<BTreeMap<String, (Value, String, String)>>,
    pub(super) checkout: Mutex<Option<collaboration::projection::Baseline>>,
}
struct Seed {
    frozen: pack::Frozen,
    key: String,
    rows: BTreeMap<String, Value>,
    sizes: BTreeMap<String, u64>,
}

pub(super) struct Source {
    pub(super) key: String,
    checkout: PathBuf,
    lower: PathBuf,
    seed: Option<Arc<Seed>>,
}

impl Source {
    pub(super) fn select(&mut self, t: &Task) -> bool {
        self.seed = t
            .node
            .seed
            .current
            .lock()
            .clone()
            .filter(|s| s.key == self.key);
        if self.seed.is_none() {
            if let Ok(seed) = recover(t, &self.key) {
                let seed = Arc::new(seed);
                *t.node.seed.current.lock() = Some(seed.clone());
                self.seed = Some(seed);
                eprintln!("workspace-phase task={} seed_restart=hit", t.id);
            }
        }
        self.seed.is_some()
    }
    pub(super) fn candidate(t: &Task, tracked: &inventory::Modes) -> Result<Option<Self>> {
        if tracked.is_empty() || tracked.len() > 100_000 || blobs::private_root(t)?.try_exists()? {
            return Ok(None);
        }
        let Some((checkout, lower, binding)) = pristine(t)? else {
            return Ok(None);
        };
        let key = crate::joint::digest(&(binding, tracked));
        Ok(Some(Self {
            key,
            checkout,
            lower,
            seed: None,
        }))
    }
    // Metadata and large-file checks use separate paths from the frozen
    // small-file pack. Join the verifier before publishing any index.
    pub(super) fn copier<'a>(
        &self,
        t: &'a Task,
        batch: &batch::Batch,
    ) -> Option<impl FnOnce() -> Result<bool> + Send + 'a> {
        let seed = self.seed.clone()?;
        let builder = batch.builder()?;
        Some(move || builder.seed(t, &seed.frozen, &seed.sizes))
    }
    pub(super) fn lookup(&self, name: &str, path: &Path, meta: &Value) -> Result<Option<Value>> {
        let Some(seed) = &self.seed else {
            return Ok(None);
        };
        let item = seed
            .rows
            .get(name)
            .context("Unexpected file in pristine overlay")?;
        let live = inventory::small::checked_stat(path)?;
        ensure!(
            inventory::stamp(&live) == *meta
                && item["size"] == live.len()
                && item["mode"] == blobs::mode(&live),
            "Overlay entry changed"
        );
        Ok(Some(item.clone()))
    }
    pub(super) fn finish(
        self,
        t: &Task,
        files: &Value,
        tracked: &inventory::Modes,
    ) -> Result<Option<Pending>> {
        let unchanged = crate::overlay::untouched(t.node, &self.checkout, &self.lower);
        if self.seed.is_some() {
            ensure!(unchanged, "Overlay changed during pack reuse");
        } else if !unchanged {
            return Ok(None);
        }
        let entries = files.as_object().context("Invalid seed inventory")?;
        if entries.len() != tracked.len() || !entries.keys().all(|k| tracked.contains_key(k)) {
            ensure!(self.seed.is_none(), "Incomplete seed capture");
            return Ok(None);
        }
        let parent = self.lower.parent().context("Missing template")?;
        storage::seal::verify(t.node, parent)?;
        if let Some(seed) = &self.seed {
            ensure!(
                seed.rows.iter().all(|(k, v)| entries.get(k) == Some(v)),
                "Seed inventory changed"
            );
            eprintln!(
                "workspace-phase task={} seed=hit files={}",
                t.id,
                seed.rows.len()
            );
            return Ok(None);
        }
        Ok(Some(Pending::from_files(&self.key, entries)?))
    }
}

impl Pending {
    fn from_files(key: &str, entries: &serde_json::Map<String, Value>) -> Result<Self> {
        let mut sizes = BTreeMap::new();
        let mut rows = BTreeMap::new();
        for (key, item) in entries {
            if item["mode"] == "120000" || item["size"].as_u64().is_none_or(|s| s > pack::LIMIT) {
                continue;
            }
            sizes.insert(
                required(item, "sha256")?.to_owned(),
                item["size"].as_u64().unwrap(),
            );
            rows.insert(key.clone(), item.clone());
        }
        Ok(Self {
            key: key.to_owned(),
            rows,
            sizes,
        })
    }
}

pub(super) struct Pending {
    key: String,
    rows: BTreeMap<String, Value>,
    sizes: BTreeMap<String, u64>,
}
impl Pending {
    pub(super) fn publish(self, t: &Task) {
        // Losing a cache insertion must not revoke an already durable cut.
        if let Ok(frozen) = pack::Frozen::capture(t, &self.sizes) {
            eprintln!(
                "workspace-phase task={} seed=fill files={}",
                t.id,
                self.rows.len()
            );
            *t.node.seed.current.lock() = Some(Arc::new(Seed {
                frozen,
                key: self.key,
                rows: self.rows,
                sizes: self.sizes,
            }));
        }
    }
}

// The slot contains three identifiers, never an extra pack, private
// content, a path from a caller, a visibility flag or a grant. The exact
// donor cut must already match this node's sealed small-file inventory.
pub(super) fn retain(t: &Task, descriptor: &Value, files: &Value) {
    let Some(seed) = t.node.seed.current.lock().clone() else {
        return;
    };
    let Some(files) = files.as_object() else {
        return;
    };
    let count = files
        .values()
        .filter(|v| v["mode"] != "120000" && v["size"].as_u64().is_some_and(|n| n <= pack::LIMIT))
        .count();
    if seed.rows.len() == count
        && seed
            .rows
            .iter()
            .all(|(name, item)| files.get(name) == Some(item))
    {
        let _ = t.node.put(
            "snapshot.seed",
            "last",
            &json!({"id":t.id,"key":seed.key,"cut":descriptor["key"]}),
        );
    }
}

fn recover(t: &Task, key: &str) -> Result<Seed> {
    let hint = t
        .node
        .get("snapshot.seed", "last")?
        .context("No retained cut")?;
    let id = required(&hint, "id")?;
    segment(id)?;
    ensure!(hint["key"] == key && id != t.id, "Different baseline");
    let donor = Task {
        id,
        node: t.node,
        root: child(&t.node.root, &format!("tasks/{id}"))?,
        state: t.node.get("tasks", id)?.context("Retired task")?,
    };
    let cut = snapshot::load_key(&donor, required(&hint, "cut")?)?;
    let p = Pending::from_files(key, cut["files"].as_object().context("Invalid cut")?)?;
    let frozen = pack::Frozen::prefix(t, id, &p.sizes)?;
    Ok(Seed {
        frozen,
        rows: p.rows,
        key: p.key,
        sizes: p.sizes,
    })
}

// One-use handoff from the initial undo checkpoint to collaboration.
// Never accepted from the caller. A missing hint means a physical scan.
fn pristine(t: &Task) -> Result<Option<(PathBuf, PathBuf, String)>> {
    let [entry] = t.entries()? else {
        return Ok(None);
    };
    if t.node.strategy != "xfs_reflink" {
        return Ok(None);
    }
    let name = required(entry, "relative")?;
    let root = join(&t.root, name)?;
    if name != "." {
        let mut contents = fs::read_dir(&t.root)?;
        if contents
            .next()
            .transpose()?
            .is_none_or(|e| e.path() != root)
            || contents.next().is_some()
        {
            return Ok(None);
        }
    }
    let pool = required(entry, "key")?;
    let commit = required(entry, "sha")?;
    let lower = child(&t.node.root, &format!("templates/{pool}/{commit}/tree"))?;
    if !crate::overlay::untouched(t.node, &root, &lower) {
        return Ok(None);
    }
    let parent = lower.parent().context("template missing")?;
    storage::seal::verify(t.node, parent)?;
    let seal = fs::read_to_string(child(parent, ".ready")?)?;
    Ok(Some((
        root,
        lower,
        crate::joint::digest(&(name, pool, commit, seal)),
    )))
}

pub(super) fn remember(t: &Task, descriptor: &Value) -> Result<()> {
    let Some((_, _, key)) = pristine(t)? else {
        return Ok(());
    };
    let mut pending = t.node.seed.pending.lock();
    if pending.len() >= 16 {
        pending.pop_first();
    }
    pending.insert(t.id.to_owned(), json!({"key":key,"descriptor":descriptor}));
    Ok(())
}

// A proof can be consumed once by each publication boundary. Only verified
// pristine, single-repository overlays qualify. No RPC accepts a proof.
fn current(t: &Task, record: &Value) -> Result<bool> {
    let Some((_, _, key)) = pristine(t)? else {
        return Ok(false);
    };
    if record["key"] != key {
        return Ok(false);
    }
    let binding = &record["descriptor"]["repositories"][0];
    let repo = t.repo(required(binding, "repo_rel_path")?)?;
    let lock = repo.gate()?;
    let waiting = std::time::Instant::now();
    let _guard = lock.maintenance.read();
    eprintln!(
        "workspace-phase task={} seed_wait_ms={}",
        t.id,
        waiting.elapsed().as_millis()
    );
    Ok(
        repo.git(&["rev-parse", "HEAD"])? == required(binding, "head")?
            && repo.git(&["rev-parse", "--abbrev-ref", "HEAD"])? == required(binding, "branch")?
            && blobs::hash(&inventory::index(&repo)?)?.raw == required(binding, "index")?,
    )
}

pub(super) fn captured(t: &Task) -> Result<Option<(Value, Value)>> {
    let Some(record) = t.node.seed.pending.lock().remove(t.id) else {
        return Ok(None);
    };
    let descriptor = &record["descriptor"];
    let binding = &descriptor["repositories"][0];
    let name = required(binding, "repo_rel_path")?;
    let repo = t.repo(name)?;
    let cut = snapshot::load(t, descriptor)?;
    // A staged deletion or untracked file requires a physical scan. Do not
    // hold the shared repository write lock while loading the cut.
    let tracked = inventory::tracked(&repo)?;
    let prefix = inventory::prefix(name);
    let files = cut["files"].as_object().context("missing initial files")?;
    if tracked.len() != files.len()
        || !tracked
            .keys()
            .all(|path| files.contains_key(&format!("{prefix}{path}")))
        || !current(t, &record)?
    {
        return Ok(None);
    }
    eprintln!("workspace-phase task={} input=checkpoint", t.id);
    Ok(Some((cut, record)))
}

pub(super) fn authorize(t: &Task, record: Value, input: &str, digest: &str) {
    let mut issued = t.node.seed.issued.lock();
    if issued.len() >= 16 {
        issued.pop_first();
    }
    issued.insert(
        t.id.to_string(),
        (record, input.to_owned(), digest.to_owned()),
    );
}

// The joint anchor was independently verified against Git. Equality of
// its path/mode/hash inventory is required in addition to the live proof.
pub(crate) fn matches_anchor(node: &Node, id: &str, input: &str, digest: &str) -> Result<bool> {
    let Some((record, snapshot_id, verified)) = node.seed.issued.lock().remove(id) else {
        return Ok(false);
    };
    if snapshot_id != input || verified != digest {
        return Ok(false);
    }
    let task = Task {
        id,
        node,
        root: child(&node.root, &format!("tasks/{id}"))?,
        state: node.get("tasks", id)?.context("missing task")?,
    };
    if !current(&task, &record)? {
        return Ok(false);
    }
    eprintln!("workspace-phase task={id} installed=checkpoint");
    Ok(true)
}
pub(super) fn forget(t: &Task) {
    t.node.seed.issued.lock().remove(t.id);
    t.node.seed.pending.lock().remove(t.id);
}
