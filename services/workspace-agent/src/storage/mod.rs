//! Node-owned workspace, checkout and repository generations.
mod cold;
mod cpu;
mod gc;
mod git;
mod load;
mod metrics;
mod pool;
#[cfg(target_os = "linux")]
pub(crate) use pool::seal;
mod process;
mod recovery;
mod rotation;
mod scan;
mod tasks;
#[cfg(test)]
mod tests;
mod transport;
mod workspaces;
pub(crate) use workspaces::name as workspace_key;

use crate::{fault, Node};
use anyhow::{anyhow, ensure, Context, Result};
pub use gc::gc;
pub use git::{repo_key, validate_commit, verify};
pub use pool::populate;
#[cfg(target_os = "linux")]
pub(crate) use pool::reflink;
pub use process::{git, git_bytes, git_output, git_trial};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
pub use tasks::activate;
pub use transport::allowed_url;
use workspace_core::{absolute, child, link, sha, within};

const NAMESPACES: &[&str] = &[
    "workspaces",
    "repos",
    "templates",
    "tasks",
    "snapshots",
    "assets",
    "previews",
    "imports",
    "transfers",
    "trash",
    "node",
    "objects",
    "cold",
    "joint-work",
];
pub fn init(node: &Node) -> Result<()> {
    ensure!(
        node.root.parent().is_some()
            && matches!(node.strategy.as_str(), "worktree" | "xfs_reflink"),
        "Dedicated workspace volume required"
    );
    absolute(&node.root)?;
    for name in NAMESPACES {
        fs::create_dir_all(child(&node.root, name)?)?
    }
    if xfs(node) {
        pool::check_volume(node)?
    }
    #[cfg(target_os = "linux")]
    if xfs(node) {
        crate::overlay::recover(node)?;
    }
    recovery::startup(node)?;
    #[cfg(target_os = "linux")]
    if xfs(node) {
        let _ = node.reclaim_startup();
    }
    Ok(())
}
fn xfs(node: &Node) -> bool {
    node.strategy == "xfs_reflink"
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn seconds(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v >= 0.)
        .map_or(default.saturating_mul(3600), |v| (v * 3600.) as u64)
}
fn setting(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}
fn checkpoint(node: &Node) -> Result<()> {
    if node.cancelled() {
        return Err(fault(409, "CANCELLED", "Operation cancelled"));
    }
    Ok(())
}
/// Sleeping on a task's workspace or template must remain interruptible even
/// while another worker is fetching a large repository.
fn acquire<'a>(
    node: &Node,
    lock: &'a parking_lot::Mutex<()>,
) -> Result<parking_lot::MutexGuard<'a, ()>> {
    loop {
        checkpoint(node)?;
        if let Some(guard) = lock.try_lock_for(Duration::from_millis(40)) {
            checkpoint(node)?;
            return Ok(guard);
        }
    }
}
fn busy() -> anyhow::Error {
    fault(503, "WORKSPACE_RESOURCE_BUSY", "Workspace is in use")
}
fn pathstr(p: &Path) -> Result<&str> {
    p.to_str().context("Invalid UTF-8 path")
}
fn field<'a>(v: &'a Value, name: &str) -> Result<&'a str> {
    v[name].as_str().context("Missing required string")
}
fn bool_field(v: &Value, name: &str) -> bool {
    v[name].as_bool().unwrap_or(false)
}
fn segment(name: &str) -> Result<&str> {
    let first = name.as_bytes().first();
    if name.len() > 160
        || !first.is_some_and(u8::is_ascii_alphanumeric)
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
        || name.ends_with('.')
        || reserved(name)
    {
        return Err(fault(
            400,
            "WORKSPACE_INVALID_IDENTIFIER",
            "Invalid resource identifier",
        ));
    }
    Ok(name)
}
fn reserved(name: &str) -> bool {
    let prefix = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    matches!(
        prefix.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || matches!(
        prefix.as_bytes(),
        [b'C', b'O', b'M', b'0'..=b'9'] | [b'L', b'P', b'T', b'0'..=b'9']
    )
}
fn workspace_name(name: &str) -> Result<&str> {
    ensure!(
        (1..=150).contains(&name.chars().count())
            && !name.ends_with([' ', '.'])
            && !reserved(name)
            && !name
                .chars()
                .any(|c| c.is_control() || "/\\:*?\"<>|".contains(c)),
        "Invalid workspace name"
    );
    Ok(name)
}
fn scoped(node: &Node, space: &str, key: &str) -> Result<PathBuf> {
    child(&node.root.join(space), segment(key)?)
}
fn task_root(node: &Node, id: &str) -> Result<PathBuf> {
    scoped(node, "tasks", id)
}
fn workspace(node: &Node, p: &Value) -> Result<PathBuf> {
    let path = Path::new(field(p, "workspace_path")?);
    let base = node.root.join("workspaces");
    let filename = workspace_name(
        path.file_name()
            .and_then(|f| f.to_str())
            .context("Missing workspace name")?,
    )?;
    if path.parent() != Some(base.as_path()) {
        return Err(fault(
            400,
            "WORKSPACE_INVALID_PATH",
            "Expected direct child of workspaces",
        ));
    }
    let dir = base.join(filename);
    if bool_field(p, "exclusive") && dir.symlink_metadata().is_ok_and(|m| link(&m)) {
        return Err(workspaces::conflict());
    }
    absolute(&dir)
}
fn checkout(root: &Path, relative: &str) -> Result<PathBuf> {
    if relative == "." {
        absolute(root)
    } else {
        child(root, segment(relative)?)
    }
}
fn default_path() -> String {
    ".".into()
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
enum RefType {
    #[default]
    #[serde(rename = "BRANCH")]
    Branch,
    #[serde(rename = "TAG")]
    Tag,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Spec {
    #[serde(default = "default_path")]
    relative: String,
    url: String,
    #[serde(default, rename = "ref")]
    reference: String,
    #[serde(default)]
    ref_type: RefType,
}
impl Spec {
    fn parse(v: &Value) -> Result<Self> {
        let s: Self = serde_json::from_value(v.clone())?;
        if s.relative != "." {
            segment(&s.relative)?;
        }
        ensure!(
            s.reference.len() <= 512 && !s.reference.chars().any(char::is_control),
            "Invalid reference"
        );
        Ok(s)
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Entry {
    base: PathBuf,
    relative: String,
    url: String,
    key: String,
    sha: String,
    #[serde(rename = "ref")]
    reference: String,
    ref_type: RefType,
    created: bool,
}
impl Entry {
    fn base(&self, node: &Node) -> Result<&Path> {
        ensure!(
            self.key == repo_key(&self.url)
                && self.base.parent() == Some(node.root.join("repos").as_path())
                && self
                    .base
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(&self.key) && n.ends_with(".git")),
            "Invalid repository record"
        );
        absolute(&self.base)?;
        Ok(&self.base)
    }
}
fn entries(value: &Value) -> Result<Vec<Entry>> {
    Ok(serde_json::from_value(value["entries"].clone())?)
}
fn task(node: &Node, id: &str) -> Result<Value> {
    node.get("tasks", segment(id)?)?.ok_or_else(|| {
        fault(
            404,
            "TASK_WORKSPACE_NOT_FOUND",
            "Task is not registered on this node",
        )
    })
}
fn with_repos<T>(
    node: &Node,
    keys: impl IntoIterator<Item = String>,
    job: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let keys: BTreeSet<_> = keys.into_iter().collect();
    let locks: Vec<_> = keys.iter().map(|key| node.repository(key)).collect();
    let mut held = Vec::new();
    for lock in &locks {
        let start = Instant::now();
        loop {
            checkpoint(node)?;
            if let Some(guard) = lock.maintenance.try_write_for(Duration::from_millis(40)) {
                held.push(guard);
                break;
            }
            gc::pressure();
            if start.elapsed() > Duration::from_secs(300) {
                return Err(fault(
                    503,
                    "WORKSPACE_REPO_LOCK_TIMEOUT",
                    "Repository in use",
                ));
            }
        }
    }
    job()
}
fn modified(path: &Path) -> u64 {
    path.symlink_metadata()
        .and_then(|m| m.modified())
        .ok()
        .and_then(|v| v.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |v| v.as_secs())
}

pub fn dispatch(node: &Node, op: &str, p: &Value) -> Result<Value> {
    checkpoint(node)?;
    let task_id = || segment(field(p, "task_id")?);
    let mut result = match op {
        "workspace.refs" => git::refs(node, field(p, "url")?),
        "workspace.create" | "workspace.prepare_batch" | "workspace.prepare" => {
            workspaces::prepare(node, op, p)
        }
        "workspace.archive" | "workspace.rollback_creation" => {
            workspaces::archive(node, p, op == "workspace.rollback_creation")
        }
        "workspace.verification" => crate::joint::shadow::settings(node, p),
        "workspace.existing_dirs" => workspaces::existing(node, p),
        "workspace.baselines" => workspaces::baselines(node, p),
        "workspace.preview_prepare" => workspaces::preview(node, p),
        "workspace.preview_release" => {
            workspaces::release(node, field(p, "preview_id")?, false)?;
            Ok(Value::Null)
        }
        "workspace.scan_repository" => scan::scan(node, p),
        "task.register" => tasks::register(node, p),
        "task.materialize" => {
            tasks::materialize(node, task_id()?)?;
            Ok(Value::Null)
        }
        "task.activate" => {
            let id = task_id()?;
            activate(node, id)?;
            Ok(json!(task_root(node, id)?))
        }
        "task.hibernate" => cold::hibernate(
            node,
            task_id()?,
            p["idle_seconds"].as_f64().unwrap_or_default(),
        ),
        "task.release" => {
            tasks::release(node, task_id()?)?;
            Ok(Value::Null)
        }
        "node.collect" => gc::collect(node, p),
        "node.stats" => metrics::stats(node, bool_field(p, "refresh_usage")),
        "node.purge_expired" => gc::purge(node),
        _ => Err(fault(404, "UNKNOWN_OPERATION", "Unknown storage operation")),
    }?;
    if matches!(op, "task.register" | "workspace.prepare_batch") {
        for row in result
            .as_array_mut()
            .into_iter()
            .flatten()
            .filter_map(Value::as_object_mut)
        {
            row.remove("url");
            row.remove("key");
        }
    }
    Ok(result)
}
