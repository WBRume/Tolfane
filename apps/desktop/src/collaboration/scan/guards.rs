use super::*;
use std::sync::atomic::AtomicU64;

pub(super) const PROBE_PREFIX: &str = ".workspace-write-watchprobe-";
static NEXT_PROBE: AtomicU64 = AtomicU64::new(1);

fn watch_state_ok(index: &Index, key: &str, expected_seq: u64) -> bool {
    if !index.watch.contains_key(key) {
        return false;
    }
    if index
        .dirty
        .lock()
        .get(key)
        .is_some_and(|rows| !rows.is_empty())
    {
        return false;
    }
    index
        .watch_seq
        .get(key)
        .is_some_and(|counter| counter.load(Ordering::Acquire) == expected_seq)
}

/// Flush all pending directory-change notifications by creating and removing a
/// private probe file in the watched root. The probe travels through the same
/// recursive watch handle as repository changes, so when the watcher reports
/// it everything that completed before the probe creation has already been
/// folded into `dirty`/`watch_seq`. Any failure (missing/dead watcher,
/// timeout, create failure) returns false and forces a full scan.
pub(super) fn probe_barrier(active: bool, seen: Option<&Arc<AtomicU64>>, root: &Path) -> bool {
    if !active {
        return false;
    }
    let Some(seen) = seen else {
        return false;
    };
    let id = NEXT_PROBE.fetch_add(1, Ordering::Relaxed);
    let path = root.join(format!("{PROBE_PREFIX}{id}"));
    let created = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path);
    if created.is_err() {
        return false;
    }
    drop(created);
    let deadline = Instant::now() + Duration::from_millis(1500);
    let mut spins = 0u32;
    while seen.load(Ordering::Acquire) < id {
        if Instant::now() >= deadline {
            let _ = fs::remove_file(&path);
            return false;
        }
        spins = spins.wrapping_add(1);
        if spins < 2000 {
            std::hint::spin_loop();
            if spins % 256 == 0 {
                std::thread::yield_now();
            }
        } else {
            std::thread::sleep(Duration::from_micros(100));
        }
    }
    let _ = fs::remove_file(&path);
    true
}

pub(super) fn watch_barrier(index: &Index, key: &str, root: &Path) -> bool {
    let _t = metrics::phase("watch_barrier");
    probe_barrier(index.watch.contains_key(key), index.probe.get(key), root)
}

/// Complete freshness check for one cached repository snapshot:
/// HEAD, index content, ignore files, every parent directory stamp, then a
/// watcher barrier followed by an exact event-seq/dirty re-check.
pub(super) fn snapshot_matches(
    index: &Index,
    key: &str,
    root: &Path,
    snapshot: &OthersSnapshot,
    known_head: Option<&str>,
) -> bool {
    let _t = metrics::phase("snap_matches");
    if !watch_state_ok(index, key, snapshot.watch_seq) {
        return false;
    }
    {
        let _t = metrics::phase("snap_head");
        let head_ok = match known_head {
            Some(head) => snapshot.head == head,
            None => matches!(gix_ops::head_oid(root), Ok(head) if head == snapshot.head),
        };
        if !head_ok {
            return false;
        }
    }
    {
        let _t = metrics::phase("snap_index");
        if index.cached_fingerprint(&snapshot.index_path).as_ref() != Some(&snapshot.index) {
            return false;
        }
    }
    {
        let _t = metrics::phase("snap_ignores");
        if snapshot.ignores.iter().any(|(path, expected)| {
            index
                .cached_fingerprint(path)
                .map(|fingerprint| fingerprint.sha256)
                != *expected
        }) {
            return false;
        }
    }
    if !watch_barrier(index, key, root) {
        return false;
    }
    watch_state_ok(index, key, snapshot.watch_seq)
}
