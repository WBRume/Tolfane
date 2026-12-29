//! Cross-request coordination. Receipts and the published head share one
//! transaction, so a lost HTTP response can be retried without a second edit.
use super::*;
use parking_lot::Mutex;
use std::sync::Arc;

#[derive(Default)]
pub(super) struct Sessions {
    anchors: Mutex<Map<String, Arc<Inventory>>>,
}

// The inventory is content-addressed. Keep only a few anchors, shared across
// authors; per-author blob access continues to use their own private root.
pub(super) fn anchor(node: &Node, author: &Author) -> Result<Arc<Inventory>> {
    by_hash(node, &author.base)
}

pub(super) fn by_hash(node: &Node, hash: &str) -> Result<Arc<Inventory>> {
    let cache = &node.checks.sessions.anchors;
    if let Some(rows) = cache.lock().get(hash).cloned() {
        return Ok(rows);
    }
    let raw = node
        .get("joint.anchor", hash)?
        .context("Missing pinned anchor")?;
    ensure!(digest(&raw) == hash, "Corrupt anchor");
    let rows = Arc::new(serde_json::from_value::<Inventory>(raw)?);
    let mut current = cache.lock();
    if current.len() >= 4 && !current.contains_key(hash) {
        current.pop_first();
    }
    current.insert(hash.to_owned(), rows.clone());
    Ok(rows)
}
