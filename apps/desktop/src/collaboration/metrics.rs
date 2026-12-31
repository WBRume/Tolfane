//! Opt-in phase timings. Only bounded operation names and numeric counters are written.
use super::*;
use std::cell::RefCell;

thread_local! {
    static SAMPLES: RefCell<Option<BTreeMap<&'static str,u64>>> = const { RefCell::new(None) };
}

const TIMINGS_LIMIT: u64 = 16 * 1024 * 1024;

#[derive(Clone, Debug, Default)]
pub struct TraceMeta {
    pub trace_id: Option<String>,
    pub operation_id: Option<String>,
    pub parent_op_id: Option<String>,
    pub task_id: Option<String>,
}

fn safe_id(value: &str) -> Option<String> {
    if !(1..=96).contains(&value.len())
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
    {
        return None;
    }
    Some(value.to_owned())
}
impl TraceMeta {
    fn sanitized(self) -> Self {
        let safe = |value: Option<&str>| value.and_then(safe_id);
        Self {
            trace_id: safe(self.trace_id.as_deref()),
            operation_id: safe(self.operation_id.as_deref()),
            parent_op_id: safe(self.parent_op_id.as_deref()),
            task_id: safe(self.task_id.as_deref()),
        }
    }
}

pub fn counting() -> bool {
    SAMPLES.with(|s| s.borrow().is_some())
}
pub struct Phase(&'static str, Instant);
pub fn phase(name: &'static str) -> Phase {
    Phase(name, Instant::now())
}
impl Drop for Phase {
    fn drop(&mut self) {
        count(self.0, self.1.elapsed().as_micros() as u64);
    }
}
pub fn count(key: &'static str, n: u64) {
    SAMPLES.with(|s| {
        if let Some(map) = s.borrow_mut().as_mut() {
            *map.entry(key).or_default() += n
        }
    });
}
pub fn measure(dir: &Path, kind: &str, run: impl FnOnce() -> Result<Value>) -> Result<Value> {
    measure_with_meta(dir, kind, TraceMeta::default(), run)
}
pub fn measure_with_meta(
    dir: &Path,
    kind: &str,
    meta: TraceMeta,
    run: impl FnOnce() -> Result<Value>,
) -> Result<Value> {
    if std::env::var_os("TOLFANE_COLLAB_METRICS").as_deref() != Some(std::ffi::OsStr::new("1")) {
        return run();
    }
    let meta = meta.sanitized();
    SAMPLES.set(Some(BTreeMap::new()));
    let at = chrono::Utc::now().timestamp_millis();
    let start = Instant::now();
    let result = run();
    let elapsed = start.elapsed().as_micros();
    let phases = SAMPLES.take();
    if kind.len() <= 32 && kind.bytes().all(|c| c.is_ascii_lowercase() || c == b'_') {
        if let Ok(file) = child(dir, "timings.jsonl") {
            if fs::metadata(&file).is_ok_and(|m| m.len() >= TIMINGS_LIMIT) {
                if let Ok(rotated) = child(dir, "timings.1.jsonl") {
                    let _ = fs::remove_file(&rotated);
                    let _ = fs::rename(&file, &rotated);
                }
            }
            if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&file) {
                let _ = writeln!(
                    f,
                    "{}",
                    json!({
                        "op": kind,
                        "ts": at,
                        "ok": result.is_ok(),
                        "us": elapsed,
                        "trace_id": meta.trace_id,
                        "operation_id": meta.operation_id,
                        "parent_op_id": meta.parent_op_id,
                        "task_id": meta.task_id,
                        "phases": phases
                    })
                );
            }
        }
    }
    result
}

// A bounded pair, never a worker per file or repository. Join on every
// exit, including failure, and charge both lanes to the originating command.
// Both threads share only that command's operation-scoped caches.
pub fn parallel<A: Send, B>(
    worker: impl FnOnce() -> Result<A> + Send,
    current: impl FnOnce() -> Result<B>,
) -> Result<(A, B)> {
    std::thread::scope(|scope| {
        let measuring = SAMPLES.with(|s| s.borrow().is_some());
        let inherited = super::delivery::operation_context_for_worker();
        let thread = std::thread::Builder::new().spawn_scoped(scope, move || {
            let previous = super::delivery::enter_operation_context(inherited);
            if measuring {
                SAMPLES.set(Some(BTreeMap::new()));
            }
            let outcome = (worker(), SAMPLES.take());
            super::delivery::restore_operation_thread(previous);
            outcome
        })?;
        let b = current();
        let (a, timers) = thread
            .join()
            .map_err(|_| anyhow::anyhow!("协同核对线程异常"))?;
        if let Some(timers) = timers {
            for (key, n) in timers {
                count(key, n);
            }
        }
        Ok((a?, b?))
    })
}
