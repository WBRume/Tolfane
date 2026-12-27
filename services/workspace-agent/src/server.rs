use crate::{
    binary, failure, fault, joint, protocol::Request, relay, segment, state::Job, storage, Node,
};
use anyhow::{ensure, Result};
use axum::{
    body::Body,
    extract::{DefaultBodyLimit, FromRequest, Path, State},
    http::{header, HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::{
    net::SocketAddr,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::sync::watch;
use uuid::Uuid;
use workspace_core::sha;

pub(crate) struct Error(pub anyhow::Error);
pub(crate) type Reply<T> = std::result::Result<T, Error>;
impl From<anyhow::Error> for Error {
    fn from(e: anyhow::Error) -> Self {
        Self(e)
    }
}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let error = failure(&self.0);
        let status = StatusCode::from_u16(error["status_code"].as_u64().unwrap_or(500) as u16)
            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        (status, Json(json!({"detail":error}))).into_response()
    }
}
pub(crate) fn valid_token(h: &HeaderMap, expected: &str) -> bool {
    use subtle::ConstantTimeEq;
    let Some(bearer) = h
        .get(header::AUTHORIZATION)
        .and_then(|v| v.as_bytes().strip_prefix(b"Bearer "))
    else {
        return false;
    };
    !expected.is_empty() && bool::from(sha(bearer).as_bytes().ct_eq(sha(expected).as_bytes()))
}
async fn auth(State(n): State<Node>, req: axum::extract::Request, next: Next) -> Response {
    let token = if req.uri().path().starts_with("/joint/") {
        &n.cfg.joint_token
    } else {
        &n.cfg.token
    };
    if !valid_token(req.headers(), token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"detail":"Unauthorized"})),
        )
            .into_response();
    }
    next.run(req).await
}
pub(crate) fn routes(node: Node) -> Router {
    let mut api = Router::new();
    if node.cfg.bind.ip().is_loopback() {
        api = api.route("/joint/{action}", post(tool));
    }
    api.route("/health", get(health))
        .route("/operations", post(start))
        .route("/operations/{id}", get(status).delete(cancel))
        .route("/operations/{id}/events", get(events))
        .route("/relays/{id}", get(relay::open))
        .route("/relays/{id}/read", post(relay::read))
        .merge(binary::routes())
        .layer(DefaultBodyLimit::max(96 * 1024 * 1024))
        .layer(middleware::from_fn_with_state(node.clone(), auth))
        .route(
            "/tools/{id}",
            post(relay::invoke).layer(DefaultBodyLimit::max(4 * 1024 * 1024)),
        )
        .with_state(node)
}
async fn health(State(node): State<Node>) -> Reply<Json<Value>> {
    let mut result = node.identity();
    let disk = fs2::statvfs(&node.root).map_err(anyhow::Error::from)?;
    result["capacity"] = json!({"total":disk.total_space(),"used":disk.total_space()-disk.free_space(),"free":disk.available_space()});
    Ok(Json(result))
}
async fn tool(
    State(node): State<Node>,
    Path(action): Path<String>,
    Json(input): Json<Value>,
) -> Reply<Json<Value>> {
    // A slow prepare or another author waiting for a concurrent shell must
    // never consume the slots needed to complete that shell or close its call.
    if action == "begin" && input["sid"].is_string() {
        if let Some(grant) = joint::launch::wait(&node, &input).await? {
            return Ok(Json(grant));
        }
    }
    let lane = match action.as_str() {
        "begin" => &node.tool_starts,
        "exec" => &node.scripts,
        "end" | "abort" => &node.tool_finishes,
        _ => return Err(fault(404, "UNKNOWN_TOOL_ACTION", "工具操作不存在。").into()),
    };
    let ready = std::time::Instant::now();
    let permit = lane
        .clone()
        .acquire_owned()
        .await
        .map_err(anyhow::Error::from)?;
    let result = blocking(move || {
        let _slot = permit;
        let out = joint::tool(&node, &action, &input);
        if ready.elapsed().as_millis() >= 200 {
            eprintln!(
                "workspace-phase tool={action} ok={} ms={}",
                out.is_ok(),
                ready.elapsed().as_millis()
            );
        }
        out
    })
    .await?;
    Ok(Json(result))
}
pub(crate) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(f).await?
}
fn dispatch(n: &Node, op: &str, p: &Value) -> Result<Value> {
    if !op.starts_with("task.") {
        return storage::dispatch(n, op, p);
    }
    let task = p["task_id"]
        .as_str()
        .ok_or_else(|| fault(400, "TASK_REQUIRED", "缺少任务标识。"))?;
    segment(task)?;
    // Session reservations and revocation use only the author/session locks, never
    // activate a task or wait for repository checkout. No other operation
    // may bypass the storage lifecycle lock.
    let action = p["action"].as_str().unwrap_or_default();
    if op == "task.joint" && matches!(action, "reserve" | "hold" | "withdraw" | "grant_read") {
        return joint_request(n, task, action, &p["data"]);
    }
    let gate = n.lock(&format!("task:{task}"));
    let _guard = loop {
        ensure!(!n.cancelled(), "cancelled");
        if let Some(guard) = gate.try_lock_for(Duration::from_millis(80)) {
            break guard;
        }
    };
    ensure!(!n.cancelled(), "cancelled");
    match op {
        "task.release" => {
            joint::release(n, task)?;
            let out = storage::dispatch(n, op, p)?;
            binary::archive(n, task)?;
            return Ok(out);
        }
        "task.materialize" | "task.register" | "task.activate" | "task.hibernate" => {
            return storage::dispatch(n, op, p)
        }
        "task.archive_snapshots" | "task.prune" | "task.asset_remove" => (),
        "task.snapshot"
            if matches!(
                p["action"].as_str(),
                Some("exists" | "cleanup" | "cleanup_dsh")
            ) => {}
        "task.repository_update" if p["action"] == "discard" => (),
        "task.human_delta" if p["source_type"] != "FILE_PATH" => (),
        "task.collaboration"
            if matches!(
                p["action"].as_str(),
                Some(
                    "has"
                        | "describe"
                        | "validate"
                        | "read_journal"
                        | "write_journal"
                        | "input_journals"
                        | "attach_content"
                        | "record"
                        | "bind"
                )
            ) => {}
        _ => storage::activate(n, task)?,
    }
    if op == "task.joint" {
        return joint_request(n, task, action, &p["data"]);
    }
    crate::disk::dispatch(n, op, p)
}
fn joint_request(n: &Node, task: &str, action: &str, data: &Value) -> Result<Value> {
    if n.cfg.joint_token.is_empty() || n.strategy != "xfs_reflink" {
        return Err(fault(
            409,
            "JOINT_UNAVAILABLE",
            "联合执行需要已配置的 XFS 节点。",
        ));
    }
    joint::dispatch(n, task, action, data)
}
mod receipts;
use receipts::{lookup, Receipt};
fn existing(n: &Node, id: &str) -> Result<Value> {
    let jobs = n.jobs.lock();
    if let Some(j) = jobs.get(id) {
        return Ok(j.events.borrow().clone());
    }
    let record =
        lookup(n, id, None)?.ok_or_else(|| fault(404, "UNKNOWN_OPERATION", "操作不存在。"))?;
    Ok(terminal_record(record))
}
fn terminal_record(record: Value) -> Value {
    if record["status"] == "ACTIVE" {
        json!({"status":"FAILED","failure":{"code":"WORKSPACE_OPERATION_UNCONFIRMED","status_code":503,"message":"操作回执写入失败。"}})
    } else {
        record
    }
}
fn submit(n: &Node, req: Request) -> Result<watch::Receiver<Value>> {
    if req.node != n.id {
        return Err(fault(
            409,
            "WORKSPACE_AGENT_MISMATCH",
            "执行节点标识不匹配。",
        ));
    }
    let value = serde_json::to_value(req.command)?;
    let id = req.id.to_string();
    let hash = sha(serde_json::to_vec(&value)?);
    let mut jobs = n.jobs.lock();
    if let Some(record) = lookup(n, &id, Some(&hash))? {
        if let Some(j) = jobs.get(&id) {
            return Ok(j.events.subscribe());
        }
        return Ok(watch::channel(terminal_record(record)).1);
    }
    let pending = json!({"status":"ACTIVE"});
    n.db.lock().execute(
        "INSERT INTO operations(id,digest,body) VALUES (?,?,?)",
        params![id, hash, pending.to_string()],
    )?;
    let (events, receiver) = watch::channel(pending);
    let job = Arc::new(Job {
        cancel: AtomicBool::new(false),
        events,
    });
    jobs.insert(id.clone(), job.clone());
    let mut worker = n.clone();
    worker.job = Some(job.clone());
    tokio::spawn(async move {
        let mut cancellation = job.events.subscribe();
        let mut shutdown = worker.shutdown.subscribe();
        let permit = tokio::select! {
            biased;
            _ = cancellation.changed() => None,
            _ = shutdown.changed() => None,
            _ = std::future::ready(()), if worker.cancelled() => None,
            slot = worker.workers.clone().acquire_owned() => slot.ok(),
        };
        let execution = worker.clone();
        let output = blocking(move || {
            let _slot = permit.ok_or_else(|| anyhow::anyhow!("cancelled"))?;
            ensure!(!execution.cancelled(), "cancelled");
            let started = std::time::Instant::now();
            let out = dispatch(
                &execution,
                value["op"].as_str().unwrap_or_default(),
                &value["params"],
            );
            if started.elapsed().as_millis() >= 200 {
                let params = &value["params"];
                eprintln!(
                    "workspace-phase task={} op={} action={} ok={} ms={}",
                    params["task_id"],
                    value["op"],
                    params["action"],
                    out.is_ok(),
                    started.elapsed().as_millis()
                );
            }
            out
        })
        .await;
        let mut response = match output {
            Ok(result) => json!({"status":"COMPLETED","result":result}),
            Err(_) if worker.cancelled() => json!({"status":"CANCELLED"}),
            Err(error) => json!({"status":"FAILED","failure":failure(&error)}),
        };
        let last = job.events.borrow().clone();
        if let Some(repo) = last.get("repository") {
            response["repository"] = repo.clone();
            if response["status"] == "FAILED" {
                response["failure"]["repository"] = repo[2].clone();
            }
        }
        let (mut response, receipt) = tokio::task::spawn_blocking(move || {
            let receipt = Receipt::prepare(&response);
            (response, receipt)
        })
        .await
        .unwrap_or_else(|e| (Value::Null, Err(e.into())));
        let mut jobs = worker.jobs.lock();
        if receipt.and_then(|r| r.publish(&worker, &id)).is_err() {
            response = json!({"status":"FAILED","failure":{"code":"WORKSPACE_OPERATION_UNCONFIRMED","status_code":503,"message":"操作回执写入失败。"}});
        }
        job.events.send_replace(response);
        jobs.remove(&id);
    });
    Ok(receiver)
}
async fn start(
    State(node): State<Node>,
    h: HeaderMap,
    req: axum::extract::Request,
) -> Reply<Json<Value>> {
    let Json(input) = Json::<Request>::from_request(req, &node)
        .await
        .map_err(|_| fault(422, "INVALID_COMMAND", "工作区操作参数不符合契约。"))?;
    let mut rx = submit(&node, input)?;
    if h.get("prefer").is_none_or(|v| v != "respond-async") {
        while rx.borrow().get("status") == Some(&json!("ACTIVE")) {
            rx.changed().await.map_err(anyhow::Error::from)?;
        }
    }
    let result = rx.borrow().clone();
    Ok(Json(result))
}
async fn status(State(n): State<Node>, Path(id): Path<Uuid>) -> Reply<Json<Value>> {
    Ok(Json(existing(&n, &id.to_string())?))
}
async fn cancel(State(n): State<Node>, Path(id): Path<Uuid>) -> Reply<Json<Value>> {
    let id = id.to_string();
    let jobs = n.jobs.lock();
    if let Some(job) = jobs.get(&id) {
        job.cancel.store(true, Ordering::Release);
        job.events.send_modify(|_| {});
        return Ok(Json(job.events.borrow().clone()));
    }
    let state = json!({"status":"CANCELLED"});
    n.db.lock()
        .execute(
            "INSERT OR IGNORE INTO operations(id,digest,body) VALUES (?1,'',?2)",
            params![id, state.to_string()],
        )
        .map_err(anyhow::Error::from)?;
    Ok(Json(terminal_record(
        lookup(&n, &id, None)?.unwrap_or(state),
    )))
}
async fn events(State(n): State<Node>, Path(id): Path<Uuid>) -> Reply<Response> {
    let id = id.to_string();
    let rx = n.jobs.lock().get(&id).map(|job| job.events.subscribe());
    let rx = match rx {
        Some(r) => r,
        None => watch::channel(existing(&n, &id)?).1,
    };
    let stream =
        futures_util::stream::unfold((rx, true, false), |(mut r, first, done)| async move {
            if done {
                return None;
            }
            if !first
                && matches!(
                    tokio::time::timeout(Duration::from_secs(1), r.changed()).await,
                    Ok(Err(_))
                )
            {
                return None;
            }
            let update = r.borrow_and_update().clone();
            let done = update["status"] != "ACTIVE";
            Some((
                Ok::<_, std::convert::Infallible>(format!("{update}\n")),
                (r, false, done),
            ))
        });
    Ok((
        [(header::CONTENT_TYPE, "application/x-ndjson")],
        Body::from_stream(stream),
    )
        .into_response())
}
async fn stop(n: Node) {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {_=term.recv()=>{},_=tokio::signal::ctrl_c()=>{}}
        } else {
            let _ = tokio::signal::ctrl_c().await;
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
    n.shutdown.send_replace(true);
    n.workers.close();
}
pub async fn serve(n: Node, bind: SocketAddr) -> Result<()> {
    let listener = tokio::net::TcpListener::bind(bind).await?;
    println!("workspace-agent listening {}", listener.local_addr()?);
    let local = if !n.cfg.joint_token.is_empty() && !bind.ip().is_loopback() {
        let addr = SocketAddr::from(([127, 0, 0, 1], bind.port()));
        let socket = tokio::net::TcpListener::bind(addr).await?;
        let mut quit = n.shutdown.subscribe();
        let app = Router::new()
            .route("/joint/{action}", post(tool))
            .layer(DefaultBodyLimit::max(16 << 20))
            .layer(middleware::from_fn_with_state(n.clone(), auth))
            .with_state(n.clone());
        Some(tokio::spawn(async move {
            axum::serve(socket, app)
                .with_graceful_shutdown(async move {
                    let _ = quit.changed().await;
                })
                .await
        }))
    } else {
        None
    };
    let mut end = n.shutdown.subscribe();
    let gc = n.clone();
    let cleaner = tokio::spawn(async move {
        loop {
            tokio::select! {
                _=end.changed()=>break,
                _=tokio::time::sleep(Duration::from_secs(gc.cfg.gc_interval))=>{
                    let current=gc.clone();
                    if blocking(move||{
                        receipts::expire(&current)?;
                        storage::gc(&current)
                    }).await.is_err(){eprintln!("workspace maintenance deferred")}
                }
            }
        }
    });
    axum::serve(listener, routes(n.clone()))
        .with_graceful_shutdown(stop(n.clone()))
        .await?;
    while !n.jobs.lock().is_empty() {
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    if let Some(local) = local {
        local.await??;
    }
    cleaner.await?;
    tokio::task::spawn_blocking(move || joint::drain(&n)).await?;
    Ok(())
}

#[cfg(test)]
mod tests;
