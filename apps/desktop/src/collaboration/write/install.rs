//! Parallelism stops at a dependency, repository or attribute boundary.
//! Workers share immutable checkout bytes. The object store is serialized,
//! never held around a filesystem move, a journal write or a content read.
use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

fn lanes(rows: &[Change]) -> usize {
    if rows.len() < 8
        || rows
            .iter()
            .any(|r| r.local["mode"] == "120000" || r.cloud["mode"] == "120000")
    {
        return 1;
    }
    let paths = rows
        .iter()
        .map(|r| r.name.to_lowercase())
        .collect::<BTreeSet<_>>();
    if paths.len() != rows.len()
        || paths
            .iter()
            .any(|p| p.match_indices('/').any(|(i, _)| paths.contains(&p[..i])))
    {
        return 1;
    }
    6
}

impl Batch {
    pub fn install(
        &self,
        rows: &[Change],
        objects: &mut objects::Objects,
        b: &Value,
        op: &str,
        context: &Value,
    ) -> Result<Vec<(usize, Result<()>)>> {
        let _span = metrics::phase("file_install");
        let workers = lanes(rows);
        metrics::count("n_install_workers", workers as u64);
        let objects = parking_lot::Mutex::new(objects);
        let stop = AtomicBool::new(false);
        let cursor = AtomicUsize::new(0);
        let run = || {
            let mut results = Vec::new();
            while !stop.load(Ordering::Acquire) {
                let i = cursor.fetch_add(1, Ordering::Relaxed);
                let Some(row) = rows.get(i) else { break };
                let result = row.apply(&objects, b, op, context, self);
                if result.is_err() {
                    stop.store(true, Ordering::Release);
                }
                results.push((i, result));
            }
            results
        };
        if workers == 1 {
            return Ok(run());
        }
        std::thread::scope(|scope| {
            let mut jobs = Vec::new();
            for _ in 1..workers {
                jobs.push(std::thread::Builder::new().spawn_scoped(scope, run)?);
            }
            let mut results = run();
            for job in jobs {
                results.extend(
                    job.join()
                        .map_err(|_| anyhow!("COLLABORATION_INSTALL_FAILED"))?,
                );
            }
            results.sort_unstable_by_key(|(i, _)| *i);
            Ok(results)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dependent_paths_never_race() {
        let mut rows = (0..12)
            .map(|i| Change {
                key: "r".into(),
                name: format!("dir/{i}"),
                local: Value::Null,
                cloud: Value::Null,
            })
            .collect::<Vec<_>>();
        assert!(lanes(&rows) > 1);
        for name in ["dir/1/sub", "DIR/1", "DIR"] {
            rows[0].name = name.into();
            assert_eq!(lanes(&rows), 1);
        }
        rows[0].name = "dir/0".into();
        rows[0].local = json!({"mode":"120000"});
        assert_eq!(lanes(&rows), 1);
    }
}
