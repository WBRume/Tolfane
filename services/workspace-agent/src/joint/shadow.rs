//! Version-bound handoff to an operator-provisioned verification worker.
//! The node publishes no commands, credentials, repository URLs or file bodies.
//! Results are advisory. They never authorize publication or installation.
use super::*;

#[derive(Deserialize)]
struct Report {
    version: String,
    status: String,
    summary: String,
    elapsed_ms: u64,
}

fn request(plan: &Plan) -> Option<Value> {
    let mut members = Map::new();
    for author in &plan.members {
        if author.open
            || author.head != author.installed
            || !author.participating
            || author.document.is_some()
            || !author.failed.is_empty()
        {
            return None;
        }
        let repos = author
            .repositories
            .iter()
            .map(|repo| {
                let changes = author
                    .delta
                    .iter()
                    .filter_map(|(path, blob)| Some((repo.relative(path)?, blob)))
                    .collect::<Map<_, _>>();
                json!({"id":repo.repository_id,"base":repo.base_commit_sha,
                   "path":repo.rel_path,"changes":changes})
            })
            .collect::<Vec<_>>();
        members.insert(
            &author.id,
            json!({"head":author.head,"job":author.job,
            "epoch":author.epoch,"generation":author.generation,"repositories":repos}),
        );
    }
    Some(json!({"workspace":plan.owner().workspace,"members":members}))
}

fn report(path: &Path, version: &str) -> Result<Value> {
    use std::io::Read;
    ensure!(
        fs::symlink_metadata(path)?.is_file(),
        "Invalid shadow report"
    );
    let mut bytes = Vec::new();
    fs::File::open(path)?.take(4097).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 4096, "Oversize shadow report");
    let r: Report = serde_json::from_slice(&bytes)?;
    ensure!(
        r.version == version
            && matches!(r.status.as_str(), "passed" | "failed" | "unavailable")
            && !r.summary.trim().is_empty()
            && r.summary.chars().count() <= 360
            && !r.summary.chars().any(char::is_control),
        "Invalid shadow evidence"
    );
    Ok(json!({"version":version,"status":r.status,"summary":r.summary,"elapsed_ms":r.elapsed_ms}))
}

pub(super) fn submit(node: &Node, plan: &Plan, disputes: &Value) -> Result<Option<Value>> {
    if plan.members.len() < 2 {
        return Ok(None);
    }
    let dir = child(&node.root, "node/shadow")?;
    if !dir.is_dir() {
        return Ok(None);
    }
    let Some(input) = request(plan) else {
        return Ok(None);
    };
    let mut versions = json!({});
    let groups = disputes.as_array().context("Invalid dispute set")?;
    if groups.is_empty() {
        versions["component"] = json!(enqueue(&dir, &input)?);
    }
    for dispute in groups {
        let slot = field(dispute, "slot")?;
        let choices = dispute["choices"]
            .as_object()
            .context("Missing review participants")?;
        if choices.len() < 2 || !choices.contains_key(&plan.owner().id) {
            continue;
        }
        let mut scope = input.clone();
        let members = scope["members"]
            .as_object_mut()
            .context("Invalid participants")?;
        members.retain(|id, _| choices.contains_key(id));
        ensure!(members.len() == choices.len(), "Scope changed");
        versions[slot] = json!(enqueue(&dir, &scope)?);
    }
    Ok(Some(versions))
}

fn enqueue(dir: &Path, input: &Value) -> Result<String> {
    let version = digest(input);
    let job = child(dir, &format!("{version}.job"))?;
    if !job.exists() && !dir.join(format!("{version}.result")).exists() {
        let raw = serde_json::to_vec(&input)?;
        ensure!(raw.len() <= MAX_WRITE, "Oversize shadow request");
        workspace_core::atomic(job, raw)?;
    }
    Ok(version)
}

pub(super) fn attach(node: &Node, facts: &mut Value) {
    let Some(versions) = facts["shadow_versions"].as_object() else {
        return;
    };
    let mut reports = json!({});
    for (slot, key) in versions {
        let Some(version) = key.as_str() else {
            continue;
        };
        if version.len() != 64 || !version.bytes().all(|v| v.is_ascii_hexdigit()) {
            return;
        }
        let Ok(path) = child(&node.root, &format!("node/shadow/{version}.result")) else {
            return;
        };
        if let Ok(row) = report(&path, version) {
            reports[slot] = row;
        }
    }
    facts["shadows"] = reports;
}

#[test]
fn binds_evidence_to_exact_generation_and_rejects_bad_input() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let p = tmp.path().join("receipt");
    let data = json!({"version":"cut","status":"failed","summary":"2 failed","elapsed_ms":18});
    workspace_core::save(&p, &data)?;
    assert_eq!(report(&p, "cut")?, data);
    assert!(report(&p, "new-cut").is_err());
    fs::write(&p, vec![b' '; 4097])?;
    assert!(report(&p, "cut").is_err());
    Ok(())
}
