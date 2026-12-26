//! Infer delivery dependencies only from changed statements and calls.
use super::*;
use similar::{capture_diff_slices, Algorithm, DiffTag};
use trees::Body;
pub(super) type Edits = Map<String, (Body, Body)>;
pub(super) type Contributions = Map<String, Edits>;
pub(super) type Weights = Map<String, usize>;
pub(super) type Edges = Set<(String, String, String)>;
fn changes(key: &str, left: &Body, right: &Body) -> Result<(syntax::Facts, usize)> {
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
        let calls = &changes(k, old, new)?.0.calls | &changes(k, new, old)?.0.calls;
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
            let (facts, cost) = changes(k, left, right)?;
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
    let mut writers = Map::new();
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
            if let Some(peer) = writers.insert(name.to_lowercase(), task.as_str()) {
                join(task, peer);
            }
        }
    }
    for (path, &task) in &writers {
        for (end, _) in path.match_indices('/') {
            if let Some(&other) = writers.get(&path[..end]) {
                join(task, other);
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
