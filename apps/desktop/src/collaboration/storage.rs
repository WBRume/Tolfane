//! Compact durable binding storage. Large baseline file inventories live in
//! content-addressed sidecar files keyed by a digest of repository file
//! inventories; the binding JSON keeps only the metadata and a reference, so
//! flag/suspend/stage updates do not rewrite multi-megabyte inventories.
use super::*;

pub(super) const REF_KEY: &str = "workspace_baseline_files_ref";
const MARKER: &str = "$workspace_files_ref";

pub(super) fn repos_files_digest(repos: &[Value]) -> String {
    let mut buf = Vec::with_capacity(2 * 1024 * 1024);
    for r in repos {
        let id = rid(r).as_bytes();
        buf.extend_from_slice(&(id.len() as u32).to_le_bytes());
        buf.extend_from_slice(id);
        let files = arr(&r["files"]);
        buf.extend_from_slice(&(files.len() as u32).to_le_bytes());
        for f in files {
            let mut path = "";
            let mut mode = "";
            let mut sha256 = "";
            let mut content = "";
            let mut size = 0u64;
            if let Some(fields) = f.as_object() {
                for (key, value) in fields {
                    match key.as_str() {
                        "path" => path = value.as_str().unwrap_or(""),
                        "mode" => mode = value.as_str().unwrap_or(""),
                        "sha256" => sha256 = value.as_str().unwrap_or(""),
                        "content_sha256" => content = value.as_str().unwrap_or(""),
                        "size" => size = value.as_u64().unwrap_or(0),
                        _ => {}
                    }
                }
            }
            for value in [path, mode, sha256, content] {
                let bytes = value.as_bytes();
                buf.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
                buf.extend_from_slice(bytes);
            }
            buf.extend_from_slice(&size.to_le_bytes());
        }
    }
    hex::encode(Sha256::digest(&buf))
}

pub(super) fn set_baseline_ref(b: &mut Value) -> Result<()> {
    let baseline = &b["baseline"];
    if baseline.is_object() && baseline["repositories"].is_array() {
        let digest = repos_files_digest(arr(&baseline["repositories"]));
        b[REF_KEY] = json!(digest);
    } else if let Some(fields) = b.as_object_mut() {
        fields.remove(REF_KEY);
    }
    Ok(())
}

pub(super) fn baseline_files_eq(old: &Value, next: &Value) -> bool {
    let (left, right) = (arr(&old["repositories"]), arr(&next["repositories"]));
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(a, b)| rid(a) == rid(b) && transport::files_eq(a, b))
}

fn sidecar(dir: &Path, digest: &str) -> PathBuf {
    dir.join("manifests").join(format!("{digest}.json"))
}

fn write_sidecar(path: &Path, repos: &[Value], digest: &str) -> Result<()> {
    let mut bytes = Vec::with_capacity(1024);
    bytes.extend_from_slice(b"{\"version\":1,\"repositories\":[");
    for (index, r) in repos.iter().enumerate() {
        if index > 0 {
            bytes.push(b',');
        }
        bytes.extend_from_slice(b"{\"task_repository_id\":");
        serde_json::to_writer(&mut bytes, &r["task_repository_id"])?;
        bytes.extend_from_slice(b",\"files\":");
        serde_json::to_writer(&mut bytes, &r["files"])?;
        bytes.push(b'}');
    }
    bytes.extend_from_slice(b"]}");
    ensure!(
        repos_files_digest(repos) == digest,
        "COLLABORATION_BINDING_STORAGE_CHANGED"
    );
    atomic(path, &bytes)
}

pub(super) fn save_binding(dir: &Path, file: &Path, b: &Value) -> Result<Option<PathBuf>> {
    let baseline = &b["baseline"];
    if !baseline.is_object() || !baseline["repositories"].is_array() {
        save(file, b)?;
        return Ok(None);
    }
    let repos = arr(&baseline["repositories"]);
    let digest = match b[REF_KEY].as_str().filter(|v| !v.is_empty()) {
        Some(digest) => digest.to_owned(),
        None => repos_files_digest(repos),
    };
    let path = sidecar(dir, &digest);
    if !path.exists() {
        write_sidecar(&path, repos, &digest)?;
    }
    let mut stored = serde_json::Map::new();
    for (key, value) in b
        .as_object()
        .context("COLLABORATION_BINDING_STORAGE_CHANGED")?
    {
        if key == "baseline" {
            continue;
        }
        stored.insert(key.clone(), value.clone());
    }
    let mut base = serde_json::Map::new();
    for (key, value) in baseline.as_object().unwrap() {
        if key == "repositories" {
            continue;
        }
        base.insert(key.clone(), value.clone());
    }
    let mut stored_repos = Vec::with_capacity(repos.len());
    for r in repos {
        let mut fields = serde_json::Map::new();
        for (key, value) in r
            .as_object()
            .context("COLLABORATION_BINDING_STORAGE_CHANGED")?
        {
            if key == "files" {
                fields.insert(key.clone(), json!({MARKER:digest}));
            } else {
                fields.insert(key.clone(), value.clone());
            }
        }
        stored_repos.push(Value::Object(fields));
    }
    base.insert("repositories".into(), Value::Array(stored_repos));
    stored.insert("baseline".into(), Value::Object(base));
    save(file, &Value::Object(stored))?;
    Ok(Some(path))
}

pub(super) fn read_binding(dir: &Path, file: &Path) -> Result<(Value, Option<PathBuf>)> {
    let mut b = read(file)?;
    let Some(repos) = b["baseline"]["repositories"].as_array_mut() else {
        return Ok((b, None));
    };
    let digest = repos
        .iter()
        .filter_map(|r| {
            r.get("files")
                .and_then(|f| f.get(MARKER))
                .and_then(Value::as_str)
        })
        .next()
        .map(str::to_owned);
    let Some(digest) = digest else {
        return Ok((b, None));
    };
    let path = sidecar(dir, &digest);
    let side = read(&path).context("COLLABORATION_BINDING_STORAGE_CHANGED")?;
    ensure!(
        side["version"] == 1
            && side["repositories"].is_array()
            && repos_files_digest(arr(&side["repositories"])) == digest,
        "COLLABORATION_BINDING_STORAGE_CHANGED"
    );
    let side_repos = arr(&side["repositories"]);
    for r in repos.iter_mut() {
        let Some(files) = r.get("files") else {
            continue;
        };
        let Some(reference) = files.get(MARKER) else {
            continue;
        };
        ensure!(
            files.as_object().is_some_and(|fields| fields.len() == 1)
                && reference.as_str() == Some(digest.as_str()),
            "COLLABORATION_BINDING_STORAGE_CHANGED"
        );
        let id = s(&r["task_repository_id"]).to_owned();
        let row = side_repos
            .iter()
            .find(|row| s(&row["task_repository_id"]) == id)
            .context("COLLABORATION_BINDING_STORAGE_CHANGED")?;
        r["files"] = row["files"].clone();
    }
    Ok((b, Some(path)))
}
