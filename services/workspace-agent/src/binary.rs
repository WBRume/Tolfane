use crate::{
    fault, segment,
    server::{blocking, Reply},
    Node,
};
use anyhow::{ensure, Context, Result};
use axum::{
    body::Body,
    extract::{Path, State},
    http::{header, HeaderMap},
    response::{IntoResponse, Response},
    routing::put,
    Json, Router,
};
use futures_util::StreamExt;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    path::{Path as FilePath, PathBuf},
};
use tempfile::NamedTempFile;
use tokio::io::AsyncWriteExt;
use tokio_util::io::ReaderStream;
use workspace_core::{child, rel};

const LIMIT: u64 = 64 * 1024 * 1024;
type AssetKey = (String, String, String, String);
pub fn routes() -> Router<Node> {
    Router::new()
        .route(
            "/files/{task}/objects/{hash}",
            put(put_object).get(get_object),
        )
        .route(
            "/files/{task}/assets/{asset}/{version}/{name}",
            put(put_asset).get(get_asset),
        )
        .route("/files/{task}/copies/{name}", put(copy))
}
fn safe_name(name: &str) -> Result<()> {
    ensure!(
        !name.contains(['\\', '/'])
            && !name.chars().any(char::is_control)
            && name.len() <= 255
            && !name.eq_ignore_ascii_case(".git"),
        "invalid file name"
    );
    rel(name)?;
    Ok(())
}
pub fn object(n: &Node, id: &str, hash: &str) -> Result<PathBuf> {
    segment(id)?;
    ensure!(
        hash.len() == 64
            && hash
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')),
        "invalid digest"
    );
    child(&n.root, &format!("objects/{id}/{}/{hash}", &hash[..2]))
}
pub fn asset(n: &Node, id: &str, a: &str, v: &str, name: &str) -> Result<PathBuf> {
    segment(id)?;
    segment(a)?;
    segment(v)?;
    safe_name(name)?;
    child(&n.root, &format!("assets/{id}/{a}/{v}/{name}"))
}
pub fn archive(n: &Node, id: &str) -> Result<()> {
    segment(id)?;
    let base = child(&n.root, "trash")?;
    fs::create_dir_all(&base)?;
    for dir in ["assets", "objects"] {
        let from = child(&n.root, &format!("{dir}/{id}"))?;
        if from.try_exists()? {
            fs::rename(
                from,
                base.join(format!("{dir}-{id}-{}", uuid::Uuid::new_v4())),
            )?;
        }
    }
    Ok(())
}
fn exists(n: &Node, task: &str) -> Result<()> {
    if n.get("tasks", task)?.is_none() {
        return Err(fault(404, "TASK_NOT_FOUND", "任务不存在。"));
    }
    Ok(())
}
fn too_big() -> anyhow::Error {
    fault(413, "FILE_TOO_LARGE", "传输内容超过文件上限。")
}
async fn receive(n: &Node, h: HeaderMap, b: Body) -> Result<NamedTempFile> {
    let dir = child(&n.root, "transfers")?;
    fs::create_dir_all(&dir)?;
    let raw = NamedTempFile::new_in(&dir)?;
    let mut file = tokio::fs::File::from_std(raw.reopen()?);
    let mut parts = b.into_data_stream();
    let mut total = 0;
    while let Some(part) =
        tokio::time::timeout(std::time::Duration::from_secs(30), parts.next()).await?
    {
        let bytes = part?;
        total += bytes.len() as u64;
        if total > LIMIT + (1 << 20) {
            return Err(too_big());
        }
        file.write_all(&bytes).await?;
    }
    file.flush().await?;
    drop(file);
    match h.get(header::CONTENT_ENCODING).map(|s| s.as_bytes()) {
        None | Some(b"identity") if total <= LIMIT => Ok(raw),
        None | Some(b"identity") => Err(too_big()),
        Some(b"zstd") => {
            blocking(move || {
                let mut dest = NamedTempFile::new_in(dir)?;
                let mut decoder = zstd::stream::read::Decoder::new(raw.reopen()?)?;
                decoder.window_log_max(26)?;
                if std::io::copy(&mut decoder.take(LIMIT + 1), &mut dest)? > LIMIT {
                    return Err(too_big());
                }
                Ok(dest)
            })
            .await
        }
        _ => Err(fault(415, "UNSUPPORTED_CODEC", "未知压缩格式。")),
    }
}
fn digest(file: &FilePath) -> Result<String> {
    let mut hasher = Sha256::new();
    std::io::copy(&mut fs::File::open(file)?.take(LIMIT + 1), &mut hasher)?;
    Ok(hex::encode(hasher.finalize()))
}
async fn store(
    n: Node,
    task: String,
    destination: PathBuf,
    expected: Option<String>,
    mutable: bool,
    h: HeaderMap,
    b: Body,
) -> Reply<Json<Value>> {
    exists(&n, &task)?;
    let _slot = n
        .workers
        .clone()
        .acquire_owned()
        .await
        .map_err(anyhow::Error::from)?;
    let claimed = h
        .get("x-content-sha256")
        .map(|x| x.to_str().unwrap_or_default().to_owned());
    let temp = receive(&n, h, b).await?;
    let response = blocking(move || {
        let checksum = digest(temp.path())?;
        if [expected, claimed]
            .into_iter()
            .flatten()
            .any(|h| h != checksum)
        {
            return Err(fault(422, "HASH_MISMATCH", "内容校验失败。"));
        }
        let size = temp.as_file().metadata()?.len();
        let gate = n.lock(&format!("task:{task}"));
        let _guard = gate.lock();
        exists(&n, &task)?;
        if mutable {
            crate::storage::activate(&n, &task)?;
        }
        let path = workspace_core::absolute(&destination)?;
        fs::create_dir_all(path.parent().context("parent")?)?;
        if mutable || !path.try_exists()? {
            temp.as_file().sync_all()?;
            if mutable {
                temp.persist(&path)?;
            } else {
                temp.persist_noclobber(&path)?;
            }
        } else if size != path.metadata()?.len() || digest(&path)? != checksum {
            return Err(fault(409, "IMMUTABLE_FILE", "版本内容不一致。"));
        }
        let mut value = json!({"size":size,"sha256":checksum});
        if mutable {
            value["path"] = json!(path.to_string_lossy().replace('\\', "/"));
        }
        Ok(value)
    })
    .await?;
    Ok(Json(response))
}
async fn put_object(
    State(n): State<Node>,
    Path((t, s)): Path<(String, String)>,
    h: HeaderMap,
    b: Body,
) -> Reply<Json<Value>> {
    let path = object(&n, &t, &s)?;
    store(n, t, path, Some(s), false, h, b).await
}
async fn put_asset(
    State(n): State<Node>,
    Path((t, a, v, name)): Path<AssetKey>,
    h: HeaderMap,
    b: Body,
) -> Reply<Json<Value>> {
    let path = asset(&n, &t, &a, &v, &name)?;
    store(n, t, path, None, false, h, b).await
}
async fn copy(
    State(n): State<Node>,
    Path((t, name)): Path<(String, String)>,
    h: HeaderMap,
    b: Body,
) -> Reply<Json<Value>> {
    segment(&t)?;
    safe_name(&name)?;
    let path = child(
        &n.root,
        &format!("tasks/{t}/.workspace-meta/diagnosis/{name}"),
    )?;
    store(n, t, path, None, true, h, b).await
}
async fn stream(n: Node, task: String, path: PathBuf, expected: Option<String>) -> Reply<Response> {
    let (file, size, hash) = blocking(move || {
        let gate = n.lock(&format!("task:{task}"));
        let _guard = gate.lock();
        exists(&n, &task)?;
        if let Some(key) = expected.as_deref() {
            crate::disk::pack::materialize(&n, &task, key, &path, true)?;
        }
        let file = fs::File::open(workspace_core::absolute(&path)?)?;
        let meta = file.metadata()?;
        ensure!(meta.is_file() && meta.len() <= LIMIT, "invalid binary");
        let hash = digest(&path)?;
        ensure!(expected.is_none_or(|s| s == hash), "object corrupt");
        Ok((file, meta.len(), hash))
    })
    .await?;
    let s = ReaderStream::with_capacity(tokio::fs::File::from_std(file), 256 * 1024);
    Ok((
        [
            ("content-type", "application/octet-stream".into()),
            ("content-length", size.to_string()),
            ("x-content-sha256", hash),
        ],
        Body::from_stream(s),
    )
        .into_response())
}
async fn get_asset(
    State(n): State<Node>,
    Path((t, a, v, name)): Path<AssetKey>,
) -> Reply<Response> {
    let path = asset(&n, &t, &a, &v, &name)?;
    stream(n, t, path, None).await
}
async fn get_object(
    State(n): State<Node>,
    Path((t, s)): Path<(String, String)>,
) -> Reply<Response> {
    let path = object(&n, &t, &s)?;
    stream(n, t, path, Some(s)).await
}
