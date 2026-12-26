//! The expert chooses a joint outcome. Every author installs a separately
//! verified row, retaining all independent edits outside the disputed term.
use super::*;
use compose::Layers;

fn key(a: &Author, rule: &Value) -> Result<String> {
    let path = field(rule, "path")?;
    trees::check(path)?;
    for repo in &a.repositories {
        if rule["slot"] == digest(&(repo.identity(), path, &rule["line"])) {
            return Ok(repo.key(path));
        }
    }
    bail!("The reviewed repository has changed")
}
fn rank(rule: &Value) -> Result<u64> {
    rule["line"]
        .as_u64()
        .filter(|v| *v > 0)
        .and_then(|v| v.checked_mul(STEP))
        .context("Invalid reviewed position")
}
pub(super) fn required(a: &Author, rule: &Value) -> Result<Set<String>> {
    if !rule["editorial"].is_null() {
        let keys: Set<String> = serde_json::from_value(rule["editorial"]["reads"][&a.id].clone())?;
        ensure!(!keys.is_empty(), "Missing review scope");
        for k in &keys {
            trees::check(k)?;
        }
        Ok(keys)
    } else {
        Ok(Set::from([key(a, rule)?]))
    }
}
pub(super) fn reads(a: &Author) -> Result<Set<String>> {
    let mut keys = Set::new();
    for r in &a.rules {
        keys.extend(required(a, r)?)
    }
    Ok(keys)
}
pub(super) fn check_writes(a: &Author, paths: &Set<String>) -> Result<()> {
    let mut allowed = Set::new();
    let mut scoped = false;
    for r in a.rules.iter().filter(|r| !r["editorial"].is_null()) {
        scoped = true;
        allowed.extend(serde_json::from_value::<Set<String>>(
            r["editorial"]["writes"][&a.id].clone(),
        )?);
    }
    ensure!(
        !scoped || paths.is_subset(&allowed),
        "本次续写只能修改本任务获准的文件，复核任务只读"
    );
    Ok(())
}
fn apply(node: &Node, a: &mut Author, rule: &Value, project: bool, base: &Inventory) -> Result<()> {
    let name = key(a, rule)?;
    let pos = rank(rule)?;
    let input = trees::read(node, &a.id, base.get(&name))?;
    let own = trees::read(node, &a.id, trees::entry(base, &a.delta, &name))?;
    ensure!(
        !a.private.contains(&name) && input.is_some() && own.is_some(),
        "Reviewed source is unavailable"
    );
    let mut rows = compose::rows(&own, a.positions.get(&name))?;
    let original = compose::rows(&input, None)?
        .remove(&pos)
        .context("Reviewed row missing")?;
    let src = field(rule, "source")?;
    ensure!(
        !src.is_empty() && src.len() <= 8192 && !src.contains(['\n', '\r', '\0']),
        "Review must refer to one source row"
    );
    let own_source = field(&rule["projections"], &a.id)?;
    ensure!(
        !own_source.is_empty()
            && own_source.len() <= 8192
            && !own_source.contains(['\n', '\r', '\0']),
        "Missing independent row"
    );
    let expected = format!(
        "{own_source}{}",
        &original[original.trim_end_matches(['\r', '\n']).len()..]
    );
    let current = rows.get_mut(&pos).context("Reviewed row moved")?;
    if project {
        *current = expected;
        let body = compose::rendered(&rows, own.unwrap().1);
        trees::apply(&mut a.delta, base, &name, trees::seal(node, &a.id, &body)?);
        a.positions.insert(name, rows.keys().copied().collect());
    } else {
        ensure!(
            *current == expected,
            "The expert decision is pinned for this continuation"
        )
    }
    Ok(())
}
pub(super) fn project(node: &Node, a: &mut Author, rules: &[Value]) -> Result<()> {
    let relevant: Vec<_> = rules
        .iter()
        .filter(|r| !r["heads"][&a.id].is_null())
        .cloned()
        .collect();
    if relevant.iter().all(|r| a.rules.contains(r)) {
        return Ok(());
    }
    let base = a.baseline(node)?;
    let mut changed = false;
    for rule in &relevant {
        ensure!(
            !a.open
                && a.participating
                && rule["heads"][&a.id] == a.head
                && rule["jobs"][&a.id] == a.job,
            "The reviewed input has advanced"
        );
        required(a, rule)?;
        if rule["editorial"].is_null() {
            ensure!(
                node.get(&format!("joint.approvals.{}", a.id), &seal_key(rule))?
                    == Some(json!(true)),
                "Unverified review projection"
            );
            apply(node, a, rule, true, &base)?;
            changed = true;
        }
    }
    if changed {
        a.advance(node, &format!("review:{}", digest(&relevant)))?;
    }
    a.rules = relevant;
    a.clashes.clear();
    Ok(())
}
pub(super) fn validate(node: &Node, a: &Author, base: &Inventory) -> Result<()> {
    let mut copy = a.clone();
    for rule in &a.rules {
        if rule["editorial"].is_null() {
            apply(node, &mut copy, rule, false, base)?;
        }
    }
    Ok(())
}
pub(super) fn check_view(a: &Author, layers: &Layers) -> Result<()> {
    for rule in a.rules.iter().filter(|r| r["editorial"].is_null()) {
        let pos = rank(rule)?;
        let item = layers
            .get(&key(a, rule)?)
            .and_then(|layer| layer.rows.get(&pos));
        ensure!(
            item.is_some_and(|s| s.trim_end_matches(['\r', '\n']) == rule["source"]),
            "The approved joint source is no longer available"
        );
    }
    Ok(())
}
pub(super) fn record(
    node: &Node,
    a: &mut Author,
    base: &Inventory,
    changes: &Delta,
    draft: &str,
) -> Result<()> {
    let call = a.call.as_ref().context("Missing active call")?;
    let plan = a.plan(node)?;
    if plan.key != call.vector || call.exit.is_some_and(|code| code != 0) {
        return Ok(());
    }
    let layers = compose::layers(node, &plan.members, a, base, false)?;
    for (k, blob) in changes {
        if a.private.contains(k) {
            continue;
        }
        let Some(layer) = layers.get(k) else { continue };
        let Some(repo) = a.repositories.iter().find(|r| r.relative(k).is_some()) else {
            continue;
        };
        let path = repo.relative(k).unwrap();
        let raw = trees::read(node, &a.id, blob.as_ref())?;
        let Some(proposal) = compose::text(&raw) else {
            continue;
        };
        if layer.chapters.is_some() || layer.rows.len() != proposal.lines().count() {
            continue;
        }
        for ((&pos, line), new) in layer.rows.iter().zip(proposal.lines()) {
            if new == line.trim_end_matches(['\r', '\n']) || pos % STEP != 0 || new.len() > 8192 {
                continue;
            }
            let mut peers = Map::new();
            for peer in plan.members.iter().skip(1) {
                let Some(other) = a.path_for(peer, k) else {
                    continue;
                };
                if peer.private.contains(&other) {
                    continue;
                }
                let Some(positions) = peer.positions.get(&other) else {
                    continue;
                };
                if !positions.contains(&pos) {
                    continue;
                }
                let body = trees::read(
                    node,
                    &peer.id,
                    peer.delta.get(&other).and_then(Option::as_ref),
                )?;
                let lines = compose::rows(&body, Some(positions))?;
                if let Some(row) = lines
                    .get(&pos)
                    .filter(|s| Some(*s) != layer.original.get(&pos))
                {
                    peers.insert(
                        peer.id.clone(),
                        json!([peer.head, row.trim_end_matches(['\r', '\n'])]),
                    );
                }
            }
            if !peers.is_empty() {
                let slot = digest(&(repo.identity(), path, pos / STEP));
                let Some(original) = layer.original.get(&pos) else {
                    continue;
                };
                let own = trees::read(node, &a.id, trees::entry(base, &a.delta, k))?;
                let own = compose::rows(&own, a.positions.get(k))?;
                let Some(before) = own.get(&pos) else {
                    continue;
                };
                a.clashes.insert(slot,json!({"key":k,"path":path,"line":pos/STEP,"peers":peers,"draft":draft,"proposed":new,
                    "head":a.head,"own":before.trim_end_matches(['\r','\n']),"base":original.trim_end_matches(['\r','\n']),
                    "current":line.trim_end_matches(['\r','\n'])}));
            }
        }
    }
    Ok(())
}
fn option(a: &Author, revision: &Value, line: &Value, isolated: bool) -> Value {
    json!({"head":a.head,"revision":revision,"source":line,"isolated":isolated,"generation":a.generation,"job":a.job,"open":a.open,"stale":!isolated&&revision!=&a.head})
}
pub(super) fn groups(plan: &Plan) -> Vec<Value> {
    let actors: Map<_, _> = plan
        .members
        .iter()
        .filter(|m| m.participating)
        .map(|m| (&m.id, m))
        .collect();
    let mut disputes = Map::new();
    for (&id, a) in &actors {
        for (slot, c) in &a.clashes {
            let Some(peers) = c["peers"].as_object() else {
                continue;
            };
            for (name, v) in peers {
                let Some(peer) = actors.get(name) else {
                    continue;
                };
                let row = disputes.entry(slot).or_insert_with(
                    || json!({"slot":slot,"path":c["path"],"line":c["line"],"choices":{}}),
                );
                if row["base"].is_null() {
                    row["base"] = c["base"].clone();
                    row["current"] = c["current"].clone();
                }
                if c["base"] != row["base"]
                    || c["current"] != row["current"]
                    || c["head"] != a.head
                    || v[0] != peer.head
                {
                    row["invalid"] = json!(true);
                }
                row["before"][id] = c["own"].clone();
                row["before"][name] = v[1].clone();
                if row["choices"][name].is_null() {
                    row["choices"][name] = option(peer, &v[0], &c["current"], false);
                }
                row["choices"][id] = option(a, &c["draft"], &c["proposed"], true);
            }
        }
    }
    disputes
        .into_values()
        .filter(|v| !v["choices"][&plan.owner().id].is_null())
        .map(|mut item| {
            if options(&mut item).is_err() {
                for c in item["choices"].as_object_mut().unwrap().values_mut() {
                    c["stale"] = json!(true);
                }
            }
            item.as_object_mut()
                .unwrap()
                .retain(|k, _| matches!(k.as_str(), "choices" | "slot" | "line" | "path"));
            item
        })
        .collect()
}

fn options(item: &mut Value) -> Result<()> {
    ensure!(item["invalid"] != true, "Mismatched reviewed rows");
    let path = field(item, "path")?.to_owned();
    let base = field(item, "base")?.to_owned();
    let current = field(item, "current")?.to_owned();
    let prior: Map<String, String> = serde_json::from_value(item["before"].clone())?;
    syntax::prove_rows(&path, &base, &prior, &current)?;
    for (id, choice) in item["choices"]
        .as_object_mut()
        .context("Missing candidates")?
    {
        let projected = if choice["isolated"] == true {
            syntax::projections(&path, &base, &current, &prior, id, field(choice, "source")?)?
        } else {
            prior.clone()
        };
        choice["projections"] = json!(projected);
    }
    Ok(())
}

fn seal_key(rule: &Value) -> String {
    digest(&(
        "projected-row-v1",
        &rule["slot"],
        &rule["line"],
        &rule["path"],
        &rule["heads"],
        &rule["jobs"],
        &rule["winner"],
        &rule["source"],
        &rule["projections"],
    ))
}

// A rule cannot swap ownership by submitting a different decomposition that
// happens to form the same joint text. The complete option is sealed before
// the first participant starts a new job, including all contributing heads.
pub(super) fn seal(node: &Node, disputes: &[Value]) -> Result<()> {
    for item in disputes {
        let choices = item["choices"].as_object().context("Missing choices")?;
        if choices
            .values()
            .any(|c| c["stale"] == true || c["open"] == true || c["projections"].is_null())
        {
            continue;
        }
        let heads: Map<_, _> = choices.iter().map(|(id, c)| (id, &c["head"])).collect();
        let jobs: Map<_, _> = choices.iter().map(|(id, c)| (id, &c["job"])).collect();
        for (id, c) in choices {
            let code = seal_key(
                &json!({"slot":item["slot"],"line":item["line"],"path":item["path"],"winner":id,"source":c["source"],
               "projections":c["projections"],"heads":heads,"jobs":jobs}),
            );
            for task in choices.keys() {
                node.put(&format!("joint.approvals.{task}"), &code, &json!(true))?;
            }
        }
    }
    Ok(())
}
