//! Advisory verification only. A runner has a workspace-scoped token, never
//! the execution-node credential. Commands are data and never executed here.
use super::*;
mod runner;
pub(crate) use runner::routes;
const QUEUE: &str = "joint.verification";
const SETTINGS: &str = "joint.verification.settings";

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    enabled: bool,
    #[serde(default)]
    compile: String,
    #[serde(default)]
    tests: String,
    #[serde(default = "timeout")]
    timeout_seconds: u64,
}
fn timeout() -> u64 {
    120
}
fn validate(p: &Profile) -> Result<()> {
    ensure!((1..=1800).contains(&p.timeout_seconds), "Invalid timeout");
    ensure!(
        !p.enabled || !p.compile.trim().is_empty() || !p.tests.trim().is_empty(),
        "Missing command"
    );
    ensure!(
        [&p.compile, &p.tests]
            .iter()
            .all(|s| s.len() <= 1024 && !s.chars().any(char::is_control)),
        "Invalid command"
    );
    Ok(())
}
fn key(workspace: &str, repo: &str) -> String {
    digest(&(workspace, repo))
}
pub(crate) fn settings(node: &Node, p: &Value) -> Result<Value> {
    let k = key(
        id(field(p, "workspace_id")?)?,
        id(field(p, "repository_id")?)?,
    );
    if let Some(raw) = p.get("verification").filter(|r| !r.is_null()) {
        if raw == &json!({"reset":true}) {
            node.put(SETTINGS, &k, &json!({"revision":uuid::Uuid::new_v4()}))?;
            return Ok(Value::Null);
        }
        let profile: Profile = serde_json::from_value(raw.clone())?;
        validate(&profile)?;
        node.put(
            SETTINGS,
            &k,
            &json!({"profile":profile,"revision":uuid::Uuid::new_v4()}),
        )?;
    }
    Ok(node.get(SETTINGS, &k)?.unwrap_or_default()["profile"].clone())
}
pub(super) fn configuration(node: &Node, a: &Author) -> Result<Value> {
    let mut data = json!({});
    for r in &a.repositories {
        if let Some(id) = &r.repository_id {
            if let Some(profile) = node.get(SETTINGS, &key(&a.workspace, id))? {
                data[id] = profile
            }
        }
    }
    Ok(data)
}
fn profile(node: &Node, a: &Author, repo: &Repo) -> Result<Option<Profile>> {
    if let Some(id) = &repo.repository_id {
        if let Some(conf) = node
            .get(SETTINGS, &key(&a.workspace, id))?
            .filter(|v| v["profile"].is_object())
        {
            return Ok(Some(serde_json::from_value(conf["profile"].clone())?));
        }
    }
    let anchor = sessions::anchor(node, a)?;
    let k = repo.key(".tolfane/verify.yaml");
    let Some(blob) = anchor.get(&k) else {
        return Ok(None);
    };
    ensure!(!a.links.contains(&k), "Verification profile is a symlink");
    let (raw, _) = trees::read(node, &a.id, Some(blob))?.context("Missing verification profile")?;
    ensure!(raw.len() <= 8192, "Oversize verification profile");
    let p: Profile = serde_yaml_ng::from_slice(&raw)?;
    validate(&p)?;
    Ok(Some(p))
}
fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
fn message(version: &str, status: &str, summary: &str) -> Value {
    json!({"version":version,"status":status,"summary":summary,"commands":[],"cases":[],"elapsed_ms":0,"provider":"platform"})
}
fn request(
    node: &Node,
    plan: &Plan,
    repo: &Repo,
    participants: &Set<String>,
) -> Result<Option<Value>> {
    let Some(id) = repo.repository_id.as_deref() else {
        return Ok(None);
    };
    let owner = plan.owner();
    let mut members = Map::new();
    let mut affected = Set::new();
    for a in &plan.members {
        if !participants.contains(&a.id) {
            continue;
        }
        if a.open
            || a.head != a.installed
            || !a.participating
            || a.document.is_some()
            || !a.failed.is_empty()
        {
            return Ok(None);
        }
        let Some(r) = a
            .repositories
            .iter()
            .find(|r| r.identity() == repo.identity())
        else {
            continue;
        };
        let changes = a
            .delta
            .iter()
            .filter_map(|(path, blob)| Some((r.relative(path)?, blob)))
            .collect::<Map<_, _>>();
        if changes.is_empty() {
            continue;
        }
        affected.extend(changes.keys().copied());
        members.insert(&a.id,json!({"head":a.installed,"job":a.job,"generation":a.generation,"epoch":a.epoch,"changes":changes,"symbols":integration::symbols(node,a,r)?}));
    }
    if members.len() < 2 || !members.contains_key(&owner.id) {
        return Ok(None);
    }
    let mut input = json!({"workspace":owner.workspace,"repository":id,"target":repo.base_commit_sha,"branch":repo.branch_name,"members":members,"files":affected,
        "configuration":configuration(node,owner)?[id]["revision"],"objects":"blobs/{task}/{sha256}"});
    let issue = match profile(node, owner, repo) {
        Err(_) => Some(("unavailable", "验证配置无效，请检查 .tolfane/verify.yaml")),
        Ok(Some(p)) if p.enabled => {
            input["profile"] = json!(p);
            None
        }
        _ => Some(("skipped", "未配置构建验证")),
    };
    let version = digest(&input);
    input["version"] = json!(version);
    if let Some((status, reason)) = issue {
        return Ok(Some(message(&version, status, reason)));
    }
    ensure!(
        serde_json::to_vec(&input)?.len() <= MAX_WRITE,
        "Oversize request"
    );
    let lock = node.lock(&format!("verification:{version}"));
    let _g = lock.lock();
    let row = if let Some(row) = node.get(QUEUE, &version)? {
        row
    } else {
        let row = json!({"input":input,"deadline":now()+input["profile"]["timeout_seconds"].as_i64().unwrap()*1000});
        node.put(QUEUE, &version, &row)?;
        row
    };
    if row["result"].is_null() && row["deadline"].as_i64().unwrap_or(0) > now() {
        node.put(
            &format!("{QUEUE}.pending.{}", owner.workspace),
            &version,
            &row["deadline"],
        )?;
    }
    Ok(Some(json!({"version":version})))
}
pub(super) fn submit(node: &Node, plan: &Plan, disputes: &Value) -> Result<Option<Value>> {
    if plan.members.len() < 2 || plan.owner().document.is_some() {
        return Ok(None);
    }
    let mut slots = Map::new();
    for d in disputes.as_array().context("Missing disputes")? {
        let ids = d["choices"]
            .as_object()
            .context("Missing choices")?
            .keys()
            .cloned()
            .collect::<Set<_>>();
        if ids.contains(&plan.owner().id) {
            slots.insert(field(d, "slot")?, ids);
        }
    }
    if slots.is_empty() {
        slots.insert(
            "component",
            plan.members.iter().map(|m| m.id.clone()).collect(),
        );
    }
    let mut entries = json!({});
    for (slot, members) in slots {
        let mut records = vec![];
        for r in &plan.owner().repositories {
            if let Some(mut job) = request(node, plan, r, &members)? {
                job["repository"] = json!(r.repository_id);
                records.push(job)
            }
        }
        if !records.is_empty() {
            entries[slot] = json!(records)
        }
    }
    Ok(Some(entries))
}
fn result(node: &Node, row: &Value) -> Result<Value> {
    if row["status"].is_string() {
        return Ok(row.clone());
    }
    let version = field(row, "version")?;
    let job = node.get(QUEUE, version)?.context("Missing job")?;
    let mut report = if job["result"].is_object() {
        job["result"].clone()
    } else if job["deadline"].as_i64().unwrap_or(0) <= now() {
        message(version, "unavailable", "构建验证超时，未收到有效结果")
    } else {
        message(version, "pending", "正在等待构建验证")
    };
    report["repository"] = row["repository"].clone();
    Ok(report)
}
pub(super) fn attach(node: &Node, facts: &mut Value) {
    let Some(slots) = facts["shadow_versions"].as_object() else {
        return;
    };
    let mut summary = json!({});
    let mut all = Vec::new();
    for (slot, rows) in slots {
        let mut reports = rows
            .as_array()
            .into_iter()
            .flatten()
            .map(|row| {
                result(node, row).unwrap_or_else(|_| message("", "unavailable", "构建结果不可用"))
            })
            .collect::<Vec<_>>();
        reports.sort_by_key(|v| match v["status"].as_str() {
            Some("failed") => 0,
            Some("pending") => 1,
            Some("unavailable") => 2,
            Some("skipped") => 3,
            _ => 4,
        });
        if let Some(r) = reports.first() {
            summary[slot] = r.clone()
        }
        all.extend(reports);
    }
    facts["verification"] = json!(all);
    facts["shadows"] = summary;
}
