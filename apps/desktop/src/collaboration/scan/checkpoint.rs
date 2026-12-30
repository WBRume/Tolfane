//! Durable evidence for content reads. No paths, modes or file data from the
//! cache enter a manifest. Only an already known file can match a fingerprint.
//! Untracked files and local drafts are always read on a process restart.
use super::*;

type Fingerprint = [u8; 32];

pub(super) struct Checkpoint {
    path: PathBuf,
    scope: String,
    known: Vec<Fingerprint>,
}

fn fingerprint(scope: &str, stamp: &Stamp, file: &Value) -> Fingerprint {
    let mut h = Sha256::new();
    h.update(scope);
    // JSON tuples are unambiguous even for unusual path names.
    h.update(
        serde_json::to_vec(&(
            stamp,
            &file["path"],
            &file["mode"],
            &file["sha256"],
            &file["content_sha256"],
            &file["size"],
        ))
        .expect("file metadata"),
    );
    h.finalize().into()
}
impl Checkpoint {
    pub fn new(dir: &Path, task: &str, r: &Value) -> Option<Self> {
        let generation = r["generation"].as_str()?;
        let scope = sha(json!([
            "inventory-1",
            task,
            rid(r),
            generation,
            path(r),
            r["git_dir"],
            r["common_git_dir"],
            r["task_branch"],
            r["base_commit_sha"]
        ])
        .to_string());
        let name = sha(json!([task, rid(r)]).to_string());
        let path = child(dir, &format!("indexes/{name}.inventory")).ok()?;
        Some(Self {
            path,
            scope,
            known: Vec::new(),
        })
    }
    pub fn load(&mut self) {
        let Ok(meta) = self.path.symlink_metadata() else {
            return;
        };
        if !meta.is_file()
            || link(&meta)
            || meta.len() > 32 * 100001
            || meta.len() < 64
            || meta.len() % 32 != 0
        {
            return;
        }
        let Ok(buf) = fs::read(&self.path) else {
            return;
        };
        if buf.len() != meta.len() as usize {
            return;
        }
        let (checksum, rows) = buf.split_at(32);
        if Sha256::digest(rows)[..] != *checksum {
            return;
        }
        self.known = rows
            .chunks_exact(32)
            .map(|v| v.try_into().unwrap())
            .collect();
    }
    pub fn matches(&self, stamp: &Stamp, mode: &str, file: &Value) -> bool {
        !self.known.is_empty()
            && stamp.reliable()
            && file["size"] == stamp.size
            && file["mode"] == mode
            && mode != "120000"
            && self
                .known
                .binary_search(&fingerprint(&self.scope, stamp, file))
                .is_ok()
    }
    pub fn save(&self, cache: &Cache) {
        let mut rows = Vec::with_capacity(cache.files.len());
        for (name, file) in &cache.files {
            if let Some(stamp) = cache.stamps.get(name).filter(|s| s.reliable()) {
                rows.push(fingerprint(&self.scope, stamp, file))
            }
        }
        rows.sort_unstable();
        let mut bytes = Vec::with_capacity(32 + rows.len() * 32);
        bytes.extend_from_slice(&Sha256::digest(rows.as_flattened()));
        bytes.extend_from_slice(rows.as_flattened());
        // Caching is optional. A failed write cannot authorize a receipt.
        let _ = atomic(&self.path, bytes);
    }
}

impl Index {
    // Called after verify_cut and task branch creation. The new generation
    // cannot reuse records from a previous binding to the same directory.
    pub fn seed_checkout(&self, dir: &Path, b: &Value) {
        self.save_bound_index(dir, b, true)
    }
    // Only after a successful, fenced install. Bind the pre-install observations
    // to the new checkout scope. Changed files still fail the stamp + expected
    // hash comparison and must be read; no filesystem state is inferred here.
    pub fn after_advance(&self, dir: &Path, b: &Value) {
        self.save_bound_index(dir, b, false)
    }
    fn save_bound_index(&self, dir: &Path, b: &Value, sealed: bool) {
        let task = s(&b["task_id"]);
        for r in arr(&b["repositories"]) {
            let key = format!("{task}:{}:{}", rid(r), path(r).display());
            if let (Some(cache), Some(cp)) = (
                self.cache
                    .get(&key)
                    .filter(|v| v.ready && (!sealed || v.sealed)),
                Checkpoint::new(dir, task, r),
            ) {
                cp.save(cache);
            }
        }
    }
}
