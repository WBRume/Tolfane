use super::*;
use crate::server::valid_token;
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Path as Param, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
    Json, Router,
};

type Http<T> = std::result::Result<T, StatusCode>;
fn authorize(h: &HeaderMap) -> Http<String> {
    let key = std::env::var("SHADOW_RUNNER_TOKEN").unwrap_or_default();
    let workspace = std::env::var("SHADOW_RUNNER_WORKSPACE").unwrap_or_default();
    if key.len() < 32 || workspace.is_empty() || !valid_token(h, &key) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(workspace)
}
pub(crate) fn routes() -> Router<Node> {
    Router::new()
        .route("/verification/pull", post(pull))
        .route("/verification/{version}/blobs/{task}/{hash}", get(blob))
        .route("/verification/{version}/result", post(report))
        .layer(DefaultBodyLimit::max(8192))
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Report {
    version: String,
    status: String,
    summary: String,
    commands: Vec<String>,
    cases: Vec<String>,
    elapsed_ms: u64,
    provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    diagnosis: Option<String>,
}
fn text(v: &str, limit: usize) -> bool {
    !v.trim().is_empty() && v.chars().count() <= limit && !v.chars().any(char::is_control)
}
fn parse(raw: &[u8], version: &str) -> Result<Value> {
    ensure!(raw.len() <= 8192, "Oversize report");
    let r: Report = serde_json::from_slice(raw)?;
    ensure!(
        r.version == version
            && matches!(
                r.status.as_str(),
                "passed" | "failed" | "skipped" | "unavailable"
            )
            && text(&r.summary, 360)
            && text(&r.provider, 64)
            && r.provider
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
            && r.provider != "platform"
            && r.commands.len() <= 12
            && r.cases.len() <= 32
            && r.commands.iter().chain(&r.cases).all(|s| text(s, 240))
            && (!matches!(r.status.as_str(), "passed" | "failed") || !r.commands.is_empty())
            && r.diagnosis
                .as_ref()
                .is_none_or(|s| r.status == "failed" && text(s, 360)),
        "Invalid verification report"
    );
    Ok(json!(r))
}
fn current(node: &Node, job: &Value, scope: &str) -> Result<bool> {
    let x = &job["input"];
    if x["workspace"] != scope {
        return Ok(false);
    }
    let setting = node
        .get(SETTINGS, &key(scope, field(x, "repository")?))?
        .unwrap_or_default();
    if setting["revision"] != x["configuration"] {
        return Ok(false);
    }
    for (task, member) in x["members"].as_object().context("No participants")? {
        let Some(row) = node.get(&format!("joint.stable.{scope}"), task)? else {
            return Ok(false);
        };
        if row["participating"] != true
            || row["installed"] != member["head"]
            || row["job"] != member["job"]
            || row["epoch"] != member["epoch"]
            || row["generation"] != member["generation"]
            || !row["repositories"].as_array().is_some_and(|rs| {
                rs.iter().any(|r| {
                    r["repository_id"] == x["repository"] && r["base_commit_sha"] == x["target"]
                })
            })
        {
            return Ok(false);
        }
    }
    Ok(true)
}
fn claim(node: &Node, scope: &str) -> Result<Value> {
    let pending = format!("{QUEUE}.pending.{scope}");
    for (version, deadline) in node.list(&pending)? {
        if deadline.as_i64().unwrap_or(0) <= now() {
            node.delete(&pending, &version)?;
            continue;
        }
        let lock = node.lock(&format!("verification:{version}"));
        let _g = lock.lock();
        let Some(mut row) = node.get(QUEUE, &version)? else {
            continue;
        };
        if row["result"].is_object()
            || row["lease_until"].as_i64().unwrap_or(0) > now()
            || !current(node, &row, scope)?
        {
            continue;
        }
        row["lease"] = json!(uuid::Uuid::new_v4());
        row["lease_until"] = row["deadline"].clone();
        node.put(QUEUE, &version, &row)?;
        let mut data = row["input"].take();
        data["lease"] = row["lease"].take();
        data["deadline_ms"] = row["deadline"].take();
        return Ok(data);
    }
    Ok(Value::Null)
}
fn authorized(node: &Node, scope: &str, version: &str, lease: &str) -> Result<Value> {
    ensure!(
        version.len() == 64 && version.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid key"
    );
    let job = node.get(QUEUE, version)?.context("Missing job")?;
    ensure!(
        job["input"]["version"] == version && job["lease"] == lease && current(node, &job, scope)?,
        "Stale job"
    );
    Ok(job)
}
fn complete(node: &Node, scope: &str, version: &str, lease: &str, receipt: Value) -> Result<()> {
    let lock = node.lock(&format!("verification:{version}"));
    let _g = lock.lock();
    let mut job = authorized(node, scope, version, lease)?;
    if job["result"].is_object() {
        ensure!(job["result"] == receipt, "Conflicting result");
        return Ok(());
    }
    ensure!(
        job["deadline"].as_i64().unwrap_or(0) > now()
            && receipt["elapsed_ms"].as_u64().context("Missing elapsed")?
                <= job["input"]["profile"]["timeout_seconds"]
                    .as_u64()
                    .context("Missing timeout")?
                    * 1000,
        "Expired"
    );
    job["result"] = receipt;
    node.put(QUEUE, version, &job)?;
    node.delete(&format!("{QUEUE}.pending.{scope}"), version)
}
fn lease(headers: &HeaderMap) -> Http<String> {
    headers
        .get("x-runner-lease")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
        .ok_or(StatusCode::FORBIDDEN)
}
async fn pull(State(n): State<Node>, headers: HeaderMap) -> Http<Json<Value>> {
    let scope = authorize(&headers)?;
    crate::server::blocking(move || claim(&n, &scope))
        .await
        .map(Json)
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
}
async fn report(
    State(n): State<Node>,
    Param(version): Param<String>,
    headers: HeaderMap,
    raw: Bytes,
) -> Http<StatusCode> {
    let scope = authorize(&headers)?;
    let key = lease(&headers)?;
    let result = parse(&raw, &version).map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
    crate::server::blocking(move || complete(&n, &scope, &version, &key, result))
        .await
        .map_err(|_| StatusCode::CONFLICT)?;
    Ok(StatusCode::NO_CONTENT)
}
async fn blob(
    State(n): State<Node>,
    Param((version, task, hash)): Param<(String, String, String)>,
    headers: HeaderMap,
) -> Http<Vec<u8>> {
    let scope = authorize(&headers)?;
    let key = lease(&headers)?;
    crate::server::blocking(move || {
        let job = authorized(&n, &scope, &version, &key)?;
        ensure!(
            !job["result"].is_object() && job["deadline"].as_i64().unwrap_or(0) > now(),
            "Expired"
        );
        let found = job["input"]["members"][&task]["changes"]
            .as_object()
            .context("No member")?
            .values()
            .any(|b| b[0] == hash);
        ensure!(found, "Not a changed blob");
        let body =
            trees::read(&n, &task, Some(&Blob(hash.clone(), false)))?.context("Missing blob")?;
        ensure!(sha(&body.0) == hash, "Invalid blob");
        Ok(body.0)
    })
    .await
    .map_err(|_| StatusCode::NOT_FOUND)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn callbacks_are_bounded_and_diagnostic_only() {
        let mut r = json!({"version":"key","status":"failed","summary":"Incompatible signatures","commands":["check"],"cases":["caller"],"provider":"test","diagnosis":"fix interface","elapsed_ms":7});
        let parse_report = |r: &Value| parse(&serde_json::to_vec(r).unwrap(), "key");
        assert_eq!(parse_report(&r).unwrap(), r);
        r["status"] = json!("passed");
        assert!(parse_report(&r).is_err());
        r.as_object_mut().unwrap().remove("diagnosis");
        assert!(parse_report(&r).is_ok());
        for (k, v) in [
            ("unexpected", json!(1)),
            ("provider", json!("platform")),
            ("version", json!("stale")),
            ("summary", json!("a".repeat(361))),
            ("commands", json!([])),
            ("cases", json!(["\\n\n"])),
            ("status", json!("approved")),
        ] {
            let mut invalid = r.clone();
            invalid[k] = v;
            assert!(parse_report(&invalid).is_err(), "{k}");
        }
    }
    #[test]
    fn lease_and_version_are_required_and_duplicates_are_immutable() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let n = Node::open(crate::Settings::testing(
            tmp.path().join("node"),
            "worktree",
        ))?;
        let version = "b".repeat(64);
        let w = "scope";
        let job = json!({"input":{"version":version,"workspace":w,"repository":"repo","members":{},"profile":{"timeout_seconds":20}},"deadline":now()+20000});
        n.put(QUEUE, &version, &job)?;
        n.put(
            "joint.verification.pending.scope",
            &version,
            &job["deadline"],
        )?;
        assert!(claim(&n, "other")?.is_null());
        let data = claim(&n, w)?;
        let lease = field(&data, "lease")?;
        assert!(claim(&n, w)?.is_null());
        let report = message(&version, "passed", "ok");
        let finish = || complete(&n, w, &version, lease, report.clone());
        assert!(complete(&n, w, &version, "other", report.clone()).is_err());
        finish()?;
        finish()?;
        assert!(complete(
            &n,
            w,
            &version,
            lease,
            message(&version, "failed", "changed")
        )
        .is_err());
        let mut expired = job;
        expired["lease"] = json!(lease);
        expired["deadline"] = json!(now() - 1);
        n.put(QUEUE, &version, &expired)?;
        assert!(finish().is_err());
        assert_eq!(
            result(&n, &json!({"version":version}))?["status"],
            "unavailable"
        );
        n.put(SETTINGS, &key(w, "repo"), &json!({"revision":"new"}))?;
        assert!(!current(&n, &expired, w)?);
        Ok(())
    }
}
