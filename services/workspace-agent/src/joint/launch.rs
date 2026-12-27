//! A reservation can host a provider session, but never grants tool access.
//! A separate grant may expose one proven file to a single Read.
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
    ensure!(
        path.parent()
            .is_some_and(|dir| dir == node.root.join("workspaces"))
            && node
                .get("workspaces", name)?
                .is_some_and(|v| v["workspace_id"] == a.workspace),
        "Invalid workspace"
    );
    if let Some(state) = node.get("tasks", task)? {
        ensure!(state["workspace"] == name, "Foreign task");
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
    let mut pending = json!({"task":task,"job":data["job"],"epoch":data["epoch"],"pending":true});
    if !gate["read_repos"].is_null() {
        pending["read"] = json!(true);
    }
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
        #[cfg(target_os = "linux")]
        preview::revoke(node, task, &gate)?;
        node.delete(RESERVED, task)?;
    }
    Ok(())
}

// Never occupy a tool worker, task mutex or a SQL transaction while waiting.
pub(crate) async fn wait(node: &Node, data: &Value) -> Result<Option<Value>> {
    #[cfg(target_os = "linux")]
    let mut offered = false;
    #[cfg(target_os = "linux")]
    let arrival = chrono::Utc::now().timestamp_millis();
    #[cfg(target_os = "linux")]
    let start = std::time::Instant::now();
    let sid = id(field(data, "sid")?)?.to_owned();
    let until = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        let n = node.clone();
        let key = sid.clone();
        let row = crate::server::blocking(move || n.get(SESSION, &key)).await?;
        let Some(binding) = row.filter(|v| v["pending"] == true) else {
            return Ok(None);
        };
        #[cfg(target_os = "linux")]
        if !offered && data["tool"] == "read" && binding["read"] == true {
            offered = true;
            let task = id(field(&binding, "task")?)?.to_owned();
            let lookup_ms = start.elapsed().as_millis();
            let slot = node.tool_starts.clone().acquire_owned().await?;
            let slot_ms = start.elapsed().as_millis() - lookup_ms;
            let n = node.clone();
            let request = data.clone();
            let result = crate::server::blocking(move || {
                let _slot = slot;
                let worker_ms = start.elapsed().as_millis() - lookup_ms - slot_ms;
                eprintln!("workspace-phase task={task} first_read=arrival at={arrival} lookup_ms={lookup_ms} slot_ms={slot_ms} worker_ms={worker_ms}");
                preview::begin(&n, &binding, &request)
            })
            .await?;
            if result.is_some() {
                return Ok(result);
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = binding;
        if tokio::time::Instant::now() >= until {
            return Err(crate::fault(
                503,
                "WORKSPACE_PREPARING",
                "任务目录仍在准备中。",
            ));
        }
        tokio::time::sleep(std::time::Duration::from_millis(220)).await;
    }
}
