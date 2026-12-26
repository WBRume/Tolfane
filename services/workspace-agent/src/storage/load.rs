//! Maintenance cooperates with interactive checkouts and obeys the container CPU quota.
use super::*;
use std::{
    cell::RefCell,
    sync::atomic::{AtomicU64, Ordering},
};

static PRESSURE: AtomicU64 = AtomicU64::new(0);
thread_local! {static BUDGET:RefCell<Option<Budget>>=const{RefCell::new(None)};}
pub(super) fn pressure() {
    PRESSURE.store(now(), Ordering::Relaxed)
}
pub(super) fn should_yield() -> bool {
    BUDGET.with_borrow_mut(|limit| limit.as_mut().is_some_and(Budget::exhausted))
}
struct Budget {
    deadline: Instant,
    measured: Instant,
    sample: Sample,
}
#[derive(Default)]
struct Sample {
    total: u64,
    idle: u64,
    wait: u64,
    quotas: BTreeMap<PathBuf, (u64, f64)>,
}
impl Sample {
    fn current() -> Self {
        let mut sample = Self::default();
        if let Ok(file) = fs::read_to_string("/proc/stat") {
            let row: Vec<u64> = file
                .lines()
                .next()
                .unwrap_or_default()
                .split_whitespace()
                .skip(1)
                .take(8)
                .filter_map(|v| v.parse().ok())
                .collect();
            if row.len() >= 5 {
                sample.total = row.iter().sum();
                sample.idle = row[3];
                sample.wait = row[4];
            }
        }
        sample.quotas = cpu::counters(Path::new("/proc/self"), cpu::affinity()).unwrap_or_default();
        sample
    }
    fn overloaded(&self, last: &Sample, elapsed: Duration) -> bool {
        let limit = setting("WORKSPACE_REPO_GC_MAX_CPU_PERCENT", 85) as f64;
        let io = setting("WORKSPACE_REPO_GC_MAX_IO_PERCENT", 65) as f64;
        let total = self.total.saturating_sub(last.total);
        let idle = self.idle.saturating_sub(last.idle);
        let wait = self.wait.saturating_sub(last.wait);
        let exceeded = total > 0
            && ((100. * total.saturating_sub(idle + wait) as f64 / total as f64) > limit
                || (100. * wait as f64 / total as f64) > io);
        exceeded
            || self.quotas.iter().any(|(path, (used, cpus))| {
                last.quotas.get(path).is_some_and(|(prev, _)| {
                    100. * used.saturating_sub(*prev) as f64
                        > limit * cpus * elapsed.as_secs_f64() * 1e6
                })
            })
    }
}
impl Budget {
    fn exhausted(&mut self) -> bool {
        if self.deadline <= Instant::now() || PRESSURE.load(Ordering::Relaxed) + 2 > now() {
            return true;
        }
        let elapsed = self.measured.elapsed();
        if elapsed < Duration::from_millis(350) {
            return false;
        }
        let next = Sample::current();
        let overloaded = next.overloaded(&self.sample, elapsed);
        self.sample = next;
        self.measured = Instant::now();
        overloaded
    }
}
struct Reset;
impl Drop for Reset {
    fn drop(&mut self) {
        BUDGET.set(None);
    }
}
pub(super) fn limited<T>(heavy: bool, action: impl FnOnce() -> Result<T>) -> Result<T> {
    let timeout = if heavy {
        setting("WORKSPACE_REPO_GC_HEAVY_SECONDS", 3600)
    } else {
        setting("WORKSPACE_REPO_GC_LIGHT_SECONDS", 5)
    };
    let _guard = Reset;
    let measured = Instant::now();
    BUDGET.set(Some(Budget {
        measured,
        deadline: measured + Duration::from_secs(timeout.clamp(1, 86400)),
        sample: Sample::current(),
    }));
    ensure!(!should_yield(), "GC busy");
    action()
}
