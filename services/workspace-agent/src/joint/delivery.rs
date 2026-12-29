//! Trial every cheap merge order on a live pinned branch. Identical Git trees
//! are mandatory; a successful textual merge alone cannot authorize delivery.
use super::*;
use crate::storage::git_bytes;
use base64::{engine::general_purpose::STANDARD, Engine};
use ownership::{Contributions, Edges, Edits, Weights};
use std::time::{Duration, Instant};
use trial::{Budget, Changes, Trial};

pub(super) fn checkout_only(
    node: &Node,
    repo: &Path,
    path: &str,
    old: &trees::Body,
    new: &trees::Body,
) -> Result<bool> {
    let (Some((before, x)), Some((after, y))) = (old, new) else {
        return Ok(false);
    };
    if x != y || !after.windows(2).any(|p| p == b"\r\n") {
        return Ok(false);
    }
    let normalized: Vec<u8> = after
        .iter()
        .enumerate()
        .filter(|(i, c)| **c != b'\r' || after.get(i + 1) != Some(&b'\n'))
        .map(|v| *v.1)
        .collect();
    if normalized != *before {
        return Ok(false);
    }
    Ok(git_bytes(
        node,
        repo,
        &["hash-object", &format!("--path={path}"), "--stdin"],
        after,
        &[],
    )? == git_bytes(
        node,
        repo,
        &["hash-object", "--no-filters", "--stdin"],
        before,
        &[],
    )?)
}
fn edits(node: &Node, plan: &Plan, repo: &Repo) -> Result<Contributions> {
    let mut deltas = Contributions::new();
    for member in &plan.members {
        let Some(mapping) = member
            .repositories
            .iter()
            .find(|r| r.identity() == repo.identity())
        else {
            continue;
        };
        let base = member.baseline(node)?;
        for (path, blob) in &member.delta {
            let Some(relative) = mapping.relative(path) else {
                continue;
            };
            let name = repo.key(relative);
            let old = trees::read(node, &member.id, base.get(path))?;
            let new = trees::read(node, &member.id, blob.as_ref())?;
            if checkout_only(
                node,
                &member.task(node)?.join(&mapping.rel_path),
                relative,
                &old,
                &new,
            )? {
                continue;
            }
            deltas
                .entry(member.id.clone())
                .or_default()
                .insert(name, (old, new));
        }
    }
    Ok(deltas)
}
fn combine(
    node: &Node,
    plan: &Plan,
    base: &Inventory,
    edits: &Contributions,
    tasks: &[String],
) -> Result<Changes> {
    let mut members = vec![];
    for id in tasks {
        let mut member = plan
            .members
            .iter()
            .find(|m| m.id == *id)
            .context("Missing author")?
            .clone();
        let keys: Set<_> = member
            .delta
            .keys()
            .filter(|k| {
                member
                    .path_for(plan.owner(), k)
                    .is_some_and(|p| edits[id].contains_key(&p))
            })
            .cloned()
            .collect();
        member.delta.retain(|k, _| keys.contains(k));
        members.push(member);
    }
    Ok(compose::layers(node, &members, plan.owner(), base, true)?
        .into_iter()
        .map(|(k, l)| (k, l.value))
        .collect())
}
fn absorbed(
    trial: &Trial<'_>,
    order: &[String],
    edits: &Contributions,
    upstream: &Set<String>,
    compose: &impl Fn(&[String]) -> Result<Changes>,
) -> Result<Vec<String>> {
    if trial.target == trial.base {
        return Ok(vec![]);
    }
    let candidates: Vec<_> = order
        .iter()
        .filter(|i| edits[*i].keys().all(|p| upstream.contains(p)))
        .cloned()
        .collect();
    let names: Set<_> = candidates.iter().flat_map(|i| edits[i].keys()).collect();
    let current: Changes = names
        .into_iter()
        .map(|k| Ok((k.clone(), trial.blob(trial.target, k)?)))
        .collect::<Result<_>>()?;
    let included = |ids: &[String]| -> Result<bool> {
        if Instant::now() >= trial.deadline {
            return Err(Budget.into());
        }
        let values = compose(ids)?;
        Ok(!values.is_empty() && values.iter().all(|(p, v)| current.get(p) == Some(v)))
    };
    if candidates.len() > 5 {
        for end in (1..=candidates.len()).rev() {
            if included(&candidates[..end])? {
                return Ok(candidates[..end].to_vec());
            }
        }
        return Ok(vec![]);
    }
    for size in (1..=candidates.len()).rev() {
        let mut found = None;
        for mask in (1usize..(1 << candidates.len())).filter(|m| m.count_ones() as usize == size) {
            let ids: Vec<_> = candidates
                .iter()
                .enumerate()
                .filter(|(i, _)| mask & (1 << i) != 0)
                .map(|v| v.1.clone())
                .collect();
            if included(&ids)? {
                ensure!(found.is_none(), "Ambiguous upstream changes");
                found = Some(ids);
            }
        }
        if let Some(tasks) = found {
            return Ok(tasks);
        }
    }
    Ok(vec![])
}
fn orders(
    row: &mut Value,
    trial: &Trial<'_>,
    pending: &[String],
    expected: &mut impl FnMut(&[String]) -> Result<String>,
) -> Result<()> {
    let mut commits = Map::new();
    for entry in pending {
        commits.insert(
            entry,
            trial.commit(&expected(std::slice::from_ref(entry))?, &[trial.target])?,
        );
    }
    // Validate both directions of each collision and the complete ordered
    // integration. This is quadratic, not factorial. Never advertise untried
    // permutations as covered.
    let mut sequences = Set::from([pending.to_vec(), pending.iter().rev().cloned().collect()]);
    if pending.len() > 2 {
        for (i, left) in pending.iter().enumerate() {
            for right in &pending[i + 1..] {
                if Instant::now() >= trial.deadline {
                    return Err(Budget.into());
                }
                sequences.insert(vec![left.clone(), right.clone()]);
                sequences.insert(vec![right.clone(), left.clone()]);
            }
        }
    }
    for sequence in &sequences {
        let mut left = trial.target.to_owned();
        let mut result = json!({"order":sequence,"status":"clean"});
        for (index, task) in sequence.iter().enumerate() {
            let (tree, files) = trial.merge(&left, &commits[task])?;
            let Some(tree) = tree else {
                result["status"] = json!("conflict");
                result["files"] = json!(files);
                result["at"] = json!(task);
                break;
            };
            if tree != expected(&sequence[..=index])? {
                result["status"] = json!("different");
                result["at"] = json!(task);
                break;
            }
            if index + 1 < sequence.len() {
                left = trial.commit(&tree, &[&left, &commits[task]])?;
            }
        }
        row["trials"]
            .as_array_mut()
            .context("Missing trial output")?
            .push(result);
    }
    Ok(())
}
pub(super) fn gate(row: &mut Value, pending: &[String], task: &str) -> Result<()> {
    let trials = row["trials"].as_array().context("Missing trials")?;
    if trials.iter().any(|t| t["status"] == "different") {
        row["status"] = json!("failed");
        return Ok(());
    }
    if row["limited"] == true || trials.iter().any(|t| t["status"] == "conflict") {
        let i = pending
            .iter()
            .position(|s| s == task)
            .context("Missing contribution")?;
        row["waiting"] = json!(&pending[..i]);
    }
    row["status"] = json!(
        if row["waiting"].as_array().is_some_and(|w| !w.is_empty()) {
            "waiting"
        } else {
            "ready"
        }
    );
    Ok(())
}
fn probe(
    node: &Node,
    plan: &Plan,
    trial: &Trial<'_>,
    order: &[String],
    edits: &Contributions,
    row: &mut Value,
) -> Result<()> {
    let owner = plan.owner();
    let task = &owner.id;
    let base = owner.baseline(node)?;
    let compose = |tasks: &[String]| combine(node, plan, &base, edits, tasks);
    let upstream = if trial.target != trial.base {
        trial.paths(trial.base, trial.target)?
    } else {
        Set::new()
    };
    let merged = absorbed(trial, order, edits, &upstream, &compose)?;
    row["merged"] = json!(merged);
    if merged.contains(task) {
        row["status"] = json!("merged");
        return Ok(());
    }
    let pending: Vec<_> = order
        .iter()
        .filter(|s| !merged.contains(s))
        .cloned()
        .collect();
    let edges: Edges = serde_json::from_value(row["edges"].clone())?;
    row["waiting"] = json!(edges
        .iter()
        .filter(|(a, b, _)| b == task && !merged.contains(a))
        .map(|x| &x.0)
        .collect::<Set<_>>());
    let prior = compose(&merged)?;
    let sources: Vec<_> = upstream
        .iter()
        .filter(|p| !prior.contains_key(*p) && syntax::supports(p))
        .collect();
    let mut callers = Map::new();
    // Limit working memory rather than discarding dependencies beyond a
    // file-count threshold. A timeout at any point still blocks delivery.
    for keys in sources.chunks(96) {
        let mut left = trial.bodies(trial.base, keys)?;
        let mut right = trial.bodies(trial.target, keys)?;
        let mut changes = Edits::new();
        for &key in keys {
            let old = left.remove(key).flatten();
            let new = right.remove(key).flatten();
            ensure!(old.is_some() || new.is_some(), "Unresolved upstream path");
            changes.insert(key.clone(), (old, new));
        }
        callers.extend(ownership::callers(&edits[task], &changes)?);
        if Instant::now() >= trial.deadline {
            return Err(Budget.into());
        }
    }
    if !callers.is_empty() {
        row["callers"] = json!(callers);
        row["files"] = json!(callers.keys().take(20).collect::<Vec<_>>());
        row["status"] = json!("conflict");
        return Ok(());
    }
    let mut cache = Map::new();
    let mut expected = |group: &[String]| -> Result<String> {
        let mut key = group.to_vec();
        key.sort();
        if let Some(tree) = cache.get(&key) {
            return Ok(String::clone(tree));
        }
        let ids: Vec<_> = merged.iter().chain(key.iter()).cloned().collect();
        let mut delta = compose(&ids)?;
        delta.retain(|k, v| prior.get(k) != Some(v));
        let unknown: Changes = delta
            .iter()
            .filter(|(k, _)| upstream.contains(*k) && !prior.contains_key(*k))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if !unknown.is_empty() {
            delta.extend(trial.transplant(&unknown)?);
        }
        let tree = trial.tree(trial.target, &delta)?;
        cache.insert(key, tree.clone());
        Ok(tree)
    };
    row["files"] = json!(edits[task]
        .keys()
        .filter(|k| upstream.contains(*k))
        .take(20)
        .collect::<Vec<_>>());
    let candidate = expected(std::slice::from_ref(task))?;
    let paths = trial.paths(trial.target, &candidate)?;
    ensure!(
        !paths.is_empty() && paths.iter().all(|p| edits[task].contains_key(p)),
        "Invalid owner delivery"
    );
    row["files"] = json!(paths.iter().take(20).collect::<Vec<_>>());
    row["tree"] = json!(candidate);
    for key in paths
        .intersection(&upstream)
        .filter(|k| syntax::supports(k))
    {
        if let Some((data, _)) = trial.blob(&candidate, key)? {
            syntax::validate(key, std::str::from_utf8(&data)?)?;
        }
    }
    row["patch"] = json!(STANDARD.encode(trial.patch(&candidate)?));
    orders(row, trial, &pending, &mut expected)?;
    gate(row, &pending, task)
}
pub(super) fn repository(
    node: &Node,
    plan: &Plan,
    repo: &Repo,
    target: &str,
    deadline: Instant,
) -> Result<Option<Value>> {
    let owner = plan.owner();
    let edits = edits(node, plan, repo)?;
    if !edits.contains_key(&owner.id) {
        return Ok(None);
    }
    let rules: Vec<_> = plan
        .members
        .iter()
        .flat_map(|m| m.rules.iter().cloned())
        .collect();
    let (mut weights, mut edges) = ownership::analyze(&edits, &rules)?;
    let related = ownership::component(&edits, &edges, &owner.id);
    weights.retain(|id, _| related.contains(id));
    edges.retain(|(a, b, _)| related.contains(a) && related.contains(b));
    let (order, cycle) = ownership::order(&weights, &edges);
    let mut row = json!({"repository":repo.task_repository_id,"branch":repo.branch_name,"base":repo.base_commit_sha,"target":target,
   "order":order,"weights":weights,"edges":edges,"merged":[],"trials":[],"status":"checking","limited":false,"files":[],"waiting":[]});
    if cycle {
        row["status"] = json!("cycle");
        return Ok(Some(row));
    }
    let result = Trial::new(node, owner, repo, target, deadline)
        .and_then(|trial| probe(node, plan, &trial, &order, &edits, &mut row));
    if let Err(e) = result {
        eprintln!("delivery trial for {} stopped: {e}", owner.id);
        if e.is::<Budget>() {
            row["limited"] = json!(true);
            row["status"] = json!("budget");
        } else {
            row["status"] = json!("conflict");
        }
        row.as_object_mut().unwrap().remove("patch");
    }
    Ok(Some(row))
}
pub(super) fn coordinate(rows: &mut [Value], task: &str) -> Result<()> {
    if rows.len() < 2 {
        return Ok(());
    }
    let mut weights = Weights::new();
    let mut edges = Edges::new();
    for row in rows.iter() {
        for (k, v) in serde_json::from_value::<Weights>(row["weights"].clone())? {
            *weights.entry(k).or_default() += v;
        }
        edges.extend(serde_json::from_value::<Edges>(row["edges"].clone())?);
    }
    let (global, cycle) = ownership::order(&weights, &edges);
    for row in rows {
        let mut order: Vec<_> = global
            .iter()
            .filter(|k| !row["weights"][*k].is_null())
            .cloned()
            .collect();
        row["order"] = json!(order);
        if !matches!(row["status"].as_str(), Some("ready" | "waiting")) {
            continue;
        }
        if cycle {
            row["status"] = json!("cycle");
            continue;
        }
        let merged: Set<String> = serde_json::from_value(row["merged"].clone())?;
        order.retain(|s| !merged.contains(s));
        gate(row, &order, task)?;
    }
    Ok(())
}
fn build(node: &Node, plan: &Plan, targets: &[String]) -> Result<Vec<Value>> {
    let mut rows = vec![];
    for (repo, target) in plan.owner().repositories.iter().zip(targets) {
        let deadline = Instant::now() + Duration::from_secs(90);
        if let Some(row) = repository(node, plan, repo, target, deadline)? {
            rows.push(row);
        }
    }
    coordinate(&mut rows, &plan.owner().id)?;
    Ok(rows)
}
pub(super) fn assess(node: &Node, plan: &Plan, data: &Value) -> Result<Value> {
    let mut pending = json!({"status":"checking","repositories":[],"version":data["vector"]});
    pending["path_a"] = plan.alignment.clone();
    if data["vector"] != plan.key
        || plan.owner().open
        || !plan.owner().participating
        || plan.owner().head != plan.owner().installed
        || !plan.owner().failed.is_empty()
    {
        return Ok(pending);
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    let targets = plan
        .owner()
        .repositories
        .iter()
        .map(|r| trial::remote(node, r, deadline))
        .collect::<Result<Vec<_>>>();
    let Ok(targets) = targets else {
        pending["status"] = json!("unavailable");
        return Ok(pending);
    };
    let key = digest(&("pr-component-1", &plan.key, &targets));
    pending["version"] = json!(key);
    let ns = format!("joint.delivery.{}", plan.owner().id);
    let now = chrono::Utc::now().timestamp();
    let Some(mut cached) = node
        .get(&ns, &key)?
        .filter(|c| c["retry_after"].as_i64().is_none_or(|d| d > now))
    else {
        let n = node.clone();
        let batch = plan.clone();
        super::schedule(node, &format!("delivery:{key}"), move || {
            if !batch.fresh(&n)? {
                return Ok(());
            }
            let start = Instant::now();
            let result = build(&n, &batch, &targets);
            eprintln!(
                "workspace-phase task={} trial_ms={} ok={}",
                batch.owner().id,
                start.elapsed().as_millis(),
                result.is_ok()
            );
            let now = chrono::Utc::now().timestamp();
            let row = match result {
                Ok(rows) if rows.iter().any(|r| r["status"] == "budget") => {
                    json!({"repositories":rows,"retry_after":now+15})
                }
                Ok(rows) => json!({"repositories":rows}),
                Err(_) => json!({"unavailable":true,"retry_after":now+5}),
            };
            if batch.fresh(&n)? {
                n.put(&ns, &key, &row)?;
            }
            Ok(())
        })?;
        return Ok(pending);
    };
    if !plan.fresh(node)? {
        return Ok(pending);
    }
    if cached["unavailable"] == true {
        pending["status"] = json!("unavailable");
        return Ok(pending);
    }
    let rows = cached["repositories"]
        .as_array_mut()
        .context("Invalid delivery plan")?;
    let status = {
        let states: Set<_> = rows.iter().filter_map(|v| v["status"].as_str()).collect();
        if rows.is_empty() || states.contains("merged") && states.contains("ready") {
            "conflict"
        } else {
            ["cycle", "failed", "budget", "conflict", "waiting", "merged"]
                .into_iter()
                .find(|s| states.contains(s))
                .unwrap_or("ready")
        }
    };
    // A merge-order constraint still permits reviewing an independently
    // proved owner patch. Never issue mixed or incomplete repository sets.
    let reviewable = rows.iter().all(|r| {
        matches!(r["status"].as_str(), Some("ready" | "waiting"))
            && r["tree"].is_string()
            && r["patch"].is_string()
    });
    if data["issue"] != true || !reviewable {
        for r in rows.iter_mut() {
            r.as_object_mut().unwrap().remove("patch");
        }
    }
    Ok(json!({"version":key,"status":status,"repositories":rows}))
}
