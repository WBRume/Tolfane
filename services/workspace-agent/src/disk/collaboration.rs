//! Public inventory, checkout delivery and immutable input checkpoint records.
use super::*;
use workspace_core::version_tree::{
    build_version_tree, compute_page_hash, compute_tree_root, entry_wire_bytes,
    validate_canonical_path, FileLeaf, PageRange, PageResponse, PageSummary, TreePage, VersionRef,
    VersionTree, MAX_PAGE_BYTES, MAX_PAGE_ENTRIES, VERSION_TREE_PROTOCOL,
};
pub(super) mod projection;

const TREE_PAGES_NAMESPACE: &str = "tree_pages";
const TREE_PAGE_ZSTD_LEVEL: i32 = 3;
const PAGE_ENCODED_LIMIT: usize = 8 * 1024 * 1024;
const PAGE_DECODED_LIMIT: usize = 8 * 1024 * 1024;
const WORKSPACE_REVIEW_BYTES: u64 = 512 * 1024 * 1024;

pub(super) struct RepoTree {
    pub(super) task_repository_id: String,
    pub(super) rel_path: String,
    pub(super) base_commit_sha: Option<String>,
    pub(super) tree_root: String,
    pub(super) total_entries: u64,
    pub(super) total_bytes: u64,
    pub(super) page_summaries: Vec<PageSummary>,
}

pub(super) struct Projected {
    pub(super) rows: Vec<Value>,
    pub(super) trees: Vec<RepoTree>,
}

pub(super) fn under(t: &Task, repo: &str, name: &str) -> Result<bool> {
    let full = inventory::prefix(repo) + name;
    Ok(!inventory::private(name)
        && inventory::scope(t.entries()?.iter().map(|v| string(&v["relative"])), &full)
            == Some(repo))
}

fn project(t: &Task, request: &[Value], cut: &Value) -> Result<Projected> {
    let public = strings(&cut["public"])?;
    let source_files = cut["files"].as_object().context("files")?;
    let entries: Vec<&str> = t
        .entries()?
        .iter()
        .map(|v| string(&v["relative"]))
        .collect();
    let mut rows = Vec::with_capacity(request.len());
    let mut trees = Vec::with_capacity(request.len());
    for item in request {
        let name = required(item, "rel_path")?;
        let prefix = inventory::prefix(name);
        let mut files = Vec::new();
        let mut leaves = Vec::new();
        let mut folded = BTreeSet::new();
        for &path in &public {
            let Some(relative) = path.strip_prefix(&prefix) else {
                continue;
            };
            if inventory::private(relative)
                || inventory::scope(entries.iter().copied(), path) != Some(name)
            {
                continue;
            }
            validate_canonical_path(relative)?;
            inventory::safe(relative)?;
            ensure!(folded.insert(relative.to_lowercase()), "case collision");
            let entry = source_files
                .get(path)
                .with_context(|| format!("missing file {path}"))?;
            let mode = required(entry, "mode")?;
            let sha256 = required(entry, "sha256")?;
            let content_sha256 = required(entry, "content_sha256")?;
            let size = entry["size"].as_u64().context("size")?;
            ensure!(size <= blobs::MAX, "file exceeds 64 MiB");
            let leaf = FileLeaf {
                path: relative.to_owned(),
                mode: mode.to_owned(),
                blob_oid: sha256.to_owned(),
                oid_alg: "sha256".to_owned(),
                raw_sha256: sha256.to_owned(),
                content_sha256: content_sha256.to_owned(),
                size,
                visibility: "public".to_owned(),
            };
            leaf.validate()?;
            leaves.push(leaf);
            files.push((
                relative,
                json!({
                    "sha256": sha256,
                    "content_sha256": content_sha256,
                    "size": size,
                    "mode": mode,
                }),
            ));
        }
        // Preserve deterministic path order even when a caller supplies an
        // unsorted public list. The borrowed paths outlive the temporary rows.
        files.sort_by(|left, right| left.0.cmp(right.0));
        let files: Vec<Value> = files
            .into_iter()
            .map(|(relative, mut entry)| {
                entry["path"] = json!(relative);
                entry
            })
            .collect();
        expose_files(t, &files)?;
        let tree = build_version_tree(leaves)?;
        let page_summaries: Vec<PageSummary> =
            tree.pages.iter().map(|page| page.summary.clone()).collect();
        let repo_tree = RepoTree {
            task_repository_id: item["task_repository_id"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            rel_path: name.to_owned(),
            base_commit_sha: item["base_commit_sha"]
                .as_str()
                .filter(|value| !value.is_empty())
                .map(str::to_owned),
            tree_root: tree.tree_root.clone(),
            total_entries: tree.total_entries,
            total_bytes: tree.total_bytes,
            page_summaries,
        };
        persist_tree(t, &tree, &repo_tree)?;
        let mut row = item.clone();
        row["files"] = Value::Array(files);
        rows.push(row);
        trees.push(repo_tree);
    }
    Ok(Projected { rows, trees })
}

fn repository_meta(tree: &RepoTree) -> Value {
    let mut meta = json!({
        "task_repository_id": tree.task_repository_id,
        "rel_path": tree.rel_path,
    });
    if let Some(base) = &tree.base_commit_sha {
        meta["base_commit_sha"] = json!(base);
    }
    meta
}

fn put_tree_records(t: &Task, records: &mut Vec<(String, Value)>) -> Result<()> {
    if records.is_empty() {
        return Ok(());
    }
    let ns = t.namespace(TREE_PAGES_NAMESPACE);
    let db = t.node.db.lock();
    let tx = db.unchecked_transaction()?;
    {
        let mut statement = tx.prepare_cached(
            "INSERT INTO state(ns,k,v) VALUES (?1,?2,?3) ON CONFLICT(ns,k) DO UPDATE SET v=excluded.v",
        )?;
        for (key, value) in records.drain(..) {
            let raw = serde_json::to_string(&value)?;
            statement.execute(rusqlite::params![ns, key, raw])?;
        }
    }
    tx.commit()?;
    Ok(())
}

fn persist_tree(t: &Task, tree: &VersionTree, repo: &RepoTree) -> Result<()> {
    let ns = t.namespace(TREE_PAGES_NAMESPACE);
    let mut records = Vec::new();
    for (index, page) in tree.pages.iter().enumerate() {
        let key = format!("{}:{index}", tree.tree_root);
        if let Some(existing) = t.node.get(&ns, &key)? {
            if existing["page_hash"] == page.summary.page_hash.as_str() {
                continue;
            }
        }
        let hash_key = format!("hash:{}", page.summary.page_hash);
        let reusable = t
            .node
            .get(&ns, &hash_key)?
            .and_then(|value| value.as_str().map(str::to_owned))
            .filter(|target| target != &key)
            .filter(|target| {
                t.node.get(&ns, target).ok().flatten().is_some_and(|value| {
                    value["page_hash"] == page.summary.page_hash.as_str()
                        && value["zstd"].is_string()
                })
            });
        if let Some(target) = reusable {
            records.push((
                key,
                json!({"page_hash": page.summary.page_hash, "ref": target}),
            ));
        } else {
            let raw = serde_json::to_vec(page)?;
            let packed = zstd::bulk::compress(&raw, TREE_PAGE_ZSTD_LEVEL)?;
            ensure!(packed.len() <= PAGE_ENCODED_LIMIT, "tree page too large");
            records.push((
                key,
                json!({"page_hash": page.summary.page_hash, "zstd": STANDARD.encode(packed)}),
            ));
            records.push((hash_key, json!(format!("{}:{index}", tree.tree_root))));
        }
        if records.len() >= 64 {
            put_tree_records(t, &mut records)?;
        }
    }
    let meta_key = format!("meta:{}", tree.tree_root);
    let mut repositories = t
        .node
        .get(&ns, &meta_key)?
        .and_then(|meta| meta["repositories"].as_array().cloned())
        .unwrap_or_default();
    let info = repository_meta(repo);
    if !repositories.iter().any(|existing| {
        existing["task_repository_id"] == info["task_repository_id"]
            && existing["rel_path"] == info["rel_path"]
    }) {
        repositories.push(info);
    }
    let meta = json!({
        "protocol_version": VERSION_TREE_PROTOCOL,
        "tree_root": tree.tree_root,
        "total_entries": tree.total_entries,
        "total_bytes": tree.total_bytes,
        "page_summaries": repo.page_summaries,
        "task": t.id,
        "version": tree.tree_root,
        "repositories": repositories,
    });
    records.push((meta_key, meta));
    put_tree_records(t, &mut records)?;
    Ok(())
}

fn tree_record(tree: &RepoTree) -> Value {
    let mut row = repository_meta(tree);
    row["tree_root"] = json!(tree.tree_root);
    row["protocol_version"] = json!(VERSION_TREE_PROTOCOL);
    row["total_entries"] = json!(tree.total_entries);
    row["total_bytes"] = json!(tree.total_bytes);
    row
}

fn compact_trees(trees: &[RepoTree]) -> Value {
    Value::Array(trees.iter().map(tree_record).collect())
}

fn full_trees(trees: &[RepoTree]) -> Result<Value> {
    Ok(Value::Array(
        trees
            .iter()
            .map(|tree| {
                let mut row = tree_record(tree);
                row["page_summaries"] = serde_json::to_value(&tree.page_summaries)?;
                Ok(row)
            })
            .collect::<Result<Vec<_>>>()?,
    ))
}

fn record_snapshot_trees(t: &Task, snapshot: &str, content_key: &str, trees: &Value) -> Result<()> {
    segment(snapshot)?;
    blobs::check_hash(content_key)?;
    let ns = t.namespace(TREE_PAGES_NAMESPACE);
    let mut entries = Vec::new();
    for tree in trees.as_array().context("trees")? {
        let root = required(tree, "tree_root")?;
        root_meta(t, root)?;
        entries.push(tree.clone());
    }
    t.node.put(
        &ns,
        &format!("snapshot:{snapshot}"),
        &json!({
            "snapshot_id": snapshot,
            "content_key": content_key,
            "trees": entries,
        }),
    )?;
    Ok(())
}

// Only after path/scope validation. Aliases have the same immutable
// digest, so expose() can safely coalesce their atomic link publication.
fn expose_files(t: &Task, files: &[Value]) -> Result<()> {
    let loose = pack::publish(t, files)?;
    let files = loose.as_slice();
    let publish = |group: &[&Value]| -> Result<()> {
        let mut published = BTreeSet::new();
        for entry in group {
            t.check()?;
            let digest = required(entry, "sha256")?;
            let size = entry["size"].as_u64().context("size")?;
            if published.insert((digest, size)) {
                blobs::expose(t, entry)?;
            }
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
        if item["trees"].is_array() {
            record_snapshot_trees(t, id, key, &item["trees"])?;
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
    let projected = project(t, repos, &cut)?;
    let trees = projected.trees;
    let mut output = Value::Array(projected.rows);
    if !initial && d["stable"] != true {
        return Ok(output);
    }
    output.sort_all_objects();
    let descriptor = match &proof {
        Some(proof) => proof["descriptor"].clone(),
        None => snapshot::save(t, &cut)?,
    };
    drop(cut);
    let raw = serde_json::to_vec(&output)?;
    let digest = sha(&raw);
    let record = json!({
        "worktree": descriptor,
        "captured_at": chrono::Utc::now().timestamp(),
        "trees": compact_trees(&trees),
    });
    let packed = if initial {
        Some(STANDARD.encode(zstd::bulk::compress(&raw, 3)?))
    } else {
        None
    };
    drop(raw);
    t.node.put(&t.namespace("captures"), &digest, &record)?;
    if !initial {
        return Ok(output);
    }
    let id = required(d, "snapshot_id")?;
    let (development_digest, proofs, changes) =
        projection::projection(t, repos, output.as_array().context("inventory")?, &trees)?;
    attach(t, &digest, id)?;
    #[cfg(target_os = "linux")]
    if let Some(proof) = proof {
        seed::authorize(t, proof, id, &development_digest);
    }
    Ok(
        json!({"development_digest":development_digest,"digest":digest,"packed":packed,"checkout":proofs,"changes":changes,"trees":full_trees(&trees)?}),
    )
}
fn workspace_files(t: &Task, cut: &Value, repos: &[&str]) -> Result<BTreeMap<String, Value>> {
    let mut result = BTreeMap::new();
    let mut bytes = 0u64;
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
        bytes = bytes
            .checked_add(v["size"].as_u64().context("size")?)
            .context("workspace review size exceeded")?;
        ensure!(
            bytes <= WORKSPACE_REVIEW_BYTES,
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

fn validate_summaries(
    root: &str,
    summaries: &[PageSummary],
    total_entries: u64,
    total_bytes: u64,
) -> Result<()> {
    blobs::check_hash(root).context("invalid tree root")?;
    let mut entries = 0u64;
    let mut bytes = 0u64;
    let mut previous: Option<&str> = None;
    let mut page_hashes = BTreeSet::new();
    for summary in summaries {
        ensure!(
            summary.count > 0 && summary.count as usize <= MAX_PAGE_ENTRIES,
            "PAGE_TOO_MANY_ENTRIES"
        );
        blobs::check_hash(&summary.page_hash).context("INVALID_PAGE_HASH")?;
        ensure!(
            page_hashes.insert(summary.page_hash.as_str()),
            "DUPLICATE_PAGE_HASH"
        );
        validate_canonical_path(&summary.first_path).context("INVALID_PAGE_SUMMARY")?;
        validate_canonical_path(&summary.last_path).context("INVALID_PAGE_SUMMARY")?;
        if summary.count == 1 {
            ensure!(
                summary.first_path == summary.last_path,
                "PAGE_SUMMARY_MISMATCH"
            );
        } else {
            ensure!(
                summary.first_path.as_bytes() < summary.last_path.as_bytes(),
                "PAGE_SUMMARY_MISMATCH"
            );
        }
        if let Some(previous) = previous {
            ensure!(
                previous.as_bytes() < summary.first_path.as_bytes(),
                "PAGE_RANGE_OVERLAP"
            );
        }
        previous = Some(summary.last_path.as_str());
        entries = entries
            .checked_add(u64::from(summary.count))
            .context("TREE_SIZE_OVERFLOW")?;
        bytes = bytes
            .checked_add(summary.total_bytes)
            .context("TREE_SIZE_OVERFLOW")?;
    }
    ensure!(
        entries == total_entries && bytes == total_bytes,
        "TREE_TOTAL_MISMATCH"
    );
    ensure!(compute_tree_root(summaries) == root, "TREE_ROOT_MISMATCH");
    Ok(())
}

fn root_meta(t: &Task, root: &str) -> Result<Value> {
    blobs::check_hash(root).context("invalid tree root")?;
    let ns = t.namespace(TREE_PAGES_NAMESPACE);
    let meta = t
        .node
        .get(&ns, &format!("meta:{root}"))?
        .with_context(|| format!("unknown tree root {root}"))?;
    ensure!(
        meta["task"] == t.id
            && meta["protocol_version"] == VERSION_TREE_PROTOCOL
            && meta["tree_root"] == root,
        "tree root metadata mismatch"
    );
    let summaries: Vec<PageSummary> =
        serde_json::from_value(meta["page_summaries"].clone()).context("invalid page summaries")?;
    validate_summaries(
        root,
        &summaries,
        meta["total_entries"].as_u64().context("total_entries")?,
        meta["total_bytes"].as_u64().context("total_bytes")?,
    )?;
    Ok(meta)
}

fn version_ref(t: &Task, d: &Value, version: &str, repositories: &[Value]) -> Result<VersionRef> {
    let generation = d["generation"]
        .as_u64()
        .or_else(|| t.state["generation"].as_u64())
        .or_else(|| t.state["workspace_revision"].as_u64())
        .unwrap_or(0);
    let mut repository_set = Vec::new();
    let mut roots = serde_json::Map::new();
    let mut target_vector = serde_json::Map::new();
    for repo in repositories {
        let rel_path = repo["rel_path"].as_str().unwrap_or_default();
        let repo_id = repo["task_repository_id"]
            .as_str()
            .filter(|value| !value.is_empty())
            .unwrap_or(if rel_path.is_empty() {
                "repo"
            } else {
                rel_path
            });
        let mut info = json!({"task_repository_id": repo_id, "rel_path": rel_path});
        if let Some(base) = repo["base_commit_sha"].as_str().filter(|v| !v.is_empty()) {
            info["base_commit_sha"] = json!(base);
            target_vector.insert(repo_id.to_owned(), json!(base));
        }
        repository_set.push(info);
        roots.insert(repo_id.to_owned(), repo["tree_root"].clone());
    }
    Ok(VersionRef {
        task: t.id.to_owned(),
        generation,
        version: version.to_owned(),
        repository_set: Value::Array(repository_set),
        target_vector: Value::Object(target_vector),
        roots: Value::Object(roots),
        policy: json!({
            "protocol_version": VERSION_TREE_PROTOCOL,
            "visibility": "public",
            "scope": "task",
        }),
    })
}

fn tree_pages(t: &Task, d: &Value) -> Result<Value> {
    let ns = t.namespace(TREE_PAGES_NAMESPACE);
    let requested_root = d["tree_root"]
        .as_str()
        .or_else(|| d["root"].as_str())
        .filter(|value| !value.is_empty());
    let selected_repo = d["task_repository_id"]
        .as_str()
        .filter(|value| !value.is_empty());
    let selected_path = d["rel_path"].as_str().filter(|value| !value.is_empty());
    let (version, entries, explicit_root) =
        if let Some(snapshot) = d["snapshot_id"].as_str().filter(|value| !value.is_empty()) {
            segment(snapshot)?;
            let record = t
                .node
                .get(&ns, &format!("snapshot:{snapshot}"))?
                .with_context(|| format!("unknown snapshot {snapshot}"))?;
            ensure!(record["snapshot_id"] == snapshot, "snapshot mismatch");
            (
                snapshot.to_owned(),
                record["trees"]
                    .as_array()
                    .context("snapshot trees")?
                    .clone(),
                requested_root.map(str::to_owned),
            )
        } else {
            let root = requested_root.context("missing tree_root or snapshot_id")?;
            let meta = root_meta(t, root)?;
            let repositories = meta["repositories"].as_array().cloned().unwrap_or_default();
            let rows = if repositories.is_empty() {
                vec![json!({"rel_path":"","task_repository_id":"","tree_root":root})]
            } else {
                repositories
                    .into_iter()
                    .map(|mut repo| {
                        repo["tree_root"] = json!(root);
                        repo
                    })
                    .collect()
            };
            (root.to_owned(), rows, Some(root.to_owned()))
        };
    if let Some(root) = explicit_root.as_deref() {
        blobs::check_hash(root).context("invalid tree root")?;
    }
    let mut repositories = Vec::new();
    let mut selected: Option<Value> = None;
    for entry in entries {
        let root = required(&entry, "tree_root")?.to_owned();
        if explicit_root
            .as_deref()
            .is_some_and(|wanted| wanted != root)
        {
            continue;
        }
        let meta = root_meta(t, &root)?;
        let rel_path = entry["rel_path"].as_str().unwrap_or_default();
        let repo_id = entry["task_repository_id"].as_str().unwrap_or_default();
        if selected_repo.is_some_and(|wanted| wanted != repo_id)
            || selected_path.is_some_and(|wanted| wanted != rel_path)
        {
            continue;
        }
        let summaries: Vec<PageSummary> = serde_json::from_value(meta["page_summaries"].clone())
            .context("invalid page summaries")?;
        let mut row = entry;
        row["tree_root"] = json!(root);
        row["protocol_version"] = json!(VERSION_TREE_PROTOCOL);
        row["total_entries"] = meta["total_entries"].clone();
        row["total_bytes"] = meta["total_bytes"].clone();
        row["page_summaries"] = serde_json::to_value(&summaries)?;
        if selected.is_none() {
            selected = Some(row.clone());
        }
        repositories.push(row);
    }
    ensure!(
        (selected_repo.is_none() && selected_path.is_none()) || !repositories.is_empty(),
        "repository not found"
    );
    ensure!(
        explicit_root.is_none() || !repositories.is_empty(),
        "tree root not found in snapshot"
    );
    let reference = serde_json::to_value(version_ref(t, d, &version, &repositories)?)?;
    let mut output = serde_json::Map::new();
    if let Some(fields) = reference.as_object() {
        for (key, value) in fields {
            output.insert(key.clone(), value.clone());
        }
    }
    output.insert("version_ref".into(), reference);
    output.insert("repositories".into(), Value::Array(repositories));
    if let Some(root) = explicit_root {
        let meta = root_meta(t, &root)?;
        let summaries: Vec<PageSummary> = serde_json::from_value(meta["page_summaries"].clone())
            .context("invalid page summaries")?;
        output.insert("tree_root".into(), json!(root));
        output.insert("protocol_version".into(), json!(VERSION_TREE_PROTOCOL));
        output.insert("total_entries".into(), meta["total_entries"].clone());
        output.insert("total_bytes".into(), meta["total_bytes"].clone());
        output.insert("page_summaries".into(), serde_json::to_value(&summaries)?);
    } else if let Some(row) = selected {
        for key in [
            "tree_root",
            "protocol_version",
            "total_entries",
            "total_bytes",
            "page_summaries",
        ] {
            output.insert(key.into(), row[key].clone());
        }
    }
    Ok(Value::Object(output))
}

fn validate_page(page: &TreePage, expected: &PageSummary) -> Result<()> {
    let entries = &page.entries;
    ensure!(
        !entries.is_empty() && entries.len() <= MAX_PAGE_ENTRIES,
        "PAGE_TOO_MANY_ENTRIES"
    );
    let mut folded = BTreeSet::new();
    let mut previous: Option<&str> = None;
    let mut wire_bytes = 0usize;
    let mut total_bytes = 0u64;
    for leaf in entries {
        leaf.validate()?;
        if let Some(previous) = previous {
            ensure!(
                previous.as_bytes() < leaf.path.as_bytes(),
                "PAGE_ENTRIES_UNSORTED"
            );
        }
        ensure!(
            folded.insert(leaf.path.to_lowercase()),
            "PATH_CASE_COLLISION"
        );
        wire_bytes = wire_bytes.saturating_add(entry_wire_bytes(leaf));
        ensure!(wire_bytes <= MAX_PAGE_BYTES, "PAGE_BYTES_EXCEEDED");
        total_bytes = total_bytes
            .checked_add(leaf.size)
            .context("PAGE_SIZE_OVERFLOW")?;
        previous = Some(leaf.path.as_str());
    }
    let page_hash = compute_page_hash(entries)?;
    ensure!(page_hash == page.summary.page_hash, "PAGE_HASH_MISMATCH");
    let first = entries.first().context("PAGE_EMPTY")?;
    let last = entries.last().context("PAGE_EMPTY")?;
    ensure!(
        page.summary.first_path == first.path
            && page.summary.last_path == last.path
            && page.summary.count as usize == entries.len()
            && page.summary.total_bytes == total_bytes,
        "PAGE_SUMMARY_MISMATCH"
    );
    ensure!(page.summary == *expected, "PAGE_SUMMARY_MISMATCH");
    Ok(())
}

fn read_page(t: &Task, d: &Value) -> Result<Value> {
    let root = d["tree_root"]
        .as_str()
        .or_else(|| d["root"].as_str())
        .filter(|value| !value.is_empty())
        .context("missing tree_root")?;
    let meta = root_meta(t, root)?;
    let summaries: Vec<PageSummary> =
        serde_json::from_value(meta["page_summaries"].clone()).context("invalid page summaries")?;
    let index = u32::try_from(d["page_index"].as_u64().context("missing page_index")?)
        .context("invalid page_index")?;
    let expected = summaries
        .get(index as usize)
        .with_context(|| format!("page {index} not found"))?;
    let ns = t.namespace(TREE_PAGES_NAMESPACE);
    let key = format!("{root}:{index}");
    let record = t
        .node
        .get(&ns, &key)?
        .with_context(|| format!("page {index} missing"))?;
    ensure!(
        record["page_hash"].as_str() == Some(expected.page_hash.as_str()),
        "PAGE_HASH_MISMATCH"
    );
    let encoded = if let Some(encoded) = record["zstd"].as_str() {
        encoded.to_owned()
    } else if let Some(reference) = record["ref"].as_str() {
        let (target_root, target_index) = reference
            .split_once(':')
            .context("corrupt tree page reference")?;
        blobs::check_hash(target_root).context("corrupt tree page reference")?;
        target_index
            .parse::<u32>()
            .context("corrupt tree page reference")?;
        let target = t
            .node
            .get(&ns, reference)?
            .with_context(|| format!("referenced page {reference} missing"))?;
        ensure!(
            target["page_hash"].as_str() == Some(expected.page_hash.as_str()),
            "PAGE_HASH_MISMATCH"
        );
        target["zstd"]
            .as_str()
            .context("corrupt tree page")?
            .to_owned()
    } else {
        bail!("corrupt tree page");
    };
    let packed = STANDARD.decode(encoded).context("corrupt tree page")?;
    ensure!(packed.len() <= PAGE_ENCODED_LIMIT, "tree page too large");
    let decoder = zstd::Decoder::new(packed.as_slice()).context("corrupt tree page")?;
    let mut raw = Vec::new();
    decoder
        .take((PAGE_DECODED_LIMIT + 1) as u64)
        .read_to_end(&mut raw)
        .context("corrupt tree page")?;
    ensure!(raw.len() <= PAGE_DECODED_LIMIT, "tree page too large");
    let page: TreePage = serde_json::from_slice(&raw).context("corrupt tree page")?;
    validate_page(&page, expected)?;
    let response = PageResponse {
        version: meta["version"].as_str().unwrap_or(root).to_owned(),
        root: root.to_owned(),
        page_index: index,
        range: PageRange {
            first_path: page.summary.first_path.clone(),
            last_path: page.summary.last_path.clone(),
        },
        page_hash: page.summary.page_hash.clone(),
        entries: page.entries,
        next_cursor: None,
        is_last: index as usize + 1 == summaries.len(),
    };
    Ok(serde_json::to_value(response)?)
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
            Ok(Value::Array(project(t, repos, &cut)?.rows))
        }
        "capture" | "capture_initial" => capture(t, d, repos, action == "capture_initial"),
        "committed" => Ok(Value::Array(committed::inventory(
            t,
            repos,
            d["canonical"] == true,
        )?)),
        "workspace_review" => review(t, d),
        "tree_pages" => tree_pages(t, d),
        "read_page" => read_page(t, d),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn repository_task(node: &Node) -> Result<Task<'_>> {
        Ok(Task {
            id: "task",
            root: child(&node.root, "tasks/task")?,
            node,
            state: json!({"entries":[{"relative":"repo"}]}),
        })
    }

    fn node_fixture() -> Result<(tempfile::TempDir, Node)> {
        let dir = tempfile::tempdir()?;
        let node = Node::open(crate::Settings::testing(
            dir.path().join("node"),
            "worktree",
        ))?;
        let blob = binary::object(&node, "task", &"a".repeat(64))?;
        atomic(&blob, b"x")?;
        Ok((dir, node))
    }

    fn synthetic_cut(count: usize) -> Result<Value> {
        let mut public = Vec::with_capacity(count);
        let mut files = serde_json::Map::new();
        let sha256 = "a".repeat(64);
        let content_sha256 = "b".repeat(64);
        for index in 0..count {
            let path = format!("repo/file-{index:06}.txt");
            public.push(Value::String(path.clone()));
            files.insert(
                path,
                json!({
                    "sha256": sha256,
                    "content_sha256": content_sha256,
                    "size": 1,
                    "mode": "100644",
                }),
            );
        }
        Ok(json!({"public": public, "files": files}))
    }

    #[test]
    fn project_accepts_large_manifests_and_builds_deterministic_pages() -> Result<()> {
        let (_dir, node) = node_fixture()?;
        let task = repository_task(&node)?;
        let request = vec![json!({
            "rel_path": "repo",
            "task_repository_id": "repo",
            "base_commit_sha": "a".repeat(40),
        })];
        for count in [99_999usize, 100_000, 100_001, 200_000] {
            let cut = synthetic_cut(count)?;
            let projected = project(&task, &request, &cut)?;
            assert_eq!(projected.trees.len(), 1);
            assert_eq!(projected.rows[0]["files"].as_array().unwrap().len(), count);
            let tree = &projected.trees[0];
            assert_eq!(tree.tree_root.len(), 64);
            assert_eq!(tree.total_entries, count as u64);
            assert_eq!(tree.total_bytes, count as u64);
            assert!(!tree.page_summaries.is_empty());
            assert_eq!(
                tree.page_summaries
                    .iter()
                    .map(|page| page.count as usize)
                    .sum::<usize>(),
                count
            );
            assert!(tree
                .page_summaries
                .iter()
                .all(|page| page.count as usize <= MAX_PAGE_ENTRIES));
            assert_eq!(
                compute_tree_root(&tree.page_summaries),
                tree.tree_root,
                "count={count}"
            );
            let pages = tree_pages(
                &task,
                &json!({"tree_root": tree.tree_root, "rel_path": "repo"}),
            )?;
            assert_eq!(pages["tree_root"], tree.tree_root);
            assert!(pages.get("files").is_none());
            assert_eq!(
                pages["page_summaries"].as_array().unwrap().len(),
                tree.page_summaries.len()
            );
            let meta = root_meta(&task, &tree.tree_root)?;
            assert_eq!(meta["total_entries"], json!(count));
        }
        Ok(())
    }

    #[test]
    fn project_is_deterministic_and_read_page_returns_verified_entries() -> Result<()> {
        let (_dir, node) = node_fixture()?;
        let task = repository_task(&node)?;
        let request = vec![json!({"rel_path":"repo","task_repository_id":"repo"})];
        let cut = synthetic_cut(100_001)?;
        let first = project(&task, &request, &cut)?;
        let second = project(&task, &request, &cut)?;
        assert_eq!(first.trees[0].tree_root, second.trees[0].tree_root);
        assert_eq!(
            first.trees[0].page_summaries,
            second.trees[0].page_summaries
        );
        record_snapshot_trees(
            &task,
            "snapshot-one",
            &sha(b"content"),
            &compact_trees(&first.trees),
        )?;
        let listed = tree_pages(&task, &json!({"snapshot_id":"snapshot-one"}))?;
        assert_eq!(listed["tree_root"], first.trees[0].tree_root);
        let summaries = first.trees[0].page_summaries.clone();
        for index in [0usize, summaries.len() / 2, summaries.len() - 1] {
            let response = read_page(
                &task,
                &json!({"tree_root": first.trees[0].tree_root, "page_index": index}),
            )?;
            let response: PageResponse = serde_json::from_value(response)?;
            assert_eq!(response.root, first.trees[0].tree_root);
            assert_eq!(response.page_index, index as u32);
            assert_eq!(response.page_hash, summaries[index].page_hash);
            assert_eq!(response.range.first_path, summaries[index].first_path);
            assert_eq!(response.range.last_path, summaries[index].last_path);
            assert_eq!(response.entries.len(), summaries[index].count as usize);
            assert_eq!(response.is_last, index + 1 == summaries.len());
            assert!(response.next_cursor.is_none());
            assert_eq!(
                compute_page_hash(&response.entries)?,
                summaries[index].page_hash
            );
        }
        Ok(())
    }

    fn assert_project_rejected(cut: &Value, needle: &str) -> Result<()> {
        let (_dir, node) = node_fixture()?;
        let task = repository_task(&node)?;
        let request = vec![json!({"rel_path":"repo","task_repository_id":"repo"})];
        let error = match project(&task, &request, cut) {
            Ok(_) => bail!("expected project rejection containing {needle}"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains(needle),
            "expected {needle}, got {error}"
        );
        Ok(())
    }

    #[test]
    fn project_rejects_oversized_case_colliding_and_escaping_paths() -> Result<()> {
        let oversized = json!({
            "public": ["repo/large.bin"],
            "files": {"repo/large.bin": {
                "sha256": "a".repeat(64),
                "content_sha256": "b".repeat(64),
                "size": blobs::MAX + 1,
                "mode": "100644",
            }},
        });
        assert_project_rejected(&oversized, "64 MiB")?;
        let colliding = json!({
            "public": ["repo/File.txt", "repo/file.txt"],
            "files": {
                "repo/File.txt": {"sha256":"a".repeat(64),"content_sha256":"b".repeat(64),"size":1,"mode":"100644"},
                "repo/file.txt": {"sha256":"a".repeat(64),"content_sha256":"b".repeat(64),"size":1,"mode":"100644"},
            },
        });
        assert_project_rejected(&colliding, "case collision")?;
        let escaping = json!({
            "public": ["repo/../escape.txt"],
            "files": {"repo/../escape.txt": {"sha256":"a".repeat(64),"content_sha256":"b".repeat(64),"size":1,"mode":"100644"}},
        });
        assert_project_rejected(&escaping, "PATH_DOT_SEGMENT")?;
        Ok(())
    }

    #[test]
    fn tree_pages_and_read_page_reject_missing_cross_task_and_corrupt_data() -> Result<()> {
        let (_dir, node) = node_fixture()?;
        let task = repository_task(&node)?;
        let request = vec![json!({"rel_path":"repo","task_repository_id":"repo"})];
        let cut = synthetic_cut(3_000)?;
        let projected = project(&task, &request, &cut)?;
        let root = projected.trees[0].tree_root.clone();
        let ns = task.namespace(TREE_PAGES_NAMESPACE);
        let mut modified = cut.clone();
        modified["files"][format!("repo/file-{:06}.txt", 2_999)]["content_sha256"] =
            json!("c".repeat(64));
        let second = project(&task, &request, &modified)?;
        let second_root = second.trees[0].tree_root.clone();
        assert_ne!(second_root, root);
        let reused = second.trees[0]
            .page_summaries
            .iter()
            .enumerate()
            .find(|(index, summary)| {
                *index == 0 && *summary == &projected.trees[0].page_summaries[0]
            })
            .map(|(index, _)| index)
            .context("expected a reused content-defined page")?;
        let record = task
            .node
            .get(&ns, &format!("{second_root}:{reused}"))?
            .context("dedup page record")?;
        assert!(
            record["ref"].is_string(),
            "expected page_hash dedup reference"
        );
        assert!(read_page(
            &task,
            &json!({"tree_root":second_root, "page_index":reused}),
        )
        .is_ok());
        assert!(tree_pages(&task, &json!({"tree_root":"f".repeat(64)})).is_err());
        assert!(read_page(&task, &json!({"tree_root":root,"page_index":99_999})).is_err());
        assert!(read_page(&task, &json!({"tree_root":root,"page_index":2})).is_err());
        let other = Task {
            id: "other",
            root: child(&node.root, "tasks/other")?,
            node: &node,
            state: json!({"entries":[{"relative":"repo"}]}),
        };
        assert!(tree_pages(&other, &json!({"tree_root":root})).is_err());
        assert!(read_page(&other, &json!({"tree_root":root,"page_index":0})).is_err());
        record_snapshot_trees(
            &task,
            "snap-a",
            &sha(b"a"),
            &compact_trees(&projected.trees),
        )?;
        assert!(tree_pages(&other, &json!({"snapshot_id":"snap-a"})).is_err());
        let key = format!("{root}:0");
        let original = task.node.get(&ns, &key)?.context("stored page")?;
        let page_hash = original["page_hash"].clone();
        task.node.put(
            &ns,
            &key,
            &json!({"page_hash": page_hash, "zstd": STANDARD.encode(b"not zstd")}),
        )?;
        assert!(read_page(&task, &json!({"tree_root":root,"page_index":0})).is_err());
        task.node.put(
            &ns,
            &key,
            &json!({"page_hash": "0".repeat(64), "zstd": STANDARD.encode(b"")}),
        )?;
        assert!(read_page(&task, &json!({"tree_root":root,"page_index":0})).is_err());
        Ok(())
    }

    #[test]
    fn committed_inventory_accepts_more_than_one_hundred_thousand_paths() -> Result<()> {
        let (_dir, node) = node_fixture()?;
        let upstream = node.root.join("imports/origin");
        fs::create_dir_all(&upstream)?;
        storage::git(&node, &upstream, &["init", "-b", "main"])?;
        fs::write(upstream.join("seed.txt"), b"x")?;
        storage::git(&node, &upstream, &["add", "seed.txt"])?;
        storage::git(
            &node,
            &upstream,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-m",
                "seed",
            ],
        )?;
        let request = json!({
            "task_id": "task",
            "workspace_path": node.root.join("workspaces/demo"),
            "repositories": [{"relative":"repo","url":upstream,"ref":"main","ref_type":"BRANCH"}],
        });
        storage::dispatch(&node, "task.register", &request)?;
        storage::dispatch(&node, "task.materialize", &request)?;
        let task = Task {
            id: "task",
            root: child(&node.root, "tasks/task")?,
            node: &node,
            state: node.get("tasks", "task")?.context("task state")?,
        };
        let repo_path = task.root.join("repo");
        let blob = storage::git(&node, &repo_path, &["rev-parse", "HEAD:seed.txt"])?;
        let total = 100_001usize;
        let mut tree_input = String::with_capacity(total * 64);
        for index in 0..total {
            tree_input.push_str(&format!("100644 blob {blob}\tfile-{index:06}.txt\0"));
        }
        let tree = String::from_utf8(storage::git_bytes(
            &node,
            &repo_path,
            &["mktree", "-z"],
            tree_input.as_bytes(),
            &[],
        )?)?;
        let tree = tree.trim().to_owned();
        let commit = storage::git(
            &node,
            &repo_path,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit-tree",
                &tree,
                "-m",
                "large",
            ],
        )?;
        let result = committed::inventory(
            &task,
            &[json!({
                "rel_path": "repo",
                "task_repository_id": "repo",
                "base_commit_sha": commit,
            })],
            true,
        )?;
        assert_eq!(result[0]["files"].as_array().unwrap().len(), total);
        Ok(())
    }
}
