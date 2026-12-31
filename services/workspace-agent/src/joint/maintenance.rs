//! Bounded background maintenance: one safe compaction per cycle and
//! conservative candidate marking. Physical reclamation is deliberately
//! deferred until a strict chain-owned reclaimer can prove the kernel mount
//! state and share the publication boundary; SQLite records alone must never
//! authorize deleting a layer.
use crate::Node;
use anyhow::{ensure, Result};
use std::time::Duration;

#[cfg(target_os = "linux")]
pub(super) const RECLAIM: &str = "joint.reclaim";

/// Ordinary XFS joint publication/mount work takes a shared read lock per
/// scope so tasks on the same scope still run in parallel. Background
/// compaction/reclamation uses `try_write` on the same gate.
pub(super) fn with_scope_read<T>(
    node: &Node,
    scope: &str,
    action: impl FnOnce() -> Result<T>,
) -> Result<T> {
    if node.strategy != "xfs_reflink" {
        return action();
    }
    let gate = node.joint_scope(scope);
    let _guard = loop {
        ensure!(!node.cancelled(), "Cancelled");
        if let Some(guard) = gate.try_read_for(Duration::from_millis(40)) {
            ensure!(!node.cancelled(), "Cancelled");
            break guard;
        }
    };
    action()
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn cycle(_node: &Node) -> Result<()> {
    Ok(())
}

#[cfg(target_os = "linux")]
mod linux {
    use super::super::{digest, sessions, trees, Author, AUTHOR};
    use super::RECLAIM;
    use crate::Node;
    use anyhow::{ensure, Result};
    use serde::{Deserialize, Serialize};
    use serde_json::{json, Value};
    use std::{
        collections::BTreeSet,
        ffi::CString,
        fs,
        os::unix::ffi::OsStrExt,
        time::{Duration, SystemTime, UNIX_EPOCH},
    };
    use trees::chain::{
        chain_id, latest_chain, layer_record, scope_key, ChainRecord, LayerRecord,
        COMPACT_WARN_DEPTH, MAX_DELTA_LAYERS, SCOPE_LATEST,
    };

    const STATUS: &str = "joint.maintenance";
    const MIB: u64 = 1024 * 1024;

    fn setting(name: &str, default: u64) -> u64 {
        std::env::var(name)
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(default)
    }

    fn now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    }

    #[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
    #[serde(deny_unknown_fields)]
    struct ReclaimCandidate {
        layer: String,
        scope: String,
        chain: String,
        generation: u64,
        logical_root: String,
        replaced_layers: Vec<String>,
        marked_at: u64,
    }

    fn parse_marker(key: &str, raw: &Value) -> std::result::Result<ReclaimCandidate, &'static str> {
        let marker: ReclaimCandidate = serde_json::from_value(raw.clone()).map_err(|_| "parse")?;
        let valid = trees::chain::valid_hex64;
        if serde_json::to_value(&marker).ok().as_ref() != Some(raw)
            || marker.layer != key
            || !valid(&marker.layer)
            || !valid(&marker.scope)
            || !valid(&marker.chain)
            || !valid(&marker.logical_root)
            || marker.generation == 0
            || marker.marked_at == 0
            || marker.replaced_layers.is_empty()
            || marker.replaced_layers.len() > MAX_DELTA_LAYERS + 1
            || marker.chain != chain_id(&marker.scope, &marker.logical_root)
        {
            return Err("binding");
        }
        let mut seen = BTreeSet::new();
        for layer in &marker.replaced_layers {
            if !valid(layer) || !seen.insert(layer.as_str()) {
                return Err("layers");
            }
        }
        if !seen.contains(marker.layer.as_str()) {
            return Err("candidate");
        }
        Ok(marker)
    }

    fn reclaim(node: &Node) -> Value {
        let markers = match node.list(RECLAIM) {
            Ok(markers) => markers,
            Err(error) => {
                return json!({"status":"deferred","reason":format!("records:{error:#}"),"removed_layers":0})
            }
        };
        if markers.is_empty() {
            return json!({"status":"idle","candidates":0,"removed_layers":0});
        }
        let mut parsed = Vec::new();
        for (key, raw) in &markers {
            match parse_marker(key, raw) {
                Ok(marker) => parsed.push(marker),
                Err(reason) => {
                    return json!({
                        "status": "deferred",
                        "reason": format!("abnormal_marker:{reason}"),
                        "candidates": markers.len(),
                        "removed_layers": 0,
                    });
                }
            }
        }
        let scopes: BTreeSet<&str> = parsed.iter().map(|marker| marker.scope.as_str()).collect();
        for scope in &scopes {
            if node.joint_scope(scope).try_write().is_none() {
                return json!({"status":"deferred","reason":"scope_busy","removed_layers":0});
            }
        }
        let batch = setting("WORKSPACE_JOINT_RECLAIM_BATCH", 4).max(1);
        // No SQLite-only deletion. Exclusive startup recovery claims these
        // markers, verifies the kernel mount view (including the broker
        // namespace) and all authoritative references, then reclaims through
        // a strict chain-owned entry using the same write boundary.
        json!({
            "status": "deferred",
            "reason": "deferred_until_startup_verified_reclaim",
            "candidates": markers.len(),
            "batch": batch,
            "removed_layers": 0,
        })
    }

    fn mark_replaced(node: &Node, new: &ChainRecord, old: &ChainRecord) -> Result<Vec<String>> {
        let keep: BTreeSet<&str> = new.layers.iter().map(String::as_str).collect();
        let mut marked = Vec::new();
        for layer in &old.layers {
            if keep.contains(layer.as_str()) {
                continue;
            }
            let marker = ReclaimCandidate {
                layer: layer.clone(),
                scope: old.scope_key.clone(),
                chain: old.id.clone(),
                generation: old.generation,
                logical_root: old.logical_root.clone(),
                replaced_layers: old.layers.clone(),
                marked_at: now(),
            };
            if let Some(existing) = node.get(RECLAIM, layer)? {
                let same = serde_json::from_value::<ReclaimCandidate>(existing)
                    .ok()
                    .is_some_and(|previous| {
                        previous.layer == marker.layer
                            && previous.scope == marker.scope
                            && previous.chain == marker.chain
                            && previous.logical_root == marker.logical_root
                    });
                ensure!(same, "Conflicting reclaim marker");
                continue;
            }
            node.put(RECLAIM, layer, &serde_json::to_value(&marker)?)?;
            marked.push(layer.clone());
        }
        Ok(marked)
    }

    pub(super) struct Peak {
        pub(super) bytes: u64,
        pub(super) files: u64,
        pub(super) dirs: u64,
    }

    fn estimate_peak(
        chain: &ChainRecord,
        records: &[LayerRecord],
        inventory: &trees::Inventory,
    ) -> Peak {
        let bytes = records.iter().fold(chain.base_bytes, |total, record| {
            total.saturating_add(record.bytes_written)
        });
        let mut dirs = BTreeSet::new();
        for key in inventory.keys() {
            for (pos, _) in key.match_indices('/') {
                dirs.insert(&key[..pos]);
            }
        }
        Peak {
            bytes,
            files: inventory.len() as u64,
            dirs: dirs.len() as u64,
        }
    }

    pub(super) fn check_headroom(
        available_bytes: u64,
        available_inodes: Option<u64>,
        peak: &Peak,
        min_free_bytes: u64,
        min_free_inodes: u64,
    ) -> std::result::Result<(), String> {
        let need_bytes = peak.bytes.saturating_mul(2).saturating_add(min_free_bytes);
        if available_bytes < need_bytes {
            return Err(format!("insufficient_space:{available_bytes}<{need_bytes}"));
        }
        if let Some(free) = available_inodes {
            let need_inodes = peak
                .files
                .saturating_add(peak.dirs)
                .saturating_add(1)
                .saturating_mul(2)
                .saturating_add(min_free_inodes);
            if free < need_inodes {
                return Err(format!("insufficient_inodes:{free}<{need_inodes}"));
            }
        }
        Ok(())
    }

    fn filesystem(node: &Node) -> Result<(u64, Option<u64>)> {
        let path = CString::new(node.root.as_os_str().as_bytes())?;
        let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: path is NUL terminated and statvfs initializes on success.
        let stats = unsafe {
            if libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) != 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            stats.assume_init()
        };
        #[allow(clippy::unnecessary_cast)]
        let inodes = (stats.f_files > 0).then_some(stats.f_favail as u64);
        Ok((fs2::available_space(&node.root)?, inodes))
    }

    fn cpu_sample() -> Option<(u64, u64, u64)> {
        let file = fs::read_to_string("/proc/stat").ok()?;
        let row: Vec<u64> = file
            .lines()
            .next()?
            .split_whitespace()
            .skip(1)
            .take(8)
            .filter_map(|value| value.parse().ok())
            .collect();
        (row.len() >= 5).then(|| (row.iter().sum(), row[3], row[4]))
    }

    fn idle(node: &Node) -> std::result::Result<(), String> {
        if !node.jobs.lock().is_empty() {
            return Err("active_operations".into());
        }
        if !node.checks.active.lock().keys.is_empty() {
            return Err("active_checks".into());
        }
        let Some(first) = cpu_sample() else {
            return Err("cpu_unavailable".into());
        };
        std::thread::sleep(Duration::from_millis(80));
        let Some(second) = cpu_sample() else {
            return Err("cpu_unavailable".into());
        };
        let total = second.0.saturating_sub(first.0);
        if total == 0 {
            return Err("cpu_unknown".into());
        }
        let wait = second.2.saturating_sub(first.2);
        let idle = second.1.saturating_sub(first.1).saturating_add(wait);
        let busy = total.saturating_sub(idle);
        let max_cpu = setting("WORKSPACE_JOINT_MAINTENANCE_MAX_CPU_PERCENT", 85) as u128;
        let max_io = setting("WORKSPACE_JOINT_MAINTENANCE_MAX_IO_PERCENT", 65) as u128;
        if u128::from(busy) * 100 > u128::from(total) * max_cpu {
            return Err("cpu_busy".into());
        }
        if u128::from(wait) * 100 > u128::from(total) * max_io {
            return Err("io_busy".into());
        }
        Ok(())
    }

    fn eligible_author(
        node: &Node,
        scope: &str,
        chain: &ChainRecord,
    ) -> Result<Option<(Author, Value)>> {
        for (key, raw) in node.list(AUTHOR)? {
            let Ok(author) = serde_json::from_value::<Author>(raw.clone()) else {
                continue;
            };
            if author.id != key
                || !author.participating
                || author.open
                || author.document.is_some()
                || author.base != chain.logical_root
                || scope_key(&author) != scope
                || serde_json::to_value(&author).ok().as_ref() != Some(&raw)
            {
                continue;
            }
            return Ok(Some((author, raw)));
        }
        Ok(None)
    }

    enum Attempt {
        Compacted(Value),
        Deferred(String),
        // Stop scanning scopes for this cycle: a global busy/resource limit,
        // or a compaction that already ran and must not repeat this round.
        Stopped(String),
        NotEligible,
    }

    fn try_compact_scope(node: &Node, scope: &str) -> Attempt {
        let chain = match latest_chain(node, scope) {
            Ok(Some(chain)) => chain,
            Ok(None) => return Attempt::NotEligible,
            Err(error) => return Attempt::Deferred(format!("latest_chain:{error:#}")),
        };
        if chain.layers.len().saturating_sub(1) < COMPACT_WARN_DEPTH {
            return Attempt::NotEligible;
        }
        if chain.scope_key != scope
            || chain.layers.len() > MAX_DELTA_LAYERS + 1
            || chain.id != chain_id(scope, &chain.logical_root)
            || !trees::chain::valid_hex64(&chain.logical_root)
        {
            return Attempt::Deferred("invalid_chain".into());
        }
        let mut records = Vec::with_capacity(chain.layers.len());
        for id in &chain.layers {
            let record = match layer_record(node, id) {
                Ok(Some(record)) => record,
                Ok(None) => return Attempt::Deferred("missing_layer_record".into()),
                Err(error) => return Attempt::Deferred(format!("layer_record:{error:#}")),
            };
            if record.id != *id || record.scope_key != scope {
                return Attempt::Deferred("layer_scope_mismatch".into());
            }
            records.push(record);
        }
        if trees::chain::validate_lineage(&records).is_err() {
            return Attempt::Deferred("invalid_lineage".into());
        }
        let (author, author_raw) = match eligible_author(node, scope, &chain) {
            Ok(Some(pair)) => pair,
            Ok(None) => return Attempt::NotEligible,
            Err(error) => return Attempt::Deferred(format!("author_scan:{error:#}")),
        };
        let inventory = match sessions::by_hash(node, &chain.logical_root) {
            Ok(inventory) => inventory,
            Err(error) => return Attempt::Deferred(format!("target_anchor:{error:#}")),
        };
        if digest(&*inventory) != chain.logical_root {
            return Attempt::Deferred("target_root_mismatch".into());
        }
        if let Err(reason) = idle(node) {
            return Attempt::Stopped(reason);
        }
        let gate = node.joint_scope(scope);
        let Some(_scope) = gate.try_write() else {
            return Attempt::Deferred("scope_busy".into());
        };
        // Revalidate everything under the exclusive write gate; ordinary
        // publication/mount paths hold shared read locks only on XFS.
        let current = match latest_chain(node, scope) {
            Ok(Some(current)) if current == chain => current,
            Ok(_) => return Attempt::Deferred("latest_changed".into()),
            Err(error) => return Attempt::Deferred(format!("latest_chain:{error:#}")),
        };
        match node.get(AUTHOR, &author.id) {
            Ok(Some(raw)) if raw == author_raw => {}
            Ok(_) => return Attempt::Deferred("author_changed".into()),
            Err(error) => return Attempt::Deferred(format!("author_read:{error:#}")),
        }
        let peak = estimate_peak(&current, &records, &inventory);
        let (available_bytes, available_inodes) = match filesystem(node) {
            Ok(values) => values,
            Err(error) => return Attempt::Stopped(format!("statvfs:{error:#}")),
        };
        if let Err(reason) = check_headroom(
            available_bytes,
            available_inodes,
            &peak,
            setting("WORKSPACE_JOINT_COMPACT_MIN_FREE_MIB", 1024).saturating_mul(MIB),
            setting("WORKSPACE_JOINT_COMPACT_MIN_FREE_INODES", 4096),
        ) {
            return Attempt::Stopped(reason);
        }
        let started = std::time::Instant::now();
        let compacted =
            match trees::layers::compact_scope(node, &author, &inventory, &current.logical_root) {
                Ok(chain) => chain,
                Err(error) => return Attempt::Deferred(format!("compact:{error:#}")),
            };
        if compacted.id != current.id
            || compacted.scope_key != scope
            || compacted.logical_root != current.logical_root
            || compacted.layers.len() != 1
            || compacted.layers.len() >= current.layers.len()
        {
            return Attempt::Stopped("compaction_changed_binding".into());
        }
        if let Ok(paths) = trees::chain::chain_layers_paths(node, &compacted) {
            if paths.iter().any(|path| !path.is_dir()) {
                return Attempt::Stopped("compacted_tree_missing".into());
            }
        } else {
            return Attempt::Stopped("compacted_paths".into());
        }
        match node.get(AUTHOR, &author.id) {
            Ok(Some(raw)) if raw == author_raw => {}
            _ => return Attempt::Stopped("author_changed_during_compaction".into()),
        }
        match latest_chain(node, scope) {
            Ok(Some(latest)) if latest == compacted => {}
            _ => return Attempt::Stopped("latest_changed_during_compaction".into()),
        }
        let marked = match mark_replaced(node, &compacted, &current) {
            Ok(marked) => marked,
            Err(error) => return Attempt::Stopped(format!("mark:{error:#}")),
        };
        eprintln!(
            "workspace-phase joint_maintenance=compacted scope={} chain={} from_layers={} to_layers={} marked={} elapsed_ms={}",
            &scope[..12.min(scope.len())],
            &compacted.id[..12.min(compacted.id.len())],
            current.layers.len(),
            compacted.layers.len(),
            marked.len(),
            started.elapsed().as_millis()
        );
        Attempt::Compacted(json!({
            "scope": scope,
            "chain": compacted.id,
            "from_layers": current.layers.len(),
            "to_layers": compacted.layers.len(),
            "marked": marked,
            "elapsed_ms": started.elapsed().as_millis(),
            "peak_bytes": peak.bytes,
            "peak_files": peak.files,
            "peak_dirs": peak.dirs,
        }))
    }

    fn compact_once(node: &Node) -> Value {
        let scopes = match node.list(SCOPE_LATEST) {
            Ok(scopes) => scopes,
            Err(error) => {
                return json!({"status":"deferred","reason":format!("scope_scan:{error:#}")})
            }
        };
        let mut deferred: Option<(String, String)> = None;
        for (scope, _) in scopes {
            match try_compact_scope(node, &scope) {
                Attempt::Compacted(report) => return json!({"status":"compacted","result":report}),
                Attempt::Deferred(reason) => {
                    if deferred.is_none() {
                        deferred = Some((scope, reason));
                    }
                }
                Attempt::Stopped(reason) => {
                    return json!({"status":"deferred","scope":scope,"reason":reason})
                }
                Attempt::NotEligible => {}
            }
        }
        match deferred {
            Some((scope, reason)) => json!({"status":"deferred","scope":scope,"reason":reason}),
            None => json!({"status":"idle"}),
        }
    }

    pub(super) fn run(node: &Node) -> Result<()> {
        if node.strategy != "xfs_reflink" {
            return Ok(());
        }
        let gate = node.lock("joint.maintenance");
        let Some(_guard) = gate.try_lock() else {
            return Ok(());
        };
        let reclaim = reclaim(node);
        let compaction = compact_once(node);
        let mut status = node
            .get(STATUS, "status")?
            .filter(|value| value.is_object())
            .unwrap_or_else(|| json!({}));
        status["last_run_at"] = json!(now());
        status["last_reclaim"] = reclaim;
        status["last_compaction"] = compaction;
        node.put(STATUS, "status", &status)?;
        Ok(())
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn cycle(node: &Node) -> Result<()> {
    linux::run(node)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::super::{trees, Author};
    use super::{with_scope_read, RECLAIM};
    use crate::{Node, Settings};
    use anyhow::{Context, Result};
    use serde_json::json;
    use std::{
        fs,
        sync::{atomic::AtomicBool, mpsc, Arc},
    };
    use trees::chain::{latest_chain, scope_key, ChainRecord};

    fn setup() -> Result<Option<(tempfile::TempDir, Node)>> {
        let Some(root) = std::env::var_os("TEST_XFS_ROOT") else {
            return Ok(None);
        };
        let dir = tempfile::tempdir_in(root)?;
        let node = Node::open(Settings::testing(dir.path().to_owned(), "xfs_reflink"))?;
        Ok(Some((dir, node)))
    }

    fn inventory(node: &Node, task: &str, rows: &[(&str, &str)]) -> Result<trees::Inventory> {
        let mut out = trees::Inventory::new();
        for (key, text) in rows {
            let blob = trees::seal(node, task, &Some((text.as_bytes().to_vec(), false)))?
                .context("empty blob")?;
            out.insert((*key).to_owned(), blob);
        }
        Ok(out)
    }

    fn publish(node: &Node, author: &Author, rows: &[(&str, &str)]) -> Result<ChainRecord> {
        let inv = inventory(node, &author.id, rows)?;
        let root = super::super::digest(&inv);
        trees::chain::publish_chain(node, author, &inv, &root)
    }

    fn eligible(node: &Node, author: &mut Author, root: &str) -> Result<()> {
        author.base = root.to_owned();
        author.participating = true;
        author.open = false;
        author.save(node)?;
        Ok(())
    }

    fn latest(node: &Node, scope: &str) -> Result<Option<ChainRecord>> {
        latest_chain(node, scope)
    }

    fn three_deltas(node: &Node, author: &Author) -> Result<ChainRecord> {
        let rows = |value: &str| -> Vec<(String, String)> {
            vec![
                ("shop/keep.txt".into(), "keep".into()),
                ("shop/a.txt".into(), value.into()),
            ]
        };
        let first = rows("a0");
        let first: Vec<(&str, &str)> = first
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let mut chain = publish(node, author, &first)?;
        for value in ["a1", "a2", "a3"] {
            let rows = rows(value);
            let rows: Vec<(&str, &str)> =
                rows.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            chain = publish(node, author, &rows)?;
        }
        Ok(chain)
    }

    #[test]
    fn maintenance_compacts_after_three_deltas_and_only_marks_old_layers() -> Result<()> {
        let Some((_dir, node)) = setup()? else {
            return Ok(());
        };
        let mut a = Author {
            id: "t0".into(),
            workspace: "ws".into(),
            ..Default::default()
        };
        let chain = three_deltas(&node, &a)?;
        assert_eq!(chain.layers.len(), 4);
        let scope = scope_key(&a);
        eligible(&node, &mut a, &chain.logical_root)?;

        crate::storage::gc(&node)?;
        let compacted = latest(&node, &scope)?.context("latest")?;
        assert_eq!(compacted.generation, chain.generation + 1);
        assert_eq!(compacted.layers.len(), 1);
        let record = trees::chain::layer_record(&node, &compacted.layers[0])?.context("record")?;
        assert_eq!(record.kind, "base");
        assert_eq!(record.rebuild_reason.as_deref(), Some("compaction"));
        for layer in &chain.layers {
            assert!(node.get(RECLAIM, layer)?.is_some());
            assert!(node.root.join("node/layers").join(layer).is_dir());
        }

        // No SQLite-only deletion: markers and old layers stay until a strict
        // kernel-mount-aware reclaimer is wired in.
        crate::storage::gc(&node)?;
        for layer in &chain.layers {
            assert!(node.root.join("node/layers").join(layer).is_dir());
        }
        let status = node.get("joint.maintenance", "status")?.context("status")?;
        assert_eq!(status["last_reclaim"]["status"], json!("deferred"));
        assert_eq!(status["last_reclaim"]["removed_layers"], json!(0));
        Ok(())
    }

    #[test]
    fn maintenance_skips_corrupt_scope_and_compacts_later_healthy_scope() -> Result<()> {
        let Some((_dir, node)) = setup()? else {
            return Ok(());
        };
        let mut a = Author {
            id: "t0".into(),
            workspace: "ws-a".into(),
            ..Default::default()
        };
        let mut b = Author {
            id: "t1".into(),
            workspace: "ws-b".into(),
            ..Default::default()
        };
        let chain_a = three_deltas(&node, &a)?;
        let chain_b = three_deltas(&node, &b)?;
        eligible(&node, &mut a, &chain_a.logical_root)?;
        eligible(&node, &mut b, &chain_b.logical_root)?;
        let scopes = node.list(trees::chain::SCOPE_LATEST)?;
        assert_eq!(scopes.len(), 2);
        let bad_scope = scopes[0].0.clone();
        let healthy_scope = scopes[1].0.clone();
        let bad_chain = latest(&node, &bad_scope)?.context("bad chain")?;
        let healthy_chain = latest(&node, &healthy_scope)?.context("healthy chain")?;
        assert_eq!(healthy_chain.layers.len(), 4);
        node.put(
            trees::chain::CHAINS,
            &bad_chain.id,
            &json!({"corrupt": true}),
        )?;

        crate::storage::gc(&node)?;

        assert_eq!(
            latest(&node, &healthy_scope)?
                .context("healthy latest")?
                .layers
                .len(),
            1
        );
        assert!(latest(&node, &bad_scope).is_err());
        let markers = node.list(RECLAIM)?;
        assert_eq!(markers.len(), healthy_chain.layers.len());
        assert!(markers
            .iter()
            .all(|(layer, _)| healthy_chain.layers.contains(layer)));
        let status = node.get("joint.maintenance", "status")?.context("status")?;
        assert_eq!(status["last_compaction"]["status"], json!("compacted"));
        assert_eq!(
            status["last_compaction"]["result"]["scope"],
            json!(&healthy_scope)
        );
        Ok(())
    }

    #[test]
    fn maintenance_waits_for_three_deltas_and_a_stable_matching_author() -> Result<()> {
        let Some((_dir, node)) = setup()? else {
            return Ok(());
        };
        let a = Author {
            id: "t0".into(),
            workspace: "ws".into(),
            ..Default::default()
        };
        let rows = |value: &str| -> Vec<(String, String)> {
            vec![
                ("shop/keep.txt".into(), "keep".into()),
                ("shop/a.txt".into(), value.into()),
            ]
        };
        let first = rows("a0");
        let first: Vec<(&str, &str)> = first
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let mut chain = publish(&node, &a, &first)?;
        for value in ["a1", "a2"] {
            let rows = rows(value);
            let rows: Vec<(&str, &str)> =
                rows.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            chain = publish(&node, &a, &rows)?;
        }
        let scope = scope_key(&a);
        let mut author = a.clone();
        eligible(&node, &mut author, &chain.logical_root)?;
        crate::storage::gc(&node)?;
        assert_eq!(
            latest(&node, &scope)?.context("latest")?.layers,
            chain.layers
        );
        assert!(node.list(RECLAIM)?.is_empty());

        let rows = rows("a3");
        let rows: Vec<(&str, &str)> = rows.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let chain = publish(&node, &a, &rows)?;
        assert_eq!(chain.layers.len(), 4);
        // Author still points at the previous root.
        crate::storage::gc(&node)?;
        assert_eq!(
            latest(&node, &scope)?.context("latest")?.layers,
            chain.layers
        );
        assert!(node.list(RECLAIM)?.is_empty());

        // Open writer is not stable.
        let mut open = a.clone();
        open.id = "t1".into();
        open.base = chain.logical_root.clone();
        open.participating = true;
        open.open = true;
        open.save(&node)?;
        crate::storage::gc(&node)?;
        assert_eq!(
            latest(&node, &scope)?.context("latest")?.layers,
            chain.layers
        );

        eligible(&node, &mut author, &chain.logical_root)?;
        crate::storage::gc(&node)?;
        assert_eq!(latest(&node, &scope)?.context("latest")?.layers.len(), 1);
        assert_eq!(node.list(RECLAIM)?.len(), chain.layers.len());
        Ok(())
    }

    #[test]
    fn maintenance_uses_same_scope_gate_as_publication_and_defers_when_busy() -> Result<()> {
        let Some((_dir, node)) = setup()? else {
            return Ok(());
        };
        let mut a = Author {
            id: "t0".into(),
            workspace: "ws".into(),
            ..Default::default()
        };
        let chain = three_deltas(&node, &a)?;
        let scope = scope_key(&a);
        eligible(&node, &mut a, &chain.logical_root)?;

        // Active API operation blocks the idle gate.
        let (events, _receiver) = tokio::sync::watch::channel(json!({"status":"ACTIVE"}));
        let job = Arc::new(crate::state::Job {
            cancel: AtomicBool::new(false),
            events,
        });
        node.jobs.lock().insert("active".into(), job);
        crate::storage::gc(&node)?;
        assert_eq!(
            latest(&node, &scope)?.context("latest")?.layers,
            chain.layers
        );
        node.jobs.lock().remove("active");

        // A real publication path (with_scope_read, also used by joint::mod)
        // shares the read gate; maintenance needs the exclusive write gate.
        let rows = [("shop/keep.txt", "keep"), ("shop/a.txt", "a4")];
        let new_inv = inventory(&node, &a.id, &rows)?;
        let new_root = super::super::digest(&new_inv);
        let node_pub = node.clone();
        let scope_pub = scope.clone();
        let author_pub = a.clone();
        let root_pub = new_root.clone();
        let (ready_tx, ready_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel();
        let handle = std::thread::spawn(move || -> Result<()> {
            with_scope_read(&node_pub, &scope_pub, || {
                ready_tx.send(()).ok();
                go_rx.recv().ok();
                let published =
                    trees::chain::publish_chain(&node_pub, &author_pub, &new_inv, &root_pub)?;
                drop(published);
                Ok(())
            })
        });
        ready_rx.recv().ok();
        crate::storage::gc(&node)?;
        assert_eq!(
            latest(&node, &scope)?.context("latest")?.layers,
            chain.layers
        );
        assert!(node.list(RECLAIM)?.is_empty());
        go_tx.send(()).ok();
        handle.join().expect("publisher thread")?;

        // Two readers on the same scope must coexist; the write gate must fail
        // while either is held.
        let gate = node.joint_scope(&scope);
        let first = gate.try_read().expect("first reader");
        let second = gate.try_read().expect("second reader runs in parallel");
        assert!(gate.try_write().is_none());
        drop((first, second));
        assert!(gate.try_write().is_some());
        let published = latest(&node, &scope)?.context("latest")?;
        assert_eq!(published.logical_root, new_root);
        assert_eq!(published.layers.len(), chain.layers.len() + 1);
        eligible(&node, &mut a, &new_root)?;
        crate::storage::gc(&node)?;
        let compacted = latest(&node, &scope)?.context("latest")?;
        assert_eq!(compacted.logical_root, new_root);
        assert_eq!(compacted.layers.len(), 1);
        Ok(())
    }

    #[test]
    fn maintenance_defers_on_abnormal_markers_and_rejects_low_headroom() -> Result<()> {
        let Some((_dir, node)) = setup()? else {
            return Ok(());
        };
        let mut a = Author {
            id: "t0".into(),
            workspace: "ws".into(),
            ..Default::default()
        };
        let chain = three_deltas(&node, &a)?;
        let scope = scope_key(&a);
        eligible(&node, &mut a, &chain.logical_root)?;
        crate::storage::gc(&node)?;
        let layer = chain.layers[0].clone();
        let original = node.get(RECLAIM, &layer)?.context("marker")?;
        node.put(RECLAIM, &layer, &json!({"layer": layer}))?;
        crate::storage::gc(&node)?;
        let status = node.get("joint.maintenance", "status")?.context("status")?;
        assert!(status["last_reclaim"]["reason"]
            .as_str()
            .is_some_and(|reason| reason.starts_with("abnormal_marker:")));
        assert!(node.root.join("node/layers").join(&layer).is_dir());
        node.put(RECLAIM, &layer, &original)?;

        let unknown = "f".repeat(64);
        let unknown_dir = node.root.join("node/layers").join(&unknown);
        fs::create_dir_all(&unknown_dir)?;
        fs::write(unknown_dir.join("keep"), b"unknown")?;
        crate::storage::gc(&node)?;
        assert!(unknown_dir.join("keep").is_file());

        let peak = super::linux::Peak {
            bytes: 1000,
            files: 10,
            dirs: 3,
        };
        assert!(super::linux::check_headroom(5000, Some(100), &peak, 1000, 10).is_ok());
        assert!(super::linux::check_headroom(2999, Some(100), &peak, 1000, 10).is_err());
        assert!(super::linux::check_headroom(5000, Some(20), &peak, 1000, 10).is_err());
        assert_eq!(latest(&node, &scope)?.context("latest")?.layers.len(), 1);
        Ok(())
    }

    #[test]
    fn maintenance_is_noop_for_non_xfs_worktree() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let node = Node::open(Settings::testing(dir.path().to_owned(), "worktree"))?;
        crate::storage::gc(&node)?;
        assert!(node.get("joint.maintenance", "status")?.is_none());
        Ok(())
    }
}
