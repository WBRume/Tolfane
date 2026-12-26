//! Opt-in phase timings. Only bounded operation names and numeric counters are written.
use super::*;
use std::cell::RefCell;

thread_local! {
    static SAMPLES: RefCell<Option<BTreeMap<&'static str,u64>>> = const { RefCell::new(None) };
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
    if std::env::var_os("TOLFANE_COLLAB_METRICS").as_deref() != Some(std::ffi::OsStr::new("1")) {
        return run();
    }
    SAMPLES.set(Some(BTreeMap::new()));
    let at = chrono::Utc::now().timestamp_millis();
    let start = Instant::now();
    let result = run();
    let elapsed = start.elapsed().as_micros();
    let phases = SAMPLES.take();
    if kind.len() <= 32 && kind.bytes().all(|c| c.is_ascii_lowercase() || c == b'_') {
        if let Ok(file) = child(dir, "timings.jsonl") {
            if fs::metadata(&file).map_or(true, |m| m.len() < 8 * 1024 * 1024) {
                if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(file) {
                    let _ = writeln!(
                        f,
                        "{}",
                        json!({"op":kind,"ts":at,"ok":result.is_ok(),"us":elapsed,"phases":phases})
                    );
                }
            }
        }
    }
    result
}

// A bounded pair, never a worker per file or repository. Join on every
// exit, including failure, and charge both lanes to the originating command.
pub fn parallel<A: Send, B>(
    worker: impl FnOnce() -> Result<A> + Send,
    current: impl FnOnce() -> Result<B>,
) -> Result<(A, B)> {
    std::thread::scope(|scope| {
        let measuring = SAMPLES.with(|s| s.borrow().is_some());
        let thread = std::thread::Builder::new().spawn_scoped(scope, move || {
            if measuring {
                SAMPLES.set(Some(BTreeMap::new()));
            }
            (worker(), SAMPLES.take())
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
