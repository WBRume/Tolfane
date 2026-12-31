//! Immutable per-author deltas over a pinned Git inventory. Only a checked
//! author delta can be installed; the disposable joint view is never exported.
mod alignment;
mod compose;
mod delivery;
mod document;
mod editorial;
mod integration;
pub(crate) mod launch;
pub(crate) mod maintenance;
mod opinion;
mod ownership;
#[cfg(target_os = "linux")]
mod private_git;
mod proof;
mod review;
mod sessions;
pub(crate) mod shadow;
mod stack;
mod syntax;
#[cfg(test)]
mod tests;
mod trees;
mod trial;
#[cfg(target_os = "linux")]
mod watch;

use crate::Node;
use anyhow::{bail, ensure, Context, Result};
use compose::Positions;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap as Map, BTreeSet as Set},
    fs,
    path::{Path, PathBuf},
};
use trees::{Blob, Delta, Inventory};
use workspace_core::{child, sha};
const AUTHOR: &str = "joint.author";
const SESSION: &str = "joint.session";
const STEP: u64 = 1_u64 << 44;
const MAX_TEXT: usize = 1 << 20;
const MAX_WRITE: usize = 8 << 20;

fn id(s: &str) -> Result<&str> {
    crate::segment(s)?;
    Ok(s)
}
fn field<'a>(v: &'a Value, name: &str) -> Result<&'a str> {
    v[name].as_str().context("Missing field")
}
pub(crate) fn digest<T: Serialize + ?Sized>(value: &T) -> String {
    // Python and Rust sign exactly the same sorted, ASCII-escaped inventory.
    let raw = serde_json::to_string(value).expect("serializable inventory");
    if raw.bytes().all(|x| x < 127) {
        return sha(raw);
    }
    let mut escaped = String::with_capacity(raw.len());
    use std::fmt::Write;
    for ch in raw.encode_utf16() {
        if ch < 127 {
            escaped.push(ch as u8 as char)
        } else {
            write!(&mut escaped, "\\u{ch:04x}").unwrap();
        }
    }
    sha(escaped)
}
#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
struct Repo {
    #[serde(default)]
    task_repository_id: String,
    #[serde(default)]
    repository_id: Option<String>,
    rel_path: String,
    repo_url: String,
    branch_name: String,
    base_commit_sha: String,
}
impl Repo {
    fn identity(&self) -> (&Option<String>, &str, &str, &str) {
        (
            &self.repository_id,
            &self.branch_name,
            &self.repo_url,
            &self.base_commit_sha,
        )
    }
    fn key(&self, name: &str) -> String {
        if self.rel_path == "." {
            name.to_string()
        } else {
            format!("{}/{name}", self.rel_path)
        }
    }
    fn relative<'a>(&self, key: &'a str) -> Option<&'a str> {
        if self.rel_path == "." {
            Some(key)
        } else {
            key.strip_prefix(&self.rel_path)?.strip_prefix('/')
        }
    }
}
#[derive(Deserialize)]
struct Prepare {
    job: String,
    epoch: u64,
    workspace: String,
    generation: u64,
    repositories: Vec<Repo>,
    input_id: String,
    #[serde(default)]
    receiving: Set<String>,
    inventory: Option<String>,
    document: Option<String>,
    #[serde(default)]
    rules: Vec<Value>,
}
#[derive(Clone, Serialize, Deserialize, Default)]
struct Author {
    id: String,
    job: String,
    epoch: u64,
    workspace: String,
    generation: u64,
    repositories: Vec<Repo>,
    document: Option<String>,
    session: Option<String>,
    base: String,
    head: String,
    installed: String,
    delta: Delta,
    installed_delta: Delta,
    positions: Positions,
    links: Set<String>,
    observed: Set<String>,
    seen: Map<String, Blob>,
    proposals: Map<String, Value>,
    stacked_parent: Option<StackedParent>,
    turns: u64,
    first_seal: i64,
    rules: Vec<Value>,
    failed: Set<String>,
    open: bool,
    participating: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
struct StackedParent {
    task: String,
    head: String,
    overlay: Delta,
    view: Delta,
    commits: Map<String, String>,
}
impl Author {
    fn work(&self, node: &Node) -> Result<PathBuf> {
        child(&node.root, &format!("joint-work/{}", id(&self.id)?))
    }
    fn task(&self, node: &Node) -> Result<PathBuf> {
        child(&node.root, &format!("tasks/{}", id(&self.id)?))
    }
    fn save(&self, node: &Node) -> Result<()> {
        node.put(AUTHOR, &self.id, &serde_json::to_value(self)?)?;
        Ok(())
    }
    fn lookup(node: &Node, key: &str) -> Result<Self> {
        Ok(serde_json::from_value(
            node.get(AUTHOR, id(key)?)?.context("Unknown author")?,
        )?)
    }
    fn checked(node: &Node, key: &str, data: &Value) -> Result<Self> {
        let a = Self::lookup(node, key)?;
        ensure!(
            data["job"] == a.job && data["epoch"] == a.epoch,
            "Fenced author"
        );
        Ok(a)
    }
    fn baseline(&self, node: &Node) -> Result<Inventory> {
        Ok((*sessions::anchor(node, self)?).clone())
    }
    fn advance(&mut self, node: &Node, origin: &str) -> Result<()> {
        let record = json!({"owner":self.id,"parent":self.head,"origin":origin,"base":self.base,"delta":self.delta,"positions":self.positions});
        self.head = digest(&record);
        node.put(&format!("joint.revision.{}", self.id), &self.head, &record)
    }
    fn path_for(&self, peer: &Author, name: &str) -> Option<String> {
        if self.document.is_some() {
            return (self.document.as_deref() == Some(name) && self.document == peer.document)
                .then(|| name.to_string());
        }
        for src in &self.repositories {
            if let Some(relative) = src.relative(name) {
                if self.id != peer.id && src.repository_id.as_deref().is_none_or(str::is_empty) {
                    return None;
                }
                let dest = peer
                    .repositories
                    .iter()
                    .find(|r| r.identity() == src.identity())?;
                return Some(dest.key(relative));
            }
        }
        None
    }
    fn related(&self, other: &Author) -> bool {
        self.workspace == other.workspace
            && other.participating
            && self.id != other.id
            && (self.document.is_some() && self.document == other.document
                || self.repositories.iter().any(|r| {
                    r.repository_id.as_deref().is_some_and(|s| !s.is_empty())
                        && other
                            .repositories
                            .iter()
                            .any(|o| r.identity() == o.identity())
                }))
    }
    /// Review and delivery use a stable participant snapshot. This plan is
    /// never used to project content into a live tool worktree.
    fn review_plan(&self, node: &Node) -> Result<Plan> {
        let members = integration::component(node, self)?;
        let stamp: Vec<_> = members
            .iter()
            .map(|m| {
                json!([
                    m.id,
                    m.base,
                    m.head,
                    m.installed,
                    m.generation,
                    m.job,
                    m.open,
                    m.participating,
                    m.repositories,
                    m.document,
                    m.rules,
                    m.proposals,
                    m.stacked_parent.as_ref().map(|s| (&s.task, &s.head)),
                    m.failed,
                    m.epoch,
                    (!m.rules.is_empty()).then_some(true)
                ])
            })
            .collect();
        let key = digest(&(
            "stable-ranges-v4",
            &stamp,
            shadow::configuration(node, self)?,
        ));
        let alignment = alignment::describe(node, &members)?;
        Ok(Plan {
            members,
            key,
            alignment,
        })
    }
}
#[derive(Clone)]
struct Plan {
    members: Vec<Author>,
    key: String,
    alignment: Value,
}
impl Plan {
    fn owner(&self) -> &Author {
        &self.members[0]
    }
    fn fresh(&self, node: &Node) -> Result<bool> {
        let author = Author::lookup(node, &self.owner().id)?;
        let current = author.review_plan(node)?;
        Ok(current.key == self.key)
    }
}

fn prepare(node: &Node, task: &str, p: Prepare) -> Result<Value> {
    id(&p.workspace)?;
    id(&p.job)?;
    launch::verify_scope(node, task, &p)?;
    let previous = node
        .get(AUTHOR, task)?
        .map(serde_json::from_value::<Author>)
        .transpose()?;
    if let Some(prev) = &previous {
        if prev.job == p.job {
            ensure!(
                prev.open
                    && p.epoch >= prev.epoch
                    && prev.workspace == p.workspace
                    && prev.generation == p.generation
                    && prev.repositories == p.repositories
                    && prev.document == p.document,
                "Execution fenced"
            );
            if p.epoch > prev.epoch {
                let mut updated = prev.clone();
                updated.epoch = p.epoch;
                updated.session = None;
                let baseline = updated.baseline(node)?;
                maintenance::with_scope_read(node, &trees::chain::scope_key(&updated), || {
                    trees::restore(node, &updated, &baseline)
                })?;
                updated.save(node)?;
            }
            return Ok(json!(prev.work(node)?));
        }
        ensure!(!prev.open, "Author still running");
    }
    let mut a = Author {
        id: task.to_owned(),
        workspace: p.workspace,
        job: p.job,
        epoch: p.epoch,
        generation: p.generation,
        repositories: p.repositories,
        document: p.document,
        participating: true,
        open: true,
        ..Default::default()
    };

    trees::validate_scope(node, &a)?;
    let old = previous.as_ref().filter(|m| {
        a.workspace == m.workspace && a.document == m.document && a.generation == m.generation
    });
    let path = a.task(node)?;
    ensure!(path.is_dir(), "Missing author directory");
    a.turns = old.map_or(0, |prev| prev.turns);
    a.first_seal = old.map_or(0, |prev| prev.first_seal);
    let baseline = if let Some(name) = &a.document {
        ensure!(
            a.repositories.is_empty()
                && document::supported(name)
                && !name.contains(['/', '\\'])
                && !name.starts_with('.'),
            "Invalid document name"
        );
        trees::check(name)?;
        let now = trees::read_blob(node, task, &path, name)?;
        let before = old
            .and_then(|m| m.installed_delta.get(name))
            .cloned()
            .flatten();
        ensure!(now == before, "Document modified outside the author");
        if let Some(blob) = now {
            a.delta.insert(name.clone(), Some(blob));
        }
        Inventory::new()
    } else {
        ensure!(!a.repositories.is_empty(), "Missing repositories");
        let expected = p.inventory.as_deref().context("Missing execution input")?;
        let (main, links) =
            maintenance::with_scope_read(node, &trees::chain::scope_key(&a), || {
                trees::anchor(node, &a)
            })?;
        a.links = links;
        #[cfg(target_os = "linux")]
        let proven = old.is_none()
            && expected == digest(&main)
            && crate::disk::matches_anchor(node, &a.id, &p.input_id, expected)?;
        #[cfg(not(target_os = "linux"))]
        let proven = false;
        if !proven {
            let installed = trees::installed(node, &a, &main)?;
            ensure!(
                digest(&installed) == expected,
                "Unauthorized execution input"
            );
            // The task checkout already includes the validated repository update
            // and any IDE handoff. Do not replay the previous delta over them.
            a.delta = trees::diff(&main, &installed);
        }
        main
    };
    a.base = digest(&baseline);
    if a.document.is_some() || !(cfg!(target_os = "linux") && node.strategy == "xfs_reflink") {
        node.put("joint.anchor", &a.base, &json!(baseline))?;
    }
    if let Some(prev) = old.filter(|prev| prev.repositories == a.repositories) {
        ensure!(prev.head == prev.installed, "Uninstalled revision");
        a.head = prev.head.clone();
        a.positions = prev.positions.clone();
    }
    let prior = old.map(|m| &m.delta);
    if !p.rules.is_empty() {
        let mut prev = old.context("Review no longer matches session")?.clone();
        ensure!(prev.delta == a.delta, "Reviewed files changed");
        review::project(node, &mut prev, &p.rules)?;
        a.installed = prev.installed;
        a.installed_delta = a.delta;
        a.delta = prev.delta;
        a.head = prev.head;
        a.positions = prev.positions;
        a.rules = prev.rules;
    } else {
        if a.document.is_none() {
            a.positions
                .retain(|k, _| a.delta.get(k) == prior.and_then(|m| m.get(k)));
        }
        a.advance(node, &format!("input:{}", p.input_id))?;
        a.installed = a.head.clone();
        a.installed_delta = a.delta.clone();
    }
    if let Some(prev) = old.filter(|m| m.participating && a.document.is_none()) {
        a.stacked_parent = stack::next(node, &a, prev, &baseline, &p.receiving)?;
    }
    let mut view = a.clone();
    if let Some(stack) = &a.stacked_parent {
        view.delta = stack.view.clone();
    }
    maintenance::with_scope_read(node, &trees::chain::scope_key(&view), || {
        trees::reset(node, &view, &baseline)
    })?;
    // Retain the previous immutable publication until its successor seals.
    a.save(node)?;
    Ok(json!(a.work(node)?))
}
fn bind(node: &Node, task: &str, data: &Value) -> Result<Value> {
    let mut a = Author::checked(node, task, data)?;
    let session = id(field(data, "session")?)?;
    ensure!(
        a.open && a.session.as_deref().is_none_or(|s| s == session),
        "Session fenced"
    );
    launch::check(node, task, session, data)?;
    let gate = node.lock(&format!("joint.session.{session}"));
    let _guard = gate.lock();
    if let Some(prev) = node.get(SESSION, session)? {
        ensure!(prev["task"] == task, "Session owned by another task");
    }
    a.session = Some(session.to_string());
    a.save(node)?;
    node.put(
        SESSION,
        session,
        &json!({"task":task,"job":a.job,"epoch":a.epoch}),
    )?;
    drop(_guard);
    launch::clear(node, task)?;
    Ok(json!(true))
}
fn checkpoint(node: &Node, task: &str, data: &Value) -> Result<Value> {
    let mut a = Author::checked(node, task, data)?;
    let cancel = data["cancel"] == true;
    let base = a.baseline(node)?;
    if cancel {
        a.open = false;
        a.participating = false;
        a.save(node)?;
        stack::withdraw(node, &a)?;
        integration::remove(node, &a)?;
        return Ok(json!({"revision":a.installed,"cancelled":true,
            "inventory":digest(&trees::inventory(&base,&a.installed_delta))}));
    }
    let view_delta = if let Some(stack) = &a.stacked_parent {
        stack.view.clone()
    } else {
        a.delta.clone()
    };
    let before = trees::inventory(&base, &view_delta);
    let after = trees::scan(node, &a, Some(&before))?;
    let changed = trees::diff(&before, &after);
    let changed_keys: Set<String> = changed.keys().cloned().collect();
    review::check_writes(&a, &changed_keys)?;
    for key in changed.keys() {
        ensure!(!a.links.contains(key), "Tracked links are read-only");
        ensure!(
            a.path_for(&a, key).is_some(),
            "File outside bound repositories"
        );
    }
    let next = if let Some(stack) = &a.stacked_parent {
        alignment::independent(node, &a, stack, &base, &after)?
    } else {
        trees::diff(&base, &after)
    };
    if let Some(name) = a.document.as_deref() {
        if !a.positions.contains_key(name) {
            let before_body = trees::read(node, &a.id, trees::entry(&base, &a.delta, name))?;
            let after_body = trees::read(node, &a.id, after.get(name))?;
            if let Some(positions) = document::independent(&a, &before_body, &after_body)? {
                a.positions.insert(name.to_owned(), positions);
            }
        }
    }
    if next != a.delta {
        a.delta = next;
        a.advance(node, "checkpoint")?;
    }
    if data["stop"] == true && a.open {
        a.turns += 1;
        if a.first_seal == 0 {
            a.first_seal = chrono::Utc::now().timestamp_micros();
        }
        if a.document.is_none() && a.session.is_some() && a.delta.is_empty() && a.rules.is_empty() {
            a.failed.insert("unchanged".into());
        }
        a.open = false;

        a.save(node)?;
    }
    if a.installed != a.head {
        trees::install(node, &a, &base)?;
        a.installed = a.head.clone();
        a.installed_delta = a.delta.clone();
        a.save(node)?;
    }
    // A document preview may read the last immutable stage even while its
    // author is writing. Delivery still requires a completed turn.
    if !a.open || a.document.is_some() {
        let started = std::time::Instant::now();
        integration::publish(node, &a)?;
        eprintln!(
            "workspace-phase task={} collision_ms={}",
            a.id,
            started.elapsed().as_millis()
        );
    }
    let mut result = proof::evidence(node, &a)?;
    result["revision"] = json!(a.installed);
    result["cancelled"] = json!(!a.participating);
    result["inventory"] = json!(digest(&trees::inventory(&base, &a.installed_delta)));
    Ok(result)
}

fn withdraw(node: &Node, task: &str) -> Result<Value> {
    launch::clear(node, task)?;
    if node.get(AUTHOR, task)?.is_some() {
        let mut a = Author::lookup(node, task)?;
        a.open = false;
        a.participating = false;
        a.save(node)?;
        stack::withdraw(node, &a)?;
        integration::remove(node, &a)?;
    }
    Ok(json!(true))
}
pub fn release(node: &Node, task: &str) -> Result<()> {
    id(task)?;
    let lock = node.lock(&format!("joint.author.{task}"));
    let _guard = lock.lock();
    let scope = node
        .get(AUTHOR, task)?
        .and_then(|raw| serde_json::from_value::<Author>(raw).ok())
        .map(|author| trees::chain::scope_key(&author));
    let run = || -> Result<()> {
        launch::clear(node, task)?;
        withdraw(node, task)?;
        #[cfg(target_os = "linux")]
        if node.strategy == "xfs_reflink" {
            crate::overlay::detach(node, &child(&node.root, &format!("joint-work/{task}"))?)?;
        }
        for (sid, binding) in node.list(SESSION)? {
            if binding["task"] == task {
                node.delete(SESSION, &sid)?;
            }
        }
        node.delete(AUTHOR, task)?;
        for source in [
            "revision",
            "proof.v2",
            "replay",
            "delivery",
            "review",
            "receipts",
            "approvals",
        ] {
            let history = format!("joint.{source}.{task}");
            node.db
                .lock()
                .execute("DELETE FROM state WHERE ns=?1", [&history])?;
        }
        for folder in ["node/joint", "joint-work"] {
            let path = child(&node.root, &format!("{folder}/{task}"))?;
            if path.try_exists()? {
                fs::remove_dir_all(path)?;
            }
        }
        Ok(())
    };
    match scope {
        Some(scope) => maintenance::with_scope_read(node, &scope, run),
        None => run(),
    }
}
pub fn dispatch(node: &Node, task: &str, action: &str, data: &Value) -> Result<Value> {
    id(task)?;
    let lock = node.lock(&format!("joint.author.{task}"));
    // Remote observation and immutable seed construction do not mutate
    // task state. A long fetch must not contend with the writer.
    let _guard = (!matches!(action, "targets" | "prime" | "evidence")).then(|| lock.lock());
    match action {
        #[cfg(target_os = "linux")]
        "prime" => {
            let workspace = id(field(data, "workspace")?)?;
            let author = Author {
                id: task.to_owned(),
                workspace: workspace.to_owned(),
                repositories: serde_json::from_value(data["repositories"].clone())?,
                ..Default::default()
            };
            maintenance::with_scope_read(node, &trees::chain::scope_key(&author), || {
                trees::layers::prime(node, &author)
            })?;
            Ok(Value::Null)
        }
        "reserve" => launch::reserve(node, task, data),
        "hold" => launch::hold(node, task, data),
        "prepare" => prepare(node, task, serde_json::from_value(data.clone())?),
        "bind" => bind(node, task, data),
        "checkpoint" => checkpoint(node, task, data),
        "withdraw" => {
            let scope = node
                .get(AUTHOR, task)?
                .and_then(|raw| serde_json::from_value::<Author>(raw).ok())
                .map(|author| trees::chain::scope_key(&author));
            match scope {
                Some(scope) => maintenance::with_scope_read(node, &scope, || withdraw(node, task)),
                None => withdraw(node, task),
            }
        }
        "stack" => stack::command(node, &Author::lookup(node, task)?, data),
        "reanchor" => {
            let mut probe = Author::checked(node, task, data)?;
            probe.repositories = serde_json::from_value::<Vec<Repo>>(data["repositories"].clone())?;
            let scope = trees::chain::scope_key(&probe);
            maintenance::with_scope_read(node, &scope, || alignment::reanchor(node, task, data))
        }
        "targets" => {
            let author = Author::lookup(node, task)?;
            ensure!(
                author.participating && author.document.is_none(),
                "Inactive task"
            );
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
            let heads = author
                .repositories
                .iter()
                .map(|repo| {
                    Ok((
                        repo.task_repository_id.clone(),
                        trial::remote(node, repo, deadline)?,
                    ))
                })
                .collect::<Result<Map<_, _>>>()?;
            Ok(json!(heads))
        }
        "evidence" => proof::evidence(node, &Author::lookup(node, task)?),
        "document" => {
            editorial::preview(node, &Author::lookup(node, task)?.review_plan(node)?, data)
        }
        "delivery" => delivery::assess(node, &Author::lookup(node, task)?.review_plan(node)?, data),
        _ => bail!("Unknown joint action"),
    }
}
// Bound expensive checks independently of the task and tool request pools.
// A version-keyed reservation collapses polling bursts across all clients.
#[derive(Default)]
pub(crate) struct Checks {
    sessions: sessions::Sessions,
    pool: parking_lot::Mutex<Option<rayon::ThreadPool>>,
    compute: parking_lot::Mutex<Option<std::sync::Arc<rayon::ThreadPool>>>,
    active: parking_lot::Mutex<Queue>,
    idle: parking_lot::Condvar,
}
#[derive(Default)]
struct Queue {
    closed: bool,
    keys: Set<String>,
}
pub(crate) fn drain(node: &Node) {
    let mut active = node.checks.active.lock();
    active.closed = true;
    while !active.keys.is_empty() {
        node.checks.idle.wait(&mut active);
    }
    node.checks.pool.lock().take();
    node.checks.compute.lock().take();
}
fn compute<T: Send>(node: &Node, work: impl FnOnce() -> Result<T> + Send) -> Result<T> {
    let pool = {
        let mut slot = node.checks.compute.lock();
        if slot.is_none() {
            let size = std::thread::available_parallelism()
                .map_or(1, usize::from)
                .min(4);
            let workers = rayon::ThreadPoolBuilder::new()
                .num_threads(size)
                .thread_name(|i| format!("joint-ast-{i}"))
                .build()?;
            *slot = Some(std::sync::Arc::new(workers));
        }
        std::sync::Arc::clone(slot.as_ref().unwrap())
    };
    pool.install(work)
}
fn schedule(
    node: &Node,
    key: &str,
    job: impl FnOnce() -> Result<()> + Send + 'static,
) -> Result<()> {
    let mut active = node.checks.active.lock();
    if active.closed || node.cancelled() || active.keys.len() >= 16 || active.keys.contains(key) {
        return Ok(());
    }
    let mut workers = node.checks.pool.lock();
    if workers.is_none() {
        *workers = Some(
            rayon::ThreadPoolBuilder::new()
                .num_threads(2)
                .thread_name(|i| format!("joint-check-{i}"))
                .build()?,
        );
    }
    let pool = workers.as_ref().unwrap();
    active.keys.insert(key.into());
    let key = key.to_owned();
    let n = node.clone();
    pool.spawn(move || {
        if !n.cancelled() {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
        }
        let mut active = n.checks.active.lock();
        active.keys.remove(&key);
        if active.keys.is_empty() {
            n.checks.idle.notify_all();
        }
    });
    Ok(())
}
