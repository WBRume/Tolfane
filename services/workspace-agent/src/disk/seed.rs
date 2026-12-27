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
    pub(super) fn prime(&mut self, t: &Task, batch: &batch::Batch) -> Result<()> {
        if let Some(seed) = &self.seed {
            if !batch.seed(t, &seed.frozen, &seed.sizes)? {
                self.seed = None;
            }
        }
        Ok(())
    }
    pub(super) fn lookup(&self, name: &str, path: &Path, meta: &Value) -> Result<Option<Value>> {
        let Some(seed) = &self.seed else {
            return Ok(None);
        };
        let item = seed
            .rows
            .get(name)
            .context("Unexpected file in pristine overlay")?;
        let (_, live) = inventory::small::checked_open(path)?;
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
        Ok(Some(Pending {
            key: self.key,
            rows,
            sizes,
        }))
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

pub(super) fn captured(t: &Task) -> Result<Option<Value>> {
    let Some(record) = t.node.seed.pending.lock().remove(t.id) else {
        return Ok(None);
    };
    let Some((_, _, key)) = pristine(t)? else {
        return Ok(None);
    };
    if record["key"] != key {
        return Ok(None);
    }
    let descriptor = &record["descriptor"];
    let binding = &descriptor["repositories"][0];
    let name = required(binding, "repo_rel_path")?;
    let repo = t.repo(name)?;
    let lock = repo.lock()?;
    let _guard = lock.lock();
    if repo.git(&["rev-parse", "HEAD"])? != required(binding, "head")?
        || repo.git(&["rev-parse", "--abbrev-ref", "HEAD"])? != required(binding, "branch")?
        || blobs::hash(&inventory::index(&repo)?)?.raw != required(binding, "index")?
    {
        return Ok(None);
    }
    let cut = snapshot::load(t, descriptor)?;
    // A Git index with staged deletions, ignored or untracked paths requires
    // the regular scan, including its ignore and path visibility checks.
    let tracked = inventory::tracked(&repo)?;
    let prefix = inventory::prefix(name);
    let files = cut["files"].as_object().context("missing initial files")?;
    if tracked.len() != files.len()
        || !tracked
            .keys()
            .all(|path| files.contains_key(&format!("{prefix}{path}")))
    {
        return Ok(None);
    }
    if pristine(t)?.is_none_or(|(_, _, live)| live != key) {
        return Ok(None);
    }
    eprintln!("workspace-phase task={} input=checkpoint", t.id);
    Ok(Some(cut))
}

pub(super) fn forget(t: &Task) {
    t.node.seed.pending.lock().remove(t.id);
}
#[cfg(test)]
impl SeedCache {
    pub(crate) fn cached(&self) -> bool {
        self.current.lock().is_some()
    }
}
