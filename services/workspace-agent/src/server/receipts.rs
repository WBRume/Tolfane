//! Short receipts remain inline. Repeated multi-megabyte inventories share one
//! compressed object, committed atomically with the terminal operation record.
use super::*;
use std::io::Read;

const INLINE: usize = 32 * 1024;

pub(super) struct Receipt {
    body: String,
    object: Option<(String, Vec<u8>)>,
}

impl Receipt {
    pub(super) fn prepare(response: &Value) -> Result<Self> {
        let mut body = serde_json::to_string(response)?;
        let object = if body.len() > INLINE {
            let hash = sha(body.as_bytes());
            let encoded = zstd::stream::encode_all(body.as_bytes(), 1)?;
            body =
                json!({"status":response["status"],"receipt":hash,"size":body.len()}).to_string();
            Some((hash, encoded))
        } else {
            None
        };
        Ok(Self { body, object })
    }

    pub(super) fn publish(self, n: &Node, id: &str) -> Result<()> {
        let mut db = n.db.lock();
        let tx = db.transaction()?;
        if let Some((hash, encoded)) = self.object {
            tx.execute(
                "INSERT OR IGNORE INTO receipts(hash,data) VALUES (?,?)",
                params![hash, encoded],
            )?;
        }
        ensure!(
            tx.execute(
                "UPDATE operations SET body=?1,updated=unixepoch() WHERE id=?2",
                params![self.body, id]
            )? == 1
        );
        tx.commit()?;
        Ok(())
    }
}

pub(super) fn lookup(n: &Node, id: &str, digest: Option<&str>) -> Result<Option<Value>> {
    let row: Option<(String, String, Option<Vec<u8>>)> =
        n.db.lock()
            .query_row(
                "SELECT o.digest,o.body,r.data FROM operations o LEFT JOIN receipts r
         ON r.hash=json_extract(o.body,'$.receipt') WHERE o.id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
    let Some((hash, body, data)) = row else {
        return Ok(None);
    };
    if !hash.is_empty() && digest.is_some_and(|d| d != hash) {
        return Err(fault(
            409,
            "OPERATION_ID_CONFLICT",
            "操作编号已用于其他请求。",
        ));
    }
    let value: Value = serde_json::from_str(&body)?;
    let Some(key) = value.get("receipt").and_then(Value::as_str) else {
        return Ok(Some(value));
    };
    let encoded = data.ok_or_else(|| fault(500, "MISSING_RECEIPT", "操作回执不可用。"))?;
    let mut bytes = Vec::new();
    zstd::stream::Decoder::new(encoded.as_slice())?
        .take(value["size"].as_u64().unwrap_or_default())
        .read_to_end(&mut bytes)?;
    ensure!(sha(&bytes) == key, "receipt checksum");
    Ok(Some(serde_json::from_slice(&bytes)?))
}

// JSON expressions have no SQLite type affinity. Strip the TEXT affinity
// from the lookup key with unary + so the receipt_ref expression index can
// seek each hash. Otherwise every hash scans the entire operation history
// while all tools, including the first Read, wait for the same connection.
// Receipt::prepare always encodes a SHA-256 as a JSON string.
const DROP_UNREFERENCED: &str = "DELETE FROM receipts WHERE NOT EXISTS (
    SELECT 1 FROM operations WHERE json_extract(body,'$.receipt')=+receipts.hash
)";

pub(super) fn expire(n: &Node) -> Result<()> {
    let mut db = n.db.lock();
    let start = std::time::Instant::now();
    let tx = db.transaction()?;
    tx.execute("DELETE FROM operations WHERE updated<unixepoch()-?1 AND json_extract(body,'$.status')!='ACTIVE'",[n.cfg.retention_hours*3600])?;
    tx.execute(DROP_UNREFERENCED, [])?;
    tx.commit()?;
    drop(db);
    eprintln!(
        "workspace-phase receipt_cleanup_ms={}",
        start.elapsed().as_millis()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn receipt_collection_seeks_live_hashes_instead_of_scanning_every_operation() -> Result<()> {
        use rusqlite::StatementStatus;
        let tmp = tempfile::tempdir()?;
        let n = Node::open(crate::Settings::testing(
            tmp.path().join("node"),
            "worktree",
        ))?;
        let mut db = n.db.lock();
        let tx = db.transaction()?;
        for i in 0..1024 {
            tx.execute(
                "INSERT INTO operations(id,digest,body) VALUES(?1,'hash','{}')",
                [i],
            )?;
        }
        for i in 0..64 {
            let hash = format!("{i:064x}");
            tx.execute("INSERT INTO receipts(hash,data) VALUES(?1,x'01')", [&hash])?;
            if i % 2 == 0 {
                tx.execute(
                    "UPDATE operations SET body=?1 WHERE id=?2",
                    rusqlite::params![json!({"receipt":hash}).to_string(), i],
                )?;
            }
        }
        let mut collect = tx.prepare(DROP_UNREFERENCED)?;
        assert_eq!(collect.execute([])?, 32);
        // A pass over the receipt table is fine. A pass over operations
        // for every object would require tens of thousands of steps.
        assert!(collect.get_status(StatementStatus::FullscanStep) < 128);
        let retained: Vec<String> = tx
            .prepare("SELECT hash FROM receipts ORDER BY hash")?
            .query_map([], |row| row.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        assert_eq!(
            retained,
            (0..64)
                .step_by(2)
                .map(|i| format!("{i:064x}"))
                .collect::<Vec<_>>()
        );
        Ok(())
    }
    #[test]
    fn identical_large_results_replay_until_the_last_receipt_expires() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = crate::Settings::testing(tmp.path().join("node"), "worktree");
        let n = Node::open(crate::Settings::testing(
            tmp.path().join("node"),
            "worktree",
        ))
        .unwrap();
        let response = json!({"status":"COMPLETED","result":"节点".repeat(INLINE)});
        for id in ["a", "b"] {
            n.db.lock()
                .execute(
                    "INSERT INTO operations(id,digest,body) VALUES(?1,'hash','{}')",
                    [id],
                )
                .unwrap();
            Receipt::prepare(&response)
                .unwrap()
                .publish(&n, id)
                .unwrap();
        }
        drop(n);
        let n = Node::open(cfg).unwrap();
        let count = || {
            n.db.lock()
                .query_row("SELECT count(*) FROM receipts", [], |r| r.get::<_, i32>(0))
                .unwrap()
        };
        assert_eq!(count(), 1);
        for id in ["a", "b"] {
            assert!(lookup(&n, id, Some("other")).is_err());
            assert_eq!(lookup(&n, id, None).unwrap().unwrap(), response);
            n.db.lock()
                .execute("UPDATE operations SET updated=0 WHERE id=?1", [id])
                .unwrap();
            expire(&n).unwrap();
            assert!(lookup(&n, id, None).unwrap().is_none());
        }
        assert_eq!(count(), 0);
    }
}
