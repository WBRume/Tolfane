//! Immutable per-task cuts and compensatable worktree restores.
//! Inputs only select a node-owned cut, never Git administration paths.
use super::*;
use std::time::Duration;

pub fn checkpoint(t: &Task, value: &str) -> Result<PathBuf> {
    let root = t.snapshots()?;
    let path = inside(value, std::slice::from_ref(&root))?;
    let relative = portable(path.strip_prefix(&root)?)?;
    let parts: Vec<_> = relative.split('/').collect();
    ensure!(
        matches!(parts.len(), 3 | 4)
            && parts[0].ends_with("_store")
            && parts[1] == format!("{}_store", t.id)
            && parts[2].starts_with("turn-"),
        "invalid checkpoint scope"
    );
    if let Some(name) = parts.get(3) {
        ensure!(
            matches!(*name, "current-worktree" | "current-recovery-worktree")
                || name
                    .strip_prefix("recovery-worktree-")
                    .is_some_and(|s| s.len() == 32
                        && s.bytes()
                            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())),
            "invalid compensation directory"
        )
    }
    Ok(path)
}
fn cut_path(t: &Task, key: &str) -> Result<PathBuf> {
    blobs::check_hash(key)?;
    child(&t.snapshots()?, &format!("cuts/{}/{key}", t.id))
}
pub fn save(t: &Task, cut: &Value) -> Result<Value> {
    let mut sorted = cut.clone();
    sorted.sort_all_objects();
    save_sorted(t, &sorted)
}
fn save_sorted(t: &Task, cut: &Value) -> Result<Value> {
    let data = serde_json::to_vec(cut)?;
    let key = sha(&data);
    let path = cut_path(t, &key)?;
    if !path.try_exists()? {
        atomic(&path, zstd::bulk::compress(&data, 3)?)?;
        sync_parents(t, &path)?;
    }
    Ok(json!({"key":key,"task_root":portable(&t.root)?,"repositories":cut["repositories"]}))
}
fn sync_parents(t: &Task, path: &Path) -> Result<()> {
    let root = t.snapshots()?;
    ensure!(path.starts_with(&root), "invalid checkpoint parent");
    for dir in path.ancestors().skip(1) {
        #[cfg(unix)]
        fs::File::open(absolute(dir)?)?.sync_all()?;
        if dir == root {
            break;
        }
    }
    Ok(())
}
pub(super) fn load(t: &Task, selector: &Value) -> Result<Value> {
    let key = required(selector, "key")?;
    ensure!(
        selector["task_root"] == portable(&t.root)?,
        "snapshot owner mismatch"
    );
    let cut = load_key(t, key)?;
    ensure!(
        selector["repositories"] == cut["repositories"],
        "corrupt manifest"
    );
    Ok(cut)
}
pub(super) fn load_key(t: &Task, key: &str) -> Result<Value> {
    let file = blobs::open(&cut_path(t, key)?)?;
    let mut bytes = Vec::new();
    zstd::Decoder::new(file)?
        .take(256 * 1024 * 1024)
        .read_to_end(&mut bytes)?;
    ensure!(sha(&bytes) == key, "snapshot digest mismatch");
    let cut: Value = serde_json::from_slice(&bytes)?;
    ensure!(cut["files"].is_object(), "corrupt manifest");
    Ok(cut)
}
pub fn read(t: &Task, path: &Path) -> Result<Value> {
    let result =
        workspace_core::read(child(path, "worktree.json")?).and_then(|selector| load(t, &selector));
    result.map_err(|_| {
        fault(
            409,
            "WORKTREE_CHECKPOINT_INVALID",
            "工作树检查点不存在或校验失败。",
        )
    })
}
pub fn create(t: &Task, p: &Value) -> Result<Value> {
    let workspace = required(p, "workspace_id")?;
    segment(workspace)?;
    if let Some(initial) = p["initial"].as_str().filter(|s| !s.is_empty()) {
        let anchor = checkpoint(t, initial)?;
        read(t, &anchor)?;
    }
    let path = child(
        &t.snapshots()?,
        &format!(
            "{workspace}_store/{}_store/turn-{}",
            t.id,
            uuid::Uuid::new_v4().simple()
        ),
    )?;
    let mut cut = if p["pinned"].is_null() {
        inventory::scan(t, false)?
    } else {
        load(t, &p["pinned"])?
    };
    cut.sort_all_objects();
    let descriptor = save_sorted(t, &cut)?;
    #[cfg(target_os = "linux")]
    if p["seed_initial"] == true && p["pinned"].is_null() {
        seed::retain(t, &descriptor, &cut["files"]);
    }
    drop(cut);
    let result = (|| {
        workspace_core::save(path.join("worktree.json"), &descriptor)?;
        let provider = provider::backup(t, &path, p, false)?;
        sync_parents(t, &path.join("worktree.json"))?;
        #[cfg(target_os = "linux")]
        if p["seed_initial"] == true && p["pinned"].is_null() {
            seed::remember(t, &descriptor)?;
        }
        Ok(json!({"root":portable(&path)?,"worktree":descriptor,"provider":provider}))
    })();
    if result.is_err() {
        remove(&path)?;
    }
    result
}

fn validate(t: &Task, cut: &Value) -> Result<()> {
    let repos = cut["repositories"]
        .as_array()
        .context("missing repositories")?;
    ensure!(
        repos.len() == t.entries()?.len(),
        "repository scope changed"
    );
    for item in repos {
        let repo = t.repo(required(item, "repo_rel_path")?)?;
        let index = required(item, "index")?;
        ensure!(
            blobs::hash(&blobs::private(t, index)?)?.raw == index,
            "invalid index backup"
        );
        storage::validate_commit(
            t.node,
            &repo.base,
            repository::oid(required(item, "head")?)?,
        )?;
        let branch = required(item, "branch")?;
        if branch != "HEAD" {
            repo.git(&["check-ref-format", &format!("refs/heads/{branch}")])?;
            ensure!(
                branch == format!("task/{}", t.id)
                    || repo.git(&["rev-parse", "--abbrev-ref", "HEAD"])? == branch,
                "checkout no longer owns this branch"
            );
        }
        inventory::index(&repo)?;
    }
    Ok(())
}
fn diff<'a>(cut: &'a Value, against: &'a Value) -> Result<Vec<(&'a String, &'a Value)>> {
    Ok(cut["files"]
        .as_object()
        .context("invalid files")?
        .iter()
        .filter(|(name, item)| against["files"][*name] != **item)
        .collect())
}
fn apply(t: &Task, cut: &Value, prior: &Value) -> Result<()> {
    validate(t, cut)?;
    let changes = diff(cut, prior)?;
    for (name, item) in &changes {
        t.check()?;
        let digest = required(item, "sha256")?;
        let path = blobs::private(t, digest)?;
        ensure!(blobs::hash(&path)?.raw == digest, "corrupt file backup");
        if item["mode"] == "120000" {
            blobs::safe_target(name, &blobs::read(&path, 4096)?)?;
        }
    }
    for (name, _) in diff(prior, cut)?.into_iter().rev() {
        t.check()?;
        if !cut["files"][name].is_null() {
            continue;
        }
        let path = t.root.join(rel(name)?);
        let mut dir = absolute(path.parent().context("parent")?)?;
        if let Ok(m) = path.symlink_metadata() {
            ensure!(!m.is_dir() || link(&m), "expected file");
            fs::remove_file(path)?;
        }
        while dir != t.root
            && !t
                .entries()?
                .iter()
                .any(|e| t.root.join(string(&e["relative"])) == dir)
            && fs::remove_dir(&dir).is_ok()
        {
            dir.pop();
        }
    }
    for (name, item) in changes {
        t.check()?;
        let path = t.root.join(rel(name)?);
        absolute(path.parent().context("parent")?)?;
        if path
            .symlink_metadata()
            .is_ok_and(|m| m.is_dir() && !link(&m))
        {
            fs::remove_dir(&path)?
        }
        blobs::install(
            t,
            &blobs::private(t, required(item, "sha256")?)?,
            &path,
            name,
            item,
            "",
        )?;
    }
    for item in cut["repositories"].as_array().context("repositories")? {
        let repo = t.repo(required(item, "repo_rel_path")?)?;
        let lock = repo.gate()?;
        let _guard = lock.maintenance.write();
        let head = required(item, "head")?;
        if item["branch"] == "HEAD" {
            repo.git(&["update-ref", "--no-deref", "HEAD", head])?;
        } else {
            let branch = required(item, "branch")?;
            if branch == format!("task/{}", t.id) {
                repo.git(&["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")])?;
            }
            repo.git(&["update-ref", "HEAD", head])?;
        }
        let index = inventory::index(&repo)?;
        atomic(
            index,
            blobs::read(
                &blobs::private(t, required(item, "index")?)?,
                blobs::PRIVATE_MAX,
            )?,
        )?;
    }
    Ok(())
}
/// Compensate even if the initiating HTTP operation was cancelled during
/// the write phase. The shared shutdown signal still stops the node.
pub(super) fn compensate(t: &Task, before: &Value) -> Result<()> {
    let mut node = t.node.clone();
    node.job = None;
    let recovery = Task {
        id: t.id,
        root: t.root.clone(),
        node: &node,
        state: t.state.clone(),
    };
    let partial = inventory::scan(&recovery, false)?;
    if partial != *before {
        apply(&recovery, before, &partial)?;
    }
    Ok(())
}
fn restore(t: &Task, path: &Path, p: &Value) -> Result<Value> {
    let parent = if path
        .file_name()
        .context("turn")?
        .to_string_lossy()
        .starts_with("turn-")
    {
        path
    } else {
        path.parent().context("turn parent")?
    };
    let current = if let Some(name) = p["backup"].as_str() {
        checkpoint(t, name)?
    } else {
        child(parent, "current-worktree")?
    };
    ensure!(
        current.parent() == Some(parent) && current != path,
        "invalid compensation path"
    );
    let target = read(t, path)?;
    validate(t, &target)?;
    let before = inventory::scan(t, false)?;
    let backup = child(&current, "worktree.json")?;
    if p["preserve_backup"] == true && backup.try_exists()? {
        read(t, &current)?;
    } else {
        workspace_core::save(backup, &save(t, &before)?)?;
    }
    if let Err(e) = apply(t, &target, &before) {
        compensate(t, &before).context("restore compensation failed")?;
        return Err(e);
    }
    Ok(Value::Null)
}
pub fn execute(t: &Task, p: &Value) -> Result<Value> {
    let root = checkpoint(t, required(p, "checkpoint")?)?;
    match required(p, "action")? {
        "exists" => Ok(json!(child(&root, "worktree.json")?.is_file())),
        "cleanup" => {
            remove(&root)?;
            Ok(Value::Null)
        }
        "restore" => restore(t, &root, p),
        _ => provider::execute(t, &root, p),
    }
}
fn entries(path: &Path) -> Result<Vec<PathBuf>> {
    if !path.try_exists()? {
        return Ok(vec![]);
    }
    fs::read_dir(path)?
        .map(|entry| absolute(&entry?.path()))
        .collect()
}
fn expired(path: &Path, key: &str, fallback: u64) -> Result<bool> {
    let ttl = std::env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(fallback);
    Ok(path.metadata()?.modified()?.elapsed().unwrap_or_default()
        > Duration::from_secs(3600_u64.saturating_mul(ttl)))
}
pub fn prune(t: &Task, p: &Value, archive: bool) -> Result<Value> {
    #[cfg(target_os = "linux")]
    seed::forget(t);
    let mut keep = BTreeSet::new();
    if !archive {
        for name in strings(&p["keep"])? {
            let path = checkpoint(t, name)?;
            keep.insert(
                if path
                    .file_name()
                    .context("turn")?
                    .to_string_lossy()
                    .starts_with("turn-")
                {
                    path
                } else {
                    path.parent().context("parent")?.to_owned()
                },
            );
        }
    }
    let root = t.snapshots()?;
    for ws in entries(&root)? {
        let name = ws.file_name().context("workspace")?.to_string_lossy();
        if !name.ends_with("_store")
            || (!archive && name != format!("{}_store", required(p, "workspace_id")?))
        {
            continue;
        }
        let task = child(&ws, &format!("{}_store", t.id))?;
        if archive {
            remove(&task)?;
            continue;
        }
        for path in entries(&task)? {
            if !keep.contains(&path) && expired(&path, "WORKSPACE_UNDO_TTL_HOURS", 168)? {
                remove(&checkpoint(t, &portable(&path)?)?)?;
            }
        }
    }
    let updates = child(&root, &format!("repository-updates/{}", t.id))?;
    for path in entries(&updates)? {
        if archive
            || (path.file_name().and_then(|x| x.to_str()) != p["update_id"].as_str()
                && expired(&path, "WORKSPACE_UPDATE_CANDIDATE_TTL_HOURS", 24)?)
        {
            updates::discard(t, &path, !archive)?;
        }
    }
    if !archive {
        collect_cuts(t)?;
    }
    if archive {
        for name in [
            "repository-updates",
            "cuts",
            "blobs",
            "collaboration",
            "pending",
        ] {
            remove(&child(&root, &format!("{name}/{}", t.id))?)?;
        }
        for ns in [
            "inventory",
            "captures",
            "records",
            "journals",
            "reviews",
            "updates",
            "tree_pages",
        ] {
            let namespace = t.namespace(ns);
            for (key, _) in t.node.list(&namespace)? {
                t.node.delete(&namespace, &key)?;
            }
        }
    }
    Ok(Value::Null)
}

/// Called under the task lock. A capture can be in flight between capture and
/// attach. Issued snapshot IDs have independent pins that last until archive.
/// Public objects are separately owned by issued downloads and are not swept.
fn collect_cuts(t: &Task) -> Result<()> {
    let mut pinned = BTreeSet::new();
    for ws in entries(&t.snapshots()?)? {
        if !ws
            .file_name()
            .context("workspace")?
            .to_string_lossy()
            .ends_with("_store")
        {
            continue;
        }
        let dir = child(&ws, &format!("{}_store", t.id))?;
        for turn in entries(&dir)? {
            for path in std::iter::once(turn.clone())
                .chain(entries(&turn)?.into_iter().filter(|v| v.is_dir()))
            {
                let file = child(&path, "worktree.json")?;
                if file.is_file() {
                    let selector = workspace_core::read(file)?;
                    pinned.insert(required(&selector, "key")?.to_owned());
                }
            }
        }
    }
    let captures = t.namespace("captures");
    let cutoff = chrono::Utc::now().timestamp().saturating_sub(86400);
    for (key, capture) in t.node.list(&captures)? {
        if capture["captured_at"]
            .as_i64()
            .is_some_and(|ts| ts < cutoff)
        {
            t.node.delete(&captures, &key)?;
        } else {
            pinned.insert(required(&capture["worktree"], "key")?.to_owned());
        }
    }
    for (_, record) in t.node.list(&t.namespace("records"))? {
        pinned.insert(required(&record["worktree"], "key")?.to_owned());
    }
    let mut candidates = vec![];
    let cuts = child(&t.snapshots()?, &format!("cuts/{}", t.id))?;
    for path in entries(&cuts)? {
        let key = path
            .file_name()
            .and_then(|s| s.to_str())
            .context("invalid cut name")?;
        if !pinned.contains(key) && expired(&path, "WORKSPACE_UNDO_TTL_HOURS", 168)? {
            candidates.push(path);
        } else {
            pinned.insert(key.to_owned());
        }
    }
    let mut active = BTreeSet::new();
    for key in pinned {
        t.check()?;
        let cut = load_key(t, &key)?;
        for file in cut["files"].as_object().context("manifest")?.values() {
            active.insert(required(file, "sha256")?.to_owned());
        }
        for repo in cut["repositories"].as_array().context("repositories")? {
            active.insert(required(repo, "index")?.to_owned());
        }
    }
    for path in candidates {
        remove(&path)?;
    }
    let mut invalidated = false;
    let root = blobs::private_root(t)?;
    if !root.is_dir() {
        return Ok(());
    }
    for shard in entries(&root)? {
        if !shard.is_dir() {
            continue;
        }
        for file in entries(&shard)? {
            let key = file
                .file_name()
                .and_then(|s| s.to_str())
                .context("invalid digest")?;
            if !active.contains(key) && expired(&file, "WORKSPACE_UNDO_TTL_HOURS", 168)? {
                // Drop stat memoization before deleting its backing bytes.
                if !invalidated {
                    t.node.delete(&t.namespace("inventory"), "stamp")?;
                    invalidated = true;
                }
                blobs::check_hash(key)?;
                fs::remove_file(file)?;
            }
        }
    }
    Ok(())
}
