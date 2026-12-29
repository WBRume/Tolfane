//! Keep every generation addressable during publication and deletion. A
//! private build is disposable until the single SQLite route swap commits.
//! A drained generation is disposable only after its last user has moved.
use super::*;

fn generation(node: &Node, key: &str, path: &Path) -> Result<PathBuf> {
    let path = absolute(path)?;
    let stem = path
        .file_name()
        .and_then(|v| v.to_str())
        .and_then(|s| s.strip_suffix(".git"))
        .context("Invalid repository path")?;
    let suffix = stem.strip_prefix(key).context("Wrong repository key")?;
    ensure!(
        key.len() == 64
            && git::oid(key)
            && path.parent() == Some(node.root.join("repos").as_path())
            && (suffix.is_empty() || suffix.strip_prefix('-').is_some_and(uuid)),
        "Invalid repository generation"
    );
    Ok(path)
}

fn uuid(text: &str) -> bool {
    uuid::Uuid::parse_str(text).is_ok_and(|u| u.to_string() == text)
}

pub(super) fn pending(route: &Value) -> bool {
    !route["discard"].is_null() || !route["archiving"].is_null()
}

/// Called with the repository guard. Neither workspace registration nor a
/// second maintenance cycle can claim the private generation under this key.
pub(super) fn begin(node: &Node, key: &str, base: &Path, dest: &Path) -> Result<()> {
    let mut route = node
        .get("repos", key)?
        .context("Missing repository route")?;
    ensure!(
        !pending(&route) && route["retired"].is_null() && route["current"] == json!(base),
        "Existing repository transition"
    );
    ensure!(
        !generation(node, key, dest)?.try_exists()?,
        "Generation already exists"
    );
    route["discard"] = json!(dest);
    node.put("repos", key, &route)?;
    fs::create_dir(dest)?;
    Ok(())
}

pub(super) fn publish(node: &Node, key: &str, base: &Path, dest: &Path) -> Result<()> {
    let route = node
        .get("repos", key)?
        .context("Missing repository route")?;
    ensure!(
        route["current"] == json!(base)
            && route["discard"] == json!(dest)
            && route["retired"].is_null()
            && dest.is_dir(),
        "Generation changed during publication"
    );
    node.put(
        "repos",
        key,
        &json!({"current":dest,"retired":base,"created_at":now()}),
    )
}

/// Called under the repository, scan and trash guards.
pub(super) fn finish(node: &Node, key: &str, route: &mut Value) -> Result<()> {
    let current = generation(node, key, Path::new(field(route, "current")?))?;
    ensure!(route["retired"].is_null(), "Repository still draining");
    if let Some(discard) = route["discard"].as_str() {
        let old = generation(node, key, Path::new(discard))?;
        ensure!(
            current.is_dir()
                && !workspace_core::overlaps(&old, &current)
                && route["archiving"].is_null()
                && workspaces::dead(node, key, &old)?,
            "Generation still referenced"
        );
        if old.try_exists()? {
            fs::remove_dir_all(old)?;
        }
        route["discard"] = Value::Null;
    } else if let Some(target) = route["archiving"].as_str() {
        // Until the route has been deleted, the archive move can be rolled
        // back. A committed archive has no repository route to recover.
        let trash = absolute(Path::new(target))?;
        let name = trash
            .file_name()
            .and_then(|v| v.to_str())
            .context("Invalid archive")?;
        ensure!(
            trash.parent() == Some(node.root.join("trash").as_path())
                && name.strip_prefix(&format!("repo-{key}-")).is_some_and(uuid),
            "Invalid archive path"
        );
        ensure!(
            current.try_exists()? != trash.try_exists()?,
            "Ambiguous archive state"
        );
        if !current.try_exists()? {
            fs::rename(&trash, &current)?;
        }
        node.delete("trash", pathstr(&trash)?)?;
        route["archiving"] = Value::Null;
    } else {
        anyhow::bail!("Unknown repository transition");
    }
    node.put("repos", key, route)
}

pub(super) fn resume(node: &Node, key: &str) -> Result<()> {
    let repo = node.repository(key);
    let _guard = repo.maintenance.try_write().ok_or_else(busy)?;
    let Some(mut route) = node.get("repos", key)? else {
        return Ok(());
    };
    if !pending(&route) {
        return Ok(());
    }
    let scan_base = route["discard"]
        .as_str()
        .unwrap_or(field(&route, "current")?);
    let scan = node.lock(&format!("scan-base:{scan_base}"));
    let _scan = scan.try_lock().ok_or_else(busy)?;
    let trash = node.lock("trash");
    let _trash = trash.try_lock().ok_or_else(busy)?;
    finish(node, key, &mut route)
}

pub(super) fn startup(node: &Node) -> Result<()> {
    // Node::open already holds the exclusive process lock. Never sweep unknown
    // directories or infer deletion rights from a filename alone.
    for (key, route) in node.list("repos")? {
        if pending(&route) {
            resume(node, &key)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_reaps_only_journaled_generations_and_recovers_archive_move() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root_arg = dir.path().join("node");
        let open = || Node::open(crate::Settings::testing(root_arg.clone(), "worktree"));
        let node = open()?;
        let root = node.root.clone();
        let key = sha("origin");
        let generation = || {
            root.join("repos")
                .join(format!("{key}-{}.git", uuid::Uuid::new_v4()))
        };
        let old = root.join("repos").join(format!("{key}.git"));
        fs::create_dir(&old)?;
        fs::write(old.join("data"), b"current")?;
        let unrelated = generation();
        fs::create_dir(&unrelated)?;
        node.put("repos", &key, &json!({"current":old}))?;
        let partial = generation();
        begin(&node, &key, &old, &partial)?;
        fs::write(partial.join("partial"), b"interrupted")?;
        drop(node);
        let node = open()?;
        assert!(old.is_dir() && !partial.exists() && unrelated.is_dir());
        let next = generation();
        begin(&node, &key, &old, &next)?;
        fs::write(next.join("data"), b"new")?;
        publish(&node, &key, &old, &next)?;
        drop(node);
        let node = open()?;
        assert!(old.is_dir() && next.is_dir());
        node.put("repos", &key, &json!({"current":next,"discard":old}))?;
        drop(node);
        let node = open()?;
        assert!(!old.exists() && unrelated.exists());
        let trash = root
            .join("trash")
            .join(format!("repo-{key}-{}", uuid::Uuid::new_v4()));
        node.put("trash", pathstr(&trash)?, &json!(now()))?;
        node.put("repos", &key, &json!({"current":next,"archiving":trash}))?;
        fs::rename(&next, &trash)?;
        drop(node);
        let node = open()?;
        assert!(!pending(&node.get("repos", &key)?.unwrap()));
        assert_eq!(fs::read(next.join("data"))?, b"new");
        assert!(node.get("trash", pathstr(&trash)?)?.is_none());
        assert!(unrelated.exists() && !trash.exists());
        Ok(())
    }

    #[test]
    fn recovery_rejects_live_worktrees_outside_paths_and_current_generation() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let node = Node::open(crate::Settings::testing(
            dir.path().join("node"),
            "worktree",
        ))?;
        let key = sha("origin");
        let base = scoped(&node, "repos", &format!("{key}.git"))?;
        let old = scoped(
            &node,
            "repos",
            &format!("{key}-{}.git", uuid::Uuid::new_v4()),
        )?;
        let outside = dir.path().join(format!("{key}.git"));
        fs::create_dir(&base)?;
        fs::create_dir_all(old.join("worktrees/live"))?;
        fs::create_dir(&outside)?;
        for target in [&old, &base, &outside] {
            node.put("repos", &key, &json!({"current":base,"discard":target}))?;
            assert!(resume(&node, &key).is_err());
            assert!(target.exists());
        }
        Ok(())
    }
}
