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
pub(in crate::joint) fn lower(node: &Node, scope: &str, hash: &str) -> Result<PathBuf> {
    ensure!(
        hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid layer hash"
    );
    ensure!(!scope.is_empty(), "Missing layer scope");
    // Only a trusted chain record for this scope and logical root authorizes a
    // lower; never probe or select a physical layer by logical-root hash alone.
    let chain = chain_record(node, scope, hash)?.context("Missing authorized chain")?;
    let base = chain.layers.last().context("Empty layer chain")?;
    ensure!(valid_hex64(base), "Invalid layer id");
    let record = layer_record(node, base)?.context("Missing layer descriptor")?;
    ensure!(
        record.id.as_str() == base.as_str() && record.kind == "base" && record.scope_key == scope,
        "Unauthorized base layer"
    );
    // The private Git index refreshes stat data against the physical base
    // layer: unchanged files keep the exact inode and timestamps they have
    // under every delta above it. Changed paths stay stat-dirty and Git
    // falls back to content checks for them only.
    let tree = child(&node.root, &format!("node/layers/{base}/tree"))?;
    ensure!(tree.is_dir(), "Missing layer tree");
    Ok(tree)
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
    let scope = scope_key(a);
    // ensure_chain hot-verifies the physical base seal and every delta once at
    // this stable point, or returns a chain verified while publishing. The
    // mount below re-checks descriptor binding without repeating the base walk.
    let chain = ensure_chain(node, a, base, &a.base)?;
    ensure!(
        chain.scope_key == scope && chain.logical_root == a.base,
        "Chain binding mismatch"
    );
    let paths = chain_layers_paths(node, &chain)?;
    // A busy mount is never force-detached.
    overlay::detach(node, work)?;
    fs::create_dir_all(work)?;
    overlay::attach_chain_verified(node, work, &paths, &scope, &a.base, |upper| {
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

/// Build and publish a complete base layer for `(scope, logical_root)`, or
/// reuse an already sealed base at the same scope-addressed identity left by an
/// earlier crash before its chain commit. Layers belonging to another scope are
/// never probed, modified or deleted.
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
    ensure!(!scope.is_empty(), "Missing layer scope");
    let id = digest(&("base-v1", scope, logical_root));
    let parent = layer_parent(node, &id)?;
    let mut occupied = parent.try_exists()?
        || node.get(LAYER_META, &id)?.is_some()
        || node.get(LAYER_SEAL, &id)?.is_some();
    if occupied
        && node.get(LAYER_META, &id)?.is_none()
        && node.get(LAYER_SEAL, &id)?.is_none()
        && parent.symlink_metadata().is_ok_and(|m| m.is_dir())
        && fs::read_dir(&parent)?.next().is_none()
    {
        // A prior build may stop after creating the scope-addressed parent but
        // before staging a tree. Remove only that empty directory; any
        // non-empty or unknown path is left untouched and rejected below.
        fs::remove_dir(&parent)?;
        occupied = false;
    }
    if occupied {
        let record = layer_record(node, &id)?.context("Base layer identity occupied")?;
        ensure!(
            record.id == id
                && record.kind == "base"
                && record.scope_key == scope
                && record.logical_root == logical_root,
            "Base layer identity occupied"
        );
        let signature = node
            .get(LAYER_SEAL, &id)?
            .and_then(|v| v.as_str().map(str::to_owned))
            .context("Unsealed live layer")?;
        ensure!(record.seal == signature, "Layer descriptor changed");
        ensure!(parent.join("tree").is_dir(), "Missing layer tree");
        ensure!(
            seal::signature(node, &parent, &id)? == signature,
            "Layer seal changed"
        );
        return Ok(record);
    }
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
    let existing = chain_record(node, &scope, logical_root)?;
    if let Some(chain) = &existing {
        let paths = chain_layers_paths(node, chain)?;
        if paths.iter().all(|p| p.is_dir()) {
            // Full validation: tampered layers are refused, never rebuilt
            // in place. Missing directories below are stale metadata.
            crate::overlay::verify_chain_for(node, &paths, &scope, logical_root)?;
            anchor()?;
            eprintln!(
                "workspace-phase task={} layer_kind=reused layer_reused=1 layer_files=0 whiteouts=0 opaques=0 chain_len={} rebuild_reason=none",
                a.id,
                chain.layers.len()
            );
            return Ok(chain.clone());
        }
    }
    let old_generation = existing.as_ref().map_or(0, |chain| chain.generation);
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
            crate::overlay::verify_chain_for(node, &paths, &scope, &prev_chain.logical_root)?;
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

/// Return the current chain for `(scope(a), logical_root)` after hot
/// verification. Hot verification still performs the real physical seal walk
/// for the base layer because owner write bits remain set on published layers.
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
                crate::overlay::verify_chain_for(node, &paths, &scope, logical_root)?;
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
    let existing = chain_record(node, &scope, target_root)?;
    if let Some(chain) = &existing {
        if chain.layers.len() == 1 {
            let paths = chain_layers_paths(node, chain)?;
            if paths.iter().all(|p| p.is_dir()) {
                crate::overlay::verify_chain_for(node, &paths, &scope, target_root)?;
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
mod tests;
