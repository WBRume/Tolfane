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

pub(super) fn same_method(node: &Node, a: &Author, b: &Author, base: &Inventory) -> Result<bool> {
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
        if let (Some(before), Some(left), Some(right)) = (
            compose::text(&old),
            compose::text(&left),
            compose::text(&right),
        ) {
            if syntax::same_callable(key, before, left, right).unwrap_or(false) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub(super) fn pin(
    node: &Node,
    a: &Author,
    base: &Inventory,
    peer: &Author,
) -> Result<StackedParent> {
    let mut overlay = Delta::new();
    for (key, blob) in &peer.installed_delta {
        let Some(k) = peer.path_for(a, key) else {
            continue;
        };
        ensure!(!a.links.contains(&k), "Read-only tracked link");
        let body = trees::read(node, &peer.id, blob.as_ref())?;
        overlay.insert(k, trees::seal(node, &a.id, &body)?);
    }
    ensure!(!overlay.is_empty(), "Missing parent changes");
    let mut pin = StackedParent {
        task: peer.id.clone(),
        head: peer.installed.clone(),
        overlay,
        commits: Map::new(),
        view: Delta::new(),
    };
    refresh(node, a, base, &mut pin)?;
    Ok(pin)
}
pub(super) fn refresh(
    node: &Node,
    a: &Author,
    base: &Inventory,
    pin: &mut StackedParent,
) -> Result<()> {
    pin.commits.clear();
    pin.view = project(
        node,
        a,
        base,
        &pin.overlay,
        &a.delta,
        false,
        &mut pin.commits,
    )?;
    Ok(())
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
    let started = Instant::now();
    let (base, links) = trees::anchor(node, &a)?;
    let anchored = started.elapsed();
    a.links = links;
    let current = trees::installed(node, &a, &base)?;
    eprintln!(
        "workspace-phase task={task} anchor_ms={} installed_ms={}",
        anchored.as_millis(),
        (started.elapsed() - anchored).as_millis()
    );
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
    if let Some(mut pin) = a.stacked_parent.take() {
        let prior = Author::lookup(node, task)?;
        let old = sessions::anchor(node, &prior)?;
        let moved = trees::diff(&old, &base);
        let affected = moved
            .into_iter()
            .filter(|(k, _)| pin.overlay.contains_key(k))
            .collect();
        let rebased = project(
            node,
            &a,
            &old,
            &affected,
            &pin.overlay,
            false,
            &mut Map::new(),
        )?;
        let new = trees::inventory(&old, &rebased);
        let target = trees::inventory(&old, &affected);
        pin.overlay = trees::diff(&target, &new);
        if pin.overlay.is_empty() {
            stack::detach(node, &a, "merged")?;
        } else {
            refresh(node, &a, &base, &mut pin)?;
            a.stacked_parent = Some(pin);
        }
    }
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
