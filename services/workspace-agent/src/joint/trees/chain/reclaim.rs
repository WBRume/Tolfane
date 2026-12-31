//! Bounded, startup-only physical reclamation of layers that were actually
//! replaced by compaction. Node::open holds the exclusive owner lock and
//! storage::init has already recovered overlay views and repository routes
//! before this module runs. It never scans `node/layers`: only strictly parsed
//! `joint.reclaim` markers are considered, and any uncertain kernel mount,
//! pending journal, bad record or live reference defers without deleting.
use super::*;
use crate::joint::Author;
use crate::storage::seal;
use crate::Node;
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs,
    io::{Read, Write},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{FileTypeExt, MetadataExt},
        io::AsRawFd,
        net::UnixStream,
    },
    path::{Path, PathBuf},
    time::Duration,
};
use workspace_core::child;

const RECLAIM: &str = "joint.reclaim";
const JOURNAL: &str = "joint.reclaim_journal";
const STATUS_NS: &str = "joint.reclaim_status";
const DEFAULT_BATCH: u64 = 4;
const MAX_BATCH: u64 = 16;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Marker {
    layer: String,
    scope: String,
    chain: String,
    generation: u64,
    logical_root: String,
    replaced_layers: Vec<String>,
    marked_at: u64,
}

fn parse_marker(key: &str, raw: &Value) -> Result<Marker> {
    let marker: Marker = serde_json::from_value(raw.clone()).context("marker parse")?;
    ensure!(
        serde_json::to_value(&marker).ok().as_ref() == Some(raw),
        "marker fields"
    );
    let valid = valid_hex64;
    ensure!(
        marker.layer == key
            && valid(&marker.layer)
            && valid(&marker.scope)
            && valid(&marker.chain)
            && valid(&marker.logical_root)
            && marker.generation > 0
            && marker.marked_at > 0
            && !marker.replaced_layers.is_empty()
            && marker.replaced_layers.len() <= MAX_DELTA_LAYERS + 1
            && marker.chain == chain_id(&marker.scope, &marker.logical_root),
        "marker binding"
    );
    let mut seen = BTreeSet::new();
    for layer in &marker.replaced_layers {
        ensure!(valid(layer) && seen.insert(layer.as_str()), "marker layers");
    }
    ensure!(seen.contains(marker.layer.as_str()), "marker candidate");
    Ok(marker)
}

fn parse_record(id: &str, raw: &Value) -> Result<LayerRecord> {
    let record: LayerRecord = serde_json::from_value(raw.clone()).context("layer parse")?;
    ensure!(
        serde_json::to_value(&record)? == *raw,
        "layer descriptor fields"
    );
    ensure!(
        record.id == id
            && valid_hex64(id)
            && valid_hex64(&record.scope_key)
            && valid_hex64(&record.logical_root)
            && valid_hex64(&record.seal),
        "layer descriptor binding"
    );
    if record.kind == "base" {
        ensure!(record.parent_root.is_empty(), "base parent");
        ensure!(
            record.id
                == digest(&(
                    "base-v1",
                    record.scope_key.as_str(),
                    record.logical_root.as_str()
                )),
            "base identity"
        );
    } else {
        ensure!(record.kind == "delta", "layer kind");
        ensure!(valid_hex64(&record.parent_root), "delta parent");
    }
    Ok(record)
}

fn parse_chain(key: &str, raw: &Value) -> Result<ChainRecord> {
    let chain: ChainRecord = serde_json::from_value(raw.clone()).context("chain parse")?;
    ensure!(serde_json::to_value(&chain)? == *raw, "chain record fields");
    ensure!(
        chain.id == key
            && valid_hex64(key)
            && valid_hex64(&chain.scope_key)
            && valid_hex64(&chain.logical_root)
            && chain.id == chain_id(&chain.scope_key, &chain.logical_root)
            && chain.generation > 0,
        "chain binding"
    );
    ensure!(
        !chain.layers.is_empty() && chain.layers.len() <= MAX_LOWERS,
        "chain length"
    );
    let mut seen = BTreeSet::new();
    for layer in &chain.layers {
        ensure!(
            valid_hex64(layer) && seen.insert(layer.as_str()),
            "chain layers"
        );
    }
    Ok(chain)
}

fn read_chain_records(node: &Node, chain: &ChainRecord) -> Result<Vec<LayerRecord>> {
    let mut out = Vec::with_capacity(chain.layers.len());
    for id in &chain.layers {
        let raw = node.get(LAYER_META, id)?.context("missing layer record")?;
        let record = parse_record(id, &raw)?;
        ensure!(record.scope_key == chain.scope_key, "layer scope");
        let seal_raw = node.get(LAYER_SEAL, id)?.context("missing layer seal")?;
        ensure!(
            seal_raw.as_str() == Some(record.seal.as_str()),
            "layer seal record"
        );
        out.push(record);
    }
    Ok(out)
}

fn validate_chain_records(chain: &ChainRecord, records: &[LayerRecord]) -> Result<()> {
    ensure!(records.len() == chain.layers.len(), "layer count");
    validate_lineage(records)?;
    ensure!(
        records.first().map(|r| r.logical_root.as_str()) == Some(chain.logical_root.as_str()),
        "chain top root"
    );
    for (index, (id, record)) in chain.layers.iter().zip(records).enumerate() {
        ensure!(
            record.id == *id && record.scope_key == chain.scope_key,
            "layer ownership"
        );
        if record.kind == "base" {
            ensure!(index + 1 == records.len(), "base position");
        } else {
            ensure!(index + 1 < records.len(), "delta position");
            ensure!(
                record.parent_root == records[index + 1].logical_root,
                "lineage parent"
            );
            let prev_chain = chain_id(&chain.scope_key, &record.parent_root);
            let expect = digest(&(
                "delta-v1",
                chain.scope_key.as_str(),
                record.logical_root.as_str(),
                prev_chain.as_str(),
                &chain.layers[index + 1..],
            ));
            ensure!(record.id == expect, "delta identity");
        }
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Pin {
    layer: String,
    path: String,
    kind: String,
    holder: String,
    created_at: i64,
}

fn parse_pin(key: &str, raw: &Value) -> Result<Pin> {
    let pin: Pin = serde_json::from_value(raw.clone()).context("pin parse")?;
    ensure!(serde_json::to_value(&pin)? == *raw, "pin fields");
    ensure!(
        valid_hex64(&pin.layer)
            && pin.path == format!("node/layers/{}/tree", pin.layer)
            && pin.created_at > 0
            && !pin.kind.is_empty()
            && !pin.holder.is_empty()
            && key == super::pin_key(&pin.layer, &pin.kind, &pin.holder),
        "pin binding"
    );
    Ok(pin)
}

#[derive(Clone, Debug)]
struct LayerIdentity {
    parent_dev: u64,
    parent_ino: u64,
    tree_dev: u64,
    tree_ino: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Journal {
    marker: Marker,
    descriptor: LayerRecord,
    seal: String,
    phase: String,
    parent_dev: u64,
    parent_ino: u64,
    tree_dev: u64,
    tree_ino: u64,
}

fn parse_journal(key: &str, raw: &Value) -> Result<Journal> {
    let journal: Journal = serde_json::from_value(raw.clone()).context("journal parse")?;
    ensure!(serde_json::to_value(&journal)? == *raw, "journal fields");
    ensure!(
        (1..=MAX_DELTA_LAYERS + 1).contains(&journal.marker.replaced_layers.len()),
        "journal marker"
    );
    let marker_raw = serde_json::to_value(&journal.marker)?;
    let marker = parse_marker(key, &marker_raw)?;
    ensure!(marker == journal.marker, "journal marker");
    ensure!(
        journal.descriptor.id == key && journal.seal == journal.descriptor.seal,
        "journal descriptor"
    );
    let descriptor_raw = serde_json::to_value(&journal.descriptor)?;
    ensure!(
        parse_record(key, &descriptor_raw)? == journal.descriptor,
        "journal descriptor"
    );
    ensure!(
        matches!(journal.phase.as_str(), "prepared" | "deleting" | "cleanup")
            && journal.parent_dev != 0
            && journal.parent_ino != 0
            && journal.tree_dev != 0
            && journal.tree_ino != 0,
        "journal phase"
    );
    Ok(journal)
}

fn setting(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

struct Registry {
    chains: BTreeMap<String, ChainRecord>,
    live_ids: BTreeSet<String>,
    live_layers: BTreeSet<String>,
    pinned_layers: BTreeSet<String>,
    latest: BTreeMap<String, ChainRecord>,
}

fn pending_records(node: &Node) -> Result<()> {
    ensure!(node.list("joint.reserved")?.is_empty(), "pending_launch");
    ensure!(node.list("joint.session")?.is_empty(), "pending_session");
    for (_, route) in node.list("repos")? {
        ensure!(
            route.is_object() && route["current"].is_string(),
            "bad_repo_route"
        );
        ensure!(
            route["discard"].is_null()
                && route["archiving"].is_null()
                && route["retired"].is_null(),
            "pending_recovery"
        );
    }
    let pending_ops: i64 = node.db.lock().query_row(
        "SELECT COUNT(*) FROM operations WHERE json_extract(body,'$.status') IN ('ACTIVE','PENDING')",
        [],
        |row| row.get(0),
    )?;
    ensure!(pending_ops == 0, "pending_operations");
    let pending_verify: i64 = node.db.lock().query_row(
        "SELECT COUNT(*) FROM state WHERE ns LIKE 'joint.verification.pending.%'",
        [],
        |row| row.get(0),
    )?;
    ensure!(pending_verify == 0, "pending_verification");
    Ok(())
}

fn build_registry(node: &Node) -> Result<Registry> {
    let views = node.list(VIEWS_NS)?;
    ensure!(views.is_empty(), "active_views:{}", views.len());
    pending_records(node)?;
    let mut latest = BTreeMap::new();
    let mut live_ids = BTreeSet::new();
    for (scope, raw) in node.list(SCOPE_LATEST)? {
        ensure!(valid_hex64(&scope), "scope latest key");
        let id = raw.as_str().context("scope latest value")?;
        ensure!(valid_hex64(id), "scope latest id");
        let raw_chain = node.get(CHAINS, id)?.context("lost scope latest chain")?;
        let chain = parse_chain(id, &raw_chain)?;
        ensure!(chain.scope_key == scope, "scope latest binding");
        latest.insert(scope, chain);
        live_ids.insert(id.to_owned());
    }
    let mut author_refs = Vec::new();
    for (key, raw) in node.list(AUTHORS_NS)? {
        let author: Author = serde_json::from_value(raw.clone()).context("author parse")?;
        ensure!(serde_json::to_value(&author)? == raw, "author fields");
        ensure!(author.id == key, "author key");
        let scope = scope_key(&author);
        ensure!(
            valid_hex64(&scope) && valid_hex64(&author.base),
            "author binding"
        );
        let id = chain_id(&scope, &author.base);
        author_refs.push((id.clone(), scope, author.base));
        live_ids.insert(id);
    }
    let mut chains = BTreeMap::new();
    for (key, raw) in node.list(CHAINS)? {
        let chain = parse_chain(&key, &raw)?;
        chains.insert(key, chain);
    }
    for (scope, chain) in &latest {
        ensure!(
            chains.get(&chain.id) == Some(chain) && chain.scope_key == *scope,
            "latest chain changed"
        );
    }
    for (id, scope, root) in &author_refs {
        let chain = chains.get(id).context("lost author chain")?;
        ensure!(
            chain.scope_key == *scope && chain.logical_root == *root,
            "author chain binding"
        );
    }
    let mut live_layers = BTreeSet::new();
    for id in &live_ids {
        let chain = chains.get(id).context("missing live chain")?;
        let records = read_chain_records(node, chain).context("live chain records")?;
        validate_chain_records(chain, &records).context("live chain lineage")?;
        live_layers.extend(chain.layers.iter().cloned());
    }
    let mut pinned_layers = BTreeSet::new();
    for (key, raw) in node.list(PINS)? {
        let pin = parse_pin(&key, &raw)?;
        pinned_layers.insert(pin.layer);
    }
    Ok(Registry {
        chains,
        live_ids,
        live_layers,
        pinned_layers,
        latest,
    })
}

fn layer_parent(node: &Node, id: &str) -> Result<PathBuf> {
    ensure!(valid_hex64(id), "layer id");
    child(&node.root, &format!("node/layers/{id}"))
}

fn lstat(path: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn walk_layer_tree(root: &Path, kind: &str, dev: u64) -> Result<()> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            ensure!(!meta.file_type().is_symlink(), "symlink in layer");
            ensure!(meta.dev() == dev, "layer cross-device");
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                ensure!(meta.nlink() == 1, "hardlink in layer");
            } else if meta.file_type().is_char_device() {
                ensure!(
                    kind == "delta" && meta.rdev() == 0,
                    "unexpected layer device"
                );
            } else {
                bail!("unexpected layer entry");
            }
        }
    }
    Ok(())
}

fn layer_layout(node: &Node, id: &str, kind: &str) -> Result<LayerIdentity> {
    let root_meta = fs::symlink_metadata(&node.root)?;
    ensure!(
        root_meta.is_dir() && !root_meta.file_type().is_symlink(),
        "invalid node root"
    );
    let root_dev = root_meta.dev();
    let layers = child(&node.root, "node/layers")?;
    let layers_meta = fs::symlink_metadata(&layers)?;
    ensure!(
        layers_meta.is_dir()
            && !layers_meta.file_type().is_symlink()
            && layers_meta.dev() == root_dev,
        "invalid layers root"
    );
    let parent = layer_parent(node, id)?;
    let parent_meta = fs::symlink_metadata(&parent)?;
    ensure!(
        parent_meta.is_dir()
            && !parent_meta.file_type().is_symlink()
            && parent_meta.dev() == root_dev,
        "invalid layer parent"
    );
    let mut names = Vec::new();
    for entry in fs::read_dir(&parent)? {
        names.push(entry?.file_name());
    }
    ensure!(
        names.len() == 1 && names[0] == "tree",
        "unexpected layer entries"
    );
    let tree = parent.join("tree");
    let tree_meta = fs::symlink_metadata(&tree)?;
    ensure!(
        tree_meta.is_dir() && !tree_meta.file_type().is_symlink() && tree_meta.dev() == root_dev,
        "invalid layer tree"
    );
    walk_layer_tree(&tree, kind, root_dev)?;
    Ok(LayerIdentity {
        parent_dev: parent_meta.dev(),
        parent_ino: parent_meta.ino(),
        tree_dev: tree_meta.dev(),
        tree_ino: tree_meta.ino(),
    })
}

fn verify_layer_seal(node: &Node, record: &LayerRecord) -> Result<()> {
    let parent = layer_parent(node, &record.id)?;
    match record.kind.as_str() {
        "base" => ensure!(
            seal::signature(node, &parent, &record.id)? == record.seal,
            "layer seal changed"
        ),
        "delta" => seal::verify_delta_seal(node, &parent, &record.id, &record.seal)?,
        _ => bail!("unknown layer kind"),
    }
    Ok(())
}

#[derive(Default)]
struct Caches {
    layers: BTreeMap<String, LayerIdentity>,
}

fn verify_layer_physical(
    node: &Node,
    record: &LayerRecord,
    cache: &mut Caches,
) -> Result<LayerIdentity> {
    if let Some(identity) = cache.layers.get(&record.id) {
        return Ok(identity.clone());
    }
    let identity = layer_layout(node, &record.id, &record.kind)?;
    verify_layer_seal(node, record)?;
    cache.layers.insert(record.id.clone(), identity.clone());
    Ok(identity)
}

fn validate_current(
    node: &Node,
    marker: &Marker,
    registry: &Registry,
    cache: &mut Caches,
) -> Result<ChainRecord> {
    let chain = registry
        .chains
        .get(&marker.chain)
        .context("missing superseding chain")?;
    ensure!(
        chain.scope_key == marker.scope
            && chain.logical_root == marker.logical_root
            && chain.generation > marker.generation,
        "chain generation binding"
    );
    ensure!(chain.layers.len() == 1, "superseding chain shape");
    let base_id = &chain.layers[0];
    ensure!(
        !marker.replaced_layers.contains(base_id)
            && *base_id
                == digest(&(
                    "base-v1",
                    marker.scope.as_str(),
                    marker.logical_root.as_str()
                )),
        "superseding base binding"
    );
    let raw = node
        .get(LAYER_META, base_id)?
        .context("missing compacted base record")?;
    let record = parse_record(base_id, &raw)?;
    ensure!(
        record.kind == "base"
            && record.scope_key == marker.scope
            && record.logical_root == marker.logical_root
            && record.rebuild_reason.as_deref() == Some("compaction"),
        "not a compaction base"
    );
    let seal_raw = node
        .get(LAYER_SEAL, base_id)?
        .context("missing compacted base seal")?;
    ensure!(
        seal_raw.as_str() == Some(record.seal.as_str()),
        "compacted base seal record"
    );
    let _ = verify_layer_physical(node, &record, cache)?;
    let latest = registry
        .latest
        .get(&marker.scope)
        .context("missing scope latest")?;
    ensure!(
        registry.chains.get(&latest.id) == Some(latest)
            && latest.scope_key == marker.scope
            && latest.generation >= chain.generation,
        "scope latest binding"
    );
    ensure!(
        !latest
            .layers
            .iter()
            .any(|layer| marker.replaced_layers.contains(layer)),
        "scope latest old layer"
    );
    Ok(chain.clone())
}

fn validate_old_chain(
    node: &Node,
    marker: &Marker,
    cache: &mut Caches,
) -> Result<(LayerRecord, LayerIdentity)> {
    let total = marker.replaced_layers.len();
    let candidate = marker
        .replaced_layers
        .iter()
        .position(|layer| layer == &marker.layer)
        .context("candidate not in old chain")?;
    let mut records: Vec<Option<LayerRecord>> = Vec::with_capacity(total);
    let mut identity = None;
    for (index, id) in marker.replaced_layers.iter().enumerate() {
        let meta = node.get(LAYER_META, id)?;
        let seal_raw = node.get(LAYER_SEAL, id)?;
        match (meta, seal_raw) {
            (Some(raw), Some(seal_raw)) => {
                let record = parse_record(id, &raw)?;
                ensure!(record.scope_key == marker.scope, "old layer scope");
                ensure!(
                    seal_raw.as_str() == Some(record.seal.as_str()),
                    "old layer seal record"
                );
                let ident = verify_layer_physical(node, &record, cache)?;
                if index == candidate {
                    identity = Some(ident);
                }
                records.push(Some(record));
            }
            (None, None) => {
                ensure!(index != candidate, "candidate record missing");
                let parent = layer_parent(node, id)?;
                ensure!(
                    lstat(&parent)?.is_none(),
                    "old sibling directory without record"
                );
                ensure!(
                    node.get(RECLAIM, id)?.is_none(),
                    "old sibling marker without record"
                );
                records.push(None);
            }
            _ => bail!("partial old layer records"),
        }
    }
    for (index, record) in records.iter().enumerate() {
        let Some(record) = record else { continue };
        if record.kind == "base" {
            ensure!(index + 1 == total, "old base position");
        } else {
            ensure!(index + 1 < total, "old delta position");
            let prev_chain = chain_id(&marker.scope, &record.parent_root);
            let expect = digest(&(
                "delta-v1",
                marker.scope.as_str(),
                record.logical_root.as_str(),
                prev_chain.as_str(),
                &marker.replaced_layers[index + 1..],
            ));
            ensure!(record.id == expect, "old delta identity");
        }
        if index == 0 {
            ensure!(record.logical_root == marker.logical_root, "old top root");
        }
    }
    for index in 0..total.saturating_sub(1) {
        if let (Some(up), Some(low)) = (&records[index], &records[index + 1]) {
            ensure!(
                up.kind == "delta" && up.parent_root == low.logical_root,
                "old layer lineage"
            );
        }
    }
    Ok((
        records[candidate].clone().context("candidate record")?,
        identity.context("candidate identity")?,
    ))
}

fn stale_chain_ids(registry: &Registry, marker: &Marker) -> Result<Vec<String>> {
    let mut stale = Vec::new();
    for (id, chain) in &registry.chains {
        if !chain.layers.contains(&marker.layer) {
            continue;
        }
        ensure!(!registry.live_ids.contains(id), "live chain reference");
        ensure!(
            chain.scope_key == marker.scope
                && chain
                    .layers
                    .iter()
                    .all(|layer| marker.replaced_layers.contains(layer)),
            "stale chain shared"
        );
        stale.push(id.clone());
    }
    Ok(stale)
}

enum Action {
    New {
        marker: Marker,
        record: LayerRecord,
        identity: LayerIdentity,
    },
    Resume {
        journal: Journal,
    },
}

fn plan_new(
    node: &Node,
    marker: &Marker,
    registry: &Registry,
    cache: &mut Caches,
) -> Result<Option<Action>> {
    if registry.live_layers.contains(&marker.layer)
        || registry.pinned_layers.contains(&marker.layer)
    {
        return Ok(None);
    }
    let _ = validate_current(node, marker, registry, cache)?;
    let (record, identity) = validate_old_chain(node, marker, cache)?;
    let _ = stale_chain_ids(registry, marker)?;
    Ok(Some(Action::New {
        marker: marker.clone(),
        record,
        identity,
    }))
}

fn check_partial_layer(node: &Node, journal: &Journal) -> Result<()> {
    let parent = layer_parent(node, &journal.marker.layer)?;
    let Some(parent_meta) = lstat(&parent)? else {
        return Ok(());
    };
    let root_meta = fs::symlink_metadata(&node.root)?;
    let root_dev = root_meta.dev();
    ensure!(
        parent_meta.is_dir()
            && !parent_meta.file_type().is_symlink()
            && parent_meta.dev() == root_dev
            && parent_meta.dev() == journal.parent_dev
            && parent_meta.ino() == journal.parent_ino,
        "resumed layer parent changed"
    );
    let mut has_tree = false;
    for entry in fs::read_dir(&parent)? {
        let entry = entry?;
        ensure!(entry.file_name() == "tree", "resumed layer entry");
        has_tree = true;
    }
    if !has_tree {
        return Ok(());
    }
    let tree = parent.join("tree");
    let tree_meta = fs::symlink_metadata(&tree)?;
    ensure!(
        tree_meta.is_dir()
            && !tree_meta.file_type().is_symlink()
            && tree_meta.dev() == root_dev
            && tree_meta.dev() == journal.tree_dev
            && tree_meta.ino() == journal.tree_ino,
        "resumed layer tree changed"
    );
    walk_layer_tree(&tree, &journal.descriptor.kind, root_dev)
}

fn plan_journal(
    node: &Node,
    journal: &Journal,
    registry: &Registry,
    cache: &mut Caches,
) -> Result<Action> {
    let marker = &journal.marker;
    ensure!(
        !registry.live_layers.contains(&marker.layer)
            && !registry.pinned_layers.contains(&marker.layer),
        "journal candidate referenced"
    );
    let _ = validate_current(node, marker, registry, cache)?;
    let _ = stale_chain_ids(registry, marker)?;
    let phase = journal.phase.as_str();
    let meta = node.get(LAYER_META, &marker.layer)?;
    let seal_raw = node.get(LAYER_SEAL, &marker.layer)?;
    let marker_raw = node.get(RECLAIM, &marker.layer)?;
    if phase == "prepared" || phase == "deleting" {
        ensure!(marker_raw.is_some(), "journal marker missing");
        let raw = meta.context("journal layer record missing")?;
        let record = parse_record(&marker.layer, &raw)?;
        ensure!(record == journal.descriptor, "journal descriptor changed");
        let seal_raw = seal_raw.context("journal layer seal missing")?;
        ensure!(
            seal_raw.as_str() == Some(journal.seal.as_str()),
            "journal layer seal changed"
        );
    } else {
        if let Some(raw) = meta {
            let record = parse_record(&marker.layer, &raw)?;
            ensure!(record == journal.descriptor, "journal descriptor changed");
        }
        if let Some(raw) = seal_raw {
            ensure!(
                raw.as_str() == Some(journal.seal.as_str()),
                "journal layer seal changed"
            );
        }
    }
    if let Some(raw) = marker_raw {
        let marker = parse_marker(&marker.layer, &raw)?;
        ensure!(marker == journal.marker, "journal marker changed");
    } else {
        ensure!(phase == "cleanup", "journal marker missing");
    }
    let parent = layer_parent(node, &marker.layer)?;
    match phase {
        "prepared" => {
            let identity = layer_layout(node, &marker.layer, &journal.descriptor.kind)?;
            ensure!(
                identity.parent_dev == journal.parent_dev
                    && identity.parent_ino == journal.parent_ino
                    && identity.tree_dev == journal.tree_dev
                    && identity.tree_ino == journal.tree_ino,
                "journal directory identity"
            );
            verify_layer_seal(node, &journal.descriptor)?;
        }
        "deleting" => check_partial_layer(node, journal)?,
        "cleanup" => ensure!(lstat(&parent)?.is_none(), "cleanup layer directory present"),
        _ => bail!("unknown journal phase"),
    }
    Ok(Action::Resume {
        journal: journal.clone(),
    })
}

fn put_journal(node: &Node, journal: &Journal) -> Result<()> {
    node.put(
        JOURNAL,
        &journal.marker.layer,
        &serde_json::to_value(journal)?,
    )
}

fn remove_layer_parent(node: &Node, journal: &Journal) -> Result<(usize, usize, u64)> {
    let parent = layer_parent(node, &journal.marker.layer)?;
    if lstat(&parent)?.is_none() {
        return Ok((0, 0, 0));
    }
    check_partial_layer(node, journal)?;
    let (files, dirs, bytes) = super::unlock_and_count(&parent)?;
    fs::remove_dir_all(&parent)?;
    ensure!(lstat(&parent)?.is_none(), "layer directory remained");
    Ok((files, dirs, bytes))
}

fn finish_cleanup(node: &Node, journal: &Journal, registry: &Registry) -> Result<()> {
    let marker = &journal.marker;
    let layer = &marker.layer;
    for (id, raw) in node.list(CHAINS)? {
        let chain = parse_chain(&id, &raw)?;
        if !chain.layers.contains(layer) {
            continue;
        }
        ensure!(!registry.live_ids.contains(&id), "live chain reference");
        ensure!(
            chain.scope_key == marker.scope
                && chain
                    .layers
                    .iter()
                    .all(|layer| marker.replaced_layers.contains(layer)),
            "stale chain shared"
        );
        node.delete(CHAINS, &id)?;
    }
    if let Some(raw) = node.get(LAYER_META, layer)? {
        let record = parse_record(layer, &raw)?;
        ensure!(record == journal.descriptor, "layer descriptor changed");
        node.delete(LAYER_META, layer)?;
    }
    if let Some(raw) = node.get(LAYER_SEAL, layer)? {
        ensure!(
            raw.as_str() == Some(journal.seal.as_str()),
            "layer seal changed"
        );
        node.delete(LAYER_SEAL, layer)?;
    }
    if let Some(raw) = node.get(RECLAIM, layer)? {
        let marker = parse_marker(layer, &raw)?;
        ensure!(marker == journal.marker, "reclaim marker changed");
        node.delete(RECLAIM, layer)?;
    }
    if let Some(raw) = node.get(JOURNAL, layer)? {
        let stored = parse_journal(layer, &raw)?;
        ensure!(
            stored.marker == journal.marker && stored.descriptor == journal.descriptor,
            "reclaim journal changed"
        );
        node.delete(JOURNAL, layer)?;
    }
    Ok(())
}

fn execute_new(
    node: &Node,
    marker: Marker,
    record: LayerRecord,
    identity: LayerIdentity,
    registry: &Registry,
) -> Result<(usize, usize, u64)> {
    let mut journal = Journal {
        marker,
        seal: record.seal.clone(),
        descriptor: record,
        phase: "prepared".into(),
        parent_dev: identity.parent_dev,
        parent_ino: identity.parent_ino,
        tree_dev: identity.tree_dev,
        tree_ino: identity.tree_ino,
    };
    put_journal(node, &journal)?;
    journal.phase = "deleting".into();
    put_journal(node, &journal)?;
    let stats = remove_layer_parent(node, &journal)?;
    journal.phase = "cleanup".into();
    put_journal(node, &journal)?;
    finish_cleanup(node, &journal, registry)?;
    Ok(stats)
}

fn execute_resume(
    node: &Node,
    mut journal: Journal,
    registry: &Registry,
) -> Result<(usize, usize, u64)> {
    match journal.phase.as_str() {
        "prepared" => {
            journal.phase = "deleting".into();
            put_journal(node, &journal)?;
            let stats = remove_layer_parent(node, &journal)?;
            journal.phase = "cleanup".into();
            put_journal(node, &journal)?;
            finish_cleanup(node, &journal, registry)?;
            Ok(stats)
        }
        "deleting" => {
            let stats = remove_layer_parent(node, &journal)?;
            journal.phase = "cleanup".into();
            put_journal(node, &journal)?;
            finish_cleanup(node, &journal, registry)?;
            Ok(stats)
        }
        "cleanup" => {
            finish_cleanup(node, &journal, registry)?;
            Ok((0, 0, 0))
        }
        _ => bail!("unknown journal phase"),
    }
}

fn decode_mount_path(raw: &str) -> Result<PathBuf> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' && index + 3 < bytes.len() {
            let digits = &bytes[index + 1..index + 4];
            if digits.iter().all(|b| (b'0'..=b'7').contains(b)) {
                let value = (digits[0] - b'0') * 64 + (digits[1] - b'0') * 8 + (digits[2] - b'0');
                out.push(value);
                index += 4;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    Ok(PathBuf::from(OsString::from_vec(out)))
}

fn escape_mount_path(path: &Path) -> String {
    let mut out = Vec::new();
    for &byte in path.as_os_str().as_bytes() {
        match byte {
            b' ' => out.extend_from_slice(b"\\040"),
            b'\t' => out.extend_from_slice(b"\\011"),
            b'\n' => out.extend_from_slice(b"\\012"),
            b'\\' => out.extend_from_slice(b"\\134"),
            _ => out.push(byte),
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

struct MountRow {
    fs_type: String,
    mount_point: PathBuf,
    raw: String,
}

fn parse_mountinfo(raw: &str) -> Result<Vec<MountRow>> {
    let mut rows = Vec::new();
    for line in raw.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let (left, right) = line.split_once(" - ").context("mountinfo separator")?;
        let left: Vec<_> = left.split_whitespace().collect();
        let right: Vec<_> = right.split_whitespace().collect();
        ensure!(left.len() >= 6 && right.len() >= 3, "mountinfo fields");
        let mount_point = decode_mount_path(left[4])?;
        ensure!(mount_point.is_absolute(), "mountinfo mount point");
        rows.push(MountRow {
            fs_type: right[0].to_owned(),
            mount_point,
            raw: line.to_owned(),
        });
    }
    ensure!(!rows.is_empty(), "mountinfo empty");
    Ok(rows)
}

fn check_mounts(node: &Node, raw: &str) -> Result<()> {
    let rows = parse_mountinfo(raw)?;
    let root = node.root.to_str().context("node root utf8")?;
    let escaped_root = escape_mount_path(&node.root);
    for row in rows {
        if row.mount_point == node.root {
            ensure!(row.fs_type == "xfs", "node root mount type");
            ensure!(
                !row.raw.contains(&format!("{escaped_root}/node/layers")),
                "node root layer bind"
            );
            continue;
        }
        ensure!(
            !row.mount_point.starts_with(&node.root),
            "unknown mount:{}",
            row.mount_point.display()
        );
        ensure!(
            !row.raw.contains("/node/layers/")
                && !row.raw.contains(&format!("{escaped_root}/node/layers")),
            "layer bind mount"
        );
        if row.fs_type == "overlay" {
            ensure!(
                !row.raw.contains(&escaped_root) && !row.raw.contains(root),
                "overlay mount references node"
            );
        }
    }
    Ok(())
}

const VIEW_PROBE: &str = "\"namespace\"\n";
const VIEW_TIMEOUT: Duration = Duration::from_secs(10);

fn mount_namespace(proc_root: &Path) -> Result<String> {
    let raw = fs::read_link(proc_root.join("self/ns/mnt"))?;
    let ns = raw.to_str().context("mount namespace identity")?;
    ensure!(
        ns.starts_with("mnt:[") && ns.ends_with(']') && ns.len() > 6,
        "mount namespace identity"
    );
    Ok(ns.to_owned())
}

fn peer_credentials(stream: &UnixStream) -> Result<libc::ucred> {
    let mut cred = std::mem::MaybeUninit::<libc::ucred>::uninit();
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: SO_PEERCRED initializes a ucred when it succeeds.
    let code = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            cred.as_mut_ptr().cast(),
            &mut len,
        )
    };
    if code == -1 {
        return Err(std::io::Error::last_os_error().into());
    }
    ensure!(
        len as usize == std::mem::size_of::<libc::ucred>(),
        "view broker credentials"
    );
    // SAFETY: getsockopt wrote a complete ucred.
    Ok(unsafe { cred.assume_init() })
}

fn broker_namespace(socket: &Path) -> Result<String> {
    let mut stream = UnixStream::connect(socket).context("view broker connect")?;
    stream.set_read_timeout(Some(VIEW_TIMEOUT))?;
    stream.set_write_timeout(Some(VIEW_TIMEOUT))?;
    let cred = peer_credentials(&stream)?;
    let uid = unsafe { libc::getuid() };
    ensure!(cred.pid > 0, "view broker pid");
    ensure!(cred.uid == uid, "view broker uid");
    stream.write_all(VIEW_PROBE.as_bytes())?;
    let mut reply = String::new();
    stream.take(1024).read_to_string(&mut reply)?;
    let rest = reply
        .strip_prefix("namespace ")
        .context("view broker namespace proof")?;
    let (pid, ns) = rest
        .split_once(' ')
        .context("view broker namespace proof")?;
    let pid: libc::pid_t = pid.parse().context("view broker namespace proof")?;
    ensure!(pid == cred.pid, "view broker pid proof");
    ensure!(
        ns.starts_with("mnt:[")
            && ns.ends_with(']')
            && ns.len() > 6
            && !ns.bytes().any(|byte| byte.is_ascii_whitespace()),
        "view broker namespace proof"
    );
    Ok(ns.to_owned())
}

fn verify_mount_domain(proc_root: &Path, socket: &Path) -> Result<()> {
    let socket_meta = fs::symlink_metadata(socket)?;
    ensure!(socket_meta.file_type().is_socket(), "view socket type");
    let uid = unsafe { libc::getuid() };
    ensure!(socket_meta.uid() == uid, "view socket owner");
    let self_ns = mount_namespace(proc_root)?;
    let broker_ns = broker_namespace(socket)?;
    ensure!(broker_ns == self_ns, "mount domain mismatch");
    Ok(())
}

fn verify_boundary(node: &Node, proc_root: &Path, socket: Option<&Path>) -> Result<()> {
    let socket = socket.context("missing WORKSPACE_VIEW_SOCKET")?;
    let socket = workspace_core::absolute(socket)?;
    verify_mount_domain(proc_root, &socket)?;
    let raw = fs::read_to_string(proc_root.join("self/mountinfo"))?;
    check_mounts(node, &raw)
}

fn store_status(node: &Node, report: &Value) {
    let _ = node.put(STATUS_NS, "startup", report);
    eprintln!(
        "workspace-phase joint_reclaim status={} removed_layers={} remaining={} reason={}",
        report["status"].as_str().unwrap_or("unknown"),
        report["removed_layers"].as_u64().unwrap_or(0),
        report["remaining"].as_u64().unwrap_or(0),
        report["reason"].as_str().unwrap_or("none")
    );
}

fn outcome(
    status: &str,
    reason: Option<String>,
    candidates: usize,
    batch: u64,
    remaining: usize,
    removed: u64,
    (files, dirs, bytes): (usize, usize, u64),
) -> Value {
    let mut report = json!({
        "status": status,
        "candidates": candidates,
        "batch": batch,
        "remaining": remaining,
        "removed_layers": removed,
        "removed_files": files,
        "removed_dirs": dirs,
        "removed_bytes": bytes,
    });
    if let Some(reason) = reason {
        report["reason"] = json!(reason);
    }
    report
}

fn deferred(reason: impl Into<String>, candidates: usize, batch: u64, remaining: usize) -> Value {
    outcome(
        "deferred",
        Some(reason.into()),
        candidates,
        batch,
        remaining,
        0,
        (0, 0, 0),
    )
}

fn run_at(node: &Node, proc_root: &Path, socket: Option<&Path>) -> Result<Value> {
    let batch = setting("WORKSPACE_JOINT_RECLAIM_BATCH", DEFAULT_BATCH).clamp(1, MAX_BATCH);
    run_at_with_batch(node, proc_root, socket, batch)
}

fn run_at_with_batch(
    node: &Node,
    proc_root: &Path,
    socket: Option<&Path>,
    batch: u64,
) -> Result<Value> {
    let markers_raw = node.list(RECLAIM)?;
    let journals_raw = node.list(JOURNAL)?;
    let fail = |report: Value| {
        store_status(node, &report);
        Ok(report)
    };
    if markers_raw.is_empty() && journals_raw.is_empty() {
        return fail(outcome("idle", None, 0, batch, 0, 0, (0, 0, 0)));
    }
    let candidates = markers_raw.len();
    let mut markers = BTreeMap::new();
    for (key, raw) in &markers_raw {
        match parse_marker(key, raw) {
            Ok(marker) => {
                markers.insert(key.clone(), marker);
            }
            Err(error) => {
                return fail(deferred(
                    format!("abnormal_marker:{error:#}"),
                    candidates,
                    batch,
                    candidates,
                ))
            }
        }
    }
    let mut journals = BTreeMap::new();
    for (key, raw) in &journals_raw {
        match parse_journal(key, raw) {
            Ok(journal) => {
                journals.insert(key.clone(), journal);
            }
            Err(error) => {
                return fail(deferred(
                    format!("abnormal_journal:{error:#}"),
                    candidates,
                    batch,
                    candidates,
                ))
            }
        }
    }
    if let Err(error) = verify_boundary(node, proc_root, socket) {
        return fail(deferred(
            format!("boundary:{error:#}"),
            candidates,
            batch,
            candidates,
        ));
    }
    let registry = match build_registry(node) {
        Ok(registry) => registry,
        Err(error) => {
            return fail(deferred(
                format!("records:{error:#}"),
                candidates,
                batch,
                candidates,
            ))
        }
    };
    let mut cache = Caches::default();
    let mut actions = Vec::new();
    for (key, journal) in &journals {
        if actions.len() >= batch as usize {
            break;
        }
        match plan_journal(node, journal, &registry, &mut cache) {
            Ok(action) => actions.push(action),
            Err(error) => {
                return fail(deferred(
                    format!("journal:{key}:{error:#}"),
                    candidates,
                    batch,
                    candidates,
                ))
            }
        }
    }
    for (key, marker) in &markers {
        if actions.len() >= batch as usize {
            break;
        }
        if journals.contains_key(key) {
            continue;
        }
        match plan_new(node, marker, &registry, &mut cache) {
            Ok(Some(action)) => actions.push(action),
            Ok(None) => {}
            Err(error) => {
                return fail(deferred(
                    format!("candidate:{key}:{error:#}"),
                    candidates,
                    batch,
                    candidates,
                ))
            }
        }
    }
    if actions.is_empty() {
        return fail(deferred(
            "candidates_referenced",
            candidates,
            batch,
            candidates,
        ));
    }
    let (mut removed_layers, mut files, mut dirs, mut bytes, mut failure) =
        (0u64, 0usize, 0usize, 0u64, None);
    for action in actions {
        let result = match action {
            Action::New {
                marker,
                record,
                identity,
            } => execute_new(node, marker, record, identity, &registry),
            Action::Resume { journal } => execute_resume(node, journal, &registry),
        };
        match result {
            Ok((f, d, b)) => {
                removed_layers += 1;
                files += f;
                dirs += d;
                bytes = bytes.saturating_add(b);
            }
            Err(error) => {
                failure = Some(format!("{error:#}"));
                break;
            }
        }
    }
    let remaining = node.list(RECLAIM)?.len();
    let report = if let Some(reason) = failure {
        outcome(
            "deferred",
            Some(format!("execute:{reason}")),
            candidates,
            batch,
            remaining,
            removed_layers,
            (files, dirs, bytes),
        )
    } else if removed_layers > 0 {
        outcome(
            "reclaimed",
            None,
            candidates,
            batch,
            remaining,
            removed_layers,
            (files, dirs, bytes),
        )
    } else {
        deferred("candidates_referenced", candidates, batch, remaining)
    };
    store_status(node, &report);
    Ok(report)
}

pub(crate) fn startup(node: &Node) -> Value {
    let socket = std::env::var_os("WORKSPACE_VIEW_SOCKET").map(PathBuf::from);
    match run_at(node, Path::new("/proc"), socket.as_deref()) {
        Ok(report) => report,
        Err(error) => {
            let report = deferred(format!("reclaim_error:{error:#}"), 0, 0, 0);
            store_status(node, &report);
            report
        }
    }
}

#[cfg(test)]
mod tests;
