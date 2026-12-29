//! Node-owned task operations. No client request carries a writable absolute path.
use crate::{binary, fault, segment, storage, Node};
use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};
use workspace_core::{absolute, atomic, child, data_path, inside, link, rel, sha};

mod batch;
mod blobs;
mod collaboration;
mod committed;
mod documents;
mod handoff;
mod inventory;
pub(crate) use inventory::{generated_output, stamps};
#[cfg(target_os = "linux")]
mod seed;
#[cfg(target_os = "linux")]
pub(crate) use inventory::{small::checked_open, stamp};
#[cfg(target_os = "linux")]
pub(crate) use seed::{matches_anchor, SeedCache};
pub(crate) mod pack;
mod provider;
mod repository;
mod snapshot;
#[cfg(test)]
mod tests;
mod updates;

fn required<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .filter(|s| !s.is_empty())
        .with_context(|| format!("missing {k}"))
}
fn string(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn strings(v: &Value) -> Result<Vec<&str>> {
    v.as_array()
        .context("array required")?
        .iter()
        .map(|s| s.as_str().context("string required"))
        .collect()
}
fn portable(p: &Path) -> Result<String> {
    Ok(p.to_str()
        .context("invalid path encoding")?
        .replace('\\', "/"))
}
fn join(root: &Path, name: &str) -> Result<PathBuf> {
    if name == "." {
        absolute(root)
    } else {
        data_path(root, name)
    }
}
fn remove(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() && !link(&m) => fs::remove_dir_all(path)?,
        Ok(_) => fs::remove_file(path)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    Ok(())
}
fn canonical(value: &Value) -> Result<Vec<u8>> {
    let mut sorted = value.clone();
    sorted.sort_all_objects();
    Ok(serde_json::to_vec(&sorted)?)
}
struct Task<'a> {
    id: &'a str,
    root: PathBuf,
    node: &'a Node,
    state: Value,
}
impl Task<'_> {
    fn entries(&self) -> Result<&[Value]> {
        Ok(self.state["entries"].as_array().context("unknown task")?)
    }
    fn repo(&self, name: &str) -> Result<Repo<'_>> {
        let entry = self
            .entries()?
            .iter()
            .find(|v| v["relative"] == name)
            .context("repository not owned by task")?;
        let path = join(&self.root, name)?;
        let base = inside(
            required(entry, "base")?,
            std::slice::from_ref(&self.node.root),
        )?;
        let repo = Repo {
            node: self.node,
            entry,
            base,
            path,
        };
        if repo.path.exists() {
            storage::verify(self.node, &repo.base, &repo.path)?;
        }
        Ok(repo)
    }
    fn namespace(&self, kind: &str) -> String {
        format!("disk:{}:{kind}", self.id)
    }
    fn snapshots(&self) -> Result<PathBuf> {
        child(&self.node.root, "snapshots")
    }
    fn check(&self) -> Result<()> {
        ensure!(!self.node.cancelled(), "operation cancelled");
        Ok(())
    }
}
struct Repo<'a> {
    node: &'a Node,
    entry: &'a Value,
    base: PathBuf,
    path: PathBuf,
}
impl Repo<'_> {
    fn git(&self, args: &[&str]) -> Result<String> {
        storage::git(self.node, &self.path, args)
    }
    fn bytes(&self, args: &[&str]) -> Result<Vec<u8>> {
        storage::git_bytes(self.node, &self.path, args, &[], &[])
    }
    fn gate(&self) -> Result<std::sync::Arc<crate::state::RepositoryGate>> {
        Ok(self.node.repository(required(self.entry, "key")?))
    }
}
pub fn dispatch(node: &Node, op: &str, p: &Value) -> Result<Value> {
    let id = required(p, "task_id")?;
    segment(id)?;
    let state = node.get("tasks", id)?;
    ensure!(
        state.is_some()
            || matches!(
                op,
                "task.archive_snapshots" | "task.asset_remove" | "task.prune" | "task.snapshot"
            ),
        "unregistered task"
    );
    let task = Task {
        id,
        node,
        root: child(&node.root, &format!("tasks/{id}"))?,
        state: state.unwrap_or_default(),
    };
    match op {
        "task.snapshot_create" => snapshot::create(&task, p),
        "task.snapshot" => snapshot::execute(&task, p),
        "task.prune" | "task.archive_snapshots" => {
            snapshot::prune(&task, p, op == "task.archive_snapshots")
        }
        "task.inspect" => repository::inspect(&task),
        "task.patch" => repository::patch(&task, p),
        "task.initialize" => repository::initialize(&task, p),
        "task.human_delta" => repository::delta(&task, p),
        "task.repository_update" => updates::execute(&task, p),
        "task.documents" => documents::execute(&task, p),
        "task.rules" => documents::rules(&task, p),
        "task.claude_catalog" => provider::catalog(&task),
        "task.skills" | "task.skill_file" => {
            let layout = required(p, "root")?;
            if op == "task.skills" {
                let payload =
                    json!({"action":"replace","files":p["files"],"preserve":p["preserve"]});
                workspace_core::skills::execute(&task.root, layout, &payload)?;
                Ok(json!([portable(&child(&task.root, layout)?)?]))
            } else {
                ensure!(p["action"] != "replace", "invalid file action");
                workspace_core::skills::execute(&task.root, layout, p)
            }
        }
        "task.asset_remove" | "task.spec_materialize" => {
            documents::asset(&task, p, op == "task.asset_remove")
        }
        "task.collaboration" => collaboration::execute(&task, required(p, "action")?, &p["data"]),
        _ => Err(fault(404, "UNKNOWN_OPERATION", "未知任务操作。")),
    }
}

pub fn discard_candidates(node: &Node, id: &str) -> Result<()> {
    segment(id)?;
    let task = Task {
        id,
        node,
        root: child(&node.root, &format!("tasks/{id}"))?,
        state: node.get("tasks", id)?.unwrap_or_default(),
    };
    updates::discard_all(&task)
}
