use super::chain::*;
use super::*;
use crate::overlay;
use std::collections::BTreeSet;

/// Full physical verification of a freshly built base tree against the pinned
/// inventory: every file name, content hash and executable bit must match.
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

// Git is pinned independently of the agent view. Only reviewed public bytes
// and inert link text enter the shared lower. Never mount a raw Git checkout
// as the development directory.
pub(in crate::joint) fn lower(node: &Node, hash: &str) -> Result<PathBuf> {
    ensure!(
        hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid layer hash"
    );
    if let Some(chain) = chain_for_logical_root(node, hash)? {
        // The private Git index refreshes stat data against the physical base
        // layer: unchanged files keep the exact inode and timestamps they have
        // under every delta above it. Changed paths stay stat-dirty and Git
        // falls back to content checks for them only.
        if let Some(base) = chain.layers.last() {
            let tree = child(&node.root, &format!("node/layers/{base}/tree"))?;
            if tree.is_dir() {
                return Ok(tree);
            }
        }
    }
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
    if let Some(committed) = node.get("joint.commits", &key)? {
        let hash = field(&committed, "digest")?;
        if let Some(record) = chain_record(node, &scope_key(a), hash)? {
            if let Some(top) = record.layers.first() {
                let tree = child(&node.root, &format!("node/layers/{top}/tree"))?;
                if tree.is_dir() {
                    // Once the chain exists, private pack validation for
                    // independent authors no longer owns the shared build lock.
                    let base = sessions::by_hash(node, hash)?;
                    let lowers = chain_layers_paths(node, &record)?;
                    drop(_guard);
                    let packed = pack::catalog(node, &a.id)?;
                    // The pack and visibility index are private to this task.
                    // Resolve each missing base blob through the composed chain
                    // (whiteouts and opaque directories included).
                    for (name, blob) in base.iter() {
                        if packed.get(&blob.0).is_some_and(|v| v.1) {
                            continue;
                        }
                        let path = resolve_key(&lowers, name)?.context("Missing baseline blob")?;
                        ensure!(
                            snap(node, &a.id, &path, None, None)?.0 == *blob,
                            "Unexpected baseline blob"
                        );
                    }
                    return Ok((
                        (*base).clone(),
                        serde_json::from_value(committed["links"].clone())?,
                    ));
                }
            }
        }
    }
    let start = std::time::Instant::now();
    let (base, links) = compute_anchor(node, a)?;
    let index = start.elapsed();
    let hash = digest(&base);
    node.put("joint.anchor", &hash, &json!(base))?;
    publish_chain(node, a, &base, &hash)?;
    eprintln!(
        "workspace-phase task={} object_index_ms={} layer_ms={}",
        a.id,
        index.as_millis(),
        (start.elapsed() - index).as_millis()
    );
    node.put("joint.commits", &key, &json!({"digest":hash,"links":links}))?;
    Ok((base, links))
}

pub(super) fn reset(node: &Node, a: &Author, base: &Inventory, work: &Path) -> Result<()> {
    ensure!(digest(base) == a.base, "Incorrect lower binding");
    pack::catalog(node, &a.id)?;
    let chain = ensure_chain(node, a, base, &a.base)?;
    let paths = chain_layers_paths(node, &chain)?;
    // Delta layers are re-verified entry by entry; the base seal is attested
    // at publish and on recover/audit. A busy mount is never force-detached.
    overlay::verify_chain_hot(node, &paths)?;
    overlay::detach(node, work)?;
    fs::create_dir_all(work)?;
    overlay::attach_chain_with(node, work, &paths, |upper| {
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

#[cfg(target_os = "linux")]
fn log_token(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ':' | '.' | '/') {
                c
            } else {
                '_'
            }
        })
        .take(96)
        .collect()
}

#[cfg(target_os = "linux")]
fn layers_root(node: &Node) -> Result<PathBuf> {
    let path = child(&node.root, "node/layers")?;
    fs::create_dir_all(&path)?;
    Ok(path)
}

#[cfg(target_os = "linux")]
pub(super) fn layer_parent(node: &Node, id: &str) -> Result<PathBuf> {
    ensure!(valid_hex64(id), "Invalid layer id");
    Ok(layers_root(node)?.join(id))
}

#[cfg(target_os = "linux")]
fn set_xattr(path: &Path, name: &str, value: &[u8]) -> Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let raw = CString::new(path.as_os_str().as_bytes())?;
    let key = CString::new(name)?;
    // SAFETY: raw and key are terminated and value lives through the call.
    let rc = unsafe {
        libc::lsetxattr(
            raw.as_ptr(),
            key.as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("xattr_failed: {name}"));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn mark_whiteout(path: &Path) -> Result<()> {
    set_xattr(path, "user.overlay.whiteout", b"")
}

#[cfg(target_os = "linux")]
fn mark_opaque(path: &Path) -> Result<()> {
    set_xattr(path, "user.overlay.opaque", b"y")
}

#[cfg(target_os = "linux")]
pub(super) fn with_pin<T>(
    node: &Node,
    layer: &str,
    kind: &str,
    holder: &str,
    work: impl FnOnce() -> Result<T>,
) -> Result<T> {
    pin_layer(node, layer, kind, holder)?;
    let result = work();
    let _ = unpin_layer(node, layer, kind, holder);
    result
}

#[cfg(target_os = "linux")]
fn tree_stats(tree: &Path) -> Result<(usize, u64)> {
    let mut files = 0usize;
    let mut bytes = 0u64;
    for item in WalkDir::new(tree).min_depth(1).follow_links(false) {
        let entry = item?;
        let meta = entry.metadata()?;
        if meta.is_dir() {
            continue;
        }
        safe(&meta)?;
        files += 1;
        bytes = bytes.saturating_add(meta.len());
    }
    Ok((files, bytes))
}

/// Build and publish a complete base layer for `logical_root`, or reuse an
/// already sealed base left by an earlier crash before its chain commit.
#[cfg(target_os = "linux")]
fn ensure_base_layer(
    node: &Node,
    a: &Author,
    inventory: &Inventory,
    logical_root: &str,
    scope: &str,
    rebuild_reason: Option<String>,
) -> Result<LayerRecord> {
    use crate::storage::seal;
    ensure!(valid_hex64(logical_root), "Invalid logical root");
    ensure!(digest(inventory) == logical_root, "Logical root mismatch");
    let root_id = logical_root.to_owned();
    let hashed_id = digest(&("base-v1", scope, logical_root));
    for id in [&root_id, &hashed_id] {
        let parent = layer_parent(node, id)?;
        if !parent.join("tree").is_dir() {
            continue;
        }
        if let (Some(signature), Some(record)) = (
            node.get(LAYER_SEAL, id)?
                .and_then(|v| v.as_str().map(str::to_owned)),
            layer_record(node, id)?,
        ) {
            if record.kind == "base"
                && record.scope_key == scope
                && record.logical_root == logical_root
                && record.seal == signature
                && seal::signature(node, &parent, id)? == signature
            {
                return Ok(record);
            }
        }
        ensure!(
            !crate::overlay::pinned(node, &parent)?,
            "Unsealed live layer"
        );
        unlock_and_count(&parent)?;
        fs::remove_dir_all(&parent)?;
        node.delete(LAYER_SEAL, id)?;
        node.delete(LAYER_META, id)?;
    }
    let occupied = |id: &str| -> Result<bool> {
        Ok(layer_parent(node, id)?.try_exists()?
            || node.get(LAYER_META, id)?.is_some()
            || node.get(LAYER_SEAL, id)?.is_some())
    };
    let id = if !occupied(&root_id)? {
        root_id
    } else if !occupied(&hashed_id)? {
        hashed_id
    } else {
        bail!("Base layer identity occupied");
    };
    let parent = layer_parent(node, &id)?;
    let holder = format!("build:{}", a.id);
    with_pin(node, &id, "publish", &holder, || {
        fs::create_dir_all(&parent)?;
        let next = build(node, a, &parent, inventory.clone())?;
        verify(node, next.path(), inventory)?;
        let tree = parent.join("tree");
        fs::rename(next.path(), &tree)?;
        seal::seal_layer_readonly(&tree)?;
        let signature = seal::signature(node, &parent, &id)?;
        let (files_materialized, bytes_written) = tree_stats(&tree)?;
        ensure!(
            files_materialized == inventory.len(),
            "Incomplete shared base layer"
        );
        let record = LayerRecord {
            id: id.clone(),
            kind: "base".into(),
            scope_key: scope.to_owned(),
            parent_root: String::new(),
            logical_root: logical_root.to_owned(),
            commit_vector: commit_vector(a),
            files_materialized,
            whiteouts: 0,
            opaques: 0,
            bytes_written,
            seal: signature.clone(),
            rebuild_reason,
            created_at: now_ms(),
        };
        node.put(LAYER_SEAL, &id, &json!(signature))?;
        node.put(LAYER_META, &id, &json!(&record))?;
        crate::trace::add_counter("materialized_files", files_materialized as u64);
        crate::trace::add_counter("bytes_written", bytes_written);
        Ok(record)
    })
}

#[cfg(target_os = "linux")]
fn delta_layer_id(scope: &str, logical_root: &str, prev: &ChainRecord) -> String {
    digest(&("delta-v1", scope, logical_root, &prev.id, &prev.layers))
}

#[cfg(target_os = "linux")]
fn validate_delta_stage(stage: &Path, delta: &NetDelta) -> Result<()> {
    use crate::storage::seal;
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let mut seen_files = BTreeSet::new();
    let mut seen_dirs = BTreeSet::new();
    for item in WalkDir::new(stage).min_depth(1).follow_links(false) {
        let entry = item?;
        let name = entry
            .path()
            .strip_prefix(stage)?
            .to_str()
            .context("Bad delta path")?
            .to_owned();
        let meta = entry.metadata()?;
        ensure!(!meta.file_type().is_symlink(), "Unsupported delta entry");
        let attrs = seal::overlay_attributes(entry.path())?;
        if meta.is_dir() {
            let opaque =
                attrs.len() == 1 && attrs[0].0 == b"user.overlay.opaque" && attrs[0].1 == b"y";
            ensure!(
                attrs.is_empty() || opaque,
                "Invalid delta directory attribute"
            );
            ensure!(
                opaque == delta.opaques.contains(&name),
                "Delta opaque marker mismatch"
            );
            seen_dirs.insert(name);
        } else {
            let device = meta.file_type().is_char_device() && meta.rdev() == 0;
            ensure!(
                meta.nlink() == 1 && (device || meta.is_file()),
                "Unsupported delta file"
            );
            let attr_whiteout =
                attrs.len() == 1 && attrs[0].0 == b"user.overlay.whiteout" && attrs[0].1.is_empty();
            ensure!(
                attrs.is_empty() || attr_whiteout,
                "Invalid delta file attribute"
            );
            // Kernel VFS rejects user.* xattrs on device nodes, so the two
            // whiteout encodings are exclusive: 0/0 char device without attrs,
            // or empty regular file carrying the marker xattr.
            ensure!(!(device && attr_whiteout), "Invalid whiteout attribute");
            let whiteout = (device && attrs.is_empty()) || (attr_whiteout && meta.is_file());
            if whiteout {
                ensure!(
                    delta.whiteouts.contains(&name) && (device || meta.len() == 0),
                    "Delta whiteout mismatch"
                );
            } else {
                ensure!(
                    !device && delta.files.contains(&name),
                    "Unexpected delta file"
                );
            }
            seen_files.insert(name);
        }
    }
    for dir in &delta.opaques {
        ensure!(seen_dirs.contains(dir), "Missing delta opaque directory");
    }
    for file in delta.files.iter().chain(delta.whiteouts.iter()) {
        ensure!(seen_files.contains(file), "Missing delta file");
    }
    ensure!(
        seen_files.len() == delta.files.len() + delta.whiteouts.len(),
        "Delta file count mismatch"
    );
    Ok(())
}

#[cfg(target_os = "linux")]
pub(super) fn build_delta_stage(
    node: &Node,
    a: &Author,
    base: &Inventory,
    delta: &NetDelta,
    stage: &Path,
) -> Result<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;
    for dir in &delta.opaques {
        let path = child(stage, dir)?;
        fs::create_dir_all(&path)?;
        mark_opaque(&path)?;
    }
    let mut bytes = 0u64;
    for key in &delta.files {
        let blob = base
            .get(key)
            .context("Delta file missing from target inventory")?;
        put_file(node, a, stage, key, Some(blob), true)?;
        let meta = child(stage, key)?.symlink_metadata()?;
        ensure!(meta.is_file(), "Unsupported delta file");
        bytes = bytes.saturating_add(meta.len());
    }
    for key in &delta.whiteouts {
        let path = child(stage, key)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        ensure!(!path.try_exists()?, "Delta path conflict");
        // Canonical OverlayFS whiteout: a 0/0 character device, filtered from
        // readdir and lookup. Unprivileged accounts may create only device 0/0;
        // if mknod is denied, fall back to an empty regular file with the
        // whiteout marker xattr.
        let raw = CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: raw is a terminated pathname and device 0/0 is a whiteout.
        let device =
            unsafe { libc::mknod(raw.as_ptr(), libc::S_IFCHR | 0o600, libc::makedev(0, 0)) } == 0;
        if !device {
            let file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o644)
                .open(&path)?;
            drop(file);
            mark_whiteout(&path)?;
        }
    }
    validate_delta_stage(stage, delta)?;
    Ok(bytes)
}

/// Publish or reuse the layer chain for `(scope(a), logical_root)`.
#[cfg(target_os = "linux")]
pub fn publish_chain(
    node: &Node,
    a: &Author,
    base: &Inventory,
    logical_root: &str,
) -> Result<ChainRecord> {
    ensure!(valid_hex64(logical_root), "Invalid logical root");
    ensure!(digest(base) == logical_root, "Logical root mismatch");
    let scope = scope_key(a);
    let cid = chain_id(&scope, logical_root);
    let lock = node.lock(&format!("chain:{scope}:{logical_root}"));
    let _guard = lock.lock();
    let anchor = || -> Result<()> {
        if node.get("joint.anchor", logical_root)?.is_none() {
            node.put("joint.anchor", logical_root, &json!(base))?;
        }
        Ok(())
    };
    if let Some(chain) = node
        .get(CHAINS, &cid)?
        .map(serde_json::from_value::<ChainRecord>)
        .transpose()?
    {
        if chain.scope_key == scope && chain.logical_root == logical_root {
            let paths = chain_layers_paths(node, &chain)?;
            if paths.iter().all(|p| p.is_dir()) {
                // Full validation: tampered layers are refused, never rebuilt
                // in place. Missing directories below are stale metadata.
                crate::overlay::verify_chain(node, &paths)?;
                anchor()?;
                eprintln!(
                    "workspace-phase task={} layer_kind=reused layer_reused=1 layer_files=0 whiteouts=0 opaques=0 chain_len={} rebuild_reason=none",
                    a.id,
                    chain.layers.len()
                );
                return Ok(chain);
            }
        }
    }
    let old_generation = node
        .get(CHAINS, &cid)?
        .map(serde_json::from_value::<ChainRecord>)
        .transpose()?
        .map_or(0, |chain: ChainRecord| chain.generation);
    let mut rebuild_reason: Option<String> = None;
    if old_generation > 0 {
        rebuild_reason = Some("chain_missing".into());
    }
    let prev = match latest_chain(node, &scope)? {
        Some(chain)
            if chain.id != cid
                && chain.logical_root != logical_root
                && chain.scope_key == scope =>
        {
            Some(chain)
        }
        _ => None,
    };
    let mut prev_ready: Option<(ChainRecord, Inventory)> = None;
    if let Some(prev_chain) = prev {
        let ready = (|| -> Result<Inventory> {
            let paths = chain_layers_paths(node, &prev_chain)?;
            ensure!(
                paths.iter().all(|p| p.is_dir()),
                "Missing predecessor layer"
            );
            crate::overlay::verify_chain_hot(node, &paths)?;
            Ok((*sessions::by_hash(node, &prev_chain.logical_root)?).clone())
        })();
        match ready {
            Ok(inventory) => {
                rebuild_reason = None;
                prev_ready = Some((prev_chain, inventory));
            }
            Err(error) => {
                let reason = if error.to_string().contains("Missing pinned anchor") {
                    "prev_inventory_missing"
                } else {
                    "prev_chain_invalid"
                };
                eprintln!(
                    "workspace-phase task={} chain_fallback reason={} detail={}",
                    a.id,
                    reason,
                    log_token(&format!("{error:#}"))
                );
                rebuild_reason = Some(reason.into());
            }
        }
    }
    if let Some((prev_chain, prev_inventory)) = &prev_ready {
        let delta = net_delta(prev_inventory, base);
        let provisional = decide_delta(&DeltaPolicyInput {
            prev_layers: prev_chain.layers.len(),
            changed_paths: delta.changed_paths,
            net_bytes: 0,
            base_entries: prev_chain.base_entries,
            base_bytes: prev_chain.base_bytes,
            unsupported: delta.unsupported.clone(),
        });
        match provisional {
            ChainDecision::RebuildBase { reason } => {
                eprintln!(
                    "workspace-phase task={} chain_fallback reason={}",
                    a.id,
                    log_token(&reason)
                );
                rebuild_reason = Some(reason);
            }
            ChainDecision::Delta { .. } => {
                let delta_id = delta_layer_id(&scope, logical_root, prev_chain);
                match stage_delta(
                    node,
                    a,
                    base,
                    &delta,
                    &delta_id,
                    &scope,
                    logical_root,
                    prev_chain,
                    &mut rebuild_reason,
                ) {
                    Ok(Some(chain)) => {
                        anchor()?;
                        return Ok(chain);
                    }
                    Ok(None) => {
                        eprintln!(
                            "workspace-phase task={} chain_fallback reason={}",
                            a.id,
                            rebuild_reason.as_deref().map(log_token).unwrap_or_default()
                        );
                    }
                    Err(error) => {
                        let _ = super::chain::cleanup_delta_stage(node, &delta_id);
                        if node.cancelled() {
                            return Err(error);
                        }
                        let text = format!("{error:#}");
                        let reason = if text.contains("xattr") {
                            "xattr_failed".to_owned()
                        } else {
                            format!("delta_build_failed:{}", log_token(&text))
                        };
                        eprintln!(
                            "workspace-phase task={} chain_fallback reason={} detail={}",
                            a.id,
                            log_token(&reason),
                            log_token(&text)
                        );
                        rebuild_reason = Some(reason);
                    }
                }
            }
        }
    }
    let record = ensure_base_layer(node, a, base, logical_root, &scope, rebuild_reason.clone())?;
    let chain = ChainRecord {
        id: cid.clone(),
        scope_key: scope.clone(),
        logical_root: logical_root.to_owned(),
        layers: vec![record.id.clone()],
        base_entries: record.files_materialized,
        base_bytes: record.bytes_written,
        generation: old_generation + 1,
    };
    node.put(CHAINS, &cid, &json!(&chain))?;
    node.put(SCOPE_LATEST, &scope, &json!(&cid))?;
    anchor()?;
    eprintln!(
        "workspace-phase task={} layer_kind=base layer_files={} whiteouts=0 opaques=0 chain_len=1 rebuild_reason={}",
        a.id,
        record.files_materialized,
        record
            .rebuild_reason
            .as_deref()
            .map(log_token)
            .unwrap_or_else(|| "none".into())
    );
    Ok(chain)
}

/// Return the current chain for `logical_root` after hot verification. Full
/// base verification is reserved for publish/reuse, recovery and audits.
#[cfg(target_os = "linux")]
pub fn ensure_chain(
    node: &Node,
    a: &Author,
    base: &Inventory,
    logical_root: &str,
) -> Result<ChainRecord> {
    ensure!(valid_hex64(logical_root), "Invalid logical root");
    ensure!(digest(base) == logical_root, "Incorrect lower binding");
    let scope = scope_key(a);
    let lock = node.lock(&format!("chain:{scope}:{logical_root}"));
    {
        let _guard = lock.lock();
        if let Some(chain) = chain_record(node, &scope, logical_root)? {
            let paths = chain_layers_paths(node, &chain)?;
            if paths.iter().all(|p| p.is_dir()) {
                crate::overlay::verify_chain_hot(node, &paths)?;
                return Ok(chain);
            }
        }
    }
    publish_chain(node, a, base, logical_root)
}

/// Fold `target_inventory` into a fresh single-layer base without touching
/// any mounted lower. Pending readers keep their old chain until they switch.
#[allow(dead_code)]
#[cfg(target_os = "linux")]
pub fn compact_scope(
    node: &Node,
    a: &Author,
    target_inventory: &Inventory,
    target_root: &str,
) -> Result<ChainRecord> {
    ensure!(
        valid_hex64(target_root) && digest(target_inventory) == target_root,
        "Incorrect compaction root"
    );
    let scope = scope_key(a);
    let cid = chain_id(&scope, target_root);
    let lock = node.lock(&format!("chain:{scope}:{target_root}"));
    let _guard = lock.lock();
    let existing = node
        .get(CHAINS, &cid)?
        .map(serde_json::from_value::<ChainRecord>)
        .transpose()?
        .filter(|chain| chain.scope_key == scope && chain.logical_root == target_root);
    if let Some(chain) = &existing {
        if chain.layers.len() == 1 {
            let paths = chain_layers_paths(node, chain)?;
            if paths.iter().all(|p| p.is_dir()) {
                crate::overlay::verify_chain(node, &paths)?;
                return Ok(chain.clone());
            }
        }
    }
    let holder = format!("compact:{}", uuid::Uuid::new_v4());
    let pinned: Vec<String> = existing
        .as_ref()
        .map(|chain| chain.layers.clone())
        .unwrap_or_default();
    for id in &pinned {
        pin_layer(node, id, "compaction", &holder)?;
    }
    let result = (|| -> Result<ChainRecord> {
        let record = ensure_base_layer(
            node,
            a,
            target_inventory,
            target_root,
            &scope,
            Some("compaction".into()),
        )?;
        let chain = ChainRecord {
            id: cid.clone(),
            scope_key: scope.clone(),
            logical_root: target_root.to_owned(),
            layers: vec![record.id.clone()],
            base_entries: record.files_materialized,
            base_bytes: record.bytes_written,
            generation: existing.as_ref().map_or(1, |chain| chain.generation + 1),
        };
        node.put(CHAINS, &cid, &json!(&chain))?;
        node.put(SCOPE_LATEST, &scope, &json!(&cid))?;
        if node.get("joint.anchor", target_root)?.is_none() {
            node.put("joint.anchor", target_root, &json!(target_inventory))?;
        }
        eprintln!(
            "workspace-phase task={} layer_kind=base layer_files={} whiteouts=0 opaques=0 chain_len=1 rebuild_reason=compaction compacted_from={}",
            a.id,
            record.files_materialized,
            pinned.len()
        );
        Ok(chain)
    })();
    for id in &pinned {
        let _ = unpin_layer(node, id, "compaction", &holder);
    }
    result
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::overlay;
    use crate::storage::seal as xfs_seal;
    use crate::Settings;
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};

    fn setup(workspace: &str) -> Result<Option<(tempfile::TempDir, Node, Author)>> {
        let Some(root) = std::env::var_os("TEST_XFS_ROOT") else {
            return Ok(None);
        };
        let dir = tempfile::tempdir_in(root)?;
        let node = Node::open(Settings::testing(dir.path().to_owned(), "xfs_reflink"))?;
        let author = Author {
            id: "t0".into(),
            workspace: workspace.into(),
            ..Default::default()
        };
        Ok(Some((dir, node, author)))
    }

    fn inventory_rows(node: &Node, task: &str, rows: &[(String, String)]) -> Result<Inventory> {
        let mut out = Inventory::new();
        for (key, text) in rows {
            let body = Some((text.as_bytes().to_vec(), false));
            let blob = crate::joint::trees::seal(node, task, &body)?.context("empty blob")?;
            out.insert(key.clone(), blob);
        }
        Ok(out)
    }

    fn inventory(node: &Node, task: &str, rows: &[(&str, &str)]) -> Result<Inventory> {
        let rows: Vec<(String, String)> = rows
            .iter()
            .map(|(key, text)| ((*key).to_owned(), (*text).to_owned()))
            .collect();
        inventory_rows(node, task, &rows)
    }

    fn publish(node: &Node, a: &Author, inv: &Inventory) -> Result<ChainRecord> {
        let root = digest(inv);
        publish_chain(node, a, inv, &root)
    }

    fn regular_files(root: &Path) -> Result<usize> {
        let mut count = 0;
        for item in WalkDir::new(root).follow_links(false).min_depth(1) {
            if !item?.metadata()?.is_dir() {
                count += 1;
            }
        }
        Ok(count)
    }

    fn scan(root: &Path) -> Result<Inventory> {
        let mut out = Inventory::new();
        for item in WalkDir::new(root).follow_links(false).min_depth(1) {
            let entry = item?;
            let meta = entry.metadata()?;
            if meta.is_dir() {
                continue;
            }
            let name = entry
                .path()
                .strip_prefix(root)?
                .to_str()
                .context("utf8")?
                .replace('\\', "/");
            out.insert(name, Blob(fingerprint(entry.path(), &meta)?, mode(&meta)));
        }
        Ok(out)
    }

    fn view_key(node: &Node, work: &Path) -> Result<String> {
        Ok(work
            .strip_prefix(&node.root)?
            .to_str()
            .context("utf8")?
            .replace('\\', "/"))
    }

    /// Real mount through the broker when the harness provides a socket;
    /// otherwise an equivalent persisted view record so GC and compaction can
    /// still be exercised on XFS without the mount service.
    fn hold(node: &Node, work: &Path, lowers: &[PathBuf]) -> Result<bool> {
        let key = view_key(node, work)?;
        if std::env::var_os("WORKSPACE_VIEW_SOCKET").is_some() {
            if work.try_exists()? {
                ensure!(fs::read_dir(work)?.next().is_none(), "Dirty mount target");
            }
            fs::create_dir_all(work)?;
            overlay::attach_chain_with(node, work, lowers, |_| Ok(()))?;
            Ok(true)
        } else {
            let rel: Vec<String> = lowers
                .iter()
                .map(|lower| {
                    Ok(lower
                        .strip_prefix(&node.root)?
                        .to_str()
                        .context("utf8")?
                        .replace('\\', "/"))
                })
                .collect::<Result<_>>()?;
            node.put("overlay", &key, &json!({"path": key, "lowers": rel}))?;
            Ok(false)
        }
    }

    fn release(node: &Node, work: &Path, mounted: bool) -> Result<()> {
        if mounted {
            overlay::detach(node, work)
        } else {
            node.delete("overlay", &view_key(node, work)?)?;
            Ok(())
        }
    }

    fn set_xattr(path: &Path, name: &str, value: &[u8]) -> Result<()> {
        let raw = CString::new(path.as_os_str().as_bytes())?;
        let key = CString::new(name)?;
        let rc = unsafe {
            libc::lsetxattr(
                raw.as_ptr(),
                key.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
            )
        };
        ensure!(
            rc == 0,
            "lsetxattr failed: {}",
            std::io::Error::last_os_error()
        );
        Ok(())
    }

    #[test]
    fn xfs_delta_chain_composes_matches_control_and_survives_recover() -> Result<()> {
        let Some((_dir, node, a)) = setup("chain")? else {
            return Ok(());
        };
        let b0_rows: &[(&str, &str)] = &[
            ("shop/keep.txt", "keep-v1"),
            ("shop/replace.txt", "old"),
            ("shop/remove.txt", "remove-me"),
            ("shop/dir/keep.txt", "dir-keep"),
            ("shop/dir/remove.txt", "dir-remove"),
            ("shop/rebuilt/old.txt", "old-a"),
            ("shop/rebuilt/sub/deep.txt", "old-grandchild"),
            ("shop/kind", "i am a file"),
        ];
        let b1_rows: &[(&str, &str)] = &[
            ("shop/keep.txt", "keep-v1"),
            ("shop/replace.txt", "new"),
            ("shop/added.txt", "added"),
            ("shop/dir/keep.txt", "dir-keep"),
            ("shop/rebuilt/new.txt", "new-child"),
            ("shop/kind/child.txt", "child"),
        ];
        let mut b2_rows = b1_rows.to_vec();
        b2_rows.push(("shop/remove.txt", "revived"));
        let b0 = inventory(&node, "t0", b0_rows)?;
        let b1 = inventory(&node, "t0", b1_rows)?;
        let b2 = inventory(&node, "t0", &b2_rows)?;
        let c0 = publish(&node, &a, &b0)?;
        assert_eq!(c0.layers.len(), 1);
        let r0 = layer_record(&node, &c0.layers[0])?.context("base record")?;
        assert_eq!(r0.kind, "base");
        assert_eq!(r0.id, digest(&b0));
        assert_eq!(r0.logical_root, digest(&b0));
        assert_eq!(r0.files_materialized, b0.len());
        assert_eq!(r0.rebuild_reason, None);
        let base_tree = child(&node.root, &format!("node/layers/{}/tree", c0.layers[0]))?;
        assert_eq!(
            fs::metadata(&base_tree)?.permissions().mode() & 0o777,
            0o755
        );
        let keep = base_tree.join("shop/keep.txt");
        assert_eq!(fs::metadata(&keep)?.permissions().mode() & 0o777, 0o644);

        let c1 = publish(&node, &a, &b1)?;
        assert_eq!(c1.layers.len(), 2);
        assert_eq!(c1.layers[1], c0.layers[0]);
        let d1 = c1.layers[0].clone();
        let r1 = layer_record(&node, &d1)?.context("delta record")?;
        assert_eq!(r1.kind, "delta");
        assert_eq!(r1.parent_root, digest(&b0));
        assert_eq!(r1.logical_root, digest(&b1));
        assert_eq!(r1.files_materialized, 4);
        assert_eq!(r1.whiteouts, 2);
        assert_eq!(r1.opaques, 2);
        let d1_parent = child(&node.root, &format!("node/layers/{d1}"))?;
        let d1_tree = d1_parent.join("tree");
        assert_eq!(regular_files(&d1_tree)?, 6);
        assert_eq!(
            regular_files(&d1_tree)?,
            r1.files_materialized + r1.whiteouts
        );
        assert!(regular_files(&d1_tree)? < b0.len());
        let whiteout = child(&d1_tree, "shop/remove.txt")?;
        let whiteout_meta = fs::symlink_metadata(&whiteout)?;
        if whiteout_meta.file_type().is_char_device() {
            assert_eq!(whiteout_meta.rdev(), 0);
            assert!(xfs_seal::overlay_attributes(&whiteout)?.is_empty());
        } else {
            assert_eq!(
                xfs_seal::overlay_attributes(&whiteout)?,
                vec![(b"user.overlay.whiteout".to_vec(), Vec::new())]
            );
        }
        assert_eq!(whiteout_meta.len(), 0);
        let opaque = vec![(b"user.overlay.opaque".to_vec(), b"y".to_vec())];
        assert_eq!(
            xfs_seal::overlay_attributes(&child(&d1_tree, "shop/kind")?)?,
            opaque
        );
        assert_eq!(
            xfs_seal::overlay_attributes(&child(&d1_tree, "shop/rebuilt")?)?,
            opaque
        );
        assert!(!child(&d1_tree, "shop/keep.txt")?.exists());
        assert_eq!(
            fs::metadata(&child(&d1_tree, "shop/kind")?)?
                .permissions()
                .mode()
                & 0o777,
            0o755
        );

        let c2 = publish(&node, &a, &b2)?;
        assert_eq!(c2.layers.len(), 3);
        assert_eq!(c2.layers[1], d1);
        assert_eq!(c2.layers[2], c0.layers[0]);
        let d2 = c2.layers[0].clone();
        let r2 = layer_record(&node, &d2)?.context("revive record")?;
        assert_eq!(r2.kind, "delta");
        assert_eq!(r2.files_materialized, 1);
        assert_eq!(r2.whiteouts, 0);
        assert_eq!(r2.opaques, 0);
        let d2_tree = child(&node.root, &format!("node/layers/{d2}/tree"))?;
        assert_eq!(regular_files(&d2_tree)?, 1);
        assert!(xfs_seal::overlay_attributes(&child(&d2_tree, "shop/remove.txt")?)?.is_empty());
        assert_eq!(
            fs::read_to_string(child(&d2_tree, "shop/remove.txt")?)?,
            "revived"
        );
        assert_eq!(c2.base_entries, b0.len());
        assert!(c2.base_bytes > 0);
        assert_eq!(c2.generation, 3);
        let lowers = chain_layers_paths(&node, &c2)?;
        overlay::verify_chain(&node, &lowers)?;
        overlay::verify_chain_hot(&node, &lowers)?;
        assert!(resolve_key(&lowers, "shop/remove.txt")?.is_some_and(|p| p.starts_with(&d2_tree)));
        assert_eq!(resolve_key(&lowers, "shop/rebuilt/sub/deep.txt")?, None);
        assert_eq!(resolve_key(&lowers, "shop/rebuilt/old.txt")?, None);
        assert_eq!(resolve_key(&lowers, "shop/dir/remove.txt")?, None);
        assert_eq!(resolve_key(&lowers, "shop/kind")?, None);
        assert!(resolve_key(&lowers, "shop/kind/child.txt")?.is_some());

        let work = a.work(&node)?;
        let mounted = hold(&node, &work, &lowers)?;
        if mounted {
            assert_eq!(scan(&work)?, b2);
            assert!(!work.join("shop/rebuilt/sub").exists());
            assert!(work.join("shop/kind").is_dir());
            assert_eq!(fs::read_to_string(work.join("shop/remove.txt"))?, "revived");
            let expected: Vec<String> = c2
                .layers
                .iter()
                .map(|id| format!("node/layers/{id}/tree"))
                .collect();
            assert_eq!(overlay::view_lowers(&node, &work)?, expected);
            for id in &c2.layers {
                let parent = child(&node.root, &format!("node/layers/{id}"))?;
                assert!(overlay::pinned(&node, &parent)?);
            }
            // Simulate a broker restart: unmount behind its back, then recover.
            let target = CString::new(work.to_str().context("utf8")?)?;
            if unsafe { libc::umount2(target.as_ptr(), libc::UMOUNT_NOFOLLOW) } == 0 {
                assert!(fs::read_dir(&work)?.next().is_none());
                overlay::recover(&node)?;
                assert_eq!(scan(&work)?, b2);
            }
            overlay::detach(&node, &work)?;
            for id in &c2.layers {
                let parent = child(&node.root, &format!("node/layers/{id}"))?;
                assert!(!overlay::pinned(&node, &parent)?);
            }
        }
        release(&node, &work, mounted)?;
        Ok(())
    }

    #[test]
    fn xfs_tampering_same_size_same_mtime_content_and_markers_is_rejected() -> Result<()> {
        let Some((_dir, node, a)) = setup("tamper-delta")? else {
            return Ok(());
        };
        let b0 = inventory(
            &node,
            "t0",
            &[
                ("shop/keep.txt", "keep"),
                ("shop/file.txt", "old-content"),
                ("shop/delete.txt", "gone"),
                ("shop/opaque/old.txt", "old"),
            ],
        )?;
        let b1 = inventory(
            &node,
            "t0",
            &[
                ("shop/keep.txt", "keep"),
                ("shop/file.txt", "new-content"),
                ("shop/opaque/new.txt", "new"),
            ],
        )?;
        publish(&node, &a, &b0)?;
        let c1 = publish(&node, &a, &b1)?;
        let lowers = chain_layers_paths(&node, &c1)?;
        overlay::verify_chain(&node, &lowers)?;
        let d1_parent = child(&node.root, &format!("node/layers/{}", c1.layers[0]))?;
        unlock_and_count(&d1_parent)?;
        let tree = d1_parent.join("tree");
        // Same-size content rewrite with restored mtime on the delta layer.
        let target = tree.join("shop/file.txt");
        let old_modified = fs::metadata(&target)?.modified()?;
        fs::write(&target, "new-c0ntent")?;
        fs::File::options()
            .write(true)
            .open(&target)?
            .set_modified(old_modified)?;
        assert_eq!(fs::read(&target)?.len(), "new-content".len());
        assert!(overlay::verify_chain(&node, &lowers).is_err());
        assert!(overlay::verify_chain_hot(&node, &lowers).is_err());
        // Whiteout replaced by a same-size fallback marker: representation and
        // inode change, so both the marker check and the seal reject it.
        let whiteout = tree.join("shop/delete.txt");
        fs::remove_file(&whiteout)?;
        let fallback = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&whiteout)?;
        drop(fallback);
        set_xattr(&whiteout, "user.overlay.whiteout", b"x")?;
        assert!(overlay::verify_chain_hot(&node, &lowers).is_err());
        set_xattr(&whiteout, "user.overlay.whiteout", b"")?;
        assert!(overlay::verify_chain_hot(&node, &lowers).is_err());
        // Opaque marker altered to a non-canonical value.
        let opaque = tree.join("shop/opaque");
        set_xattr(&opaque, "user.overlay.opaque", b"n")?;
        let expected = layer_record(&node, &c1.layers[0])?
            .context("delta record")?
            .seal;
        assert!(xfs_seal::verify_delta_seal(&node, &d1_parent, &c1.layers[0], &expected).is_err());

        let Some((_dir2, node2, a2)) = setup("tamper-base")? else {
            return Ok(());
        };
        let b0 = inventory(
            &node2,
            "t0",
            &[
                ("shop/file.txt", "old-content"),
                ("shop/opaque/old.txt", "old"),
            ],
        )?;
        let c0 = publish(&node2, &a2, &b0)?;
        let lowers = chain_layers_paths(&node2, &c0)?;
        overlay::verify_chain(&node2, &lowers)?;
        let base_parent = child(&node2.root, &format!("node/layers/{}", c0.layers[0]))?;
        unlock_and_count(&base_parent)?;
        let base_file = base_parent.join("tree/shop/file.txt");
        let old_modified = fs::metadata(&base_file)?.modified()?;
        fs::write(&base_file, "0ld-content")?;
        fs::File::options()
            .write(true)
            .open(&base_file)?
            .set_modified(old_modified)?;
        assert_eq!(fs::read(&base_file)?.len(), "old-content".len());
        let expected = node2
            .get("joint.layer", &c0.layers[0])?
            .and_then(|v| v.as_str().map(str::to_owned))
            .context("base seal")?;
        assert_ne!(
            xfs_seal::signature(&node2, &base_parent, &c0.layers[0])?,
            expected
        );
        assert!(overlay::verify_chain(&node2, &lowers).is_err());
        // Recovery validates the full chain before remounting; it must refuse.
        node2.put(
            "overlay",
            "joint-work/t0",
            &json!({"path": "joint-work/t0", "lowers": c0.layers.iter().map(|id| format!("node/layers/{id}/tree")).collect::<Vec<_>>()}),
        )?;
        assert!(overlay::recover(&node2).is_err());
        Ok(())
    }

    #[test]
    fn xfs_compaction_cycles_reclaim_old_layers_only_after_views_pins_and_authors_release(
    ) -> Result<()> {
        let Some((_dir, node, mut a)) = setup("compact")? else {
            return Ok(());
        };
        let rows0: &[(&str, &str)] = &[
            ("shop/keep.txt", "keep"),
            ("shop/a.txt", "a0"),
            ("shop/b.txt", "b0"),
        ];
        let rows1: &[(&str, &str)] = &[
            ("shop/keep.txt", "keep"),
            ("shop/a.txt", "a1"),
            ("shop/b.txt", "b0"),
        ];
        let rows2: &[(&str, &str)] = &[
            ("shop/keep.txt", "keep"),
            ("shop/a.txt", "a1"),
            ("shop/b.txt", "b2"),
            ("shop/c.txt", "c2"),
        ];
        let b0 = inventory(&node, "t0", rows0)?;
        let b1 = inventory(&node, "t0", rows1)?;
        let b2 = inventory(&node, "t0", rows2)?;
        publish(&node, &a, &b0)?;
        publish(&node, &a, &b1)?;
        let c2 = publish(&node, &a, &b2)?;
        assert_eq!(c2.layers.len(), 3);
        a.base = c2.logical_root.clone();
        a.save(&node)?;
        let old = c2.layers.clone();
        let old_paths = chain_layers_paths(&node, &c2)?;
        let work = a.work(&node)?;
        let mounted = hold(&node, &work, &old_paths)?;
        let pinned_layer = old[2].clone();
        pin_layer(&node, &pinned_layer, "pending_adopt", "plan-gc")?;
        let layer_dir = |id: &str| child(&node.root, &format!("node/layers/{id}"));
        let compacted = compact_scope(&node, &a, &b2, &c2.logical_root)?;
        assert_eq!(compacted.layers, vec![c2.logical_root.clone()]);
        assert_eq!(compacted.generation, c2.generation + 1);
        assert_eq!(
            latest_chain(&node, &scope_key(&a))?.map(|c| c.id),
            Some(compacted.id.clone())
        );
        let new_record = layer_record(&node, &compacted.layers[0])?.context("compacted base")?;
        assert_eq!(new_record.kind, "base");
        assert_eq!(new_record.rebuild_reason.as_deref(), Some("compaction"));
        overlay::verify_chain(&node, &chain_layers_paths(&node, &compacted)?)?;
        // Old readers keep a fully verifiable, untouched old chain.
        overlay::verify_chain(&node, &old_paths)?;
        for id in &old {
            assert!(layer_dir(id)?.join("tree").is_dir());
        }
        // Active view + pin: nothing is collected.
        assert_eq!(gc_unpinned_layers(&node)?.layers, 0);
        // Release the mount, keep the pin: view-only layers are reclaimed.
        release(&node, &work, mounted)?;
        let stats = gc_unpinned_layers(&node)?;
        assert_eq!(stats.layers, 2);
        assert!(layer_dir(&pinned_layer)?.is_dir());
        assert!(!layer_dir(&old[0])?.exists());
        assert!(!layer_dir(&old[1])?.exists());
        // Releasing the pin reclaims the last old layer; the compacted chain is
        // still protected by the scope head and the active author.
        unpin_layer(&node, &pinned_layer, "pending_adopt", "plan-gc")?;
        assert_eq!(gc_unpinned_layers(&node)?.layers, 1);
        assert!(!layer_dir(&pinned_layer)?.exists());
        assert!(layer_dir(&compacted.layers[0])?.is_dir());

        // Second compaction cycle: new delta over the compacted base, new base.
        let rows3: &[(&str, &str)] = &[
            ("shop/keep.txt", "keep"),
            ("shop/a.txt", "a3"),
            ("shop/b.txt", "b2"),
            ("shop/c.txt", "c2"),
        ];
        let b3 = inventory(&node, "t0", rows3)?;
        let c3 = publish(&node, &a, &b3)?;
        assert_eq!(c3.layers.len(), 2);
        assert_eq!(c3.layers[1], compacted.layers[0]);
        let d3 = layer_record(&node, &c3.layers[0])?.context("d3 record")?;
        assert_eq!(d3.kind, "delta");
        assert_eq!(d3.parent_root, c2.logical_root);
        let d3_paths = chain_layers_paths(&node, &c3)?;
        overlay::verify_chain(&node, &d3_paths)?;
        let work2 = a.work(&node)?;
        let mounted2 = hold(&node, &work2, &d3_paths)?;
        let compacted2 = compact_scope(&node, &a, &b3, &c3.logical_root)?;
        assert_eq!(compacted2.layers, vec![c3.logical_root.clone()]);
        assert_eq!(compacted2.generation, c3.generation + 1);
        overlay::verify_chain(&node, &chain_layers_paths(&node, &compacted2)?)?;
        // View holds d3 + first compacted base; active author still at root2.
        assert_eq!(gc_unpinned_layers(&node)?.layers, 0);
        release(&node, &work2, mounted2)?;
        let stats = gc_unpinned_layers(&node)?;
        assert_eq!(stats.layers, 1);
        assert!(!layer_dir(&c3.layers[0])?.exists());
        assert!(layer_dir(&compacted.layers[0])?.is_dir());
        // Moving the author to the new root releases the older chain.
        a.base = compacted2.logical_root.clone();
        a.save(&node)?;
        assert_eq!(gc_unpinned_layers(&node)?.layers, 1);
        assert!(!layer_dir(&compacted.layers[0])?.exists());
        assert!(layer_dir(&compacted2.layers[0])?.is_dir());
        assert_eq!(gc_unpinned_layers(&node)?.layers, 0);
        assert_eq!(
            latest_chain(&node, &scope_key(&a))?.map(|c| c.layers),
            Some(compacted2.layers.clone())
        );
        Ok(())
    }

    #[test]
    fn xfs_three_tasks_requesting_same_target_publish_layer_once() -> Result<()> {
        let Some((_dir, node, a)) = setup("single-flight")? else {
            return Ok(());
        };
        let rows0: &[(&str, &str)] = &[("shop/keep.txt", "keep"), ("shop/a.txt", "a0")];
        let rows1: &[(&str, &str)] = &[
            ("shop/keep.txt", "keep"),
            ("shop/a.txt", "a1"),
            ("shop/new.txt", "new"),
        ];
        let b0 = inventory(&node, "t0", rows0)?;
        let c0 = publish(&node, &a, &b0)?;
        let tasks = ["t0", "t1", "t2"];
        let mut authors = Vec::new();
        let mut inventories = Vec::new();
        for task in tasks {
            let mut author = a.clone();
            author.id = task.to_owned();
            authors.push(author);
            inventories.push(inventory(&node, task, rows1)?);
        }
        let root1 = digest(&inventories[0]);
        assert!(inventories.iter().all(|inv| digest(inv) == root1));
        let before: Set<String> = node.list(LAYER_META)?.into_iter().map(|(k, _)| k).collect();
        let results: Vec<Result<ChainRecord>> = std::thread::scope(|scope| {
            let handles: Vec<_> = authors
                .iter()
                .zip(&inventories)
                .map(|(author, inv)| {
                    let node = node.clone();
                    let root = root1.clone();
                    scope.spawn(move || publish_chain(&node, author, inv, &root))
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().expect("publish thread"))
                .collect()
        });
        let mut chains = Vec::new();
        for result in results {
            chains.push(result?);
        }
        assert!(chains.iter().all(|chain| *chain == chains[0]));
        assert_eq!(chains[0].layers.len(), 2);
        assert_eq!(chains[0].layers[1], c0.layers[0]);
        let after: Set<String> = node.list(LAYER_META)?.into_iter().map(|(k, _)| k).collect();
        let added: Vec<String> = after.difference(&before).cloned().collect();
        assert_eq!(added, vec![chains[0].layers[0].clone()]);
        let matching: Vec<_> = node
            .list(LAYER_META)?
            .into_iter()
            .filter(|(_, record)| record["logical_root"] == root1.as_str())
            .collect();
        assert_eq!(matching.len(), 1);
        let delta = layer_record(&node, &chains[0].layers[0])?.context("delta record")?;
        assert_eq!(delta.kind, "delta");
        assert_eq!(delta.files_materialized, 2);
        overlay::verify_chain(&node, &chain_layers_paths(&node, &chains[0])?)?;
        Ok(())
    }

    #[test]
    fn xfs_dir_to_file_and_path_budget_rebuild_base_with_exact_reason() -> Result<()> {
        let Some((_dir, node, a)) = setup("safe-exit")? else {
            return Ok(());
        };
        let b0 = inventory(
            &node,
            "t0",
            &[("shop/tree/child.txt", "child"), ("shop/keep.txt", "keep")],
        )?;
        publish(&node, &a, &b0)?;
        let b1 = inventory(
            &node,
            "t0",
            &[("shop/tree", "now a file"), ("shop/keep.txt", "keep")],
        )?;
        let c1 = publish(&node, &a, &b1)?;
        assert_eq!(c1.layers.len(), 1);
        let r1 = layer_record(&node, &c1.layers[0])?.context("rebuild record")?;
        assert_eq!(r1.kind, "base");
        assert_eq!(r1.logical_root, digest(&b1));
        assert_eq!(
            r1.rebuild_reason.as_deref(),
            Some("unsupported:dir_to_file:shop/tree")
        );
        assert_eq!(r1.files_materialized, 2);
        let tree = child(&node.root, &format!("node/layers/{}/tree", c1.layers[0]))?;
        assert_eq!(fs::read_to_string(tree.join("shop/tree"))?, "now a file");
        overlay::verify_chain(&node, &chain_layers_paths(&node, &c1)?)?;

        // Path budget: 50 base entries -> max(32, 5) = 32; 33 added paths rebuild.
        let mut rows: Vec<(String, String)> = (0..50)
            .map(|i| (format!("bulk/f{i}.txt"), format!("v{i}")))
            .collect();
        let b2 = inventory_rows(&node, "t0", &rows)?;
        let c2 = publish(&node, &a, &b2)?;
        assert_eq!(c2.layers.len(), 1);
        assert_eq!(c2.base_entries, 50);
        for i in 50..83 {
            rows.push((format!("bulk/f{i}.txt"), format!("v{i}")));
        }
        let b3 = inventory_rows(&node, "t0", &rows)?;
        let c3 = publish(&node, &a, &b3)?;
        assert_eq!(c3.layers.len(), 1);
        let r3 = layer_record(&node, &c3.layers[0])?.context("rebuild record")?;
        assert_eq!(r3.kind, "base");
        assert_eq!(r3.rebuild_reason.as_deref(), Some("path_threshold"));
        assert_eq!(r3.files_materialized, 83);
        overlay::verify_chain(&node, &chain_layers_paths(&node, &c3)?)?;
        Ok(())
    }
}
