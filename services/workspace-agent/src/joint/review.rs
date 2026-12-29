//! The expert chooses a joint outcome. Every author installs a separately
//! verified row, retaining all independent edits outside the disputed term.
use super::*;
mod blocks;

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
#[cfg(test)]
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
    if !rule["ranges"].is_null() {
        return blocks::apply(node, a, rule, project, base);
    }
    let name = key(a, rule)?;
    let pos = rank(rule)?;
    let input = trees::read(node, &a.id, base.get(&name))?;
    let own = trees::read(node, &a.id, trees::entry(base, &a.delta, &name))?;
    ensure!(
        input.is_some() && own.is_some(),
        "Reviewed source is unavailable"
    );
    let mut rows =
        compose::attributed(&compose::rows(&input, None)?, &own, a.positions.get(&name))?;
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
pub(super) fn check_view(node: &Node, a: &Author, base: &Inventory) -> Result<()> {
    for rule in a.rules.iter().filter(|r| r["editorial"].is_null()) {
        if !rule["ranges"].is_null() {
            blocks::apply(node, &mut a.clone(), rule, false, base)?;
            continue;
        }
        let name = key(a, rule)?;
        let pos = rank(rule)?;
        let original_body = trees::read(node, &a.id, base.get(&name))?;
        let current_body = trees::read(node, &a.id, trees::entry(base, &a.delta, &name))?;
        let original = compose::rows(&original_body, None)?;
        let current = compose::attributed(&original, &current_body, a.positions.get(&name))?;
        let item = current.get(&pos);
        let original = original.get(&pos).context("Reviewed row missing")?;
        let projection = field(&rule["projections"], &a.id)?;
        let expected = format!(
            "{projection}{}",
            &original[original.trim_end_matches(['\r', '\n']).len()..]
        );
        ensure!(
            item.is_some_and(|s| s == &expected),
            "The approved joint source is no longer available"
        );
    }
    Ok(())
}
/// Compare independent editions at a stable point. Conflict candidates are
/// never inferred from a rejected tool or a shared working directory.
pub(super) fn groups(node: &Node, plan: &Plan) -> Result<Vec<Value>> {
    let a = plan.owner();
    let mut result = Vec::new();
    if plan.members.len() < 2 || a.document.is_some() {
        return Ok(result);
    }
    // Conflict rows must use the same immutable input that the author saw.
    // For a stacked child this includes the parent stable snapshot.
    let base = a.baseline(node)?;
    for key in a.delta.keys().filter(|k| syntax::supports(k)) {
        let Some(repo) = a.repositories.iter().find(|r| r.relative(key).is_some()) else {
            continue;
        };
        let path = repo.relative(key).unwrap();
        let input = trees::read(node, &a.id, base.get(key))?;
        let original = compose::rows(&input, None)?;
        let mut changed = Map::<u64, Map<String, String>>::new();
        for m in &plan.members {
            let Some(other) = a.path_for(m, key) else {
                continue;
            };
            let Some(Some(entry)) = m.delta.get(&other) else {
                continue;
            };
            let body = trees::read(node, &m.id, Some(entry))?;
            let Ok(rows) = compose::attributed(&original, &body, m.positions.get(&other)) else {
                continue;
            };
            for (pos, line) in rows {
                if original.get(&pos).is_some_and(|s| s != &line) {
                    changed.entry(pos).or_default().insert(
                        m.id.clone(),
                        line.trim_end_matches(['\r', '\n']).to_string(),
                    );
                }
            }
        }
        let mut conflicts = vec![];
        for (pos, rows) in changed {
            if rows.len() < 2 || !rows.contains_key(&a.id) {
                continue;
            }
            let base = original[&pos].trim_end_matches(['\r', '\n']);
            if rows
                .values()
                .try_fold(base.to_owned(), |prev, row| {
                    syntax::merge(path, base, &prev, row)
                })
                .is_ok()
            {
                continue;
            }
            let mut options = Map::new();
            for winner in plan.members.iter().filter(|m| rows.contains_key(&m.id)) {
                // Only compose deltas authored independently against the same base.
                let (source, projections) = syntax::decision(path, base, &rows, &winner.id)?;
                options.insert(&winner.id,json!({"head":winner.head,"revision":winner.head,"source":source,"projections":projections,
                    "isolated":false,"generation":winner.generation,"job":winner.job,"open":winner.open,"stale":false}));
            }
            conflicts.push(json!({"slot":digest(&(repo.identity(),path,pos/STEP)),"line":pos/STEP,"path":path,"choices":options}));
        }
        result.extend(blocks::group(node, plan, key, &input, conflicts)?);
    }
    Ok(result)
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
        &rule["ranges"],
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
               "projections":c["projections"],"ranges":item["ranges"],"heads":heads,"jobs":jobs}),
            );
            for task in choices.keys() {
                node.put(&format!("joint.approvals.{task}"), &code, &json!(true))?;
            }
        }
    }
    Ok(())
}
