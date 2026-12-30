//! Sanitized, bounded per-operation workload tracing.
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    fs::OpenOptions,
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

const MAX_ID_LEN: usize = 96;
const JSONL_LIMIT: u64 = 32 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraceContext {
    pub trace_id: String,
    pub op_id: String,
    pub parent_op_id: Option<String>,
    pub request_id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkloadCounters {
    pub git_calls: u64,
    pub git_us: u64,
    pub git_stdout_bytes: u64,
    pub git_stdin_bytes: u64,
    pub git_cmds: BTreeMap<String, u64>,
    pub walk_entries: u64,
    pub materialized_files: u64,
    pub bytes_read: u64,
    pub bytes_written: u64,
    pub reused_objects: u64,
    pub fsyncs: u64,
}

thread_local! {
    static COUNTERS: RefCell<Option<WorkloadCounters>> = const { RefCell::new(None) };
}

pub fn sanitize_id(v: &str) -> Option<String> {
    let safe = (1..=MAX_ID_LEN).contains(&v.len())
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'));
    safe.then(|| v.to_owned())
}

fn safe_subcmd(v: &str) -> Option<&str> {
    let safe = (1..=32).contains(&v.len())
        && v.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    safe.then_some(v)
}

pub fn with_scope<T>(_ctx: TraceContext, f: impl FnOnce() -> T) -> (T, WorkloadCounters) {
    let previous = COUNTERS.with(|c| c.borrow_mut().replace(WorkloadCounters::default()));
    struct Restore(Option<WorkloadCounters>);
    impl Drop for Restore {
        fn drop(&mut self) {
            COUNTERS.with(|c| *c.borrow_mut() = self.0.take());
        }
    }
    let restore = Restore(previous);
    let result = f();
    let counters = COUNTERS.with(|c| c.borrow_mut().take()).unwrap_or_default();
    drop(restore);
    (result, counters)
}

pub fn record_git(subcmd: &str, elapsed_us: u64, stdin_bytes: u64, stdout_bytes: u64) {
    let subcmd = safe_subcmd(subcmd).unwrap_or("other");
    COUNTERS.with(|c| {
        let mut guard = c.borrow_mut();
        let Some(counters) = guard.as_mut() else {
            return;
        };
        counters.git_calls = counters.git_calls.saturating_add(1);
        counters.git_us = counters.git_us.saturating_add(elapsed_us);
        counters.git_stdin_bytes = counters.git_stdin_bytes.saturating_add(stdin_bytes);
        counters.git_stdout_bytes = counters.git_stdout_bytes.saturating_add(stdout_bytes);
        let count = counters.git_cmds.entry(subcmd.to_owned()).or_default();
        *count = count.saturating_add(1);
    });
}

#[allow(dead_code)]
pub fn add_counter(key: &str, delta: u64) {
    COUNTERS.with(|c| {
        let mut guard = c.borrow_mut();
        let Some(counters) = guard.as_mut() else {
            return;
        };
        let slot = match key {
            "walk_entries" => &mut counters.walk_entries,
            "materialized_files" => &mut counters.materialized_files,
            "bytes_read" => &mut counters.bytes_read,
            "bytes_written" => &mut counters.bytes_written,
            "reused_objects" => &mut counters.reused_objects,
            "fsyncs" => &mut counters.fsyncs,
            _ => return,
        };
        *slot = (*slot).saturating_add(delta);
    });
}

pub fn record_json(
    ctx: &TraceContext,
    task_id: &str,
    op: &str,
    action: &str,
    ok: bool,
    elapsed: Duration,
    counters: &WorkloadCounters,
) -> Value {
    let id = |v: &str| sanitize_id(v).unwrap_or_default();
    let parent = ctx.parent_op_id.as_deref().and_then(sanitize_id);
    let ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
    json!({
        "utc_ms": chrono::Utc::now().timestamp_millis(),
        "trace_id": id(&ctx.trace_id),
        "op_id": id(&ctx.op_id),
        "parent_op_id": parent,
        "request_id": id(&ctx.request_id),
        "task_id": id(task_id),
        "op": id(op),
        "action": id(action),
        "ok": ok,
        "ms": ms,
        "git_calls": counters.git_calls,
        "git_ms": counters.git_us / 1000,
        "git_cmds": &counters.git_cmds,
        "git_stdout_bytes": counters.git_stdout_bytes,
        "walk_entries": counters.walk_entries,
        "materialized_files": counters.materialized_files,
        "bytes_read": counters.bytes_read,
        "bytes_written": counters.bytes_written,
        "reused_objects": counters.reused_objects,
        "fsyncs": counters.fsyncs,
    })
}

pub fn trace_jsonl_path() -> Option<PathBuf> {
    let path = PathBuf::from(std::env::var_os("WORKSPACE_TRACE_JSONL")?);
    if !path.is_absolute() {
        return None;
    }
    workspace_core::absolute(&path).ok()
}

pub fn append_jsonl(path: &Path, record: &Value) -> std::io::Result<()> {
    if std::fs::metadata(path).is_ok_and(|m| m.len() >= JSONL_LIMIT) {
        let mut rotated = path.as_os_str().to_owned();
        rotated.push(".1");
        let rotated = PathBuf::from(rotated);
        let _ = std::fs::remove_file(&rotated);
        let _ = std::fs::rename(path, &rotated);
    }
    let mut line = serde_json::to_vec(record)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    line.push(b'\n');
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(&line)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context() -> TraceContext {
        TraceContext {
            trace_id: "trace-1".into(),
            op_id: "op-1".into(),
            parent_op_id: Some("parent-1".into()),
            request_id: "request-1".into(),
        }
    }

    #[test]
    fn trace_sanitize_id_enforces_alphabet_and_bounds() {
        for valid in ["a", "trace-1", "op:1.2_3", &"x".repeat(96)] {
            assert_eq!(sanitize_id(valid).as_deref(), Some(valid));
        }
        for invalid in [
            "",
            "a/b",
            "C:\\Users\\name",
            "https://host/path?token=secret",
            "has space",
            "line\nbreak",
            "中文",
            &"x".repeat(97),
        ] {
            assert_eq!(sanitize_id(invalid), None, "{invalid}");
        }
    }

    #[test]
    fn trace_scope_collects_bounded_workload_counters() {
        let (value, counters) = with_scope(context(), || {
            record_git("status", 1200, 10, 200);
            record_git("fetch", 300, 0, 50);
            record_git("../secret?token=x", 1, 0, 0);
            add_counter("walk_entries", 7);
            add_counter("materialized_files", 3);
            add_counter("bytes_read", 4096);
            add_counter("bytes_written", 2048);
            add_counter("reused_objects", 5);
            add_counter("fsyncs", 2);
            add_counter("secret_key", 99);
            42
        });
        assert_eq!(value, 42);
        assert_eq!(counters.git_calls, 3);
        assert_eq!(counters.git_us, 1501);
        assert_eq!(counters.git_stdin_bytes, 10);
        assert_eq!(counters.git_stdout_bytes, 250);
        assert_eq!(counters.git_cmds.get("status"), Some(&1));
        assert_eq!(counters.git_cmds.get("fetch"), Some(&1));
        assert_eq!(counters.git_cmds.get("other"), Some(&1));
        assert!(!counters.git_cmds.keys().any(|k| k.contains("secret")));
        assert_eq!(counters.walk_entries, 7);
        assert_eq!(counters.materialized_files, 3);
        assert_eq!(counters.bytes_read, 4096);
        assert_eq!(counters.bytes_written, 2048);
        assert_eq!(counters.reused_objects, 5);
        assert_eq!(counters.fsyncs, 2);

        record_git("status", 9999, 1, 1);
        add_counter("fsyncs", 1);
        let (_, fresh) = with_scope(context(), || ());
        assert_eq!(fresh, WorkloadCounters::default());
    }

    #[test]
    fn trace_record_json_is_sanitized_and_rotates_jsonl() -> anyhow::Result<()> {
        let mut ctx = context();
        ctx.parent_op_id = Some("bad parent?token=secret".into());
        let counters = WorkloadCounters {
            git_calls: 2,
            git_us: 2500,
            git_stdout_bytes: 100,
            git_stdin_bytes: 10,
            git_cmds: BTreeMap::from([("status".to_owned(), 2)]),
            walk_entries: 4,
            materialized_files: 1,
            bytes_read: 64,
            bytes_written: 32,
            reused_objects: 3,
            fsyncs: 1,
        };
        let record = record_json(
            &ctx,
            "task-1",
            "task.collaboration",
            "capture",
            true,
            Duration::from_millis(250),
            &counters,
        );
        assert_eq!(record["trace_id"], "trace-1");
        assert_eq!(record["op_id"], "op-1");
        assert!(record["parent_op_id"].is_null());
        assert_eq!(record["request_id"], "request-1");
        assert_eq!(record["task_id"], "task-1");
        assert_eq!(record["op"], "task.collaboration");
        assert_eq!(record["action"], "capture");
        assert_eq!(record["ok"], true);
        assert_eq!(record["ms"], 250);
        assert_eq!(record["git_calls"], 2);
        assert_eq!(record["git_ms"], 2);
        assert_eq!(record["git_cmds"]["status"], 2);
        assert_eq!(record["git_stdout_bytes"], 100);
        assert_eq!(record["walk_entries"], 4);
        assert_eq!(record["materialized_files"], 1);
        assert_eq!(record["bytes_read"], 64);
        assert_eq!(record["bytes_written"], 32);
        assert_eq!(record["reused_objects"], 3);
        assert_eq!(record["fsyncs"], 1);
        assert!(record["utc_ms"].as_i64().is_some());
        assert!(!record.to_string().contains("secret"));

        let dir = tempfile::tempdir()?;
        let path = dir.path().join("trace.jsonl");
        append_jsonl(&path, &record)?;
        append_jsonl(&path, &record)?;
        let lines: Vec<_> = std::fs::read_to_string(&path)?
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(lines.len(), 2);

        let file = std::fs::OpenOptions::new().write(true).open(&path)?;
        file.set_len(JSONL_LIMIT)?;
        drop(file);
        append_jsonl(&path, &record)?;
        let rotated = dir.path().join("trace.jsonl.1");
        assert_eq!(std::fs::metadata(&rotated)?.len(), JSONL_LIMIT);
        let text = std::fs::read_to_string(&path)?;
        assert_eq!(text.lines().count(), 1);
        let row: Value = serde_json::from_str(text.lines().next().unwrap())?;
        assert_eq!(row["trace_id"], "trace-1");
        Ok(())
    }
}
