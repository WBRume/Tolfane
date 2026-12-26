//! Each MCP invocation has a short-lived token and a single owning WebSocket.
use crate::{
    fault,
    server::{blocking, valid_token, Reply},
    storage, Node,
};
use anyhow::{ensure, Context, Result};
use axum::{
    extract::{
        ws::{Message, WebSocket},
        Path, State, WebSocketUpgrade,
    },
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::HashMap, fs, path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;
use workspace_core::data_path;

pub type Registry = Mutex<HashMap<Uuid, Arc<Lease>>>;
pub struct Lease {
    token: String,
    directory: Option<PathBuf>,
    tx: mpsc::Sender<Value>,
    pending: Mutex<HashMap<Uuid, oneshot::Sender<Answer>>>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    node_id: String,
    task_id: Option<String>,
    view: Option<Value>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer {
    id: Uuid,
    status: u16,
    body: Value,
}
pub async fn open(
    State(n): State<Node>,
    Path(id): Path<Uuid>,
    socket: WebSocketUpgrade,
) -> Response {
    socket
        .max_message_size(4 << 20)
        .on_upgrade(move |ws| async move {
            let _ = bridge(n, id, ws).await;
        })
}
async fn bridge(n: Node, id: Uuid, mut ws: WebSocket) -> Result<()> {
    let mut shutdown = n.shutdown.subscribe();
    let raw = tokio::time::timeout(Duration::from_secs(5), ws.recv())
        .await?
        .context("disconnected")??;
    let start: Start = serde_json::from_slice(&raw.into_data())?;
    ensure!(start.node_id == n.id, "node mismatch");
    let key = n.lock(&format!("relay:{id}"));
    let (tx, mut out) = mpsc::channel(16);
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let owner = n.clone();
    let (root,reader)=blocking(move||{
   let _guard=key.lock();
   ensure!(owner.relays.lock().get(&id).is_none(),"duplicate lease");
   let reader=if let Some(ref task)=start.task_id{
        crate::segment(task)?;
        ensure!(owner.get("tasks",task)?.is_some(),"unregistered task");
        Some(workspace_core::child(&owner.root,&format!("tasks/{task}"))?)
   }else{None};
   let args=if let Some(view)=&start.view{
     ensure!(view["profile"]==owner.identity(),"workspace mismatch");
     json!({"workspace_path":view["workspace_path"],"preview_id":id,"repositories":view["repositories"],"pins":view["pins"],"relay":true})
   }else{json!({"workspace_path":null,"preview_id":id,"repositories":[],"pins":{},"relay":true})};
   let path=storage::dispatch(&owner,"workspace.preview_prepare",&args)?;
   let root=workspace_core::absolute(std::path::Path::new(path["path"].as_str().context("preview")?))?;
   let reader=if start.view.is_some(){Some(root.clone())}else{reader};
   let leased=reader.is_some();
   owner.relays.lock().insert(id,Arc::new(Lease{token,directory:reader,tx,pending:Default::default()}));
   Ok((root,leased))
 }).await?;
    let lease = n.relays.lock().get(&id).cloned().context("lease ended")?;
    let result=async{
   let ready=json!({"directory":root,"node_reader":reader,"binding":{"type":"http","url":format!("{}/tools/{id}",n.cfg.tool_url.trim_end_matches('/')),"headers":{"Authorization":format!("Bearer {}",lease.token)}}});
   ws.send(Message::Text(ready.to_string().into())).await?;
   loop {
     tokio::select!{
       _=shutdown.changed()=>break,
       msg=out.recv()=>match msg{Some(v)=>ws.send(Message::Text(v.to_string().into())).await?,None=>break},
       msg=ws.recv()=>match msg{
         Some(Ok(Message::Text(v)))=>{
           let answer:Answer=serde_json::from_str(&v)?;
           if let Some(waiter)=lease.pending.lock().remove(&answer.id){let _=waiter.send(answer);}
         }
         Some(Ok(Message::Ping(_)|Message::Pong(_)))=>continue,
         _=>break,
       }
     }
   }
   Ok::<(),anyhow::Error>(())
 }.await;
    lease.pending.lock().clear();
    let owner = n.clone();
    let _ = blocking(move || {
        storage::dispatch(
            &owner,
            "workspace.preview_release",
            &json!({"preview_id":id}),
        )
    })
    .await;
    n.relays.lock().remove(&id);
    result
}
struct Waiter(Arc<Lease>, Uuid);
impl Drop for Waiter {
    fn drop(&mut self) {
        self.0.pending.lock().remove(&self.1);
    }
}
pub async fn invoke(
    State(n): State<Node>,
    Path(id): Path<Uuid>,
    h: HeaderMap,
    body: axum::body::Bytes,
) -> Reply<Response> {
    let lease = n
        .relays
        .lock()
        .get(&id)
        .cloned()
        .filter(|item| valid_token(&h, &item.token))
        .ok_or_else(|| fault(401, "UNAUTHORIZED", "无效的工具凭证。"))?;
    if h.contains_key(header::ORIGIN) {
        return Err(fault(403, "ORIGIN", "禁止浏览器调用。").into());
    }
    let headers: HashMap<_, _> = ["mcp-name", "mcp-protocol-version", "mcp-method", "accept"]
        .iter()
        .filter_map(|name| Some((*name, h.get(*name)?.to_str().ok()?)))
        .collect();
    let payload: Value =
        serde_json::from_slice(&body).map_err(|_| fault(400, "BAD_JSON", "无效的工具请求。"))?;
    let key = Uuid::new_v4();
    let (sender, rx) = oneshot::channel();
    {
        let mut queue = lease.pending.lock();
        if queue.len() >= 16 {
            return Err(fault(429, "BUSY", "工具调用繁忙。").into());
        }
        queue.insert(key, sender);
    }
    let _waiter = Waiter(lease.clone(), key);
    lease
        .tx
        .try_send(json!({"id":key,"request":payload,"headers":headers}))
        .map_err(|_| fault(410, "CLOSED", "工具连接已关闭。"))?;
    let answer = tokio::time::timeout(Duration::from_secs(300), rx)
        .await
        .map_err(|_| fault(504, "TIMEOUT", "工具调用超时。"))?
        .map_err(|_| fault(410, "CLOSED", "工具连接已关闭。"))?;
    let status = match answer.status {
        200 => StatusCode::OK,
        400 => StatusCode::BAD_REQUEST,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    Ok((
        status,
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(answer.body),
    )
        .into_response())
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Query {
    path: String,
    start_line: usize,
    max_lines: usize,
}
fn restricted(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.starts_with(".env")
        || matches!(
            lower.as_str(),
            ".git" | ".ssh" | ".aws" | "node_modules" | ".venv" | "venv" | ".workspace-meta"
        )
}
fn contents(base: PathBuf, q: Query) -> Result<Value> {
    let invalid = || {
        fault(
            422,
            "WORKSPACE_PATH_OUTSIDE_MOUNT",
            "WORKSPACE_PATH_OUTSIDE_MOUNT",
        )
    };
    if q.path.len() > 1000 || q.start_line == 0 || !(1..=500).contains(&q.max_lines) {
        return Err(invalid());
    }
    let path = if q.path == "." {
        workspace_core::absolute(&base)?
    } else {
        data_path(&base, &q.path).map_err(|_| invalid())?
    };
    if q.path.split(['/', '\\']).any(restricted) {
        return Err(fault(
            422,
            "WORKSPACE_PATH_RESTRICTED",
            "WORKSPACE_PATH_RESTRICTED",
        ));
    }
    if path.is_dir() {
        let mut entries = Vec::new();
        for e in fs::read_dir(path)? {
            let item = e?;
            let name = item.file_name().to_string_lossy().to_string();
            if restricted(&name) || workspace_core::link(&item.path().symlink_metadata()?) {
                continue;
            }
            entries.push(name + if item.file_type()?.is_dir() { "/" } else { "" });
        }
        entries.sort();
        let truncated = entries.len() > 1000;
        entries.truncate(1000);
        return Ok(json!({"kind":"directory","entries":entries,"truncated":truncated}));
    }
    if !path.is_file() {
        return Err(fault(
            422,
            "WORKSPACE_FILE_NOT_FOUND",
            "WORKSPACE_FILE_NOT_FOUND",
        ));
    }
    let file = fs::File::open(&path)?;
    use std::io::Read;
    let mut bytes = Vec::new();
    file.take(2_000_001).read_to_end(&mut bytes)?;
    if bytes.len() > 2_000_000 {
        return Err(fault(
            422,
            "WORKSPACE_FILE_TOO_LARGE",
            "WORKSPACE_FILE_TOO_LARGE",
        ));
    }
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| fault(422, "WORKSPACE_FILE_NOT_UTF8", "WORKSPACE_FILE_NOT_UTF8"))?;
    let lines = text
        .lines()
        .skip(q.start_line - 1)
        .take(q.max_lines)
        .collect::<Vec<_>>()
        .join("\n");
    Ok(
        json!({"kind":"file","path":q.path,"start_line":q.start_line,"total_lines":text.lines().count(),"text":lines}),
    )
}
pub async fn read(
    State(n): State<Node>,
    Path(id): Path<Uuid>,
    Json(q): Json<Query>,
) -> Reply<Json<Value>> {
    let root = n
        .relays
        .lock()
        .get(&id)
        .and_then(|l| l.directory.clone())
        .ok_or_else(|| fault(410, "CLOSED", "工具连接已关闭。"))?;
    Ok(Json(blocking(move || contents(root, q)).await?))
}
