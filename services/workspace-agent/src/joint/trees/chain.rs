//! Fixed-shape layer chains on top of the shared XFS base layer. Pure policy,
//! net-difference and reference accounting compile on every platform; the
//! Linux runtime materializes sealed layers and compaction targets.
use super::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Policy constants from `docs/architecture/path-a-scale/phase-2.md` §3.1.
pub const MAX_DELTA_LAYERS: usize = 4;
pub const COMPACT_WARN_DEPTH: usize = 3;
pub const MAX_DELTA_PATH_RATIO_PCT: usize = 10;
pub const MAX_DELTA_BYTE_RATIO_PCT: usize = 20;
/// One base layer, at most four bounded deltas and one dependency layer.
pub const MAX_LOWERS: usize = 6;
pub const MIN_DELTA_PATH_BUDGET: usize = 32;
pub const MIN_DELTA_BYTE_BUDGET: u64 = 4 * 1024 * 1024;

pub const LAYER_META: &str = "joint.layer_meta";
pub const LAYER_SEAL: &str = "joint.layer";
pub const CHAINS: &str = "joint.chain";
pub const SCOPE_LATEST: &str = "joint.scope_latest";
pub const PINS: &str = "joint.pins";
const VIEWS_NS: &str = "overlay";
const AUTHORS_NS: &str = "joint.author";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct LayerRecord {
    pub id: String,
    /// `base` or `delta`.
    pub kind: String,
    pub scope_key: String,
    /// Previous logical root; empty for a base layer.
    pub parent_root: String,
    pub logical_root: String,
    /// Target commits this layer was built from (sorted, deduplicated).
    #[serde(default)]
    pub commit_vector: Vec<String>,
    pub files_materialized: usize,
    pub whiteouts: usize,
    pub opaques: usize,
    pub bytes_written: u64,
    pub seal: String,
    #[serde(default)]
    pub rebuild_reason: Option<String>,
    pub created_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChainRecord {
    pub id: String,
    pub scope_key: String,
    pub logical_root: String,
    /// Ordered layer IDs, highest priority first.
    pub layers: Vec<String>,
    pub base_entries: usize,
    pub base_bytes: u64,
    pub generation: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GcStats {
    pub layers: usize,
    pub files: usize,
    pub dirs: usize,
    pub bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetDelta {
    /// Paths whose target bytes/mode must be materialized in the delta layer.
    pub files: BTreeSet<String>,
    /// Empty regular files carrying `user.overlay.whiteout`.
    pub whiteouts: BTreeSet<String>,
    /// Directories carrying `user.overlay.opaque=y`.
    pub opaques: BTreeSet<String>,
    pub added: BTreeSet<String>,
    pub removed: BTreeSet<String>,
    pub replaced: BTreeSet<String>,
    /// Logical changed paths: added + removed + replaced.
    pub changed_paths: usize,
    /// Set when the change set cannot be proven lossless and must rebuild.
    pub unsupported: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeltaPolicyInput {
    /// Number of layers in the predecessor chain (`[D1, B0]` is 2).
    pub prev_layers: usize,
    pub changed_paths: usize,
    pub net_bytes: u64,
    pub base_entries: usize,
    pub base_bytes: u64,
    pub unsupported: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChainDecision {
    Delta { compact_warn: bool },
    RebuildBase { reason: String },
}

pub fn valid_hex64(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn valid_hex40(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Strict whitelist for a view binding. Kept in lock-step with `View::validate`
/// in `overlay.rs`: 1..=6 unique lowers, template lowers only for `tasks/...`
/// and layer lowers only for a single-segment `joint-work/<task>`.
pub fn validate_binding(path: &str, lowers: &[String]) -> Result<()> {
    let clean = |s: &str| {
        !s.is_empty()
            && !s.contains([':', ',', '\\', '\n', '\r', '\0'])
            && !s.contains("..")
            && !s.split('/').any(|p| p.is_empty() || p.starts_with('.'))
    };
    ensure!(clean(path), "Invalid layer binding");
    ensure!(
        (1..=MAX_LOWERS).contains(&lowers.len()),
        "Invalid layer count"
    );
    let kind = if path.starts_with("tasks/") {
        1
    } else if path.starts_with("joint-work/") && path.matches('/').count() == 1 {
        2
    } else {
        bail!("Invalid layer binding")
    };
    let mut seen = BTreeSet::new();
    for lower in lowers {
        ensure!(clean(lower), "Invalid layer binding");
        let parts: Vec<&str> = lower.split('/').collect();
        let valid = match parts.as_slice() {
            ["templates", key, oid, "tree"] => {
                kind == 1 && valid_hex64(key) && (valid_hex40(oid) || valid_hex64(oid))
            }
            ["node", "layers", hash, "tree"] => kind == 2 && valid_hex64(hash),
            _ => false,
        };
        ensure!(valid, "Invalid layer binding");
        ensure!(seen.insert(lower.as_str()), "Duplicate layer lower");
    }
    Ok(())
}

/// Highest-priority-first descriptors must form one scope ending in a base.
pub fn validate_lineage(records: &[LayerRecord]) -> Result<()> {
    ensure!(
        !records.is_empty() && records.len() <= MAX_LOWERS,
        "Invalid chain length"
    );
    ensure!(
        records.len() - 1 <= MAX_DELTA_LAYERS,
        "Chain depth exceeded"
    );
    let base = records.last().expect("non-empty chain");
    ensure!(
        base.kind == "base" && base.parent_root.is_empty(),
        "Chain does not end in a base layer"
    );
    ensure!(!base.scope_key.is_empty(), "Missing layer scope");
    let mut ids = BTreeSet::new();
    for (index, record) in records.iter().enumerate() {
        ensure!(record.scope_key == base.scope_key, "Layer scope mismatch");
        ensure!(
            !record.id.is_empty() && ids.insert(record.id.as_str()),
            "Duplicate layer descriptor"
        );
        ensure!(!record.logical_root.is_empty(), "Missing layer root");
        if index + 1 == records.len() {
            ensure!(
                record.kind == "base" && record.parent_root.is_empty(),
                "Invalid base layer"
            );
        } else {
            ensure!(record.kind == "delta", "Delta missing below base");
            ensure!(
                !record.parent_root.is_empty()
                    && record.parent_root == records[index + 1].logical_root,
                "Layer parent mismatch"
            );
        }
    }
    Ok(())
}

pub fn delta_path_budget(base_entries: usize) -> usize {
    base_entries
        .saturating_mul(MAX_DELTA_PATH_RATIO_PCT)
        .checked_div(100)
        .unwrap_or(0)
        .max(MIN_DELTA_PATH_BUDGET)
}

pub fn delta_byte_budget(base_bytes: u64) -> u64 {
    (base_bytes.saturating_mul(MAX_DELTA_BYTE_RATIO_PCT as u64) / 100).max(MIN_DELTA_BYTE_BUDGET)
}

pub fn decide_delta(input: &DeltaPolicyInput) -> ChainDecision {
    if let Some(reason) = &input.unsupported {
        return ChainDecision::RebuildBase {
            reason: reason.clone(),
        };
    }
    if input.prev_layers == 0 {
        return ChainDecision::RebuildBase {
            reason: "no_prev_chain".into(),
        };
    }
    if input.prev_layers > MAX_DELTA_LAYERS {
        return ChainDecision::RebuildBase {
            reason: "delta_depth_exceeded".into(),
        };
    }
    if input.changed_paths > delta_path_budget(input.base_entries) {
        return ChainDecision::RebuildBase {
            reason: "path_threshold".into(),
        };
    }
    if input.net_bytes > delta_byte_budget(input.base_bytes) {
        return ChainDecision::RebuildBase {
            reason: "byte_threshold".into(),
        };
    }
    ChainDecision::Delta {
        compact_warn: input.prev_layers >= COMPACT_WARN_DEPTH,
    }
}

fn has_desc(inv: &Inventory, dir: &str) -> bool {
    let prefix = format!("{dir}/");
    inv.range(prefix.clone()..)
        .next()
        .is_some_and(|(key, _)| key.starts_with(&prefix))
}

fn inventory_dirs(inv: &Inventory) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for key in inv.keys() {
        for (pos, _) in key.match_indices('/') {
            out.insert(key[..pos].to_owned());
        }
    }
    out
}

fn topmost(set: &BTreeSet<String>) -> BTreeSet<String> {
    set.iter()
        .filter(|dir| {
            let mut node: &str = dir;
            while let Some(pos) = node.rfind('/') {
                node = &node[..pos];
                if set.contains(node) {
                    return false;
                }
            }
            true
        })
        .cloned()
        .collect()
}

fn under(dir: &str, path: &str) -> bool {
    path == dir
        || path
            .strip_prefix(dir)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Exact net difference between two pinned inventories. Deletions are encoded
/// as whiteouts, rebuilt directories and file->directory switches as opaque
/// directories, and directory->file switches are refused for a safe base
/// rebuild. Deletion followed by revival in a later step is just an addition.
pub fn net_delta(prev: &Inventory, next: &Inventory) -> NetDelta {
    let mut out = NetDelta::default();
    for (key, blob) in prev {
        match next.get(key) {
            None => {
                out.removed.insert(key.clone());
            }
            Some(other) if other != blob => {
                out.replaced.insert(key.clone());
            }
            Some(_) => {}
        }
    }
    for key in next.keys() {
        if !prev.contains_key(key) {
            out.added.insert(key.clone());
        }
    }
    out.changed_paths = out.added.len() + out.removed.len() + out.replaced.len();
    if next.keys().any(|key| has_desc(next, key)) || prev.keys().any(|key| has_desc(prev, key)) {
        out.unsupported = Some("invalid_inventory".into());
        return out;
    }
    let dir_to_file: BTreeSet<String> = next
        .keys()
        .filter(|key| !prev.contains_key(*key) && has_desc(prev, key))
        .cloned()
        .collect();
    if let Some(path) = dir_to_file.iter().next() {
        out.unsupported = Some(format!("unsupported:dir_to_file:{path}"));
        return out;
    }
    let prev_dirs = inventory_dirs(prev);
    let next_dirs = inventory_dirs(next);
    let mut candidates: BTreeSet<String> = prev
        .keys()
        .filter(|key| !next.contains_key(*key) && has_desc(next, key))
        .cloned()
        .collect();
    for dir in prev_dirs.intersection(&next_dirs) {
        let prefix = format!("{dir}/");
        let mut survivor = false;
        let mut has_next = false;
        for (key, blob) in next
            .range(prefix.clone()..)
            .take_while(|(key, _)| key.starts_with(&prefix))
        {
            has_next = true;
            if prev.get(key) == Some(blob) {
                survivor = true;
                break;
            }
        }
        if has_next && !survivor {
            candidates.insert(dir.clone());
        }
    }
    out.opaques = topmost(&candidates);
    out.files = out
        .added
        .union(&out.replaced)
        .cloned()
        .collect::<BTreeSet<_>>();
    for dir in &out.opaques {
        let prefix = format!("{dir}/");
        for (key, _) in next
            .range(prefix.clone()..)
            .take_while(|(key, _)| key.starts_with(&prefix))
        {
            out.files.insert(key.clone());
        }
    }
    let deleted_dirs: BTreeSet<String> = prev_dirs
        .iter()
        .filter(|dir| !next.contains_key(dir.as_str()) && !has_desc(next, dir))
        .cloned()
        .collect();
    let deleted_top = topmost(&deleted_dirs);
    let covered = |path: &str| out.opaques.iter().any(|dir| under(dir, path));
    for dir in &deleted_top {
        if !covered(dir) {
            out.whiteouts.insert(dir.clone());
        }
    }
    for key in &out.removed {
        if covered(key) {
            continue;
        }
        if deleted_top.iter().any(|dir| under(dir, key)) {
            continue;
        }
        out.whiteouts.insert(key.clone());
    }
    out
}

pub fn scope_key(a: &Author) -> String {
    let mut repos: Vec<(&str, String)> = a
        .repositories
        .iter()
        .map(|r| (r.rel_path.as_str(), crate::storage::repo_key(&r.repo_url)))
        .collect();
    repos.sort();
    digest(&("scope-v1", &a.workspace, &repos, &a.document))
}

pub fn commit_vector(a: &Author) -> Vec<String> {
    let mut commits: Vec<String> = a
        .repositories
        .iter()
        .map(|r| r.base_commit_sha.clone())
        .filter(|s| !s.is_empty())
        .collect();
    commits.sort();
    commits.dedup();
    commits
}

pub fn chain_id(scope: &str, logical_root: &str) -> String {
    digest(&("chain-v1", scope, logical_root))
}

pub(super) fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub fn layer_record(node: &Node, id: &str) -> Result<Option<LayerRecord>> {
    node.get(LAYER_META, id)?
        .map(serde_json::from_value)
        .transpose()
        .map_err(Into::into)
}

pub fn chain_record(node: &Node, scope: &str, logical_root: &str) -> Result<Option<ChainRecord>> {
    let id = chain_id(scope, logical_root);
    let Some(raw) = node.get(CHAINS, &id)? else {
        return Ok(None);
    };
    let chain: ChainRecord = serde_json::from_value(raw)?;
    ensure!(
        chain.id == id && chain.scope_key == scope && chain.logical_root == logical_root,
        "Chain binding mismatch"
    );
    Ok(Some(chain))
}

pub fn latest_chain(node: &Node, scope: &str) -> Result<Option<ChainRecord>> {
    let Some(id) = node
        .get(SCOPE_LATEST, scope)?
        .and_then(|v| v.as_str().map(str::to_owned))
    else {
        return Ok(None);
    };
    let Some(raw) = node.get(CHAINS, &id)? else {
        return Ok(None);
    };
    let chain: ChainRecord = serde_json::from_value(raw)?;
    ensure!(
        chain.id == id && chain.scope_key == scope,
        "Chain binding mismatch"
    );
    Ok(Some(chain))
}

pub fn chain_layers_paths(node: &Node, chain: &ChainRecord) -> Result<Vec<PathBuf>> {
    ensure!(!chain.layers.is_empty(), "Empty layer chain");
    chain
        .layers
        .iter()
        .map(|id| {
            ensure!(valid_hex64(id), "Invalid layer id");
            child(&node.root, &format!("node/layers/{id}/tree"))
        })
        .collect()
}

fn pin_key(layer: &str, kind: &str, holder: &str) -> String {
    format!(
        "{layer}:{}",
        sha(serde_json::to_string(&(kind, holder)).unwrap_or_default())
    )
}

/// Register an active holder (pending adoption, recovery point, compaction or
/// an in-flight publication) so the collector must keep the layer.
pub fn pin_layer(node: &Node, layer: &str, kind: &str, holder: &str) -> Result<()> {
    ensure!(valid_hex64(layer), "Invalid layer id");
    node.put(
        PINS,
        &pin_key(layer, kind, holder),
        &json!({"layer": layer, "path": format!("node/layers/{layer}/tree"),
                "kind": kind, "holder": holder, "created_at": now_ms()}),
    )?;
    Ok(())
}

pub fn unpin_layer(node: &Node, layer: &str, kind: &str, holder: &str) -> Result<()> {
    ensure!(valid_hex64(layer), "Invalid layer id");
    node.delete(PINS, &pin_key(layer, kind, holder))?;
    Ok(())
}

fn extract_layer_id(lower: &str) -> Option<&str> {
    match lower.split('/').collect::<Vec<_>>().as_slice() {
        ["node", "layers", id, "tree"] if valid_hex64(id) => Some(id),
        _ => None,
    }
}

fn layer_referenced(node: &Node, id: &str) -> Result<bool> {
    for (_, view) in node.list(VIEWS_NS)? {
        if view["lowers"].as_array().is_some_and(|lowers| {
            lowers
                .iter()
                .any(|l| l.as_str().and_then(extract_layer_id) == Some(id))
        }) {
            return Ok(true);
        }
    }
    for (_, pin) in node.list(PINS)? {
        if pin["layer"].as_str() == Some(id)
            || pin["path"].as_str().and_then(extract_layer_id) == Some(id)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn unlock_and_count(path: &Path) -> Result<(usize, usize, u64)> {
    let meta = path.symlink_metadata()?;
    let (mut files, mut dirs, mut bytes) = (0usize, 0usize, 0u64);
    if meta.is_dir() {
        for entry in fs::read_dir(path)? {
            let (f, d, b) = unlock_and_count(&entry?.path())?;
            files += f;
            dirs += d;
            bytes += b;
        }
        dirs += 1;
    } else {
        files += 1;
        bytes += meta.len();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if meta.is_dir() { 0o700 } else { 0o600 };
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    {
        if meta.permissions().readonly() {
            let mut permissions = meta.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            permissions.set_readonly(false);
            let _ = fs::set_permissions(path, permissions);
        }
    }
    Ok((files, dirs, bytes))
}

/// Collect every layer reachable from views, pins, scope heads and active
/// authors. Unreferenced layers are confirmed twice, unlocked and removed.
pub fn gc_unpinned_layers(node: &Node) -> Result<GcStats> {
    let mut referenced: BTreeSet<String> = BTreeSet::new();
    for (_, view) in node.list(VIEWS_NS)? {
        if let Some(lowers) = view["lowers"].as_array() {
            for lower in lowers {
                if let Some(id) = lower.as_str().and_then(extract_layer_id) {
                    referenced.insert(id.to_owned());
                }
            }
        }
    }
    for (_, pin) in node.list(PINS)? {
        if let Some(id) = pin["layer"].as_str() {
            referenced.insert(id.to_owned());
        }
        if let Some(id) = pin["path"].as_str().and_then(extract_layer_id) {
            referenced.insert(id.to_owned());
        }
    }
    for (_, latest) in node.list(SCOPE_LATEST)? {
        let id = latest
            .as_str()
            .map(str::to_owned)
            .or_else(|| latest["chain"].as_str().map(str::to_owned));
        if let Some(id) = id {
            if let Some(raw) = node.get(CHAINS, &id)? {
                if let Ok(chain) = serde_json::from_value::<ChainRecord>(raw) {
                    referenced.extend(chain.layers);
                }
            }
        }
    }
    for (_, raw) in node.list(AUTHORS_NS)? {
        let Ok(author) = serde_json::from_value::<Author>(raw) else {
            continue;
        };
        if let Some(chain) = chain_record(node, &scope_key(&author), &author.base)? {
            referenced.extend(chain.layers);
        }
    }
    let layers_dir = child(&node.root, "node/layers")?;
    let mut candidates: BTreeSet<String> = BTreeSet::new();
    for (id, _) in node.list(LAYER_META)? {
        if valid_hex64(&id) {
            candidates.insert(id);
        }
    }
    if layers_dir.is_dir() {
        for entry in fs::read_dir(&layers_dir)? {
            let entry = entry?;
            if let Some(name) = entry.file_name().to_str() {
                if valid_hex64(name) && entry.path().is_dir() {
                    candidates.insert(name.to_owned());
                }
            }
        }
    }
    let mut stats = GcStats::default();
    let mut deleted: BTreeSet<String> = BTreeSet::new();
    for id in candidates {
        if referenced.contains(&id) {
            continue;
        }
        let layer_dir = layers_dir.join(&id);
        // Second confirmation against the live view and pin registries.
        #[cfg(target_os = "linux")]
        if crate::overlay::pinned(node, &layer_dir)? {
            continue;
        }
        if layer_referenced(node, &id)? {
            continue;
        }
        if layer_dir.try_exists()? {
            let (files, dirs, bytes) = unlock_and_count(&layer_dir)?;
            fs::remove_dir_all(&layer_dir)?;
            stats.files += files;
            stats.dirs += dirs;
            stats.bytes += bytes;
        }
        node.delete(LAYER_META, &id)?;
        node.delete(LAYER_SEAL, &id)?;
        deleted.insert(id.clone());
        stats.layers += 1;
    }
    if !deleted.is_empty() {
        for (id, raw) in node.list(CHAINS)? {
            if let Ok(chain) = serde_json::from_value::<ChainRecord>(raw) {
                if chain.layers.iter().any(|layer| deleted.contains(layer)) {
                    node.delete(CHAINS, &id)?;
                }
            }
        }
        eprintln!(
            "workspace-phase gc layers={} files={} dirs={} bytes={}",
            stats.layers, stats.files, stats.dirs, stats.bytes
        );
    }
    Ok(stats)
}

#[cfg(target_os = "linux")]
pub(super) fn cleanup_delta_stage(node: &Node, delta_id: &str) -> Result<()> {
    let parent = super::layers::layer_parent(node, delta_id)?;
    let stage = parent.join("tree.tmp");
    if stage.try_exists()? {
        unlock_and_count(&stage)?;
        fs::remove_dir_all(&stage)?;
    }
    if parent.join("tree").try_exists()? && node.get(LAYER_SEAL, delta_id)?.is_none() {
        ensure!(
            !crate::overlay::pinned(node, &parent)?,
            "Unsealed live layer"
        );
        unlock_and_count(&parent)?;
        fs::remove_dir_all(&parent)?;
    }
    if parent.try_exists()? && fs::read_dir(&parent)?.next().is_none() {
        let _ = fs::remove_dir(&parent);
    }
    Ok(())
}

/// Stage and commit a delta over `prev`. `Ok(None)` means the staged byte
/// count or policy forced a full base rebuild with `rebuild_reason` set.
#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)]
pub(super) fn stage_delta(
    node: &Node,
    a: &Author,
    base: &Inventory,
    delta: &NetDelta,
    delta_id: &str,
    scope: &str,
    logical_root: &str,
    prev: &ChainRecord,
    rebuild_reason: &mut Option<String>,
) -> Result<Option<ChainRecord>> {
    use crate::storage::seal;
    let parent = super::layers::layer_parent(node, delta_id)?;
    let tree = parent.join("tree");
    if tree.is_dir() {
        if let (Some(signature), Some(record)) = (
            node.get(LAYER_SEAL, delta_id)?
                .and_then(|v| v.as_str().map(str::to_owned)),
            layer_record(node, delta_id)?,
        ) {
            if record.kind == "delta"
                && record.scope_key == scope
                && record.logical_root == logical_root
                && record.parent_root == prev.logical_root
                && record.seal == signature
            {
                seal::verify_delta_seal(node, &parent, delta_id, &signature)?;
                let chain = ChainRecord {
                    id: chain_id(scope, logical_root),
                    scope_key: scope.to_owned(),
                    logical_root: logical_root.to_owned(),
                    layers: std::iter::once(delta_id.to_owned())
                        .chain(prev.layers.iter().cloned())
                        .collect(),
                    base_entries: prev.base_entries,
                    base_bytes: prev.base_bytes,
                    generation: prev.generation + 1,
                };
                node.put(CHAINS, &chain.id, &json!(&chain))?;
                node.put(SCOPE_LATEST, scope, &json!(&chain.id))?;
                return Ok(Some(chain));
            }
        }
        ensure!(
            !crate::overlay::pinned(node, &parent)?,
            "Unsealed live layer"
        );
        unlock_and_count(&parent)?;
        fs::remove_dir_all(&parent)?;
        node.delete(LAYER_SEAL, delta_id)?;
        node.delete(LAYER_META, delta_id)?;
    }
    let holder = format!("build:{}", a.id);
    super::layers::with_pin(node, delta_id, "publish", &holder, || {
        fs::create_dir_all(&parent)?;
        let stage = parent.join("tree.tmp");
        if stage.try_exists()? {
            unlock_and_count(&stage)?;
            fs::remove_dir_all(&stage)?;
        }
        fs::create_dir(&stage)?;
        let bytes = super::layers::build_delta_stage(node, a, base, delta, &stage)?;
        let decision = decide_delta(&DeltaPolicyInput {
            prev_layers: prev.layers.len(),
            changed_paths: delta.changed_paths,
            net_bytes: bytes,
            base_entries: prev.base_entries,
            base_bytes: prev.base_bytes,
            unsupported: delta.unsupported.clone(),
        });
        match decision {
            ChainDecision::RebuildBase { reason } => {
                *rebuild_reason = Some(reason);
                let _ = fs::remove_dir_all(&stage);
                let _ = fs::remove_dir(&parent);
                return Ok(None);
            }
            ChainDecision::Delta { compact_warn } => {
                if compact_warn {
                    eprintln!(
                        "workspace-phase task={} compact_warn=1 prev_chain_len={} changed_paths={} bytes={}",
                        a.id,
                        prev.layers.len(),
                        delta.changed_paths,
                        bytes
                    );
                }
            }
        }
        seal::seal_layer_readonly(&stage)?;
        fs::rename(&stage, &tree)?;
        let signature = seal::signature(node, &parent, delta_id)?;
        let record = LayerRecord {
            id: delta_id.to_owned(),
            kind: "delta".into(),
            scope_key: scope.to_owned(),
            parent_root: prev.logical_root.clone(),
            logical_root: logical_root.to_owned(),
            commit_vector: commit_vector(a),
            files_materialized: delta.files.len(),
            whiteouts: delta.whiteouts.len(),
            opaques: delta.opaques.len(),
            bytes_written: bytes,
            seal: signature.clone(),
            rebuild_reason: None,
            created_at: now_ms(),
        };
        let chain = ChainRecord {
            id: chain_id(scope, logical_root),
            scope_key: scope.to_owned(),
            logical_root: logical_root.to_owned(),
            layers: std::iter::once(delta_id.to_owned())
                .chain(prev.layers.iter().cloned())
                .collect(),
            base_entries: prev.base_entries,
            base_bytes: prev.base_bytes,
            generation: prev.generation + 1,
        };
        node.put(LAYER_SEAL, delta_id, &json!(signature))?;
        node.put(LAYER_META, delta_id, &json!(&record))?;
        node.put(CHAINS, &chain.id, &json!(&chain))?;
        node.put(SCOPE_LATEST, scope, &json!(&chain.id))?;
        crate::trace::add_counter("materialized_files", delta.files.len() as u64);
        crate::trace::add_counter("bytes_written", bytes);
        eprintln!(
            "workspace-phase task={} layer_kind=delta layer_files={} whiteouts={} opaques={} chain_len={} rebuild_reason=none",
            a.id,
            delta.files.len(),
            delta.whiteouts.len(),
            delta.opaques.len(),
            chain.layers.len()
        );
        Ok(Some(chain))
    })
}

/// Linux runtime entry points live beside the overlay-aware mount logic in
/// `layers.rs`; re-exported here so callers share one chain surface.
#[cfg(target_os = "linux")]
#[allow(unused_imports)]
pub use super::layers::{compact_scope, ensure_chain, publish_chain};
#[cfg(target_os = "linux")]
pub(super) mod reclaim;

#[cfg(target_os = "linux")]
fn entry_at(layer: &Path, rel: &str) -> Result<Option<fs::Metadata>> {
    match layer.join(rel).symlink_metadata() {
        Ok(meta) => Ok(Some(meta)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

#[cfg(target_os = "linux")]
fn is_whiteout(path: &Path, meta: &fs::Metadata) -> Result<bool> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    if meta.file_type().is_char_device() {
        return Ok(meta.rdev() == 0);
    }
    if !meta.is_file() || meta.len() != 0 {
        return Ok(false);
    }
    Ok(crate::storage::seal::overlay_attributes(path)?
        .iter()
        .any(|(key, value)| key == b"user.overlay.whiteout" && value.is_empty()))
}

#[cfg(target_os = "linux")]
fn is_opaque(path: &Path, meta: &fs::Metadata) -> Result<bool> {
    if !meta.is_dir() {
        return Ok(false);
    }
    Ok(crate::storage::seal::overlay_attributes(path)?
        .iter()
        .any(|(key, value)| key == b"user.overlay.opaque" && value == b"y"))
}

/// Resolve which physical file a composed chain exposes for `key`, simulating
/// OverlayFS lookup across ordered lowers (whiteouts, opaque directories,
/// file/directory type changes). Returns `None` when the key is hidden.
#[cfg(target_os = "linux")]
pub fn resolve_key(lowers: &[PathBuf], key: &str) -> Result<Option<PathBuf>> {
    ensure!(!lowers.is_empty(), "Missing layer chain");
    ensure!(
        !key.is_empty()
            && !key.contains(['\\', '\n', '\r', '\0'])
            && !key.split('/').any(|part| part.is_empty()
                || part == "."
                || part == ".."
                || part.eq_ignore_ascii_case(".git")),
        "Invalid lookup key"
    );
    let mut active: Vec<usize> = (0..lowers.len()).collect();
    let parts: Vec<&str> = key.split('/').collect();
    let mut rel = String::new();
    for (index, part) in parts.iter().enumerate() {
        if !rel.is_empty() {
            rel.push('/');
        }
        rel.push_str(part);
        let last = index + 1 == parts.len();
        let mut found = false;
        let mut next_active = Vec::new();
        for (position, &layer) in active.iter().enumerate() {
            let path = lowers[layer].join(&rel);
            let Some(meta) = entry_at(&lowers[layer], &rel)? else {
                continue;
            };
            found = true;
            if is_whiteout(&path, &meta)? {
                return Ok(None);
            }
            if meta.is_dir() {
                if last {
                    return Ok(None);
                }
                for &lower in &active[position..] {
                    let other = lowers[lower].join(&rel);
                    let Some(other_meta) = entry_at(&lowers[lower], &rel)? else {
                        continue;
                    };
                    if other_meta.is_dir() {
                        next_active.push(lower);
                        if is_opaque(&other, &other_meta)? {
                            break;
                        }
                    } else {
                        break;
                    }
                }
                break;
            }
            if last {
                return Ok(Some(path));
            }
            return Ok(None);
        }
        if !found || last {
            return Ok(None);
        }
        active = next_active;
        if active.is_empty() {
            return Ok(None);
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Settings;

    fn blob(text: &str) -> Blob {
        Blob(sha(text), false)
    }

    fn inv(rows: &[(&str, &str)]) -> Inventory {
        rows.iter()
            .map(|(key, text)| (key.to_string(), blob(text)))
            .collect()
    }

    fn record(id: &str, kind: &str, scope: &str, parent: &str, root: &str) -> LayerRecord {
        LayerRecord {
            id: id.into(),
            kind: kind.into(),
            scope_key: scope.into(),
            parent_root: parent.into(),
            logical_root: root.into(),
            commit_vector: vec![],
            files_materialized: if kind == "delta" { 1 } else { 3 },
            whiteouts: 0,
            opaques: 0,
            bytes_written: 10,
            seal: "seal".into(),
            rebuild_reason: None,
            created_at: 0,
        }
    }

    fn hx(c: char) -> String {
        c.to_string().repeat(64)
    }

    #[test]
    fn view_whitelist_accepts_fixed_chains_and_rejects_unsafe_bindings() -> Result<()> {
        let a = hx('a');
        let template = format!("templates/{a}/40{}/tree", "b".repeat(38));
        let template2 = format!("templates/{a}/{a}/tree");
        let layer = |ch: char| format!("node/layers/{}/tree", hx(ch));
        assert!(validate_binding("tasks/t1", std::slice::from_ref(&template)).is_ok());
        assert!(validate_binding("tasks/t1/repo", &[template.clone(), template2.clone()]).is_ok());
        assert!(validate_binding("joint-work/t1", &[layer('a')]).is_ok());
        let six: Vec<String> = ['a', 'b', 'c', 'd', 'e', 'f']
            .into_iter()
            .map(layer)
            .collect();
        assert!(validate_binding("joint-work/t1", &six).is_ok());
        let seven: Vec<String> = ['a', 'b', 'c', 'd', 'e', 'f', '0']
            .into_iter()
            .map(layer)
            .collect();
        assert!(validate_binding("joint-work/t1", &seven).is_err());
        assert!(validate_binding("joint-work/t1", &[]).is_err());
        assert!(validate_binding("joint-work/t1", &[layer('a'), layer('a')]).is_err());
        // Template lowers only for task checkouts; layer lowers only for
        // single-segment joint worktrees. Cross-kind or cross-task is refused.
        assert!(validate_binding("joint-work/t1", std::slice::from_ref(&template)).is_err());
        assert!(validate_binding("tasks/t1", &[layer('a')]).is_err());
        assert!(validate_binding("joint-work/t1/repo", &[layer('a')]).is_err());
        assert!(validate_binding("joint-work/t1", &[layer('a'), template.clone()]).is_err());
        assert!(validate_binding("tasks/t1", &["tasks/t2/tree".into()]).is_err());
        for bad in [
            "joint-work/../t1",
            "joint-work/t1/./x",
            "joint-work/a,b",
            "joint-work/a:b",
            "joint-work/a\\b",
            "joint-work/a\nb",
            "joint-work/.hidden",
            "node",
            "tasks/../a",
            "tasks/a/.git",
            "joint-work/a/b",
            "tasks/b",
            "node/layers/../tree",
        ] {
            assert!(validate_binding(bad, &[layer('a')]).is_err(), "{bad}");
        }
        for bad in [
            format!("node/layers/{}/tree", "a".repeat(63)),
            format!("node/layers/{}/tree", "g".repeat(64)),
            format!("templates/{a}/40{}/tree", "b".repeat(40)),
            format!("node/layers/{}/../tree", hx('a')),
            format!("node/layers/{}/tree/x", hx('a')),
            format!("node/layers/{}/tree:", hx('a')),
            "node/layers/bin/tree".into(),
        ] {
            assert!(
                validate_binding("joint-work/t1", std::slice::from_ref(&bad)).is_err(),
                "{bad}"
            );
        }
        assert!(validate_binding(&format!("tasks/a:{}", "b".repeat(64)), &[template]).is_err());
        Ok(())
    }

    #[test]
    fn net_delta_covers_replacements_whiteouts_opaques_and_revival() -> Result<()> {
        let prev = inv(&[
            ("shop/keep.txt", "keep"),
            ("shop/replace.txt", "old"),
            ("shop/delete.txt", "gone"),
            ("shop/rebuilt/old.txt", "old"),
            ("shop/rebuilt/sub/deep.txt", "deep"),
            ("shop/kind", "file"),
            ("shop/gone/a.txt", "a"),
            ("shop/gone/b.txt", "b"),
        ]);
        let next = inv(&[
            ("shop/keep.txt", "keep"),
            ("shop/replace.txt", "new"),
            ("shop/added.txt", "added"),
            ("shop/rebuilt/new.txt", "new"),
            ("shop/kind/child.txt", "child"),
            ("shop/gone2.txt", "x"),
        ]);
        let delta = net_delta(&prev, &next);
        assert_eq!(delta.unsupported, None);
        assert_eq!(
            delta.replaced,
            ["shop/replace.txt"].map(String::from).into()
        );
        assert_eq!(delta.added.len(), 4);
        assert!(delta.added.contains("shop/kind/child.txt"));
        // Directory deleted and recreated and file turned directory: one
        // opaque marker each; no per-file whiteouts for their old contents.
        assert_eq!(
            delta.opaques,
            ["shop/kind", "shop/rebuilt"].map(String::from).into()
        );
        assert!(delta.files.contains("shop/rebuilt/new.txt"));
        assert!(!delta.files.contains("shop/rebuilt/sub/deep.txt"));
        // Plain deletion -> whiteout; fully deleted directory -> one whiteout.
        assert!(delta.whiteouts.contains("shop/delete.txt"));
        assert!(delta.whiteouts.contains("shop/gone"));
        assert!(!delta.whiteouts.contains("shop/gone/a.txt"));
        assert!(!delta
            .whiteouts
            .iter()
            .any(|w| w.starts_with("shop/rebuilt/")));
        assert!(!delta.whiteouts.contains("shop/kind"));
        assert_eq!(
            delta.changed_paths,
            delta.added.len() + delta.removed.len() + delta.replaced.len()
        );
        // Directory -> file must safe-exit to a full base rebuild.
        let blocked = net_delta(
            &inv(&[("shop/tree/child.txt", "child")]),
            &inv(&[("shop/tree", "now a file")]),
        );
        assert_eq!(
            blocked.unsupported.as_deref(),
            Some("unsupported:dir_to_file:shop/tree")
        );
        let prev2 = inv(&[("d/x.txt", "x"), ("y", "y")]);
        let next2 = inv(&[("d", "file"), ("y", "y")]);
        assert_eq!(
            net_delta(&prev2, &next2).unsupported.as_deref(),
            Some("unsupported:dir_to_file:d")
        );
        // Deletion followed by revival in the next step is a plain addition.
        let revived = inv(&[("shop/delete.txt", "back")]);
        let step = net_delta(&inv(&[]), &revived);
        assert!(step.files.contains("shop/delete.txt"));
        assert!(step.whiteouts.is_empty());
        // Mode-only change still materializes a replacement.
        let mut next_mode = prev.clone();
        next_mode.get_mut("shop/keep.txt").unwrap().1 = true;
        let mode_only = net_delta(&prev, &next_mode);
        assert_eq!(mode_only.files, ["shop/keep.txt"].map(String::from).into());
        assert!(mode_only.whiteouts.is_empty() && mode_only.opaques.is_empty());
        Ok(())
    }

    #[test]
    fn delta_policy_bounds_depth_paths_bytes_and_warnings() {
        let base =
            |prev_layers, changed_paths, net_bytes, base_entries, base_bytes| DeltaPolicyInput {
                prev_layers,
                changed_paths,
                net_bytes,
                base_entries,
                base_bytes,
                unsupported: None,
            };
        assert_eq!(MAX_DELTA_LAYERS, 4);
        assert_eq!(COMPACT_WARN_DEPTH, 3);
        assert_eq!(delta_path_budget(100), 32);
        assert_eq!(delta_path_budget(1_000), 100);
        assert_eq!(delta_path_budget(200_000), 20_000);
        assert_eq!(delta_byte_budget(1 << 20), 4 << 20);
        assert_eq!(delta_byte_budget(100 << 20), 20 << 20);
        // Four existing layers may still receive a bounded delta (the result
        // has one base + four deltas); a fifth layer must rebuild.
        for prev_layers in 1..=4 {
            assert_eq!(
                decide_delta(&base(prev_layers, 30, 1024, 200_000, 1 << 30)),
                ChainDecision::Delta {
                    compact_warn: prev_layers >= 3
                }
            );
        }
        assert_eq!(
            decide_delta(&base(5, 30, 1024, 200_000, 1 << 30)),
            ChainDecision::RebuildBase {
                reason: "delta_depth_exceeded".into()
            }
        );
        // Path threshold: max(32, 10% of base entries).
        assert_eq!(
            decide_delta(&base(1, 32, 0, 100, 1 << 20)),
            ChainDecision::Delta {
                compact_warn: false
            }
        );
        assert_eq!(
            decide_delta(&base(1, 33, 0, 100, 1 << 20)),
            ChainDecision::RebuildBase {
                reason: "path_threshold".into()
            }
        );
        assert_eq!(
            decide_delta(&base(1, 100, 0, 1_000, 1 << 20)),
            ChainDecision::Delta {
                compact_warn: false
            }
        );
        assert_eq!(
            decide_delta(&base(1, 101, 0, 1_000, 1 << 20)),
            ChainDecision::RebuildBase {
                reason: "path_threshold".into()
            }
        );
        // Byte threshold: max(4 MiB, 20% of base bytes).
        assert_eq!(
            decide_delta(&base(1, 1, 4 << 20, 200_000, 10 << 20)),
            ChainDecision::Delta {
                compact_warn: false
            }
        );
        assert_eq!(
            decide_delta(&base(1, 1, (4 << 20) + 1, 200_000, 10 << 20)),
            ChainDecision::RebuildBase {
                reason: "byte_threshold".into()
            }
        );
        assert_eq!(
            decide_delta(&base(1, 1, 20 << 20, 200_000, 100 << 20)),
            ChainDecision::Delta {
                compact_warn: false
            }
        );
        assert_eq!(
            decide_delta(&base(1, 1, (20 << 20) + 1, 200_000, 100 << 20)),
            ChainDecision::RebuildBase {
                reason: "byte_threshold".into()
            }
        );
        let mut blocked = base(1, 1, 0, 200_000, 1 << 30);
        blocked.unsupported = Some("unsupported:dir_to_file:shop/x".into());
        assert_eq!(
            decide_delta(&blocked),
            ChainDecision::RebuildBase {
                reason: "unsupported:dir_to_file:shop/x".into()
            }
        );
    }

    #[test]
    fn lineage_rejects_wrong_order_depth_and_scope() -> Result<()> {
        let base = record(&hx('b'), "base", "s", "", &hx('0'));
        let d1 = record(&hx('d'), "delta", "s", &hx('0'), &hx('1'));
        let d2 = record(&hx('e'), "delta", "s", &hx('1'), &hx('2'));
        assert!(validate_lineage(&[d2.clone(), d1.clone(), base.clone()]).is_ok());
        assert!(validate_lineage(std::slice::from_ref(&base)).is_ok());
        // Wrong order / missing base / parent mismatch / scope mismatch.
        assert!(validate_lineage(&[d1.clone(), d2.clone(), base.clone()]).is_err());
        assert!(validate_lineage(std::slice::from_ref(&d1)).is_err());
        assert!(validate_lineage(&[d2.clone(), d1.clone()]).is_err());
        let mut wrong_scope = d1.clone();
        wrong_scope.scope_key = "other".into();
        assert!(validate_lineage(&[wrong_scope, base.clone()]).is_err());
        let mut bad_parent = d1.clone();
        bad_parent.parent_root = hx('f');
        assert!(validate_lineage(&[bad_parent, base.clone()]).is_err());
        // More than four deltas is outside the hard bound.
        let mut chain = vec![base];
        let zero = hx('0');
        for index in 0..5 {
            let root = digest(&("root", index));
            let next = digest(&("root", index + 1));
            chain.insert(
                0,
                record(
                    &digest(&("id", index)),
                    "delta",
                    "s",
                    if index == 0 { &zero } else { &root },
                    &next,
                ),
            );
        }
        assert!(validate_lineage(&chain).is_err());
        Ok(())
    }

    #[test]
    fn gc_keeps_active_view_pin_scope_head_and_author_layers() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let node = Node::open(Settings::testing(dir.path().to_owned(), "worktree"))?;
        let layers = node.root.join("node/layers");
        let author = Author {
            id: "task-a".into(),
            workspace: "space-gc".into(),
            base: hx('e'),
            ..Default::default()
        };
        let scope = scope_key(&author);
        let make = |id: &str, kind: &str, parent: &str, root: &str| -> Result<()> {
            let layer = layers.join(id);
            fs::create_dir_all(layer.join("tree/shop"))?;
            fs::write(layer.join("tree/shop/f.txt"), format!("payload-{id}"))?;
            let mut rec = record(id, kind, &scope, parent, root);
            rec.seal = format!("seal-{id}");
            node.put(LAYER_META, id, &json!(&rec))?;
            node.put(LAYER_SEAL, id, &json!(rec.seal))?;
            Ok(())
        };
        let (b0, d1, d2) = (hx('1'), hx('2'), hx('3'));
        let (head, author_layer) = (hx('4'), hx('5'));
        let (pinned, orphan) = (hx('6'), hx('7'));
        make(&b0, "base", "", &hx('a'))?;
        make(&d1, "delta", &hx('a'), &hx('b'))?;
        make(&d2, "delta", &hx('b'), &hx('c'))?;
        make(&head, "base", "", &hx('d'))?;
        make(&author_layer, "base", "", &hx('e'))?;
        make(&pinned, "delta", &hx('f'), &hx('9'))?;
        make(&orphan, "delta", &hx('8'), &hx('7'))?;
        let put_chain = |id: &str, root: &str, layers: &[&str]| -> Result<()> {
            let record = ChainRecord {
                id: id.into(),
                scope_key: scope.clone(),
                logical_root: root.into(),
                layers: layers.iter().map(|s| s.to_string()).collect(),
                base_entries: 1,
                base_bytes: 4,
                generation: 1,
            };
            node.put(CHAINS, id, &json!(&record))?;
            Ok(())
        };
        let head_chain = chain_id(&scope, &hx('d'));
        put_chain(&head_chain, &hx('d'), &[&head])?;
        node.put(SCOPE_LATEST, &scope, &json!(&head_chain))?;
        put_chain(&chain_id(&scope, &hx('e')), &hx('e'), &[&author_layer])?;
        node.put(AUTHORS_NS, "task-a", &json!(&author))?;
        // Active view holds the three-layer chain; a pending adoption pin
        // holds another layer; one orphan layer has no reference at all.
        node.put(
            VIEWS_NS,
            "joint-work/t1",
            &json!({"path":"joint-work/t1","lowers":[
                format!("node/layers/{d2}/tree"),
                format!("node/layers/{d1}/tree"),
                format!("node/layers/{b0}/tree")
            ]}),
        )?;
        pin_layer(&node, &pinned, "pending_adopt", "plan-1")?;

        let stats = gc_unpinned_layers(&node)?;
        assert_eq!(stats.layers, 1, "only the orphan layer is collected");
        assert!(stats.files >= 1 && stats.bytes > 0);
        assert!(!layers.join(&orphan).exists());
        assert!(node.get(LAYER_META, &orphan)?.is_none());
        assert!(node.get(LAYER_SEAL, &orphan)?.is_none());
        for kept in [&b0, &d1, &d2, &head, &author_layer, &pinned] {
            assert!(layers.join(kept).exists(), "{kept} must survive");
        }

        // Release the view and the pin: view-only chain layers and the pinned
        // layer are reclaimed; scope head and active author chain remain.
        node.delete(VIEWS_NS, "joint-work/t1")?;
        unpin_layer(&node, &pinned, "pending_adopt", "plan-1")?;
        let stats = gc_unpinned_layers(&node)?;
        assert_eq!(stats.layers, 4);
        for gone in [&b0, &d1, &d2, &pinned] {
            assert!(!layers.join(gone).exists(), "{gone} must be collected");
        }
        assert!(layers.join(&head).exists());
        assert!(layers.join(&author_layer).exists());
        assert_eq!(gc_unpinned_layers(&node)?.layers, 0);

        // Releasing the active author makes its non-head chain collectable.
        node.delete(AUTHORS_NS, "task-a")?;
        let stats = gc_unpinned_layers(&node)?;
        assert_eq!(stats.layers, 1);
        assert!(!layers.join(&author_layer).exists());
        assert!(layers.join(&head).exists());
        let mut document = author.clone();
        document.document = Some("notes.md".into());
        assert_ne!(scope_key(&document), scope);
        Ok(())
    }

    #[test]
    fn chain_lookup_rejects_cross_scope_and_wrong_binding_records() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let node = Node::open(Settings::testing(dir.path().to_owned(), "worktree"))?;
        let scope_a = hx('a');
        let scope_b = hx('b');
        let root = hx('1');
        let chain = ChainRecord {
            id: chain_id(&scope_a, &root),
            scope_key: scope_a.clone(),
            logical_root: root.clone(),
            layers: vec![hx('c')],
            base_entries: 1,
            base_bytes: 1,
            generation: 1,
        };
        node.put(CHAINS, &chain.id, &json!(&chain))?;
        assert_eq!(
            chain_record(&node, &scope_a, &root)?.map(|c| c.id),
            Some(chain.id.clone())
        );
        assert!(chain_record(&node, &scope_b, &root)?.is_none());
        // Same key with another scope's identity is rejected.
        let bad = ChainRecord {
            id: chain_id(&scope_b, &root),
            scope_key: scope_b.clone(),
            ..chain.clone()
        };
        node.put(CHAINS, &chain_id(&scope_a, &root), &json!(&bad))?;
        assert!(chain_record(&node, &scope_a, &root).is_err());
        // Scope head pointing at a chain from another scope is rejected.
        node.put(CHAINS, &bad.id, &json!(&bad))?;
        node.put(SCOPE_LATEST, &scope_a, &json!(&bad.id))?;
        node.put(SCOPE_LATEST, &scope_b, &json!(&bad.id))?;
        assert!(latest_chain(&node, &scope_a).is_err());
        assert!(latest_chain(&node, &scope_b)?.is_some());
        Ok(())
    }
}
