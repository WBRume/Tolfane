//! Git is pinned independently of the agent view. Only reviewed public bytes
//! and inert link text enter the shared lower. Never mount a raw Git checkout
//! as the development directory.
use super::*;
use crate::overlay;
pub(in crate::joint) fn lower(node: &Node, hash: &str) -> Result<PathBuf> {
    child(&node.root, &format!("node/layers/{hash}/tree"))
}
fn binding(a: &Author) -> String {
    digest(
        &a.repositories
            .iter()
            .map(|r| {
                (
                    &r.rel_path,
                    crate::storage::repo_key(&r.repo_url),
                    &r.base_commit_sha,
                )
            })
            .collect::<Vec<_>>(),
    )
}
// This stage never mounts a task, makes a session writable or publishes any
// checkout. Re-authorization and live source verification stay in prepare.
pub(in crate::joint) fn prime(node: &Node, a: &Author) -> Result<()> {
    ensure!(!a.repositories.is_empty(), "Empty Git input");
    validate_scope(node, a)?;
    let (base, links) = anchor(node, a)?;
    private_git::prime(node, a, &digest(&base), &links)
}
pub(super) fn anchor(node: &Node, a: &Author) -> Result<(Inventory, Set<String>)> {
    let key = binding(a);
    let lock = node.lock(&format!("anchor:{key}"));
    let _guard = lock.lock();
    if let Some(binding) = node.get("joint.commits", &key)? {
        let hash = field(&binding, "digest")?;
        let tree = lower(node, hash)?;
        if tree.is_dir() {
            // Once the layer exists, private pack validation for independent
            // authors no longer owns the shared build lock.
            let base = sessions::by_hash(node, hash)?;
            drop(_guard);
            let packed = pack::catalog(node, &a.id)?;
            // The pack and visibility index are private to this task. If a
            // base blob is missing pin it from the proven, sanitised lower.
            for (key, blob) in base.iter() {
                if packed.get(&blob.0).is_some_and(|v| v.1) {
                    continue;
                }
                let path = child(&tree, key)?;
                ensure!(
                    snap(node, &a.id, &path, None, None)?.0 == *blob,
                    "Unexpected baseline blob"
                );
            }
            return Ok((
                (*base).clone(),
                serde_json::from_value(binding["links"].clone())?,
            ));
        }
    }
    let start = std::time::Instant::now();
    let (base, links) = compute_anchor(node, a)?;
    let index = start.elapsed();
    let hash = digest(&base);
    node.put("joint.anchor", &hash, &json!(base))?;
    publish(node, a, &base, &hash)?;
    eprintln!(
        "workspace-phase task={} object_index_ms={} layer_ms={}",
        a.id,
        index.as_millis(),
        (start.elapsed() - index).as_millis()
    );
    node.put("joint.commits", &key, &json!({"digest":hash,"links":links}))?;
    Ok((base, links))
}
fn publish(node: &Node, a: &Author, base: &Inventory, hash: &str) -> Result<PathBuf> {
    let tree = lower(node, hash)?;
    let lock = node.lock(&format!("layer:{hash}"));
    let _guard = lock.lock();
    let parent = tree.parent().context("No parent")?;
    if !tree.try_exists()? {
        fs::create_dir_all(parent)?;
        let next = build(node, a, parent, base.clone())?;
        verify(node, next.path(), base)?;
        fs::rename(next.path(), &tree)?;
    } else if node.get("joint.layer", hash)?.is_some() {
        return Ok(tree);
    } else {
        // A crash may leave a complete but not yet sealed directory. Never
        // trust it by name, and never re-seal a layer serving a live view.
        ensure!(!overlay::pinned(node, parent)?, "Missing layer seal");
        verify(node, &tree, base)?;
    }
    {
        let signature = crate::storage::seal::signature(node, parent, hash)?;
        node.put("joint.layer", hash, &json!(signature))?;
    }
    Ok(tree)
}
fn verify(node: &Node, path: &Path, base: &Inventory) -> Result<()> {
    let mut count = 0;
    for item in WalkDir::new(path).follow_links(false).min_depth(1) {
        ensure!(!node.cancelled(), "Cancelled");
        let item = item?;
        let m = item.metadata()?;
        if m.is_dir() {
            continue;
        }
        safe(&m)?;
        let name = item
            .path()
            .strip_prefix(path)?
            .to_str()
            .context("Bad lower")?;
        ensure!(
            base.get(name) == Some(&Blob(fingerprint(item.path(), &m)?, mode(&m))),
            "Corrupt lower {name}"
        );
        count += 1;
    }
    ensure!(count == base.len(), "Incomplete shared layer");
    Ok(())
}
pub(super) fn reset(node: &Node, a: &Author, base: &Inventory, work: &Path) -> Result<()> {
    ensure!(digest(base) == a.base, "Incorrect lower binding");
    pack::catalog(node, &a.id)?;
    let tree = publish(node, a, base, &a.base)?;
    overlay::verify_layer(node, &tree)?;
    overlay::detach(node, work)?;
    fs::create_dir_all(work)?;
    overlay::attach_with(node, work, &tree, |upper| {
        private_git::install(node, a, upper)
    })?;
    if let Some(stack) = &a.stacked_parent {
        for (name, entry) in &stack.overlay {
            put_file(node, a, work, name, entry.as_ref(), true)?;
        }
        private_git::commit_parent(node, a, work, &stack.head)?;
        for name in stack.overlay.keys() {
            if !a.delta.contains_key(name) {
                put_file(node, a, work, name, base.get(name), true)?;
            }
        }
    }
    for (name, entry) in &a.delta {
        put_file(node, a, work, name, entry.as_ref(), true)?;
    }
    Ok(())
}
