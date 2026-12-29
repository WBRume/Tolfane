//! Public inventory, checkout delivery and immutable input checkpoint records.
use super::*;
pub(super) mod projection;
const FILE_LIMIT: usize = 100_000;
pub(super) fn under(t: &Task, repo: &str, name: &str) -> Result<bool> {
    let full = inventory::prefix(repo) + name;
    Ok(!inventory::private(name)
        && inventory::scope(t.entries()?.iter().map(|v| string(&v["relative"])), &full)
            == Some(repo))
}
fn project(t: &Task, request: &[Value], cut: &Value) -> Result<Vec<Value>> {
    let public = strings(&cut["public"])?;
    let mut results = vec![];
    let mut count = 0;
    for item in request {
        let name = required(item, "rel_path")?;
        let prefix = inventory::prefix(name);
        let mut files = BTreeMap::new();
        let mut folded = BTreeSet::new();
        for &path in &public {
            let Some(relative) = path.strip_prefix(&prefix) else {
                continue;
            };
            if !under(t, name, relative)? {
                continue;
            }
            inventory::safe(relative)?;
            ensure!(folded.insert(relative.to_lowercase()), "case collision");
            let mut entry = cut["files"][path].clone();
            entry["path"] = json!(relative);
            files.insert(relative, entry);
            count += 1;
            ensure!(count <= FILE_LIMIT, "manifest file limit");
        }
        let files: Vec<_> = files.into_values().collect();
        expose_files(t, &files)?;
        let mut row = item.clone();
        row["files"] = Value::Array(files);
        results.push(row);
    }
    Ok(results)
}
// Only after path/scope validation. Aliases have the same immutable
// digest, so expose() can safely coalesce their atomic link publication.
fn expose_files(t: &Task, files: &[Value]) -> Result<()> {
    let loose = pack::publish(t, files)?;
    let files = loose.as_slice();
    let publish = |group: &[&Value]| -> Result<()> {
        for entry in group {
            t.check()?;
            blobs::expose(t, entry)?;
        }
        Ok(())
    };
    if files.len() < 512 || t.node.strategy != "xfs_reflink" {
        return publish(files);
    }
    std::thread::scope(|scope| {
        let workers = files
            .chunks(files.len().div_ceil(4))
            .map(|part| scope.spawn(move || publish(part)))
            .collect::<Vec<_>>();
        for worker in workers {
            worker
                .join()
                .map_err(|_| anyhow::anyhow!("inventory publication failed"))??;
        }
        Ok(())
    })
}
fn files_map(r: &Value) -> Result<BTreeMap<&str, &Value>> {
    r["files"]
        .as_array()
        .context("files")?
        .iter()
        .map(|x| Ok((required(x, "path")?, x)))
        .collect()
}
fn checkout(base: &[Value], current: &[Value]) -> Result<(Vec<Value>, Vec<Value>)> {
    ensure!(base.len() == current.len(), "checkout scope mismatch");
    let mut proofs = vec![];
    let mut changes = vec![];
    for (before, after) in base.iter().zip(current) {
        let mut old = files_map(before)?;
        let rows: Vec<_> = old
            .values()
            .map(|v| {
                json!([
                    v["path"],
                    v["sha256"],
                    v["content_sha256"],
                    v["size"],
                    v["mode"]
                ])
            })
            .collect();
        proofs.push(json!({"task_repository_id":after["task_repository_id"],"base_commit_sha":after["base_commit_sha"],"files_digest":sha(serde_json::to_vec(&rows)?)}));
        let mut next = after.clone();
        let mut changed = vec![];
        for (path, value) in files_map(after)? {
            if old.remove(path) != Some(value) {
                changed.push(value.clone());
            }
        }
        next["files"] = Value::Array(changed);
        next["deleted"] = json!(old.keys().collect::<Vec<_>>());
        changes.push(next);
    }
    Ok((proofs, changes))
}
fn attach(t: &Task, key: &str, id: &str) -> Result<()> {
    segment(id)?;
    blobs::check_hash(key)?;
    let ns = t.namespace("records");
    if let Some(item) = t.node.get(&t.namespace("captures"), key)? {
        if let Some(record) = t.node.get(&ns, id)? {
            ensure!(
                item["worktree"] == record["worktree"],
                "input checkpoint already pinned"
            );
        } else {
            t.node.put(&ns, id, &json!({"worktree":item["worktree"]}))?;
        }
    }
    Ok(())
}
fn capture(t: &Task, d: &Value, repos: &[Value], initial: bool) -> Result<Value> {
    #[cfg(target_os = "linux")]
    let prior = if initial { seed::captured(t)? } else { None };
    #[cfg(not(target_os = "linux"))]
    let prior: Option<(Value, Value)> = None;
    let (cut, proof) = match prior {
        Some((cut, proof)) => (cut, Some(proof)),
        None => (inventory::scan(t, false)?, None),
    };
    let mut output = Value::Array(project(t, repos, &cut)?);
    if !initial && d["stable"] != true {
        return Ok(output);
    }
    output.sort_all_objects();
    let raw = serde_json::to_vec(&output)?;
    let digest = sha(&raw);
    let descriptor = match &proof {
        Some(proof) => proof["descriptor"].clone(),
        None => snapshot::save(t, &cut)?,
    };
    drop(cut);
    let record = json!({"worktree":descriptor,"captured_at":chrono::Utc::now().timestamp()});
    t.node.put(&t.namespace("captures"), &digest, &record)?;
    if !initial {
        return Ok(output);
    }
    let id = required(d, "snapshot_id")?;
    let (development_digest, proofs, changes) =
        projection::projection(t, repos, output.as_array().context("inventory")?)?;
    attach(t, &digest, id)?;
    #[cfg(target_os = "linux")]
    if let Some(proof) = proof {
        seed::authorize(t, proof, id, &development_digest);
    }
    Ok(
        json!({"development_digest":development_digest,"digest":digest,"packed":STANDARD.encode(zstd::bulk::compress(&raw,3)?),"checkout":proofs,"changes":changes}),
    )
}
fn workspace_files(t: &Task, cut: &Value, repos: &[&str]) -> Result<BTreeMap<String, Value>> {
    let mut result = BTreeMap::new();
    let mut bytes = 0;
    for (name, v) in cut["files"].as_object().context("missing cut")? {
        if inventory::safe(name).is_err()
            || inventory::secret(name)
            || inventory::scope(repos.iter().copied(), name).is_some()
            || name.contains("/skills/")
            || v["mode"] == "120000"
            || v["size"].as_u64().unwrap_or_default() > blobs::MAX
        {
            continue;
        }
        bytes += v["size"].as_u64().context("size")?;
        ensure!(
            result.len() < FILE_LIMIT && bytes <= 512 * 1024 * 1024,
            "workspace review size exceeded"
        );
        blobs::expose(t, v)?;
        let mut item = v.clone();
        item["path"] = json!(name);
        result.insert(name.clone(), item);
    }
    Ok(result)
}
fn review(t: &Task, d: &Value) -> Result<Value> {
    let repos = strings(&d["repository_paths"])?;
    let key = sha(canonical(&json!([d["generation"], d["revision"], repos]))?);
    let ns = t.namespace("reviews");
    let running = d["running"] == true;
    let new = if running {
        let Some(data) = t.node.get(&ns, "latest")? else {
            return Ok(json!([[], true]));
        };
        if data["key"] != key {
            return Ok(json!([[], true]));
        }
        serde_json::from_value(data["files"].clone())?
    } else {
        let entries = workspace_files(t, &inventory::scan(t, true)?, &repos)?;
        t.node
            .put(&ns, "latest", &json!({"key":key,"files":entries}))?;
        entries
    };
    let mut old = BTreeMap::new();
    if let Some(path) = d["checkpoint"].as_str().filter(|s| !s.is_empty()) {
        let root = snapshot::checkpoint(t, path)?;
        if child(&root, "worktree.json")?.is_file() {
            old = workspace_files(t, &snapshot::read(t, &root)?, &repos)?;
        }
    }
    let mut output = vec![];
    for path in old.keys().chain(new.keys()).collect::<BTreeSet<_>>() {
        let a = old.get(path).unwrap_or(&Value::Null);
        let b = new.get(path).unwrap_or(&Value::Null);
        if handoff::same(a, b) {
            continue;
        }
        output.push(json!({"task_repository_id":"workspace","repo_slug":"","path":path,"change":if b.is_null(){"D"}else if a.is_null(){"A"}else{"M"},"left":a,"right":b}));
    }
    Ok(json!([output, running]))
}
pub fn execute(t: &Task, action: &str, d: &Value) -> Result<Value> {
    let repos = d["repositories"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    for r in repos {
        t.repo(required(r, "rel_path")?)?;
    }
    let ns = t.namespace("journals");
    match action {
        "bind" | "checkpoint" => {
            let root = snapshot::checkpoint(t, required(d, "checkpoint")?)?;
            let cut = snapshot::read(t, &root)?;
            if action == "bind" {
                return Ok(Value::Null);
            }
            Ok(Value::Array(project(t, repos, &cut)?))
        }
        "capture" | "capture_initial" => capture(t, d, repos, action == "capture_initial"),
        "committed" => Ok(Value::Array(committed::inventory(
            t,
            repos,
            d["canonical"] == true,
        )?)),
        "workspace_review" => review(t, d),
        "apply" => handoff::apply(t, d),
        "tracked" => {
            let repo = t.repo(required(d, "relative")?)?;
            let mut modes = inventory::tracked(&repo)?;
            let links = if d["links"] == true {
                inventory::placeholders(&repo, &modes)?
            } else {
                BTreeSet::new()
            };
            if !d["paths"].is_null() {
                let names = strings(&d["paths"])?.into_iter().collect::<BTreeSet<_>>();
                modes.retain(|s, _| names.contains(s.as_str()));
            }
            Ok(json!({"modes":modes,"placeholders":links}))
        }
        "attach_content" => {
            attach(t, required(d, "content_key")?, required(d, "snapshot_id")?)?;
            Ok(Value::Null)
        }
        "record" => {
            let id = required(d, "snapshot_id")?;
            segment(id)?;
            Ok(t.node.get(&t.namespace("records"), id)?.unwrap_or_default())
        }
        "read_objects" => {
            let hashes = strings(&d["hashes"])?;
            ensure!(!hashes.is_empty() && hashes.len() <= 128, "Invalid batch");
            let mut reader = pack::Reader::open(t.node, t.id)?;
            let mut remaining = 1024 * 1024;
            let mut rows = Vec::with_capacity(hashes.len());
            for name in hashes {
                let path = binary::object(t.node, t.id, name)?;
                let data = if path.try_exists()? {
                    blobs::read(&path, remaining as u64)?
                } else {
                    reader
                        .as_mut()
                        .context("Missing pack")?
                        .read(name, true)?
                        .context("Missing public object")?
                };
                ensure!(
                    data.len() <= remaining && sha(&data) == name,
                    "Invalid batch object"
                );
                remaining -= data.len();
                rows.push(json!({"sha256":name, "content":STANDARD.encode(data)}));
            }
            Ok(Value::Array(rows))
        }
        "has" | "describe" => {
            let mut sizes = BTreeMap::new();
            let mut reader = pack::Reader::open(t.node, t.id)?;
            for name in strings(&d["hashes"])? {
                let path = binary::object(t.node, t.id, name)?;
                if !path.try_exists()? {
                    if let Some(r) = &mut reader {
                        if let Some(bytes) = r.read(name, true)? {
                            sizes.insert(name, bytes.len() as u64);
                        }
                    }
                    continue;
                }
                {
                    let digest = blobs::hash(&path)?;
                    if digest.raw == name {
                        sizes.insert(name, digest.size);
                    }
                }
            }
            if action == "has" {
                Ok(json!(sizes.keys().collect::<Vec<_>>()))
            } else {
                Ok(json!(sizes))
            }
        }
        "validate" => Ok(json!(d["entries"]
            .as_array()
            .context("entries")?
            .iter()
            .all(|v| handoff::validate(t, v).is_ok()))),
        "read_journal" => Ok(t
            .node
            .get(&ns, required(d, "operation_id")?)?
            .unwrap_or_default()),
        "write_journal" => {
            let id = required(d, "operation_id")?;
            ensure!(
                d["value"].is_object() && d["value"]["status"] != "APPLYING",
                "reserved handoff journal"
            );
            t.node.put(&ns, id, &d["value"])?;
            Ok(Value::Null)
        }
        "input_journals" => {
            let submission = required(d, "submission_id")?;
            Ok(Value::Array(
                t.node
                    .list(&ns)?
                    .into_iter()
                    .filter_map(|(_, v)| (v["target"]["submission_id"] == submission).then_some(v))
                    .collect(),
            ))
        }
        _ => bail!("unknown collaboration operation"),
    }
}
