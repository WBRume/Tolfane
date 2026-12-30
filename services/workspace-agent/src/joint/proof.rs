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
    let paths: Set<_> = a.delta.keys().collect();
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
            // An A/B disagreement must not freeze S when both S+A and
            // S+B replay cleanly. Delivery still checks all S dependencies,
            // including the current remote target and merge order.
            let separate = members.len() > 2
                && members[1..]
                    .iter()
                    .filter(|peer| !peer.delta.is_empty())
                    .all(|peer| {
                        let pair = [a.clone(), peer.clone()];
                        compose::layers(node, &pair, a, base, true).is_ok_and(|layers| {
                            layers.iter().all(|(k, l)| {
                                l.owners.len() < 2
                                    || !syntax::supports(k)
                                    || l.value.is_none()
                                    || compose::text(&l.value)
                                        .is_some_and(|s| syntax::validate(k, s).is_ok())
                            })
                        })
                    });
            if separate {
                result["runs"].as_array_mut().unwrap().push(json!({"label":"pairwise","status":"passed","count":members[1..].iter().filter(|m| !m.delta.is_empty()).count()}));
                "verified"
            } else {
                count = paths.len();
                "overlap"
            }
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
    let mut disputes = review::groups(node, plan)?;
    review::seal(node, &disputes)?;
    if let Some(check) = disputes
        .is_empty()
        .then(|| editorial::inspect(node, plan))
        .transpose()?
        .flatten()
    {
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
    let pin_check = review::validate(node, a, &base)
        .and_then(|_| compose::layers(node, &plan.members, a, &base, true))
        .and_then(|_| review::check_view(node, a, &base));
    let pinned = a.rules.iter().all(|r| !r["editorial"].is_null()) || pin_check.is_ok();
    if pinned {
        aligned.extend(a.rules.iter().map(|r| r["version"].clone()));
    }
    if !a.failed.is_empty() || !pinned {
        result["status"] = json!("unfinished");
    } else if !a.rules.is_empty()
        && !a.open
        && result["independent"] == "unchanged"
        && matches!(result["status"].as_str(), Some("unfinished" | "verified"))
        && aligned.len() == a.rules.len()
        && a.rules
            .iter()
            .all(|r| r["editorial"].is_null() && r["winner"] != a.id)
    {
        let valid = review::validate(node, a, &base)
            .and_then(|_| compose::layers(node, &plan.members, a, &base, false))
            .and_then(|_| review::check_view(node, a, &base));
        result["status"] = json!(if valid.is_ok() { "covered" } else { "overlap" });
    }
    result["aligned"] = json!(aligned);
    result["disputes"] = json!(disputes);
    Ok(result)
}
fn finish(plan: &Plan, mut result: Value) -> Value {
    result["key"] = json!(plan.key);
    result["revision"] = json!(plan.owner().head);
    result["path_count"] = json!(plan.owner().delta.len());
    result["path_a"] = plan.alignment.clone();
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
        json!({"status":"pending","runs":[],"paths":[],"aligned":[],"disputes":[]}),
    )
}
pub(super) fn evidence(node: &Node, a: &Author) -> Result<Value> {
    let plan = a.review_plan(node)?;
    // A failed proof is a recoverable execution result, not a terminal
    // delivery state.  Version the namespace so an old cached `unavailable`
    // row cannot hide a fresh proof after the node or its dependencies restart.
    let namespace = format!("joint.proof.component.{}", a.id);
    if let Some(mut v) = node.get(&namespace, &plan.key)? {
        shadow::attach(node, &mut v);
        stack::describe(node, &plan, &mut v)?;
        return Ok(v);
    }
    if a.open {
        return Ok(pending(&plan));
    }
    {
        let n = node.clone();
        let batch = plan.clone();
        super::schedule(node, &format!("proof:{}", plan.key), move || {
            if !batch.fresh(&n)? {
                return Ok(());
            }
            let started = Instant::now();
            let mut check = match evaluate(&n, &batch) {
                Ok(value) => finish(&batch, value),
                Err(error) => {
                    // Keep the failure auditable without converting it into a
                    // proof that the collaboration is permanently unavailable.
                    // The next evidence request will schedule a fresh attempt.
                    eprintln!(
                        "joint proof deferred task={} key={} error={:#}",
                        batch.owner().id,
                        batch.key,
                        error
                    );
                    return Ok(());
                }
            };
            if batch.fresh(&n)? {
                match shadow::submit(&n, &batch, &check["disputes"]) {
                    Ok(Some(versions)) => check["shadow_versions"] = versions,
                    Err(err) => eprintln!(
                        "shadow handoff deferred task={} error={err}",
                        batch.owner().id
                    ),
                    Ok(None) => {}
                }
                n.put(&namespace, &batch.key, &check)?;
                eprintln!(
                    "workspace-phase task={} proof_ms={} peers={}",
                    batch.owner().id,
                    started.elapsed().as_millis(),
                    batch.members.len() - 1
                );
                // Warm only a clean, sealed candidate. The actual permit still
                // re-reads the remote tip and verifies the component key.
                if check["status"] == "verified"
                    && check["disputes"] == json!([])
                    && !batch.owner().delta.is_empty()
                    && batch.owner().document.is_none()
                {
                    delivery::assess(&n, &batch, &json!({"vector":batch.key}))?;
                }
            }
            Ok(())
        })?;
        Ok(pending(&plan))
    }
}
