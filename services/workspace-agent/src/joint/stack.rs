//! Decisions are distinct from the installed parent. Pinning never inspects
//! an active checkout; an explicit decision takes effect at the next boundary.
use super::*;

fn ns(a: &Author) -> String {
    format!("joint.stack.{}", a.workspace)
}
fn state(node: &Node, a: &Author) -> Result<Value> {
    Ok(node.get(&ns(a), &a.id)?.unwrap_or_default())
}
fn record(node: &Node, a: &Author, parent: Option<&str>, reason: &str) -> Result<()> {
    let key = ns(a);
    let lock = node.lock(&key);
    let _g = lock.lock();
    if let Some(p) = parent {
        ensure!(
            p != a.id
                && !node
                    .list(&key)?
                    .iter()
                    .any(|(id, v)| v["parent"] == a.id || (id == p && v["parent"].is_string())),
            "Stack depth exceeded"
        );
        let current = Author::lookup(node, p)?;
        ensure!(
            current.participating && current.stacked_parent.is_none(),
            "Unavailable parent"
        );
    }
    node.put(&key, &a.id, &json!({"parent":parent,"reason":reason}))
}
pub(super) fn detach(node: &Node, a: &Author, reason: &str) -> Result<()> {
    record(node, a, None, reason)
}
pub(super) fn withdraw(node: &Node, a: &Author) -> Result<()> {
    let key = ns(a);
    let lock = node.lock(&key);
    let _g = lock.lock();
    node.delete(&key, &a.id)?;
    for (id, row) in node.list(&key)? {
        if row["parent"] == a.id {
            node.put(&key, &id, &json!({"reason":"withdrawn","previous":a.id}))?;
        }
    }
    Ok(())
}

fn candidates(node: &Node, plan: &Plan) -> Result<Vec<Value>> {
    let a = plan.owner();
    if a.document.is_some() || plan.members.len() < 2 || a.turns == 0 || !a.rules.is_empty() {
        return Ok(vec![]);
    }
    let (weights, edges) = integration::signals(node, &plan.members)?;
    let providers =
        |from: &Author, to: &Author| edges.iter().any(|(p, c, _)| p == &from.id && c == &to.id);
    let graph = node.list(&ns(a))?;
    if graph.iter().any(|(_, s)| s["parent"] == a.id) {
        return Ok(vec![]);
    }
    let rank = |p: &Author, other: &Author| {
        (
            providers(p, other),
            edges
                .iter()
                .filter(|(id, _, _)| id == &p.id)
                .map(|(_, c, _)| c)
                .collect::<Set<_>>()
                .len(),
            weights.get(&p.id).copied().unwrap_or_default(),
            std::cmp::Reverse((p.first_seal, p.id.clone())),
        )
    };
    let base = sessions::anchor(node, a)?;
    let mut options = vec![];
    for p in &plan.members[1..] {
        if p.stacked_parent.is_some()
            || p.turns < 1
            || p.installed != p.head
            || p.base != a.base
            || !p.failed.is_empty()
            || !p.rules.is_empty()
            || !p.participating
            || p.delta.is_empty()
            || graph
                .iter()
                .any(|(id, row)| id == &p.id && row["parent"].is_string())
        {
            continue;
        }
        let dependency = providers(p, a);
        if !dependency && !providers(a, p) && !alignment::same_method(node, a, p, &base)? {
            continue;
        }
        let priority = rank(p, a);
        let recommended = priority > rank(a, p);
        options.push((
            priority,
            json!({"task":p.id,"revision":p.installed,"recommended":recommended,
            "source":if dependency{"provider"}else if providers(a,p){"caller"}else{"method"}}),
        ));
    }
    options.sort_by(|a, b| b.0.cmp(&a.0));
    Ok(options.into_iter().map(|(_, v)| v).collect())
}

pub(super) fn describe(node: &Node, plan: &Plan, check: &mut Value) -> Result<()> {
    let a = plan.owner();
    if a.document.is_some() {
        return Ok(());
    }
    let mut info = state(node, a)?;
    if info.is_null() {
        info = json!({})
    }
    info["installed"] = json!(a.stacked_parent.as_ref().map(|p| &p.task));
    info["revision"] = json!(a.stacked_parent.as_ref().map(|p| &p.head));
    if check["status"] == "verified"
        && check["disputes"] == json!([])
        && !info["parent"].is_string()
    {
        info["candidates"] = json!(candidates(node, plan)?);
    }
    check["path_a"]["stack"] = info;
    Ok(())
}

pub(super) fn command(node: &Node, a: &Author, data: &Value) -> Result<Value> {
    ensure!(
        !a.open && a.participating && a.document.is_none(),
        "Wait for turn boundary"
    );
    let plan = a.review_plan(node)?;
    ensure!(plan.key == field(data, "version")?, "Stale decision");
    if data["parent"].is_null() {
        detach(node, a, "manual_exit")?;
    } else {
        let p = field(data, "parent")?;
        ensure!(
            a.stacked_parent.is_none()
                && candidates(node, &plan)?.iter().any(|x| x["task"] == p)
                && review::groups(node, &plan)?.is_empty(),
            "Invalid parent"
        );
        record(node, a, Some(p), "manual")?;
    }
    state(node, a)
}

fn build(node: &Node, a: &Author, base: &Inventory, p: &Author) -> Result<StackedParent> {
    let cache = format!("joint.replay.{}", p.id);
    if !node
        .get(&cache, &p.installed)?
        .is_some_and(|v| v["status"] == "passed")
    {
        proof::replay(node, p, base)?;
    }
    let result = alignment::pin(node, a, base, p)?;
    let sealed = node.get(&format!("joint.stable.{}", a.workspace), &p.id)?;
    ensure!(
        sealed.is_some_and(|v| v["installed"] == p.installed),
        "Parent advanced during preparation"
    );
    Ok(result)
}
pub(super) fn next(
    node: &Node,
    a: &Author,
    prev: &Author,
    base: &Inventory,
    receiving: &Set<String>,
) -> Result<Option<StackedParent>> {
    let choice = state(node, a)?;
    if choice["reason"] == "manual_exit"
        || (prev.stacked_parent.is_some()
            && matches!(choice["reason"].as_str(), Some("withdrawn" | "merged")))
    {
        return Ok(None);
    }
    let keep = prev.stacked_parent.as_ref();
    if keep.is_none() && (a.delta.is_empty() || prev.turns == 0 || !a.rules.is_empty()) {
        return Ok(None);
    }
    let wanted = choice["parent"]
        .as_str()
        .or_else(|| keep.map(|s| s.task.as_str()));
    let plan = prev.review_plan(node)?;
    let eligible = prev.base == a.base
        && a.rules.is_empty()
        && prev.rules.is_empty()
        && review::groups(node, &plan)?.is_empty();
    if let Some(id) = wanted {
        if eligible {
            if let Some(peer) = plan.members.iter().skip(1).find(|p| {
                p.id == id
                    && p.base == a.base
                    && p.turns >= 1
                    && p.stacked_parent.is_none()
                    && p.rules.is_empty()
                    && p.installed == p.head
                    && p.failed.is_empty()
            }) {
                if keep.is_none_or(|k| k.head != peer.installed) {
                    match build(node, a, base, peer) {
                        Ok(s) => return Ok(Some(s)),
                        Err(e) if keep.is_some() => {
                            eprintln!("stack refresh deferred task={} reason={e}", a.id)
                        }
                        Err(e) => return Err(e),
                    }
                }
            }
        }
        let mut pin = keep.cloned().context("Selected parent unavailable")?;
        ensure!(
            prev.base == a.base,
            "Stack requires baseline synchronization"
        );
        alignment::refresh(node, a, base, &mut pin)?;
        return Ok(Some(pin));
    }
    if !eligible || plan.members.len() < 2 {
        return Ok(None);
    }
    for item in candidates(node, &plan)? {
        if item["recommended"] != true {
            continue;
        }
        let id = field(&item, "task")?;
        if receiving.contains(id) {
            return Ok(None);
        }
        let p = plan
            .members
            .iter()
            .find(|p| p.id == id)
            .context("Stale parent")?;
        let pin = match build(node, a, base, p) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("stack unavailable task={} reason={e}", a.id);
                continue;
            }
        };
        if !plan.fresh(node)? || record(node, a, Some(id), "automatic").is_err() {
            return Ok(None);
        }
        return Ok(Some(pin));
    }
    Ok(None)
}
