//! Immutable per-author deltas over a pinned Git inventory. Only a checked
//! author delta can be installed; the disposable joint view is never exported.
mod compose;
mod converge;
mod delivery;
mod document;
mod editorial;
mod inspection;
pub(crate) mod launch;
mod opinion;
mod ownership;
#[cfg(target_os = "linux")]
mod preview;
mod proof;
mod review;
mod sessions;
mod syntax;
#[cfg(test)]
mod tests;
mod tools;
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
    inventory: Option<String>,
    document: Option<String>,
    #[serde(default)]
    rules: Vec<Value>,
}
#[derive(Clone, Serialize, Deserialize, Default)]
struct Seen {
    entry: Option<Blob>,
    independent: Option<String>,
}
#[derive(Clone, Serialize, Deserialize, Default)]
struct Call {
    id: String,
    request: String,
    replacement: Value,
    tool: String,
    path: String,
    vector: String,
    base: String,
    expected: Option<Blob>,
    previous: Option<Blob>,
    command: Option<String>,
    cwd: String,
    outputs: Option<Set<String>>,
    output_hash: Option<String>,
    exit: Option<i64>,
    started: i64,
    advanced: bool,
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
    input: String,
    delta: Delta,
    view: Delta,
    installed_delta: Delta,
    positions: Positions,
    private: Set<String>,
    links: Set<String>,
    observed: Set<String>,
    seen: Map<String, Seen>,
    clashes: Map<String, Value>,
    proposals: Map<String, Value>,
    rules: Vec<Value>,
    failed: Set<String>,
    conflicts: Map<String, usize>,
    blocked: bool,
    open: bool,
    participating: bool,
    call: Option<Call>,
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
        sessions::notify(node, self);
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
        let raw = node
            .get("joint.anchor", &self.base)?
            .context("Missing pinned anchor")?;
        ensure!(digest(&raw) == self.base, "Corrupt anchor");
        Ok(serde_json::from_value(raw)?)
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
    fn plan(&self, node: &Node) -> Result<Plan> {
        let mut members = vec![self.clone()];
        for mut m in sessions::peers(node, self)? {
            if self.related(&m) {
                if self.open {
                    let rules: Vec<_> = self
                        .rules
                        .iter()
                        .filter(|r| r["editorial"].is_null() && !r["heads"][&m.id].is_null())
                        .cloned()
                        .collect();
                    if !rules.is_empty() && !rules.iter().all(|r| m.rules.contains(r)) {
                        review::project(node, &mut m, &rules)?;
                    }
                }
                members.push(m);
            }
        }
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
                    m.clashes,
                    m.proposals,
                    m.failed,
                    m.epoch,
                    m.private,
                    (!m.rules.is_empty()).then_some(&m.observed)
                ])
            })
            .collect();
        let key = digest(&("review-projection-v1", &stamp));
        Ok(Plan { members, key })
    }
}
#[derive(Clone)]
struct Plan {
    members: Vec<Author>,
    key: String,
}
impl Plan {
    fn owner(&self) -> &Author {
        &self.members[0]
    }
    fn fresh(&self, node: &Node) -> Result<bool> {
        Ok(Author::lookup(node, &self.owner().id)?.plan(node)?.key == self.key)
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
                updated.call = None;
                updated.session = None;
                updated.seen.clear();
                trees::restore(node, &updated, &updated.baseline(node)?)?;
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
        a.workspace == m.workspace
            && a.repositories == m.repositories
            && a.document == m.document
            && a.generation == m.generation
    });
    let path = a.task(node)?;
    ensure!(path.is_dir(), "Missing author directory");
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
        let (base, links) = if let Some(prev) = old {
            (prev.baseline(node)?, prev.links.clone())
        } else {
            trees::anchor(node, &a)?
        };
        a.links = links;
        let input = trees::installed(node, &a)?;
        ensure!(
            Some(digest(&input)) == p.inventory,
            "Unauthorized execution input"
        );
        #[cfg(target_os = "linux")]
        preview::adopt(node, &mut a, &base, &input)?;
        a.delta = trees::diff(&base, &input);
        base
    };
    a.base = digest(&baseline);
    // A shared Git anchor is already persisted before publishing its binding.
    if a.document.is_some()
        || (old.is_none() && !(cfg!(target_os = "linux") && node.strategy == "xfs_reflink"))
    {
        node.put("joint.anchor", &a.base, &json!(baseline))?;
    }
    if let Some(prev) = old {
        ensure!(prev.head == prev.installed, "Uninstalled revision");
        a.head = prev.head.clone();
        a.positions = prev.positions.clone();
        a.private = prev.private.clone();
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
            a.private.retain(|k| a.delta.contains_key(k));
            a.positions
                .retain(|k, _| a.delta.get(k) == prior.and_then(|m| m.get(k)));
            for (k, v) in &a.delta {
                if prior.and_then(|m| m.get(k)) != Some(v) {
                    a.private.insert(k.clone());
                }
            }
        }
        a.advance(node, &format!("input:{}", p.input_id))?;
        a.installed = a.head.clone();
        a.installed_delta = a.delta.clone();
    }
    a.input = digest(&a.delta);
    a.view = a.delta.clone();
    trees::reset(node, &a, &baseline)?;
    let gate = node.lock(&format!("joint.work.{}", a.workspace));
    let _guard = gate.lock();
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
    if (data["stop"] == true && a.open) || cancel {
        // Keep the bounded journal until the last participant reconciles.
        // The seal itself still requires an independent full scan.
        if a.call.is_some() || trees::full_scan(node, &a, None)? != trees::inventory(&base, &a.view)
        {
            a.failed.insert("unsealed".into());
        }
        if !review::reads(&a)?.is_subset(&a.observed) {
            a.failed.insert("decision-not-read".into());
        }
        if !cancel
            && a.document.is_none()
            && a.session.is_some()
            && a.plan(node)?.members.len() > 1
            && digest(&a.delta) == a.input
            && a.delta.keys().all(|name| a.private.contains(name))
            && a.rules.is_empty()
        {
            a.failed.insert("unchanged".into());
        }
        a.open = false;
        a.participating &= !cancel;
        a.call = None;
        let lock = node.lock(&format!("joint.work.{}", a.workspace));
        let _gate = lock.lock();
        a.save(node)?;
    }
    if a.installed != a.head {
        trees::install(node, &a, &base)?;
        a.installed = a.head.clone();
        a.installed_delta = a.delta.clone();
        a.save(node)?;
    }
    let mut result = proof::evidence(node, &a)?;
    result["revision"] = json!(a.installed);
    result["cancelled"] = json!(!a.participating);
    result["inventory"] = json!(digest(&trees::inventory(&base, &a.installed_delta)));
    result["blocked"] = json!(a.blocked);
    Ok(result)
}
fn withdraw(node: &Node, task: &str) -> Result<Value> {
    launch::clear(node, task)?;
    if node.get(AUTHOR, task)?.is_some() {
        let mut a = Author::lookup(node, task)?;
        let lock = node.lock(&format!("joint.work.{}", a.workspace));
        let _guard = lock.lock();
        a.open = false;
        a.participating = false;
        a.call = None;
        a.save(node)?;
    }
    Ok(json!(true))
}
pub fn release(node: &Node, task: &str) -> Result<()> {
    id(task)?;
    let lock = node.lock(&format!("joint.author.{task}"));
    let _guard = lock.lock();
    launch::clear(node, task)?;
    withdraw(node, task)?;
    #[cfg(target_os = "linux")]
    watch::forget(node, task);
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
        "proof",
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
}
pub fn dispatch(node: &Node, task: &str, action: &str, data: &Value) -> Result<Value> {
    id(task)?;
    let lock = node.lock(&format!("joint.author.{task}"));
    #[cfg(target_os = "linux")]
    let _guard = preview::acquire(node, task, action, &lock)?;
    #[cfg(not(target_os = "linux"))]
    let _guard = lock.lock();
    match action {
        #[cfg(target_os = "linux")]
        "grant_read" => preview::grant(node, task, data),
        #[cfg(target_os = "linux")]
        "prime" => {
            let workspace = id(field(data, "workspace")?)?;
            let author = Author {
                id: task.to_owned(),
                workspace: workspace.to_owned(),
                repositories: serde_json::from_value(data["repositories"].clone())?,
                ..Default::default()
            };
            trees::layers::prime(node, &author)?;
            Ok(Value::Null)
        }
        "reserve" => launch::reserve(node, task, data),
        "hold" => launch::hold(node, task, data),
        "prepare" => prepare(node, task, serde_json::from_value(data.clone())?),
        "bind" => bind(node, task, data),
        "checkpoint" => {
            let result = checkpoint(node, task, data)?;
            if data["stop"] == true || data["cancel"] == true {
                let closed = Author::checked(node, task, data)?;
                drop(_guard);
                converge::close(node, &closed)?;
            }
            Ok(result)
        }
        "withdraw" => withdraw(node, task),
        "evidence" => proof::evidence(node, &Author::lookup(node, task)?),
        "document" => editorial::preview(node, &Author::lookup(node, task)?.plan(node)?, data),
        "delivery" => delivery::assess(node, &Author::lookup(node, task)?.plan(node)?, data),
        _ => bail!("Unknown joint action"),
    }
}
pub fn tool(node: &Node, action: &str, data: &Value) -> Result<Value> {
    tools::invoke(node, action, data).map_err(|e| {
        crate::fault(
            409,
            "JOINT_REJECTED",
            &e.to_string().chars().take(220).collect::<String>(),
        )
    })
}

// Bound expensive checks independently of the task and tool request pools.
// A version-keyed reservation collapses polling bursts across all clients.
#[derive(Default)]
pub(crate) struct Checks {
    sessions: sessions::Sessions,
    #[cfg(target_os = "linux")]
    watches: watch::Watches,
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
