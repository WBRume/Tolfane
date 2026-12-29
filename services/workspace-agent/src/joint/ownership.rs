//! Infer delivery dependencies only from changed statements and calls.
use super::*;
use similar::{capture_diff_slices, Algorithm, DiffTag};
use trees::Body;
pub(super) type Edits = Map<String, (Body, Body)>;
pub(super) type Contributions = Map<String, Edits>;
pub(super) type Weights = Map<String, usize>;
pub(super) type Edges = Set<(String, String, String)>;
fn changed_rows(old: &Body, new: &Body) -> Set<usize> {
    let before: Vec<_> = compose::text(old)
        .unwrap_or_default()
        .split_inclusive('\n')
        .collect();
    let after: Vec<_> = compose::text(new)
        .unwrap_or_default()
        .split_inclusive('\n')
        .collect();
    let mut rows = Set::new();
    for op in capture_diff_slices(Algorithm::Patience, &before, &after) {
        if op.tag() != DiffTag::Equal {
            rows.extend(op.old_range());
        }
    }
    rows
}
pub(super) fn overlap(left: &Edits, right: &Edits, path: &str) -> bool {
    let Some((left_old, left_new)) = left.get(path) else {
        return false;
    };
    let Some((right_old, right_new)) = right.get(path) else {
        return false;
    };
    let a = changed_rows(left_old, left_new);
    let b = changed_rows(right_old, right_new);
    !a.is_empty() && a.intersection(&b).next().is_some()
}
pub(super) fn changes(key: &str, left: &Body, right: &Body) -> Result<(syntax::Facts, usize)> {
    let old: Vec<_> = compose::text(left).unwrap_or_default().lines().collect();
    let new: Vec<_> = compose::text(right).unwrap_or_default().lines().collect();
    if old.len() + new.len() > 12000 {
        return Ok((Default::default(), old.len() + new.len()));
    }
    let mut rows = Set::new();
    let mut weight = 0;
    for op in capture_diff_slices(Algorithm::Patience, &old, &new) {
        if op.tag() == DiffTag::Equal {
            continue;
        }
        rows.extend(op.new_range().map(|i| i + 1));
        weight += op.old_range().len().max(op.new_range().len());
    }
    let facts = if rows.is_empty() {
        syntax::Facts::default()
    } else {
        syntax::facts(key, compose::text(right).unwrap_or_default(), Some(&rows))?
    };
    Ok((facts, weight))
}
pub(super) fn callers(edits: &Edits, upstream: &Edits) -> Result<Map<String, Set<String>>> {
    let mut symbols = Set::new();
    for (k, (old, new)) in edits {
        symbols.extend(changes(k, old, new)?.0.provides);
        symbols.extend(changes(k, new, old)?.0.provides);
    }
    let mut risks = Map::new();
    if symbols.is_empty() {
        return Ok(risks);
    }
    for (k, (old, new)) in upstream {
        // facts() emits verbatim source slices for call names. If no
        // provider name occurs on either side, the intersection is empty
        // even for dialects that the parser cannot represent. Overlapping
        // paths still go through transplantation and syntax validation.
        let relevant = [old, new].iter().any(|body| {
            compose::text(body).is_some_and(|text| {
                symbols.iter().any(|name| {
                    if !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                        || name.is_empty()
                    {
                        return text.contains(name);
                    }
                    // A suffix of a longer ASCII identifier (e.g. renderDuration)
                    // cannot be the separate call name emitted by facts().
                    let ident = |b: &u8| b.is_ascii_alphabetic() || *b == b'_';
                    text.match_indices(name).any(|(i, _)| {
                        !text.as_bytes()[..i].last().is_some_and(ident)
                            && !text.as_bytes().get(i + name.len()).is_some_and(ident)
                    })
                })
            })
        });
        if !relevant {
            continue;
        }
        let calls = &changes(k, old, new)
            .with_context(|| format!("Invalid upstream source {k}"))?
            .0
            .calls
            | &changes(k, new, old)
                .with_context(|| format!("Invalid upstream base {k}"))?
                .0
                .calls;
        let overlap = &calls & &symbols;
        if !overlap.is_empty() {
            risks.insert(k.clone(), overlap);
        }
    }
    Ok(risks)
}
pub(super) fn analyze(deltas: &Contributions, rules: &[Value]) -> Result<(Weights, Edges)> {
    let mut writers = Map::new();
    let mut readers = Map::new();
    let mut weights = Weights::new();
    for (task, edits) in deltas {
        let mut weight = edits.len() * 4;
        for (k, (left, right)) in edits {
            let (mut facts, cost) = changes(k, left, right)?;
            let (old, _) = changes(k, right, left)?;
            facts.provides.extend(old.provides);
            facts.calls.extend(old.calls);
            weight += cost + 2 * facts.writes.len();
            for name in &facts.provides {
                writers
                    .entry(("", name.clone()))
                    .or_insert_with(Set::new)
                    .insert(task);
            }
            for name in &facts.calls {
                readers
                    .entry(("", name.clone()))
                    .or_insert_with(Set::new)
                    .insert(task);
            }
            for name in &facts.writes {
                writers
                    .entry((k.as_str(), name.clone()))
                    .or_insert_with(Set::new)
                    .insert(task);
            }
            for name in facts.reads.difference(&facts.writes) {
                readers
                    .entry((k.as_str(), name.clone()))
                    .or_insert_with(Set::new)
                    .insert(task);
            }
        }
        weights.insert(task.clone(), weight);
    }
    let mut edges = Edges::new();
    for (symbol, providers) in writers {
        if providers.len() != 1 {
            continue;
        }
        let provider = *providers.first().unwrap();
        for &consumer in readers.get(&symbol).into_iter().flatten() {
            if consumer != provider {
                edges.insert((provider.clone(), consumer.clone(), symbol.1.clone()));
            }
        }
    }
    for rule in rules {
        let Some(winner) = rule["winner"].as_str().filter(|s| deltas.contains_key(*s)) else {
            continue;
        };
        let peers = rule["heads"]
            .as_object()
            .or_else(|| rule["jobs"].as_object())
            .context("Missing expert participants")?;
        for peer in peers
            .keys()
            .filter(|p| p.as_str() != winner && deltas.contains_key(*p))
        {
            edges.insert((winner.into(), peer.clone(), "专家验收".into()));
        }
    }
    Ok((weights, edges))
}
pub(super) fn order(weights: &Weights, edges: &Edges) -> (Vec<String>, bool) {
    let mut pending: Set<_> = weights.keys().cloned().collect();
    let mut order = vec![];
    let mut incoming = Map::<&String, Set<String>>::new();
    let mut outgoing = Map::<&String, Set<String>>::new();
    for (a, b, _) in edges {
        incoming.entry(b).or_default().insert(a.clone());
        outgoing.entry(a).or_default().insert(b.clone());
    }
    while !pending.is_empty() {
        let ready: Vec<_> = pending
            .iter()
            .filter(|t| incoming.get(*t).is_none_or(|r| r.is_disjoint(&pending)))
            .cloned()
            .collect();
        let rank = |t: &String| {
            (
                std::cmp::Reverse(
                    outgoing
                        .get(t)
                        .map_or(0, |s| s.intersection(&pending).count()),
                ),
                weights[t],
                t.clone(),
            )
        };
        if ready.is_empty() {
            let mut remaining: Vec<_> = pending.iter().cloned().collect();
            remaining.sort_by_key(rank);
            order.extend(remaining);
            return (order, true);
        }
        let item = ready.into_iter().min_by_key(rank).unwrap();
        pending.remove(&item);
        order.push(item);
    }
    (order, false)
}
/// Only related changes can require this task to wait. Include transitive
/// dependencies and directory/file collisions (e.g. deleting a directory and
/// adding a file with the same name). A shared directory alone is harmless.
pub(super) fn component(deltas: &Contributions, edges: &Edges, owner: &str) -> Set<String> {
    let mut writers: Map<String, Vec<&str>> = Map::new();
    let mut links = Map::<&str, Set<&str>>::new();
    let mut join = |a, b| {
        links.entry(a).or_default().insert(b);
        links.entry(b).or_default().insert(a);
    };
    for (a, b, _) in edges {
        join(a.as_str(), b.as_str());
    }
    for (task, edits) in deltas {
        for name in edits.keys() {
            let path = name.to_lowercase();
            let peers = writers.entry(path).or_default();
            for peer in peers.iter().copied() {
                if overlap(&deltas[peer], edits, name) {
                    join(task, peer);
                }
            }
            peers.push(task.as_str());
        }
    }
    for (path, tasks) in &writers {
        let task = tasks[0];
        for (end, _) in path.match_indices('/') {
            if let Some(others) = writers.get(&path[..end]) {
                for other in others {
                    join(task, other);
                }
            }
        }
    }
    let mut pending = vec![owner];
    let mut related = Set::new();
    while let Some(task) = pending.pop() {
        if related.insert(task.to_owned()) {
            if let Some(peers) = links.get(task) {
                pending.extend(peers.iter().copied());
            }
        }
    }
    related
}

#[test]
fn large_upstream_keeps_added_and_removed_callers_and_rejects_uncertain_syntax() -> Result<()> {
    let source = |s: &str| Some((s.as_bytes().to_vec(), false));
    let function = source("export function computeCharge() { return 1; }");
    let edits = Edits::from([("lib.ts".to_owned(), (None, function))]);
    let mut upstream = Edits::new();
    for i in 0..192 {
        upstream.insert(
            format!("other-{i}.ts"),
            (None, source("rendercomputeCharge();")),
        );
    }
    let call = source("export const total = computeCharge();");
    upstream.insert("added.ts".into(), (None, call.clone()));
    upstream.insert("removed.ts".into(), (call, None));
    let risks = callers(&edits, &upstream)?;
    assert_eq!(risks.len(), 2);
    assert!(risks["added.ts"].contains("computeCharge"));
    assert!(risks["removed.ts"].contains("computeCharge"));
    upstream.insert(
        "uncertain.ts".into(),
        (None, source("function ( { computeCharge();")),
    );
    assert!(callers(&edits, &upstream).is_err());
    Ok(())
}
