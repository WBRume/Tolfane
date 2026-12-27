//! Cross-request coordination. Receipts and the published head share one
//! transaction, so a lost HTTP response can be retried without a second edit.
use super::*;
use parking_lot::{Condvar, Mutex};
use rusqlite::params;
use std::{
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct Sessions {
    indexed: OnceLock<()>,
    finished: Condvar,
    active: Mutex<Map<String, String>>,
    anchors: Mutex<Map<String, Arc<Inventory>>>,
}

pub(super) fn peers(node: &Node, owner: &Author) -> Result<Vec<Author>> {
    let data = {
        let db = node.db.lock();
        let index = &node.checks.sessions.indexed;
        if index.get().is_none() {
            db.execute_batch("CREATE INDEX IF NOT EXISTS joint_members ON state(json_extract(v,'$.workspace'), k)
                WHERE ns='joint.author' AND json_extract(v,'$.participating')=1;")?;
            let _ = index.set(());
        }
        let mut query = db.prepare_cached("SELECT v FROM state WHERE ns='joint.author'
            AND json_extract(v,'$.participating')=1 AND json_extract(v,'$.workspace')=?1 AND k!=?2 ORDER BY k")?;
        let rows = query.query_map(params![owner.workspace, owner.id], |row| {
            row.get::<_, String>(0)
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    // Decoding large deltas must not block other workspaces' SQLite writes.
    data.into_iter()
        .map(|raw| Ok(serde_json::from_str(&raw)?))
        .collect()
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

pub(super) fn notify(node: &Node, a: &Author) {
    let state = &node.checks.sessions;
    let mut active = state.active.lock();
    if let Some(call) = a.call.as_ref().filter(|c| c.tool == "shell") {
        active.insert(a.id.clone(), call.id.clone());
    } else if active.remove(&a.id).is_some() {
        state.finished.notify_all();
    }
}

// Only allow a bounded number of waiting editors. Leave a slot for a shell's
// completion even when every task in the group is trying to publish at once.
pub(super) fn wait_script(node: &Node, a: &Author) -> Result<()> {
    let state = &node.checks.sessions;
    if state.active.lock().is_empty() || node.cfg.workers <= 1 {
        return Ok(());
    }
    let pending: Vec<_> = a
        .plan(node)?
        .members
        .into_iter()
        .skip(1)
        .filter_map(|peer| {
            let call = peer.call?;
            (call.tool == "shell" && chrono::Utc::now().timestamp_millis() - call.started < 8000)
                .then_some((peer.id, call.id))
        })
        .collect();
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut active = state.active.lock();
    while pending
        .iter()
        .any(|(id, call)| active.get(id) == Some(call))
        && !node.cancelled()
        && node.tool_finishes.available_permits() > 0
    {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        state
            .finished
            .wait_for(&mut active, remaining.min(Duration::from_millis(250)));
    }
    Ok(())
}

pub(super) fn key(a: &Author, data: &Value) -> Result<String> {
    Ok(digest(&(a.session.as_deref(), field(data, "call")?)))
}

pub(super) fn previous(
    node: &Node,
    a: &Author,
    action: &str,
    data: &Value,
) -> Result<Option<Value>> {
    let Some(r) = node.get(&format!("joint.receipts.{}", a.id), &key(a, data)?)? else {
        return Ok(None);
    };
    ensure!(
        r["job"] == a.job
            && r["epoch"] == a.epoch
            && r["action"] == action
            && r["request"] == digest(data),
        "Completed or fenced tool call"
    );
    if let Some(error) = r["error"].as_str() {
        bail!("{}", error)
    }
    Ok(Some(r["response"].clone()))
}

pub(super) fn finish(
    node: &Node,
    a: &Author,
    action: &str,
    data: &Value,
    result: Result<Value>,
) -> Result<Value> {
    let receipt = json!({"action":action,"request":digest(data),"job":a.job,"epoch":a.epoch,
        "response":result.as_ref().ok(),"error":result.as_ref().err().map(ToString::to_string)});
    let author = serde_json::to_string(a)?;
    let raw = serde_json::to_string(&receipt)?;
    let id = key(a, data)?;
    {
        let mut db = node.db.lock();
        let tx = db.transaction()?;
        tx.execute(
            "INSERT INTO state(ns,k,v) VALUES (?1,?2,?3)",
            params![format!("joint.receipts.{}", a.id), id, raw],
        )?;
        ensure!(
            tx.execute(
                "UPDATE state SET v=?3 WHERE ns=?1 AND k=?2",
                params![AUTHOR, a.id, author]
            )? == 1,
            "Missing author"
        );
        tx.commit()?;
    }
    notify(node, a);
    result
}
