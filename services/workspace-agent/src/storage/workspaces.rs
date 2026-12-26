use super::*;

pub(super) fn tick() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64
}
pub(super) fn conflict() -> anyhow::Error {
    fault(
        409,
        "WORKSPACE_PATH_CONFLICT",
        "工作区目录仍属于其他工作区。",
    )
}
pub(super) fn name(directory: &Path) -> Result<String> {
    let value = pathstr(directory)?;
    Ok(if cfg!(windows) {
        value.replace('\\', "/").to_lowercase()
    } else {
        value.to_owned()
    })
}
pub(super) fn specs(p: &Value) -> Result<Vec<Spec>> {
    p["repositories"]
        .as_array()
        .context("Missing repositories")?
        .iter()
        .map(Spec::parse)
        .collect()
}
pub(super) fn dead(node: &Node, key: &str, base: &Path) -> Result<bool> {
    for ns in ["tasks", "workspaces", "previews"] {
        for (_, value) in node.list(ns)? {
            if entries(&value)?
                .iter()
                .any(|entry| entry.base == base && entry.key == key)
            {
                return Ok(false);
            }
        }
    }
    for (_, archive) in node.list("archives")? {
        if entries(&archive["binding"])?
            .iter()
            .any(|entry| entry.base == base && entry.key == key)
        {
            return Ok(false);
        }
    }
    let wt = child(base, "worktrees")?;
    Ok(!wt.exists() || fs::read_dir(wt)?.next().is_none())
}
pub(super) fn discard_new(node: &Node, key: &str, base: &Path) -> Result<()> {
    let lock = node.lock(&format!("scan-base:{}", pathstr(base)?));
    let Some(_guard) = lock.try_lock() else {
        return Ok(());
    };
    if !base.is_dir() || !dead(node, key, base)? {
        return Ok(());
    }
    if let Some(route) = node.get("repos", key)? {
        if recovery::pending(&route)
            || route["retired"].is_string()
            || Path::new(field(&route, "current")?) != base
        {
            return Ok(());
        }
        node.delete("repos", key)?;
    }
    fs::remove_dir_all(absolute(base)?)?;
    let pool = scoped(node, "templates", key)?;
    if pool.is_dir() {
        fs::remove_dir_all(pool)?
    }
    Ok(())
}
pub(super) fn group<T>(
    node: &Node,
    dir: Option<&Path>,
    specs: &[Spec],
    pins: &Value,
    warm: bool,
    finish: impl FnOnce(&[Entry]) -> Result<T>,
) -> Result<T> {
    let mut wanted = BTreeSet::new();
    let mut names = BTreeSet::new();
    let mut targets = Vec::new();
    let start = tick();
    for spec in specs {
        let url = allowed_url(node, &spec.url)?;
        let key = repo_key(&url);
        let rel = if cfg!(windows) {
            spec.relative.to_lowercase()
        } else {
            spec.relative.clone()
        };
        ensure!(
            wanted.insert(key.clone())
                && names.insert(rel.clone())
                && (rel != "." || specs.len() == 1),
            "Duplicate repository or overlapping path"
        );
        targets.push((spec, url, key));
    }
    if let Some(pins) = pins.as_object() {
        ensure!(
            pins.keys()
                .all(|name| specs.iter().any(|v| v.relative == *name)),
            "Unknown pin"
        )
    }
    with_repos(node, wanted, || {
        let mut owned = Vec::new();
        let result = (|| {
            let mut list = Vec::new();
            for (index, (s, url, key)) in targets.into_iter().enumerate() {
                checkpoint(node)?;
                let label = if s.relative == "." {
                    dir.and_then(Path::file_name)
                        .and_then(|v| v.to_str())
                        .unwrap_or("workspace")
                } else {
                    &s.relative
                };
                node.progress(index + 1, specs.len(), label);
                if let Some(job) = &node.job {
                    job.events
                        .send_modify(|ev| ev["repository"][3] = json!(s.reference));
                }
                let route = node.get("repos", &key)?;
                let mut base = match &route {
                    Some(route) => absolute(Path::new(field(route, "current")?))?,
                    None => scoped(node, "repos", &format!("{key}.git"))?,
                };
                ensure!(
                    base.parent() == Some(node.root.join("repos").as_path()),
                    "Invalid repository path"
                );
                if route.is_some() {
                    ensure!(base.is_dir(), "Missing registered repository")
                }
                let created = git::clone_bare(node, &url, &base)?;
                if created {
                    owned.push((key.clone(), base.clone()))
                }
                let pinned = pins[&s.relative].as_str();
                if let Some(pin) = pinned {
                    ensure!(git::oid(pin), "Invalid pin");
                    if let Some(retired) = route.as_ref().and_then(|r| r["retired"].as_str()) {
                        let old = absolute(Path::new(retired))?;
                        if git::revision(node, &base, pin).is_err()
                            && git::revision(node, &old, pin).is_ok()
                        {
                            base = old;
                        }
                    }
                }
                let (reference, sha) = git::fetch(node, &base, s, pinned, start)?;
                validate_commit(node, &base, &sha)?;
                if warm && xfs(node) {
                    pool::prepare(node, &base, &sha, None, false)?
                }
                if route.is_none() {
                    node.put(
                        "repos",
                        &key,
                        &json!({"current":base,"created_at":now(),"retired":null}),
                    )?
                }
                list.push(Entry {
                    base,
                    relative: s.relative.clone(),
                    url,
                    key,
                    sha,
                    reference,
                    ref_type: s.ref_type.clone(),
                    created,
                });
            }
            checkpoint(node)?;
            finish(&list)
        })();
        if result.is_err() {
            for (key, base) in owned.into_iter().rev() {
                let _ = discard_new(node, &key, &base);
            }
        }
        result
    })
}
pub(super) fn prepare(node: &Node, op: &str, p: &Value) -> Result<Value> {
    let dir = workspace(node, p)?;
    let k = name(&dir)?;
    let lock = node.lock(&format!("workspace:{k}"));
    let _guard = acquire(node, &lock)?;
    let previous = node.get("workspaces", &k)?;
    let exclusive = bool_field(p, "exclusive");
    let requested = match op {
        "workspace.create" => {
            if let Some(url) = p["url"].as_str() {
                vec![Spec::parse(&json!({"url":url}))?]
            } else {
                vec![]
            }
        }
        "workspace.prepare" => vec![Spec::parse(&p["repository"])?],
        _ => specs(p)?,
    };
    let owner = p["workspace_id"].as_str().map(segment).transpose()?;
    if op == "workspace.prepare_batch" {
        ensure!(owner.is_some(), "Missing workspace owner")
    }
    if let Some(old) = &previous {
        if owner.is_some() && old["workspace_id"].as_str() != owner {
            return Err(conflict());
        }
        if owner.is_some() && old["sources"] == json!(requested) && dir.is_dir() {
            return Ok(if op == "workspace.create" {
                Value::Null
            } else {
                old["entries"].clone()
            });
        }
    }
    let new = match fs::create_dir(&dir) {
        Ok(()) => true,
        Err(e)
            if e.kind() == std::io::ErrorKind::AlreadyExists
                && (!exclusive || previous.is_some())
                && dir.is_dir() =>
        {
            false
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(conflict()),
        Err(e) => return Err(e.into()),
    };
    let result = group(node, Some(&dir), &requested, &Value::Null, true, |list| {
        if let Some(id) = owner {
            node.put("workspaces",&k,&json!({"workspace_id":id,"sources":requested,"entries":list,"created_directory":new||previous.as_ref().is_some_and(|p|bool_field(p,"created_directory"))}))?;
        }
        Ok(match op {
            "workspace.create" => Value::Null,
            "workspace.prepare" => json!(list[0].sha),
            _ => json!(list),
        })
    });
    if result.is_err() && new {
        let _ = fs::remove_dir(&dir);
    }
    result
}
pub(super) fn existing(node: &Node, p: &Value) -> Result<Value> {
    let names = p["names"].as_array().context("Missing names")?;
    ensure!((1..=32).contains(&names.len()), "Invalid names");
    let mut result = Vec::new();
    for s in names {
        let n = workspace_name(s.as_str().context("Invalid name")?)?;
        if node
            .root
            .join("workspaces")
            .join(n)
            .symlink_metadata()
            .is_ok()
        {
            result.push(n)
        }
    }
    Ok(json!(result))
}
pub(super) fn baselines(node: &Node, p: &Value) -> Result<Value> {
    let k = name(&workspace(node, p)?)?;
    let id = segment(field(p, "workspace_id")?)?;
    let Some(old) = node.get("workspaces", &k)? else {
        return Ok(json!([]));
    };
    if old["workspace_id"] != id {
        return Err(conflict());
    }
    let mut sources = old["sources"]
        .as_array()
        .context("Missing binding")?
        .clone();
    let list = entries(&old)?;
    ensure!(list.len() == sources.len(), "Mismatched sources");
    for (source, entry) in sources.iter_mut().zip(list) {
        source["sha"] = json!(entry.sha);
    }
    Ok(Value::Array(sources))
}
pub(super) fn archive(node: &Node, p: &Value, rollback: bool) -> Result<Value> {
    let dir = workspace(node, p)?;
    let id = segment(field(p, "workspace_id")?)?;
    let k = name(&dir)?;
    let lock = node.lock(&format!("workspace:{k}"));
    let _guard = acquire(node, &lock)?;
    let scan = node.lock(&format!("scan:{k}"));
    let _scan = scan.try_lock().ok_or_else(busy)?;
    let archive = scoped(node, "trash", &format!("workspace-{id}"))?;
    let trash = node.lock("trash");
    let _trash = acquire(node, &trash)?;
    let binding = node.get("workspaces", &k)?;
    if binding.as_ref().is_some_and(|v| v["workspace_id"] != id) {
        return Ok(Value::Null);
    }
    if bool_field(p, "restore") && !rollback {
        if let Some(saved) = node.get("archives", id)? {
            if saved["path"] == k && archive.is_dir() && !dir.exists() {
                fs::rename(&archive, &dir)?;
                if let Err(e) = node.put("workspaces", &k, &saved["binding"]) {
                    fs::rename(&dir, &archive)?;
                    return Err(e);
                }
                node.delete("archives", id)?;
                node.delete("trash", pathstr(&archive)?)?;
            }
        }
    } else if let Some(old) = binding {
        if rollback {
            if old["created_directory"] == true
                && dir.is_dir()
                && fs::read_dir(&dir)?.next().is_none()
            {
                fs::remove_dir(&dir)?;
            }
            node.delete("workspaces", &k)?;
            drop(_trash);
            let saved = entries(&old)?;
            with_repos(node, saved.iter().map(|s| s.key.clone()), || {
                for e in &saved {
                    if e.created {
                        discard_new(node, &e.key, e.base(node)?)?
                    }
                }
                Ok(())
            })?;
        } else {
            if dir.exists() {
                ensure!(!archive.exists(), "Archive already exists");
                node.put("archives", id, &json!({"path":k,"binding":old,"at":now()}))?;
                fs::rename(&dir, &archive)?;
                node.put("trash", pathstr(&archive)?, &json!(now()))?;
            }
            node.delete("workspaces", &k)?;
        }
    }
    Ok(Value::Null)
}
pub(super) fn boot_id() -> Option<String> {
    fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()
}
pub(super) fn preview(node: &Node, p: &Value) -> Result<Value> {
    let id = segment(field(p, "preview_id")?)?;
    let lock = node.lock(&format!("preview:{id}"));
    let _g = acquire(node, &lock)?;
    let dir = scoped(node, "previews", id)?;
    let specs = specs(p)?;
    let root = if p["workspace_path"].is_string() {
        Some(workspace(node, p)?)
    } else {
        None
    };
    ensure!(root.is_some() || specs.is_empty(), "Missing workspace");
    let owner = sha(serde_json::to_vec(p)?);
    if node
        .get("released_previews", id)?
        .is_some_and(|v| v.as_u64().unwrap_or_default() > now())
    {
        return Err(fault(410, "PREVIEW_RELEASED", "预览作业已释放。"));
    }
    if let Some(v) = node.get("previews", id)? {
        ensure!(v["owner"] == owner, "Conflicting preview owner");
        if bool_field(&v, "ready") && dir.is_dir() {
            return Ok(json!({"path":dir}));
        }
        discard_view(node, id, &v)?;
    }
    group(node, root.as_deref(), &specs, &p["pins"], false, |list| {
        ensure!(!dir.exists(), "Preview already exists");
        let mut record = json!({"entries":list,"owner":owner,"relay":bool_field(p,"relay"),"expires":now()+86400,"boot_id":boot_id(),"ready":false});
        node.put("previews", id, &record)?;
        let create = (|| {
            if !list.iter().any(|v| v.relative == ".") {
                fs::create_dir(&dir)?
            }
            for entry in list {
                let path = checkout(&dir, &entry.relative)?;
                git(
                    node,
                    &entry.base,
                    &[
                        "worktree",
                        "add",
                        "--no-checkout",
                        "--detach",
                        pathstr(&path)?,
                        &entry.sha,
                    ],
                )?;
                populate(node, &entry.base, &path, &entry.sha)?;
            }
            record["ready"] = json!(true);
            node.put("previews", id, &record)?;
            Ok(json!({"path":dir}))
        })();
        if create.is_err() {
            let _ = discard_view(node, id, &record);
        }
        create
    })
}
fn discard_view(node: &Node, id: &str, record: &Value) -> Result<()> {
    let dir = scoped(node, "previews", id)?;
    for e in entries(record)? {
        tasks::remove(node, e.base(node)?, &checkout(&dir, &e.relative)?)?;
    }
    if dir.exists() {
        fs::remove_dir_all(&dir)?
    }
    node.delete("previews", id)
}
pub(super) fn protected(state: &Value) -> bool {
    bool_field(state, "ready")
        && (!bool_field(state, "relay")
            && (state["boot_id"].is_null() || boot_id().is_none_or(|b| state["boot_id"] == b)))
}
pub(super) fn release(node: &Node, id: &str, expired: bool) -> Result<bool> {
    let id = segment(id)?;
    let lock = node.lock(&format!("preview:{id}"));
    let _g = if expired {
        lock.try_lock().ok_or_else(busy)?
    } else {
        acquire(node, &lock)?
    };
    if !expired {
        node.put("released_previews", id, &json!(now() + 3600))?
    }
    let Some(mut state) = node.get("previews", id)? else {
        return Ok(false);
    };
    if expired && (protected(&state) || state["expires"].as_u64().unwrap_or_default() > now()) {
        return Ok(false);
    }
    state["ready"] = json!(false);
    state["expires"] = json!(0);
    node.put("previews", id, &state)?;
    with_repos(node, entries(&state)?.into_iter().map(|e| e.key), || {
        discard_view(node, id, &state)
    })?;
    Ok(true)
}
