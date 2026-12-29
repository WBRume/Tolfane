//! Publish independently verified bare generations. Active checkouts never change their gitdir.
use super::*;
type Refs = BTreeMap<String, String>;
const PIN: &str = "refs/workspace/maintenance/";
const PRIVATE: [&str; 6] = [
    PIN,
    "refs/workspace/hibernated/",
    "refs/workspace/initialize/",
    "refs/workspace/fetch/",
    "refs/workspace/templates/",
    "refs/workspace/undo/",
];

fn refs(node: &Node, repo: &Path) -> Result<Refs> {
    git(
        node,
        repo,
        &["for-each-ref", "--format=%(objectname) %(refname)"],
    )?
    .lines()
    .map(|s| {
        let (oid, name) = s.split_once(' ').context("Invalid ref format")?;
        ensure!(
            git::oid(oid) && name.starts_with("refs/") && !name.chars().any(char::is_whitespace),
            "Invalid ref"
        );
        Ok((name.into(), oid.into()))
    })
    .collect()
}
fn public(node: &Node, base: &Path) -> Result<Refs> {
    let mut names = refs(node, base)?;
    let mut branches = BTreeSet::new();
    for (id, v) in node.list("tasks")? {
        if entries(&v)?.iter().any(|e| e.base == base) {
            branches.insert(format!("refs/heads/task/{id}"));
        }
    }
    names
        .retain(|name, _| !PRIVATE.iter().any(|p| name.starts_with(p)) && !branches.contains(name));
    Ok(names)
}
fn pins(node: &Node, key: &str, request: &Value) -> Result<BTreeSet<String>> {
    let mut ids = BTreeSet::new();
    for p in request["pins"][key].as_array().into_iter().flatten() {
        let pin = p.as_str().context("Invalid pin")?;
        ensure!(git::oid(pin), "Invalid pin");
        ids.insert(pin.to_owned());
    }
    for (_, ws) in node.list("workspaces")? {
        ids.extend(
            entries(&ws)?
                .into_iter()
                .filter(|e| e.key == key)
                .map(|e| e.sha),
        );
    }
    for (_, archive) in node.list("archives")? {
        ids.extend(
            entries(&archive["binding"])?
                .into_iter()
                .filter(|e| e.key == key)
                .map(|e| e.sha),
        );
    }
    let pool = scoped(node, "templates", key)?;
    if pool.is_dir() {
        for item in fs::read_dir(pool)? {
            let dir = item?.path();
            if let Some(name) = dir
                .file_name()
                .and_then(|v| v.to_str())
                .filter(|n| git::oid(n))
            {
                if child(&dir, ".ready")?.is_file() {
                    ids.insert(name.into());
                }
            }
        }
    }
    Ok(ids)
}
fn present(node: &Node, repo: &Path, wanted: &BTreeSet<String>) -> Result<Refs> {
    let commands = wanted.iter().map(|s| format!("{s}\n")).collect::<String>();
    let mut available = Refs::new();
    if !commands.is_empty() {
        let rows = String::from_utf8(git_bytes(
            node,
            repo,
            &["cat-file", "--batch-check=%(objectname) %(objecttype)"],
            commands.as_bytes(),
            &[],
        )?)?;
        for line in rows.lines() {
            if let Some(pin) = line.strip_suffix(" commit") {
                ensure!(wanted.contains(pin), "Unexpected pin");
                available.insert(format!("{PIN}{pin}"), pin.into());
            }
        }
    }
    Ok(available)
}
fn send(
    node: &Node,
    source: &Path,
    destination: &Path,
    map: &Refs,
    incremental: bool,
) -> Result<()> {
    if map.is_empty() {
        return Ok(());
    }
    let mut roots = map
        .values()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|s| format!("{s}\n"))
        .collect::<String>();
    let prefix = child(destination, "objects/pack/pack")?;
    let mut pack = vec!["pack-objects", "--quiet", "--threads=1", "--no-reuse-delta"];
    let data = if incremental {
        // Unlike a thin pack fetched via alternates, this copy is independently readable
        // after removal of the source directory. Only missing object IDs enter the pack.
        let known = present(node, destination, &map.values().cloned().collect())?;
        for commit in known.values() {
            roots.push_str(&format!("^{commit}\n"));
        }
        let all = git_bytes(
            node,
            source,
            &["rev-list", "--objects", "--no-object-names", "--stdin"],
            roots.as_bytes(),
            &[],
        )?;
        let rows = String::from_utf8(git_bytes(
            node,
            destination,
            &["cat-file", "--batch-check=%(objectname)"],
            &all,
            &[],
        )?)?;
        rows.lines()
            .filter_map(|line| line.strip_suffix(" missing"))
            .map(|id| format!("{id}\n"))
            .collect::<String>()
    } else {
        pack.push("--revs");
        roots
    };
    if !data.is_empty() {
        pack.push(pathstr(&prefix)?);
        git_bytes(node, source, &pack, data.as_bytes(), &[])?;
    }
    let updates = map
        .iter()
        .map(|(name, id)| format!("update {name} {id}\n"))
        .collect::<String>();
    git_bytes(
        node,
        destination,
        &["update-ref", "--stdin"],
        updates.as_bytes(),
        &[],
    )?;
    Ok(())
}
fn initialize(node: &Node, old: &Path, stage: &Path) -> Result<()> {
    for name in ["objects/info/alternates", "shallow"] {
        ensure!(!child(old, name)?.exists(), "Repository not self-contained");
    }
    let algo = git(node, old, &["rev-parse", "--show-object-format"])?;
    let head = git(node, old, &["symbolic-ref", "HEAD"])?;
    let branch = head.strip_prefix("refs/heads/").context("Invalid HEAD")?;
    let origin = git(
        node,
        old,
        &["config", "--local", "--get", "remote.origin.url"],
    )?;
    git(
        node,
        stage,
        &[
            "init",
            "--bare",
            &format!("--initial-branch={branch}"),
            &format!("--object-format={algo}"),
        ],
    )?;
    for (key, value) in [
        ("remote.origin.url", origin.as_str()),
        ("remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*"),
        ("gc.auto", "0"),
        ("maintenance.auto", "false"),
        ("core.trustctime", "true"),
        ("core.checkStat", "default"),
    ] {
        git(node, stage, &["config", "--local", key, value])?;
    }
    Ok(())
}
fn validate_request(node: &Node, request: &Value) -> Result<()> {
    let current = node
        .get("gc", "references")?
        .context("Missing GC references")?;
    ensure!(
        current["epoch"] == request["epoch"]
            && current["received"]
                .as_u64()
                .is_some_and(|v| v + 7200 >= now()),
        "Stale GC references"
    );
    Ok(())
}
fn snapshot(node: &Node, key: &str, base: &Path, request: &Value) -> Result<Refs> {
    let mut map = public(node, base)?;
    map.extend(present(node, base, &pins(node, key, request)?)?);
    Ok(map)
}
pub(super) fn rotate(node: &Node, key: &str, base: &Path, request: &Value) -> Result<()> {
    let repo = node.repository(key);
    let generation = uuid::Uuid::new_v4();
    let dest = scoped(node, "repos", &format!("{key}-{generation}.git"))?;
    let result = build(node, key, base, request, &dest, &repo);
    if result.is_err() {
        let _ = recovery::resume(node, key);
    }
    result
}
fn build(
    node: &Node,
    key: &str,
    base: &Path,
    request: &Value,
    dest: &Path,
    repo: &crate::state::RepositoryGate,
) -> Result<()> {
    let mut source = {
        let _g = repo.maintenance.try_write().ok_or_else(busy)?;
        recovery::begin(node, key, base, dest)?;
        snapshot(node, key, base, request)?
    };
    initialize(node, base, dest)?;
    send(node, base, dest, &source, false)?;
    let request_lock = node.lock("collect");
    let mut repeats = 0;
    let (_guard, _request) = loop {
        git(
            node,
            dest,
            &[
                "fsck",
                "--connectivity-only",
                "--no-reflogs",
                "--no-dangling",
            ],
        )?;
        let leased = repo.maintenance.try_write().ok_or_else(busy)?;
        let latest = node
            .get("gc", "references")?
            .context("Missing GC references")?;
        ensure!(
            latest["pins"].is_object()
                && latest["keys"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|v| v == key)),
            "Repository unbound while rotating"
        );
        let mut current = snapshot(node, key, base, &latest)?;
        ensure!(
            source
                .iter()
                .all(|(name, oid)| name.starts_with(PIN) || current.get(name) == Some(oid)),
            "Repository advanced while rotating"
        );
        current.retain(|name, oid| source.get(name) != Some(oid));
        if current.is_empty() {
            let guarded = request_lock.try_lock().ok_or_else(busy)?;
            validate_request(node, &latest)?;
            break (leased, guarded);
        }
        drop(leased);
        repeats += 1;
        ensure!(repeats <= 3, "Repository still changing");
        send(node, base, dest, &current, true)?;
        source.extend(current);
    };
    recovery::publish(node, key, base, dest)
}
fn rebind(node: &Node, ns: &str, id: &str, source: &Path, dest: &Path) -> Result<()> {
    let lock = node.lock(&format!(
        "{}:{id}",
        if ns == "tasks" { "task" } else { "workspace" }
    ));
    let Some(_guard) = lock.try_lock() else {
        return Ok(());
    };
    let Some(mut state) = node.get(ns, id)? else {
        return Ok(());
    };
    let mut list = entries(&state)?;
    let Some(e) = list.iter_mut().find(|e| e.base == source) else {
        return Ok(());
    };
    if ns == "tasks" {
        if state["cold_phase"] != "COLD" {
            return Ok(());
        }
        let snapshot = field(&state["cold"][&e.relative], "commit")?;
        let cold = cold::reference(id);
        let branch = format!("refs/heads/task/{id}");
        let undo = format!("refs/workspace/undo/task-{id}/");
        let mut map = refs(node, source)?;
        map.retain(|r, _| r == &cold || r == &branch || r.starts_with(&undo));
        ensure!(
            map.get(&cold).is_some_and(|v| v == snapshot),
            "Cold root is missing"
        );
        map.insert(format!("{PIN}{}", e.sha), e.sha.clone());
        let installed = refs(node, dest)?;
        ensure!(
            map.iter()
                .all(|(name, oid)| installed.get(name).is_none_or(|v| v == oid)),
            "Conflicting task refs"
        );
        send(node, source, dest, &map, true)?;
        git(
            node,
            dest,
            &[
                "rev-list",
                "--objects",
                "--no-object-names",
                "--quiet",
                snapshot,
            ],
        )?;
    }
    git::revision(node, dest, &e.sha)?;
    e.base = dest.to_path_buf();
    e.created = false;
    state["entries"] = json!(list);
    node.put(ns, id, &state)
}
fn preserve(node: &Node, old: &Path, dest: &Path, key: &str, request: &Value) -> Result<()> {
    let current = refs(node, dest)?;
    let mut pending = Refs::new();
    for (name, oid) in public(node, old)? {
        if name.starts_with("refs/remotes/origin/") || current.get(&name) == Some(&oid) {
            continue;
        }
        let conflicts = current.keys().any(|v| {
            v == &name || v.starts_with(&format!("{name}/")) || name.starts_with(&format!("{v}/"))
        });
        let target = if conflicts {
            let generation = old
                .file_stem()
                .and_then(|v| v.to_str())
                .context("Invalid generation")?;
            format!("refs/workspace/retired/{generation}/{}/{oid}", sha(name))
        } else {
            name
        };
        ensure!(
            current.get(&target).is_none_or(|v| v == &oid),
            "Archive ref collision"
        );
        pending.insert(target, oid);
    }
    for (name, oid) in present(node, old, &pins(node, key, request)?)? {
        if !current.contains_key(&name) {
            pending.insert(name, oid);
        }
    }
    if !pending.is_empty() {
        send(node, old, dest, &pending, true)?;
    }
    Ok(())
}
pub(super) fn drain(
    node: &Node,
    key: &str,
    old: &Path,
    dest: &Path,
    request: &Value,
) -> Result<()> {
    let repo = node.repository(key);
    let _g = repo.maintenance.try_write().ok_or_else(busy)?;
    let scan = node.lock(&format!("scan-base:{}", pathstr(old)?));
    let _s = scan.try_lock().ok_or_else(busy)?;
    let mut route = node.get("repos", key)?.context("Missing route")?;
    ensure!(
        route["retired"] == json!(old) && route["current"] == json!(dest),
        "Generation changed"
    );
    validate_request(node, request)?;
    for ns in ["workspaces", "tasks"] {
        for (id, v) in node.list(ns)? {
            if entries(&v)?.iter().any(|e| e.base == old) {
                rebind(node, ns, &id, old, dest)?
            }
        }
    }
    if !workspaces::dead(node, key, old)? {
        return Ok(());
    }
    let trash = node.lock("trash");
    let _trash = trash.try_lock().ok_or_else(busy)?;
    for (_, v) in node.list("archives")? {
        if entries(&v["binding"])?.iter().any(|e| e.base == old) {
            return Ok(());
        }
    }
    preserve(node, old, dest, key, request)?;
    let request_lock = node.lock("collect");
    let _request = request_lock.try_lock().ok_or_else(busy)?;
    validate_request(node, request)?;
    route["retired"] = Value::Null;
    route["discard"] = json!(old);
    node.put("repos", key, &route)?;
    recovery::finish(node, key, &mut route)
}
