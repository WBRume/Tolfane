//! Only sealed revisions can become parents. A stack never becomes a
//! delivery inventory. Resolve the direction once, before opening a turn.
use super::*;
use crate::storage::{git_bytes, git_trial};
use std::time::{Duration, Instant};

pub(super) fn describe(_node: &Node, members: &[Author]) -> Result<Value> {
    let mut incoming = Map::new();
    let mut edges = vec![];
    for m in members {
        if let Some(p) = &m.stacked_parent {
            if members.iter().any(|a| a.id == p.task) {
                incoming.insert(m.id.clone(), p.task.clone());
                edges.push(json!({"parent":p.task,"child":m.id,"parent_head":p.head,
                    "child_head":m.head,"commits":p.commits,"stacked":true,"sync":"turn_boundary","forward_only":true}));
            }
        }
    }
    let mut order = Vec::new();
    while order.len() < members.len() {
        let next = members
            .iter()
            .filter(|m| {
                !order.contains(&m.id) && incoming.get(&m.id).is_none_or(|p| order.contains(p))
            })
            .min_by_key(|m| (m.turns, m.delta.len(), &m.id))
            .context("Cyclic stacked parent")?;
        order.push(next.id.clone());
    }
    let mode = if !edges.is_empty() {
        "stacked_base"
    } else if members.len() > 1 {
        "leader_follower"
    } else {
        "independent"
    };
    Ok(json!({"mode":mode,"leader":order.first(),"order":order,"edges":edges}))
}

fn same_method(node: &Node, a: &Author, b: &Author, base: &Inventory) -> Result<bool> {
    for (key, blob) in &a.delta {
        let Some(other) = a.path_for(b, key) else {
            continue;
        };
        let Some(peer) = b.delta.get(&other) else {
            continue;
        };
        if blob == peer || !syntax::supports(key) {
            continue;
        }
        let old = trees::read(node, &a.id, base.get(key))?;
        let left = trees::read(node, &a.id, blob.as_ref())?;
        let right = trees::read(node, &b.id, peer.as_ref())?;
        if let (Ok((x, _)), Ok((y, _))) = (
            ownership::changes(key, &old, &left),
            ownership::changes(key, &old, &right),
        ) {
            if !x.provides.is_disjoint(&y.provides) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub(super) fn parent(node: &Node, a: &Author, prev: &Author) -> Result<Option<StackedParent>> {
    if a.delta.is_empty() || prev.turns == 0 || prev.base != a.base || !prev.rules.is_empty() {
        return Ok(None);
    }
    let base = sessions::anchor(node, a)?;
    let plan = prev.review_plan(node)?;
    // Never auto-stack an unresolved conflict or an unverified composition.
    if plan.members.len() < 2 || !review::groups(node, &plan)?.is_empty() {
        return Ok(None);
    }
    let prior = prev.stacked_parent.as_ref().map(|s| &s.task);
    let mut peers = plan.members[1..]
        .iter()
        .filter(|p| {
            !p.open
                && p.stacked_parent.is_none()
                && p.turns >= 2
                && p.rules.is_empty()
                && p.base == a.base
                && p.head == p.installed
                && p.participating
                && p.failed.is_empty()
                && prior.map_or_else(
                    || (p.first_seal, &p.id) < (prev.first_seal, &a.id),
                    |id| id == &p.id,
                )
        })
        .collect::<Vec<_>>();
    peers.sort_by_key(|p| (p.first_seal, &p.id));
    for peer in peers {
        if !same_method(node, a, peer, &base)? {
            continue;
        }
        let mut overlay = Delta::new();
        for (key, blob) in &peer.delta {
            let Some(k) = peer.path_for(a, key) else {
                continue;
            };
            ensure!(!a.links.contains(&k), "Read-only tracked link");
            let body = trees::read(node, &peer.id, blob.as_ref())?;
            overlay.insert(k, trees::seal(node, &a.id, &body)?);
        }
        let mut commits = Map::new();
        let view = match project(node, a, &base, &overlay, &a.delta, false, &mut commits) {
            Ok(d) => d,
            Err(e) if e.to_string().contains("STACK_CONFLICT") => continue,
            Err(e) => return Err(e),
        };
        let pinned = StackedParent {
            task: peer.id.clone(),
            head: peer.head.clone(),
            overlay,
            commits,
            view,
        };
        ensure!(plan.fresh(node)?, "Stack source changed");
        return Ok(Some(pinned));
    }
    Ok(None)
}

// Recreate a sparse, trusted Git shadow of the complete changed path set.
// Unchanged paths are identical by inventory hash. No Agent-controlled index,
// hooks, refs or configuration participate in these commits.
fn project(
    node: &Node,
    a: &Author,
    base: &Inventory,
    parent: &Delta,
    input: &Delta,
    peel: bool,
    commits: &mut Map<String, String>,
) -> Result<Delta> {
    let start = Instant::now();
    let mut output = input.clone();
    for repo in &a.repositories {
        let keys: Set<_> = parent
            .keys()
            .chain(input.keys())
            .filter(|k| repo.relative(k).is_some())
            .collect();
        if !keys.iter().any(|k| parent.contains_key(*k)) {
            continue;
        }
        let tmp = tempfile::tempdir_in(node.root.join("node"))?;
        let root = tmp.path();
        let env = [
            (
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            ),
            ("GIT_AUTHOR_NAME", "Workspace"),
            ("GIT_COMMITTER_NAME", "Workspace"),
            ("GIT_AUTHOR_EMAIL", "workspace@localhost"),
            ("GIT_COMMITTER_EMAIL", "workspace@localhost"),
            ("GIT_AUTHOR_DATE", "2001-01-01T00:00:00Z"),
            ("GIT_COMMITTER_DATE", "2001-01-01T00:00:00Z"),
        ];
        let run = |argv: &[&str]| -> Result<String> {
            Ok(String::from_utf8(git_bytes(node, root, argv, &[], &env)?)?
                .trim()
                .to_owned())
        };
        run(&["init", "-q", "--template=", "-b", "main"])?;
        let commit = |delta: &Delta, tag: &str| -> Result<String> {
            for key in &keys {
                let relative = repo.relative(key).context("Unbound stack file")?;
                trees::check(relative)?;
                let path = child(root, relative)?;
                if let Some((bytes, x)) = trees::read(node, &a.id, trees::entry(base, delta, key))?
                {
                    fs::create_dir_all(path.parent().unwrap())?;
                    fs::write(&path, bytes)?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        fs::set_permissions(
                            path,
                            fs::Permissions::from_mode(if x { 0o755 } else { 0o644 }),
                        )?;
                    }
                    #[cfg(not(unix))]
                    let _ = x;
                } else if path.exists() {
                    fs::remove_file(path)?;
                }
            }
            run(&["add", "-f", "-A", "--", "."])?;
            run(&["commit", "--allow-empty", "-qm", tag])?;
            run(&["rev-parse", "HEAD"])
        };
        let main = commit(&Delta::new(), &repo.base_commit_sha)?;
        let pinned = commit(parent, "stack parent")?;
        if let Some(old) = commits.insert(repo.rel_path.clone(), pinned.clone()) {
            ensure!(old == pinned, "Parent identity changed");
        }
        let (onto, from) = if peel {
            (&main, &pinned)
        } else {
            run(&["reset", "--hard", &main])?;
            (&pinned, &main)
        };
        let tip = commit(input, "task changes")?;
        let (ok, _) = git_trial(
            node,
            root,
            &["rebase", "--onto", onto, from, &tip],
            &[],
            &env,
            Instant::now() + Duration::from_secs(30),
        )?;
        ensure!(ok, "STACK_CONFLICT: {}", repo.rel_path);
        for key in &keys {
            let name = repo.relative(key).unwrap();
            let path = child(root, name)?;
            let blob = if path.try_exists()? {
                trees::read_blob(node, &a.id, root, name)?
            } else {
                None
            };
            trees::apply(&mut output, base, key, blob);
        }
    }
    eprintln!(
        "workspace-phase task={} job={} rebase_onto={} ms={}",
        a.id,
        a.job,
        if peel { "main" } else { "parent" },
        start.elapsed().as_millis()
    );
    Ok(output)
}

pub(super) fn independent(
    node: &Node,
    a: &Author,
    stack: &StackedParent,
    base: &Inventory,
    after: &Inventory,
) -> Result<Delta> {
    let view = trees::diff(base, after);
    if view == stack.view {
        return Ok(a.delta.clone());
    }
    let mut commits = Map::new();
    let own = project(node, a, base, &stack.overlay, &view, true, &mut commits)?;
    let replay = project(node, a, base, &stack.overlay, &own, false, &mut Map::new())?;
    ensure!(replay == view, "Stack replay changed content");
    for (key, v) in &own {
        ensure!(
            stack.overlay.get(key) != Some(v) || a.delta.get(key) == Some(v),
            "Parent-only change cannot be delivered"
        );
    }
    Ok(own)
}

/// Publish the new independent delta from the installed checkout. The update
/// journal already replayed the child alone. Never diff a live stacked view.
pub(super) fn reanchor(node: &Node, task: &str, data: &Value) -> Result<Value> {
    let mut a = Author::checked(node, task, data)?;
    ensure!(!a.open && a.document.is_none(), "Writer still active");
    let repos: Vec<Repo> = serde_json::from_value(data["repositories"].clone())?;
    let expected = field(data, "inventory")?;
    let before = field(data, "revision")?;
    let stamp = format!("baseline:{}", field(data, "operation")?);
    let retry = before != a.head;
    if retry {
        let record = node
            .get(&format!("joint.revision.{task}"), &a.head)?
            .context("Missing revision")?;
        ensure!(
            record["origin"] == stamp && record["parent"] == before && a.repositories == repos,
            "Baseline update fenced"
        );
    }
    a.repositories = repos;
    trees::validate_scope(node, &a)?;
    let (base, links) = trees::anchor(node, &a)?;
    a.links = links;
    let current = trees::installed(node, &a, &base)?;
    ensure!(
        expected == digest(&current),
        "Updated tree does not match the authorized capture"
    );
    a.base = digest(&base);
    a.delta = trees::diff(&base, &current);
    a.installed_delta = a.delta.clone();
    a.rules.clear();
    a.positions.clear();
    a.failed.clear();
    a.stacked_parent = None;
    a.participating = !a.delta.is_empty();
    if !retry {
        a.advance(node, &stamp)?;
    }
    a.installed = a.head.clone();
    a.save(node)?;
    if a.participating {
        integration::publish(node, &a)?;
    } else {
        integration::remove(node, &a)?;
    }
    // The first task to adopt a new Git tip can prime its sanitised
    // template before the next model request. A missed warmup is harmless.
    #[cfg(target_os = "linux")]
    if node.strategy == "xfs_reflink" {
        let n = node.clone();
        let seed = a.clone();
        super::schedule(node, &format!("prime:{}", a.base), move || {
            let start = Instant::now();
            let result = private_git::prime(&n, &seed, &seed.base, &seed.links);
            eprintln!(
                "workspace-phase task={} prewarm_ms={} ok={}",
                seed.id,
                start.elapsed().as_millis(),
                result.is_ok()
            );
            result
        })?;
    }
    let mut result = proof::evidence(node, &a)?;
    result["inventory"] = json!(expected);
    result["revision"] = json!(a.head);
    result["merged"] = json!(!a.participating);
    Ok(result)
}
