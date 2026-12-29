//! A reservation can host a provider session, but never grants tool access.
//! Only bind() on the verified author replaces a pending session record.
use super::*;
pub(super) const RESERVED: &str = "joint.reserved";

// Pin the requested repository identities before Git resolves immutable
// commits. A reservation grants no repository access, even for a warm SHA.
pub(super) fn identity(repos: &[Repo]) -> Value {
    let mut keys: Vec<_> = repos
        .iter()
        .map(|r| {
            (
                &r.task_repository_id,
                &r.repository_id,
                &r.rel_path,
                &r.branch_name,
                crate::storage::repo_key(&r.repo_url),
            )
        })
        .collect();
    keys.sort();
    json!(keys)
}
pub(super) fn verify_scope(node: &Node, task: &str, p: &Prepare) -> Result<()> {
    if let Some(g) = node.get(RESERVED, task)? {
        ensure!(
            g["job"] == p.job
                && g["epoch"] == p.epoch
                && g["workspace"] == p.workspace
                && !g["session"].is_null()
                && p.document.is_none()
                && g["scope"] == identity(&p.repositories),
            "Reserved workspace changed"
        );
    }
    Ok(())
}

pub(super) fn reserve(node: &Node, task: &str, data: &Value) -> Result<Value> {
    let a = Author {
        id: task.to_owned(),
        job: id(field(data, "job")?)?.to_owned(),
        epoch: data["epoch"].as_u64().context("Missing launch epoch")?,
        workspace: id(field(data, "workspace")?)?.to_owned(),
        repositories: serde_json::from_value(data["repositories"].clone())?,
        ..Default::default()
    };
    ensure!(
        !a.repositories.is_empty() && a.epoch > 0 && node.get(AUTHOR, task)?.is_none(),
        "Invalid initial author"
    );
    let name = field(data, "workspace_path")?;
    let path = Path::new(name);
    let workspace_key = crate::storage::workspace_key(path)?;
    ensure!(
        path.parent()
            .is_some_and(|dir| dir == node.root.join("workspaces"))
            && node
                .get("workspaces", &workspace_key)?
                .is_some_and(|v| v["workspace_id"] == a.workspace),
        "Invalid workspace"
    );
    if let Some(state) = node.get("tasks", task)? {
        let task_workspace = Path::new(
            state["workspace"]
                .as_str()
                .context("Missing task workspace")?,
        );
        ensure!(
            crate::storage::workspace_key(task_workspace)? == workspace_key,
            "Foreign task"
        );
    }
    let scope = identity(&a.repositories);
    let path = a.work(node)?;
    if let Some(prev) = node.get(RESERVED, task)? {
        ensure!(
            prev["job"] == a.job
                && prev["epoch"] == a.epoch
                && prev["workspace"] == a.workspace
                && prev["scope"] == scope,
            "Launch fenced"
        );
    }
    fs::create_dir_all(&path)?;
    ensure!(
        fs::read_dir(&path)?.next().is_none(),
        "Expected unopened workspace"
    );
    if node.get(RESERVED, task)?.is_none() {
        node.put(
            RESERVED,
            task,
            &json!({"job":a.job,"epoch":a.epoch,"workspace":a.workspace,"scope":scope}),
        )?;
    }
    Ok(json!(path))
}

pub(super) fn hold(node: &Node, task: &str, data: &Value) -> Result<Value> {
    let mut gate = node.get(RESERVED, task)?.context("Missing launch")?;
    let session = id(field(data, "session")?)?;
    let lock = node.lock(&format!("joint.session.{session}"));
    let _guard = lock.lock();
    ensure!(
        gate["job"] == data["job"]
            && gate["epoch"] == data["epoch"]
            && (gate["session"].is_null() || gate["session"] == session)
            && node.get(AUTHOR, task)?.is_none(),
        "Launch fenced"
    );
    let pending = json!({"task":task,"job":data["job"],"epoch":data["epoch"],"pending":true});
    ensure!(
        node.get(SESSION, session)?.is_none_or(|v| v == pending),
        "Session bound"
    );
    gate["session"] = json!(session);
    node.put(RESERVED, task, &gate)?;
    node.put(SESSION, session, &pending)?;
    Ok(json!(true))
}

pub(super) fn check(node: &Node, task: &str, session: &str, data: &Value) -> Result<()> {
    if let Some(gate) = node.get(RESERVED, task)? {
        ensure!(
            gate["job"] == data["job"]
                && gate["epoch"] == data["epoch"]
                && gate["session"] == session,
            "Wrong launch session"
        );
    }
    Ok(())
}

pub(super) fn clear(node: &Node, task: &str) -> Result<()> {
    if let Some(gate) = node.get(RESERVED, task)? {
        if let Some(sid) = gate["session"].as_str() {
            let lock = node.lock(&format!("joint.session.{sid}"));
            let _guard = lock.lock();
            if node
                .get(SESSION, sid)?
                .is_some_and(|v| v["pending"] == true && v["task"] == task)
            {
                node.delete(SESSION, sid)?;
            }
        }
        node.delete(RESERVED, task)?;
    }
    Ok(())
}
