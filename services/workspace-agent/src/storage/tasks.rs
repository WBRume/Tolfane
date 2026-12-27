//! Two-phase task provisioning. The existing owner is checked before touching a checkout.
use super::workspaces::{group, name, specs};
use super::*;

pub(super) fn add(
    node: &Node,
    id: &str,
    base: &Path,
    work: &Path,
    oid: &str,
    detached: bool,
) -> Result<()> {
    let branch = format!("task/{id}");
    let reference = format!("refs/heads/{branch}");
    if work.exists() {
        verify(node, base, work)?;
        ensure!(
            git::revision(node, work, "HEAD")? == oid
                && git(node, work, &["symbolic-ref", "HEAD"])? == reference,
            "Checkout not at registered revision"
        );
        return Ok(());
    }
    fs::create_dir_all(work.parent().context("Task parent missing")?)?;
    if detached {
        git(
            node,
            base,
            &[
                "worktree",
                "add",
                "--no-checkout",
                "--detach",
                pathstr(work)?,
                oid,
            ],
        )?;
    } else if let Some(prev) = git::optional(
        node,
        base,
        &["rev-parse", "--quiet", "--verify", &reference],
    )? {
        ensure!(prev == oid, "Existing task branch does not match");
        git(
            node,
            base,
            &["worktree", "add", "--no-checkout", pathstr(work)?, &branch],
        )?;
    } else {
        git(
            node,
            base,
            &[
                "worktree",
                "add",
                "--no-checkout",
                "-b",
                &branch,
                pathstr(work)?,
                oid,
            ],
        )?;
    }
    verify(node, base, work)
}
pub(super) fn remove(node: &Node, base: &Path, work: &Path) -> Result<()> {
    if !work.try_exists()? {
        return Ok(());
    }
    verify(node, base, work)?;
    #[cfg(target_os = "linux")]
    if xfs(node) && work.starts_with(node.root.join("tasks")) {
        crate::overlay::detach(node, work)?;
        verify(node, base, work)?;
    }
    git(
        node,
        base,
        &["worktree", "remove", "--force", "--", pathstr(work)?],
    )?;
    Ok(())
}
fn register_worktrees(node: &Node, id: &str, ready: bool, list: &[Entry]) -> Result<Value> {
    let root = task_root(node, id)?;
    let mut result = Vec::new();
    for entry in list {
        let base = entry.base(node)?;
        let path = checkout(&root, &entry.relative)?;
        if !ready {
            add(node, id, base, &path, &entry.sha, false)?;
        }
        let mut row = serde_json::to_value(entry)?;
        row["path"] = json!(path);
        row["commit"] = git::commit(node, base, &entry.sha)?;
        result.push(row);
    }
    Ok(Value::Array(result))
}
fn advance_binding(node: &Node, key: &str, items: &[Spec], list: &[Entry]) -> Result<()> {
    let Some(mut binding) = node.get("workspaces", key)? else {
        return Ok(());
    };
    let mut current = entries(&binding)?;
    let sources: Vec<Spec> = serde_json::from_value(binding["sources"].clone())?;
    ensure!(sources.len() == current.len(), "Invalid baseline binding");
    let mut changed = false;
    for (spec, entry) in sources.iter().zip(&mut current) {
        if let Some(i) = items.iter().position(|s| s == spec) {
            let latest = &list[i];
            if entry.base != latest.base
                || entry.sha != latest.sha
                || entry.reference != latest.reference
            {
                entry.base = latest.base.clone();
                entry.sha = latest.sha.clone();
                entry.reference = latest.reference.clone();
                changed = true;
            }
        }
    }
    if changed {
        binding["entries"] = json!(current);
        node.put("workspaces", key, &binding)?;
    }
    Ok(())
}

pub(super) fn register(node: &Node, p: &Value) -> Result<Value> {
    let id = segment(field(p, "task_id")?)?;
    let dir = workspace(node, p)?;
    let items = specs(p)?;
    let root = task_root(node, id)?;
    let key = name(&dir)?;
    let lock = node.lock(&format!("workspace:{key}"));
    let _guard = acquire(node, &lock)?;
    if let Some(state) = node.get("tasks", id)? {
        ensure!(
            state["workspace"] == json!(dir) && state["sources"] == json!(items),
            "Different task registration"
        );
        let list = entries(&state)?;
        return with_repos(node, list.iter().map(|e| e.key.clone()), || {
            register_worktrees(node, id, bool_field(&state, "ready"), &list)
        });
    }
    ensure!(!root.exists(), "Unowned task directory");
    group(node, Some(&dir), &items, &Value::Null, false, |list| {
        let state = json!({"workspace":dir,"sources":items,"entries":list,"ready":false,"last_active_at":now(),"cold_phase":"PROVISIONING"});
        node.put("tasks", id, &state)?;
        let registered = register_worktrees(node, id, false, list).and_then(|reply| {
            advance_binding(node, &key, &items, list)?;
            Ok(reply)
        });
        if registered.is_err() {
            let mut cleanup = node.clone();
            cleanup.job = None;
            rollback(&cleanup, id, list)?;
        }
        registered
    })
}
fn rollback(node: &Node, id: &str, list: &[Entry]) -> Result<()> {
    let root = task_root(node, id)?;
    for entry in list {
        let work = checkout(&root, &entry.relative)?;
        let base = entry.base(node)?;
        if work.join(".git").is_file() {
            remove(node, base, &work)?
        }
        git(
            node,
            base,
            &[
                "update-ref",
                "-d",
                &format!("refs/heads/task/{id}"),
                &entry.sha,
            ],
        )?;
    }
    if root.is_dir() {
        fs::remove_dir_all(root)?
    }
    node.delete("tasks", id)
}
pub(super) fn materialize(node: &Node, id: &str) -> Result<()> {
    let mut state = task(node, id)?;
    if state["ready"] == true {
        return Ok(());
    }
    let list = entries(&state)?;
    let root = task_root(node, id)?;
    // A delivery can resume after a failed checkout or a lost HTTP reply.
    // Recreate missing worktrees at the registered SHAs without fetching.
    if list.is_empty() {
        fs::create_dir_all(&root)?;
    }
    let result = (|| {
        for (i, e) in list.iter().enumerate() {
            checkpoint(node)?;
            node.progress(i + 1, list.len(), &e.relative);
            let path = checkout(&root, &e.relative)?;
            let base = e.base(node)?;
            if path.try_exists()? {
                add(node, id, base, &path, &e.sha, false)?;
            } else {
                with_repos(node, [e.key.clone()], || {
                    add(node, id, base, &path, &e.sha, false)
                })?;
            }
            if xfs(node) {
                #[cfg(target_os = "linux")]
                crate::overlay::detach(node, &path)?;
                for item in fs::read_dir(&path)? {
                    checkpoint(node)?;
                    let item = item?;
                    if item.file_name() == ".git" {
                        continue;
                    }
                    if item.file_type()?.is_dir() {
                        fs::remove_dir_all(item.path())?
                    } else {
                        fs::remove_file(item.path())?
                    }
                }
            }
            populate(node, base, &path, &e.sha)?;
        }
        checkpoint(node)?;
        state["ready"] = json!(true);
        state["last_active_at"] = json!(now());
        state["cold_phase"] = json!("HOT");
        node.put("tasks", id, &state)
    })();
    if result.is_err() {
        let mut cleanup = node.clone();
        cleanup.job = None;
        with_repos(&cleanup, list.iter().map(|e| e.key.clone()), || {
            // Keep the registration and branch pins until terminal task.release.
            // The control plane may already have committed its SHA receipt.
            for e in &list {
                remove(&cleanup, e.base(&cleanup)?, &checkout(&root, &e.relative)?)?;
            }
            if root.is_dir() && fs::read_dir(&root)?.next().is_none() {
                fs::remove_dir(&root)?;
            }
            Ok(())
        })?;
    }
    result
}
pub fn activate(node: &Node, id: &str) -> Result<()> {
    let mut state = task(node, id)?;
    ensure!(state["ready"] == true, "Task is still provisioning");
    let root = task_root(node, id)?;
    let list = entries(&state)?;
    if !state["cold"].is_null() {
        with_repos(node, list.iter().map(|e| e.key.clone()), || {
            cold::wake(node, id, &root, &mut state, &list)
        })?;
    }
    ensure!(root.is_dir(), "Task directory missing");
    for e in &list {
        verify(node, e.base(node)?, &checkout(&root, &e.relative)?)?
    }
    if state["last_active_at"].as_u64() != Some(now()) {
        state["last_active_at"] = json!(now());
        node.put("tasks", id, &state)?;
    }
    Ok(())
}
pub(super) fn release(node: &Node, id: &str) -> Result<()> {
    crate::disk::discard_candidates(node, id)?;
    let Some(state) = node.get("tasks", id)? else {
        return Ok(());
    };
    let list = entries(&state)?;
    let root = task_root(node, id)?;
    with_repos(node, list.iter().map(|e| e.key.clone()), || {
        for e in &list {
            let base = e.base(node)?;
            let work = checkout(&root, &e.relative)?;
            remove(node, base, &work)?;
            let undo = format!("refs/workspace/undo/task-{id}/");
            let refs = git(node, base, &["for-each-ref", "--format=%(refname)", &undo])?;
            let mut edits = format!(
                "delete refs/heads/task/{id}\ndelete {}\n",
                cold::reference(id)
            );
            for name in refs.lines() {
                ensure!(
                    name.starts_with(&undo) && !name.chars().any(char::is_whitespace),
                    "Unexpected task reference"
                );
                edits.push_str(&format!("delete {name}\n"));
            }
            git_bytes(
                node,
                base,
                &["update-ref", "--stdin"],
                edits.as_bytes(),
                &[],
            )?;
        }
        if root.exists() {
            let lock = node.lock("trash");
            let _guard = acquire(node, &lock)?;
            let mut archive = scoped(node, "trash", id)?;
            if archive.exists() {
                archive = child(
                    &node.root.join("trash"),
                    &format!("{id}-{}", uuid::Uuid::new_v4()),
                )?
            }
            fs::rename(&root, &archive)?;
            node.put("trash", pathstr(&archive)?, &json!(now()))?;
        }
        let extras = scoped(node, "cold", id)?;
        if extras.exists() {
            fs::remove_dir_all(extras)?;
        }
        node.delete("tasks", id)?;
        Ok(())
    })
}
