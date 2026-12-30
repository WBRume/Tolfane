//! Reuse only the result of comparing an exact public projection to Git.
//! The task has already published its own validated, scoped files. No task
//! identity, manifest, permission, checkout path or change is shared.
use super::*;

#[cfg(target_os = "linux")]
#[derive(Clone)]
pub(in crate::disk) struct Baseline {
    key: String,
    development: String,
    files: String,
    // Only canonical Git names, hashes and sizes for checkout conversions.
    originals: BTreeMap<String, (String, u64)>,
}

#[cfg(target_os = "linux")]
impl Baseline {
    fn install(
        &self,
        t: &Task,
        repo: &Value,
        row: &Value,
    ) -> Result<(String, Vec<Value>, Vec<Value>)> {
        let commit = repository::oid(required(repo, "base_commit_sha")?)?;
        let own = t.repo(required(repo, "rel_path")?)?;
        let mut changes = Vec::new();
        // Re-read just the differing canonical Git objects in this task.
        // Never take a blob, visibility bit or task ID from the earlier task.
        for entry in row["files"].as_array().context("Missing files")? {
            let name = required(entry, "path")?;
            let Some((hash, size)) = self.originals.get(name) else {
                continue;
            };
            t.check()?;
            inventory::safe(name)?;
            let bytes = own.bytes(&["cat-file", "blob", &format!("{commit}:{name}")])?;
            ensure!(
                bytes.len() as u64 == *size && sha(&bytes) == *hash,
                "Canonical Git content changed"
            );
            let path = binary::object(t.node, t.id, hash)?;
            let mut tmp = tempfile::NamedTempFile::new_in(child(&t.node.root, "transfers")?)?;
            tmp.write_all(&bytes)?;
            blobs::publish(tmp, &path, *size)?;
            ensure!(
                blobs::hash(&path)?.raw == *hash,
                "Invalid canonical Git content"
            );
            changes.push(entry.clone());
        }
        ensure!(
            changes.len() == self.originals.len(),
            "Missing checkout conversion"
        );
        let mut change = repo.clone();
        change["files"] = Value::Array(changes);
        change["deleted"] = json!([]);
        let proof = json!({"task_repository_id":repo["task_repository_id"],"base_commit_sha":commit,"files_digest":self.files});
        eprintln!(
            "workspace-phase task={} checkout=hit conversions={}",
            t.id,
            self.originals.len()
        );
        Ok((self.development.clone(), vec![proof], vec![change]))
    }
}

pub(super) fn projection(
    t: &Task,
    repos: &[Value],
    output: &[Value],
    trees: &[RepoTree],
) -> Result<(String, Vec<Value>, Vec<Value>)> {
    ensure!(
        trees.len() == repos.len() && trees.len() == output.len(),
        "projection tree mismatch"
    );
    #[cfg(target_os = "linux")]
    let key = if let ([repo], [_row], [_]) = (repos, output, t.entries()?) {
        let entry = t.repo(required(repo, "rel_path")?)?.entry;
        let tree = trees.first().context("missing tree root")?;
        Some(sha(serde_json::to_vec(&(
            required(entry, "key")?,
            required(repo, "rel_path")?,
            repository::oid(required(repo, "base_commit_sha")?)?,
            &tree.tree_root,
        ))?))
    } else {
        None
    };
    #[cfg(target_os = "linux")]
    if let Some(key) = key.as_ref() {
        let hint = t.node.seed.checkout.lock().clone();
        if let Some(baseline) = hint.filter(|v| v.key == *key) {
            return baseline.install(t, &repos[0], &output[0]);
        }
    }
    let mut development = BTreeMap::new();
    for repo in output {
        let prefix = inventory::prefix(required(repo, "rel_path")?);
        for f in repo["files"].as_array().context("files")? {
            let name = prefix.clone() + required(f, "path")?;
            ensure!(
                development
                    .insert(name, (required(f, "sha256")?, f["mode"] == "100755"))
                    .is_none(),
                "Ambiguous development path"
            );
        }
    }
    let digest = crate::joint::digest(&development);
    let base = committed::inventory(t, repos, true)?;
    let (proofs, changes) = checkout(&base, output)?;
    #[cfg(target_os = "linux")]
    if let Some(key) = key {
        let changed = files_map(&changes[0])?;
        if changed.len() <= 32 && changes[0]["deleted"] == json!([]) {
            let before = files_map(&base[0])?;
            let mut originals = BTreeMap::new();
            for path in changed.keys() {
                if let Some(prior) = before.get(path) {
                    if let Some(size) = prior["size"].as_u64().filter(|n| *n <= pack::LIMIT) {
                        originals.insert(
                            (*path).to_string(),
                            (required(prior, "sha256")?.to_string(), size),
                        );
                    }
                }
            }
            if originals.len() == changed.len() {
                *t.node.seed.checkout.lock() = Some(Baseline {
                    key,
                    development: digest.clone(),
                    files: required(&proofs[0], "files_digest")?.to_string(),
                    originals,
                });
            }
        }
    }
    Ok((digest, proofs, changes))
}
