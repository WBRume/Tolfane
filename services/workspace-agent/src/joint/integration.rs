//! Graph of sealed task revisions. The index and snapshot are published in
//! one SQLite transaction. No observer follows a live author's directory.
use super::*;
use rusqlite::params;

#[derive(Default, Serialize, Deserialize)]
struct Scope {
    paths: Set<String>,
    providers: Set<String>,
    callers: Set<String>,
    prose: bool,
}

impl Scope {
    fn touches(&self, other: &Self) -> bool {
        (self.prose && other.prose && self.paths.is_empty() && other.paths.is_empty())
            || !self.providers.is_disjoint(&other.callers)
            || !other.providers.is_disjoint(&self.callers)
            || !self.paths.is_disjoint(&other.paths)
            || [(&self.paths, &other.paths), (&other.paths, &self.paths)]
                .iter()
                .any(|(a, b)| {
                    a.iter()
                        .any(|p| p.match_indices('/').any(|(end, _)| b.contains(&p[..end])))
                })
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Index {
    head: String,
    scopes: Map<String, Scope>,
    participants: Set<String>,
}

fn index(node: &Node, author: &Author) -> Result<Index> {
    let mut idx = Index {
        head: author.head.clone(),
        ..Default::default()
    };
    for rule in &author.rules {
        if let Some(heads) = rule["heads"].as_object() {
            idx.participants.extend(heads.keys().cloned());
        }
    }
    if let Some(doc) = &author.document {
        idx.scopes
            .entry(digest(&("document", doc)))
            .or_default()
            .prose = true;
        return Ok(idx);
    }
    // A stacked child is indexed against its pinned parent snapshot. Using the
    // live repository anchor here would erase the parent-to-child dependency
    // and could classify a pure child edit as an unrelated patch.
    let base = author.baseline(node)?;
    for (key, entry) in &author.delta {
        let repo = author
            .repositories
            .iter()
            .find(|r| r.relative(key).is_some())
            .context("File outside repository")?;
        if repo.repository_id.as_deref().is_none_or(str::is_empty) {
            continue;
        }
        let scope = idx.scopes.entry(digest(&repo.identity())).or_default();
        scope
            .paths
            .insert(repo.relative(key).unwrap().to_lowercase());
        scope.prose |= document::supported(key);
        if !syntax::supports(key) {
            continue;
        }

        let old = trees::read(node, &author.id, base.get(key))?;
        let new = trees::read(node, &author.id, entry.as_ref())?;
        for (left, right) in [(&old, &new), (&new, &old)] {
            // A partial or unsupported parse cannot invalidate an author's
            // edits. Keep the actual path edge even without symbol evidence.
            if let Ok((facts, _)) = ownership::changes(key, left, right) {
                scope.providers.extend(facts.provides);
                if let Some(exports) = facts.exports {
                    scope
                        .providers
                        .extend(exports.intersection(&facts.writes).cloned());
                }
                scope.callers.extend(facts.calls);
                scope
                    .callers
                    .extend(facts.reads.difference(&facts.writes).cloned());
            }
        }
    }
    Ok(idx)
}

fn namespaces(a: &Author) -> (String, String) {
    (
        format!("joint.stable.{}", a.workspace),
        format!("joint.edges.{}", a.workspace),
    )
}

pub(super) fn remove(node: &Node, a: &Author) -> Result<()> {
    let (stable, edges) = namespaces(a);
    node.db.lock().execute(
        "DELETE FROM state WHERE ns IN (?1,?2) AND k=?3",
        params![stable, edges, a.id],
    )?;
    Ok(())
}

pub(super) fn publish(node: &Node, a: &Author) -> Result<()> {
    if !a.participating || !a.failed.is_empty() {
        return remove(node, a);
    }
    ensure!(
        a.head == a.installed && a.delta == a.installed_delta,
        "Uninstalled revision"
    );
    let (stable, edges) = namespaces(a);
    let raw = serde_json::to_string(a)?;
    let summary = serde_json::to_string(&index(node, a)?)?;
    let mut db = node.db.lock();
    let tx = db.transaction()?;
    for (ns, value) in [(stable, raw), (edges, summary)] {
        tx.execute(
            "INSERT OR REPLACE INTO state(ns,k,v) VALUES (?1,?2,?3)",
            params![ns, a.id, value],
        )?;
    }
    tx.commit()?;
    Ok(())
}

pub(super) fn component(node: &Node, owner: &Author) -> Result<Vec<Author>> {
    let mut members = vec![owner.clone()];
    if !owner.participating || !owner.failed.is_empty() || owner.head != owner.installed {
        return Ok(members);
    }
    let (stable, edges) = namespaces(owner);
    let mut pending = node
        .list(&edges)?
        .into_iter()
        .map(|(k, v)| Ok((k, serde_json::from_value::<Index>(v)?)))
        .collect::<Result<Map<_, _>>>()?;
    let Some(root) = pending.remove(&owner.id).filter(|v| v.head == owner.head) else {
        return Ok(members);
    };
    let mut frontier = vec![(owner.id.clone(), root)];
    while let Some((id, idx)) = frontier.pop() {
        let mut linked = vec![];
        for (peer, p) in &pending {
            if idx.participants.contains(peer)
                || p.participants.contains(&id)
                || idx
                    .scopes
                    .iter()
                    .any(|(k, s)| p.scopes.get(k).is_some_and(|t| s.touches(t)))
            {
                linked.push(peer.clone());
            }
        }
        for peer in linked {
            let entry = pending.remove(&peer).unwrap();
            let record = node
                .get(&stable, &peer)?
                .context("Stable participant changed")?;
            let m: Author = serde_json::from_value(record)?;
            ensure!(
                m.id == peer && m.head == entry.head && m.installed == m.head,
                "Stable participant advanced"
            );
            if owner.related(&m) {
                members.push(m);
                frontier.push((peer, entry));
            }
        }
    }
    members[1..].sort_by(|a, b| a.id.cmp(&b.id));
    Ok(members)
}
