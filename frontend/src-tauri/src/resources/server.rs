use super::*;
use axum::{
    body::to_bytes,
    extract::{Request, State},
    http::StatusCode,
    Json, Router,
};
use journal::Journal;
use subtle::ConstantTimeEq;
use tokio::sync::oneshot;
type Response = (StatusCode, Json<Value>);
fn message(status: StatusCode, detail: &str) -> Response {
    (status, Json(json!({"detail":detail})))
}
struct Host {
    db: Journal,
    auth: [u8; 32],
    identity: Value,
    io: Arc<tokio::sync::Semaphore>,
}
pub struct Server {
    stop: Option<oneshot::Sender<()>>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Drop for Server {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}
impl Server {
    pub fn running(&self) -> bool {
        self.worker.as_ref().is_some_and(|h| !h.is_finished())
    }
    pub fn start(dir: &Path, listener: TcpListener) -> Result<Self> {
        let c = read(dir.join("host.json"))?;
        let token = s(&c["token"]);
        ensure!(
            token.len() >= 32,
            "Invalid desktop local resource configuration"
        );
        let db = Journal::open(dir)?;
        let identity = read(dir.join("identity.json"))?;
        let host = Arc::new(Host {
            db,
            auth: Sha256::digest(format!("Bearer {token}")).into(),
            identity,
            io: Arc::new(tokio::sync::Semaphore::new(2)),
        });
        let router = Router::new().fallback(serve).with_state(host);
        let (tx, rx) = oneshot::channel();
        listener.set_nonblocking(true)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let listener = {
            let _ctx = runtime.enter();
            tokio::net::TcpListener::from_std(listener)?
        };
        let worker = thread::spawn(move || {
            runtime.block_on(async {
                tokio::select! {_ = rx=>{}, _=async{let _=axum::serve(listener,router).await;}=>{}}
            })
        });
        Ok(Self {
            stop: Some(tx),
            worker: Some(worker),
        })
    }
}
async fn serve(State(host): State<Arc<Host>>, req: Request) -> Response {
    let auth = req
        .headers()
        .get("authorization")
        .map(|x| x.as_bytes())
        .unwrap_or_default();
    if !bool::from(Sha256::digest(auth)[..].ct_eq(&host.auth)) {
        return message(StatusCode::UNAUTHORIZED, "Resource credential required");
    }
    let path = req.uri().path().to_string();
    let uri = req.uri().clone();
    let get = req.method() == "GET";
    if get && path == "/v1/identity" {
        return (
            StatusCode::OK,
            Json(
                json!({"host_id":host.identity["host_id"],"implementation":"rust","protocol_version":2,"platform":if cfg!(windows){"nt"}else{"posix"},"capabilities":["provision","checkpoint","materialize","generate_patch","apply_patch","restore","release","skills","documents","roots_grant","repository_details"]}),
            ),
        );
    }
    if !(get && path.starts_with("/v1/operations/")
        || req.method() == "POST"
            && matches!(
                path.as_str(),
                "/v1/operations" | "/v1/roots/grant" | "/v1/repositories/inspect"
            ))
    {
        return message(StatusCode::NOT_FOUND, "Not found");
    }
    let Ok(b) = to_bytes(req.into_body(), 64 * 1024 * 1024).await else {
        return message(StatusCode::PAYLOAD_TOO_LARGE, "Request too large");
    };
    let permit = if get {
        None
    } else {
        host.io.clone().acquire_owned().await.ok()
    };
    let runtime = host.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<Response> {
        // A client disconnect must not free capacity while the disk worker is running.
        let _permit = permit;
        let _work = process::Work::start()?;
        let db = &runtime.db;
        let value = if get {
            let url = reqwest::Url::parse(&format!("http://localhost{uri}"))?;
            let params: HashMap<_, _> = url.query_pairs().collect();
            let Some(v) = db.lookup(
                &path[15..],
                params.get("task_id").map(|x| x.as_ref()),
                params.get("resource_id").map(|x| x.as_ref()),
            )?
            else {
                return Ok(message(StatusCode::NOT_FOUND, "Operation not found"));
            };
            v
        } else {
            let p: Value = serde_json::from_slice(&b)?;
            match path.as_str() {
                "/v1/roots/grant" => {
                    let mut items = vec![];
                    for item in arr(&p["roots"])
                        .iter()
                        .chain([&p["workspace_root"]])
                        .chain(arr(&p["repo_roots"]))
                    {
                        if !s(item).trim().is_empty() {
                            items.push(s(item).to_owned())
                        }
                    }
                    match grant(&db.dir, &items, true) {
                        Ok(roots) => json!({"ok":true,"allowed_roots":roots}),
                        Err(e) => return Ok(message(StatusCode::BAD_REQUEST, &e.to_string())),
                    }
                }
                "/v1/repositories/inspect" => db.inspect(&p)?,
                _ => db.execute(p)?,
            }
        };
        Ok((StatusCode::OK, Json(value)))
    })
    .await
    .unwrap_or_else(|e| Err(e.into()));
    result.unwrap_or_else(|e|{let text=e.to_string();(StatusCode::CONFLICT,Json(json!({"detail":{"code":if text.starts_with("EXECUTION_UNKNOWN"){"EXECUTION_UNKNOWN"}else{"RESOURCE_OPERATION_FAILED"},"message":text}})))})
}
