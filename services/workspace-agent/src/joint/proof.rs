//! Sparse binary patch replay, joint-file composition and editorial evidence.
//! Never execute project tests, hooks or commands as a side effect of a proof.
use super::*;
use crate::storage::git_trial;
use std::time::{Duration, Instant};

fn materialize(root: &Path, key: &str, value: &trees::Body) -> Result<()> {
    if let Some((data, mode)) = value {
        let path = child(root, key)?;
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(&path, data)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(
                path,
                fs::Permissions::from_mode(if *mode { 0o755 } else { 0o644 }),
            )?;
        }
        #[cfg(not(unix))]
        let _ = mode;
    }
    Ok(())
}
pub(super) fn replay(node: &Node, a: &Author, base: &Inventory) -> Result<()> {
    let temp = tempfile::tempdir_in(child(&node.root, "node")?)?;
    let dir = temp.path();
    for name in ["a", "b", "check"] {
        fs::create_dir(dir.join(name))?;
    }
    for (k, blob) in &a.delta {
        let old = trees::read(node, &a.id, base.get(k))?;
        for folder in ["a", "check"] {
            materialize(&dir.join(folder), k, &old)?;
        }
        materialize(&dir.join("b"), k, &trees::read(node, &a.id, blob.as_ref())?)?;
    }
    let run = |args: &[&str], stdin: &[u8]| {
        let global = if cfg!(windows) { "NUL" } else { "/dev/null" };
        git_trial(
            node,
            dir,
            args,
            stdin,
            &[("GIT_CONFIG_GLOBAL", global)],
            Instant::now() + Duration::from_secs(15),
        )
    };
    let (ok, patch) = run(
        &[
            "-c",
            "core.autocrlf=false",
            "diff",
            "--no-index",
            "--binary",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "a",
            "b",
        ],
        &[],
    )?;
    ensure!(!ok && !patch.is_empty(), "Missing independent patch");
    let (ok, _) = run(
        &[
            "-c",
            "core.autocrlf=false",
            "apply",
            "--no-index",
            "--whitespace=nowarn",
            "-p2",
            "--directory=check",
            "-",
        ],
        &patch,
    )?;
    ensure!(ok, "Patch replay failed");
    let mut files = Set::new();
    for entry in walkdir::WalkDir::new(dir.join("check")).min_depth(1) {
        let entry = entry?;
        if entry.file_type().is_dir() {
            continue;
        }
        let key = entry
            .path()
            .strip_prefix(dir.join("check"))?
            .to_str()
            .context("Invalid patch path")?
            .replace('\\', "/");
        ensure!(
            trees::read_blob(node, &a.id, &dir.join("check"), &key)?.as_ref()
                == a.delta.get(&key).and_then(Option::as_ref),
            "Independent patch mismatch"
        );
        files.insert(key);
    }
    ensure!(
        files
            == a.delta
                .iter()
                .filter(|(_, v)| v.is_some())
                .map(|(k, _)| k.clone())
                .collect(),
        "Incomplete replay"
    );
    Ok(())
}
fn verify(node: &Node, plan: &Plan, base: &Inventory) -> Result<Value> {
    let a = plan.owner();
    if let Some(doc) = &a.document {
        return Ok(json!({"status":"review","paths":[doc],"runs":[]}));
    }
    let paths: Set<_> = a.delta.keys().filter(|k| !a.private.contains(*k)).collect();
    let mut result = json!({"status":"verified","paths":paths.iter().take(40).collect::<Vec<_>>(),"runs":[],"independent":"unchanged"});
    if a.delta.is_empty() {
        if plan.members.iter().skip(1).any(|m| !m.delta.is_empty()) {
            result["status"] = json!("unfinished");
        }
        return Ok(result);
    }
    let cache = format!("joint.replay.{}", a.id);
    let run = if let Some(v) = node.get(&cache, &a.head)? {
        v
    } else {
        let start = Instant::now();
        let success = replay(node, a, base).is_ok();
        let run = json!({"label":"replay","status":if success{"passed"}else{"failed"},"count":a.delta.len(),"elapsed_ms":start.elapsed().as_millis() as u64});
        if success {
            node.put(&cache, &a.head, &run)?;
        }
        run
    };
    result["runs"] = json!([run]);
    result["independent"] = run["status"].clone();
    if run["status"] != "passed" {
        result["status"] = json!("independent_failed");
        return Ok(result);
    }
    let mut members = plan.members.clone();
    for peer in members.iter_mut().skip(1) {
        let relevant: Set<_> = peer
            .delta
            .keys()
            .filter(|p| peer.path_for(a, p).is_some_and(|k| paths.contains(&k)))
            .cloned()
            .collect();
        peer.delta.retain(|k, _| relevant.contains(k));
    }
    let mut count = 0;
    let outcome = match compose::layers(node, &members, a, base, true) {
        Ok(layers) => {
            let mut status = "verified";
            for (k, l) in layers.iter().filter(|(_, l)| l.owners.len() > 1) {
                count += 1;
                if syntax::supports(k)
                    && l.value.is_some()
                    && compose::text(&l.value).is_none_or(|t| syntax::validate(k, t).is_err())
                {
                    status = "syntax";
                }
            }
            status
        }
        Err(_) => {
            count = paths.len();
            "overlap"
        }
    };
    if count > 0 {
        result["runs"].as_array_mut().unwrap().push(json!({"label":"composition","status":if outcome=="verified"{"passed"}else{"failed"},"count":count}));
        result["status"] = json!(outcome);
    }
    Ok(result)
}
fn evaluate(node: &Node, plan: &Plan) -> Result<Value> {
    let a = plan.owner();
    let base = a.baseline(node)?;
    let mut result = verify(node, plan, &base)?;
    let mut disputes = review::groups(plan);
    review::seal(node, &disputes)?;
    if let Some(check) = editorial::inspect(node, plan)? {
        let status = field(&check, "status")?;
        result["document_check"] = json!({"status":status,"issues":check["evidence"],"proof":check["proof"].as_array().cloned().unwrap_or_default()});
        let approved = check["approved"].as_array().cloned().unwrap_or_default();
        result["editorial_approved"] = json!(approved);
        let issues: Vec<_> = check["issues"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|i| !i["choices"][&a.id].is_null())
            .cloned()
            .collect();
        if matches!(result["status"].as_str(), Some("verified" | "review")) {
            if status == "unknown" {
                result["status"] = json!("unavailable");
            }
            if status == "conflict" && !issues.is_empty() {
                result["status"] = json!("semantic_conflict");
            }
        }
        if !approved.is_empty() && a.document.is_some() && a.delta.is_empty() {
            result["status"] = json!("covered");
        }
        disputes.extend(issues);
    }
    let mut aligned = vec![];
    let pinned = a.rules.iter().all(|r| !r["editorial"].is_null())
        || review::validate(node, a, &base)
            .and_then(|_| compose::layers(node, &plan.members, a, &base, true))
            .and_then(|layers| review::check_view(a, &layers))
            .is_ok();
    for r in &a.rules {
        if pinned && review::required(a, r)?.is_subset(&a.observed) {
            aligned.push(r["version"].clone());
        }
    }
    if !a.failed.is_empty() || !pinned {
        result["status"] = json!("unfinished");
    } else if !a.rules.is_empty()
        && !a.open
        && result["independent"] == "unchanged"
        && result["status"] == "unfinished"
        && aligned.len() == a.rules.len()
        && a.rules
            .iter()
            .all(|r| r["editorial"].is_null() && r["winner"] != a.id)
    {
        let valid = review::validate(node, a, &base)
            .and_then(|_| compose::layers(node, &plan.members, a, &base, false))
            .and_then(|v| review::check_view(a, &v));
        result["status"] = json!(if valid.is_ok() { "covered" } else { "overlap" });
    }
    result["aligned"] = json!(aligned);
    result["disputes"] = json!(disputes);
    Ok(result)
}
fn finish(plan: &Plan, mut result: Value) -> Value {
    result["key"] = json!(plan.key);
    result["revision"] = json!(plan.owner().head);
    result["members"] = json!(plan
        .members
        .iter()
        .map(|m| (&m.id, &m.head))
        .collect::<Map<_, _>>());
    result
}
fn pending(plan: &Plan) -> Value {
    finish(
        plan,
        json!({"status":"pending","runs":[],"paths":[],"aligned":[],"disputes":review::groups(plan)}),
    )
}
pub(super) fn evidence(node: &Node, a: &Author) -> Result<Value> {
    let plan = a.plan(node)?;
    let namespace = format!("joint.proof.{}", a.id);
    if let Some(v) = node.get(&namespace, &plan.key)? {
        return Ok(v);
    }
    let expensive = plan.members.len() > 1
        && plan.members.iter().all(|m| !m.open)
        && plan
            .members
            .iter()
            .any(|m| m.document.is_some() || m.delta.keys().any(|k| document::supported(k)));
    if expensive {
        let n = node.clone();
        let batch = plan.clone();
        super::schedule(node, &format!("proof:{}", plan.key), move || {
            if !batch.fresh(&n)? {
                return Ok(());
            }
            let check = evaluate(&n, &batch).unwrap_or_else(
                |_| json!({"status":"unavailable","runs":[],"paths":[],"aligned":[],"disputes":[]}),
            );
            if batch.fresh(&n)? {
                n.put(&namespace, &batch.key, &finish(&batch, check))?;
            }
            Ok(())
        })?;
        return Ok(pending(&plan));
    }
    let check = evaluate(node, &plan)?;
    if !plan.fresh(node)? {
        return Ok(pending(&a.plan(node)?));
    }
    let result = finish(&plan, check);
    node.put(&namespace, &plan.key, &result)?;
    Ok(result)
}
