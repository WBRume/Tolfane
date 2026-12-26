//! Prepare the complete transaction before touching the checkout. Recovery
//! rechecks every item against the durable old and new content identities.
use super::*;
pub fn same(a: &Value, b: &Value) -> bool {
    a.is_null() == b.is_null()
        && a["mode"] == b["mode"]
        && a["content_sha256"] == b["content_sha256"]
}
pub fn forms(
    repo: &Repo,
    names: &[&str],
    commit: Option<&str>,
) -> Result<BTreeMap<String, String>> {
    let mut result = BTreeMap::new();
    if names.is_empty() {
        return Ok(result);
    }
    let data = names.join("\0") + "\0";
    let response = if let Some(commit) = commit {
        let tmp = tempfile::tempdir()?;
        let path = portable(&tmp.path().join("index"))?;
        let env = [("GIT_INDEX_FILE", path.as_str())];
        storage::git_bytes(
            repo.node,
            &repo.path,
            &["read-tree", repository::oid(commit)?],
            &[],
            &env,
        )?;
        storage::git_bytes(
            repo.node,
            &repo.path,
            &["check-attr", "--cached", "-z", "--stdin", "text", "eol"],
            data.as_bytes(),
            &env,
        )?
    } else {
        storage::git_bytes(
            repo.node,
            &repo.path,
            &["check-attr", "-z", "--stdin", "text", "eol"],
            data.as_bytes(),
            &[],
        )?
    };
    let auto = repo
        .git(&["config", "--get", "core.autocrlf"])
        .unwrap_or_default()
        .to_ascii_lowercase();
    let values: Vec<_> = std::str::from_utf8(&response)?
        .split_terminator('\0')
        .collect();
    ensure!(values.len() == names.len() * 6, "invalid attributes");
    for row in values.chunks_exact(6) {
        let (name, text, eol) = (row[0], row[2], row[5]);
        if matches!(text, "set" | "auto")
            || (text == "unspecified" && matches!(auto.as_str(), "true" | "input"))
        {
            let crlf = eol == "crlf" || (eol != "lf" && auto == "true");
            result.insert(name.to_owned(), if crlf { "crlf" } else { "lf" }.to_owned());
        }
    }
    Ok(result)
}
fn digest(repos: &[Value]) -> Result<String> {
    let mut rows = BTreeMap::new();
    for r in repos {
        let mut files = BTreeMap::new();
        for f in r["files"].as_array().context("files")? {
            let name = required(f, "path")?;
            ensure!(
                files
                    .insert(
                        name,
                        json!([name, required(f, "mode")?, required(f, "content_sha256")?])
                    )
                    .is_none(),
                "duplicate path"
            );
        }
        let id = required(r, "task_repository_id")?;
        ensure!(
            rows.insert(id, json!([id, files.into_values().collect::<Vec<_>>()]))
                .is_none(),
            "duplicate repository"
        );
    }
    // Python's json.dumps uses ASCII escapes, including UTF-16 surrogate pairs.
    let mut output = String::new();
    for c in serde_json::to_string(&rows.into_values().collect::<Vec<_>>())?.encode_utf16() {
        if c < 127 {
            output.push(c as u8 as char)
        } else {
            output.push_str(&format!("\\u{c:04x}"))
        }
    }
    Ok(sha(output))
}
fn files(r: &Value) -> Result<BTreeMap<&str, &Value>> {
    let mut result = BTreeMap::new();
    let mut folded = BTreeSet::new();
    for item in r["files"].as_array().context("manifest entries")? {
        let path = required(item, "path")?;
        inventory::safe(path)?;
        ensure!(folded.insert(path.to_lowercase()), "case collision");
        ensure!(
            matches!(required(item, "mode")?, "100644" | "100755" | "120000"),
            "unsupported mode"
        );
        blobs::check_hash(required(item, "sha256")?)?;
        blobs::check_hash(required(item, "content_sha256")?)?;
        ensure!(
            item["size"].as_u64().is_some_and(|x| x <= blobs::MAX),
            "invalid size"
        );
        result.insert(path, item);
    }
    Ok(result)
}
pub fn validate(t: &Task, item: &Value) -> Result<()> {
    let id = required(item, "sha256")?;
    let path = blobs::public(t, id)?;
    ensure!(
        blobs::open(&path)?.metadata()?.len() <= blobs::MAX,
        "object too large"
    );
    let info = blobs::hash(&path)?;
    ensure!(
        info.raw == id
            && item["size"] == info.size
            && item["content_sha256"]
                .as_str()
                .is_none_or(|s| s == info.content),
        "input checksum mismatch"
    );
    Ok(())
}
fn current(path: &Path, linked: bool) -> Result<Value> {
    let m = match path.symlink_metadata() {
        Ok(m) => m,
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(Value::Null)
        }
        Err(e) => return Err(e.into()),
    };
    absolute(path.parent().context("parent")?)?;
    let info = if link(&m) {
        ensure!(linked && m.file_type().is_symlink(), "unexpected link");
        let raw = portable(&fs::read_link(path)?)?;
        blobs::process(raw.as_bytes(), std::io::sink(), "", 4096)?
    } else if m.is_dir() {
        return Ok(Value::Null);
    } else {
        ensure!(
            m.is_file() && m.len() <= blobs::MAX && (!linked || cfg!(windows)),
            "invalid server file"
        );
        blobs::hash(path)?
    };
    Ok(json!(info.content))
}
fn item_path(t: &Task, item: &Value) -> Result<(PathBuf, PathBuf)> {
    let repo = required(item, "repo")?;
    let name = required(item, "path")?;
    inventory::safe(name)?;
    let full = inventory::prefix(repo) + name;
    let entries = t.entries()?;
    ensure!(
        inventory::scope(entries.iter().map(|e| string(&e["relative"])), &full) == Some(repo)
            && !entries.iter().any(|e| e["relative"] == full),
        "invalid repository scope"
    );
    let root = join(&t.root, repo)?;
    let path = root.join(name);
    // Validate all existing parents, allowing file→directory swaps.
    let mut parent = root.clone();
    for component in name.split('/').take(name.matches('/').count()) {
        parent.push(component);
        if parent
            .symlink_metadata()
            .is_ok_and(|m| !m.is_dir() && !link(&m))
        {
            break;
        }
        absolute(&parent)?;
    }
    Ok((root, path))
}
fn plan(t: &Task, baseline: &[Value], target: &[Value]) -> Result<Vec<Value>> {
    let mut items: Vec<Value> = vec![];
    ensure!(baseline.len() == target.len(), "repository count mismatch");
    let mut seen = BTreeSet::new();
    for r in target {
        let scope = required(r, "rel_path")?;
        ensure!(seen.insert(scope), "duplicate repository");
        let repo = t.repo(scope)?;
        let prev = baseline
            .iter()
            .find(|v| v["task_repository_id"] == r["task_repository_id"] && v["rel_path"] == scope)
            .context("baseline repository missing")?;
        let old = files(prev)?;
        let new = files(r)?;
        let paths: BTreeSet<_> = old.keys().chain(new.keys()).copied().collect();
        let pair = |s: &str| {
            (
                old.get(s).copied().unwrap_or(&Value::Null),
                new.get(s).copied().unwrap_or(&Value::Null),
            )
        };
        let changed: Vec<_> = paths
            .into_iter()
            .filter(|s| {
                let (a, b) = pair(s);
                !same(a, b)
            })
            .collect();
        // A path cannot simultaneously be a file and a parent. Reject
        // colliding manifests before installing any earlier changes.
        let mut parents = BTreeSet::new();
        for &name in &changed {
            if !new.contains_key(name) {
                continue;
            }
            for (i, _) in name.match_indices('/') {
                let parent = &name[..i];
                if !parents.insert(parent) {
                    continue;
                }
                ensure!(!new.contains_key(parent), "input paths collide");
                if repo
                    .path
                    .join(parent)
                    .symlink_metadata()
                    .is_ok_and(|m| !m.is_dir())
                {
                    ensure!(
                        old.contains_key(parent),
                        "untracked file blocks input directory"
                    );
                }
            }
        }
        let forms = forms(&repo, &changed, None)?;
        let placeholders = if changed.iter().any(|name| pair(name).0["mode"] == "120000") {
            inventory::placeholders(&repo, &inventory::tracked(&repo)?)?
        } else {
            BTreeSet::new()
        };
        for name in changed {
            let (a, b) = pair(name);
            let linked = a["mode"] == "120000";
            ensure!(
                b.is_null() || linked == (b["mode"] == "120000"),
                "link creation or conversion"
            );
            ensure!(
                !cfg!(windows)
                    || b.is_null()
                    || ((!linked || placeholders.contains(name))
                        && a["mode"].as_str().unwrap_or("100644") == b["mode"]),
                "unsupported mode change"
            );
            let item = json!({"repo":scope,"path":name,"old":a,"new":b,"checkout":if linked{None}else{forms.get(name)},"status":"PENDING"});
            let (_, path) = item_path(t, &item)?;
            ensure!(
                current(&path, linked)? == a["content_sha256"],
                "server file changed outside authorized run: {name}"
            );
            if !b.is_null() {
                validate(t, b)?;
                if linked {
                    blobs::safe_target(
                        name,
                        &blobs::read(&blobs::public(t, required(b, "sha256")?)?, 4096)?,
                    )?;
                }
                if path
                    .symlink_metadata()
                    .is_ok_and(|m| m.is_dir() && !link(&m))
                {
                    for entry in walkdir::WalkDir::new(&path)
                        .follow_links(false)
                        .min_depth(1)
                    {
                        let p = entry?.into_path();
                        let sub = inventory::relative(&repo.path, &p)?;
                        ensure!(
                            !link(&p.symlink_metadata()?)
                                && (p.is_dir()
                                    || (old.contains_key(sub.as_str())
                                        && !new.contains_key(sub.as_str()))),
                            "directory replacement blocked by {sub}"
                        );
                    }
                }
            }
            items.push(item);
        }
    }
    items.sort_by_cached_key(|v| {
        let name = string(&v["path"]);
        let depth = name.matches('/').count() as i64;
        let write = !v["new"].is_null();
        (
            write,
            if write { depth } else { -depth },
            string(&v["repo"]).to_owned(),
            name.to_owned(),
        )
    });
    Ok(items)
}
fn install(t: &Task, item: &Value, recover: bool) -> Result<()> {
    t.check()?;
    let (repo, path) = item_path(t, item)?;
    let linked = item["old"]["mode"] == "120000";
    let new = &item["new"];
    let actual = current(&path, linked)?;
    if recover && actual == new["content_sha256"] {
        if !new.is_null() && !linked {
            blobs::set_mode(&path, required(new, "mode")?)?;
        }
        return Ok(());
    }
    ensure!(
        actual == item["old"]["content_sha256"],
        "server file changed during handoff"
    );
    if new.is_null() {
        fs::remove_file(&path)?;
        let mut parent = path.parent().context("parent")?.to_owned();
        while parent != repo && fs::remove_dir(&parent).is_ok() {
            parent.pop();
        }
    } else {
        if path
            .symlink_metadata()
            .is_ok_and(|m| m.is_dir() && !link(&m))
        {
            fs::remove_dir(&path)?;
        }
        let file = blobs::public(t, required(new, "sha256")?)?;
        blobs::install(
            t,
            &file,
            &path,
            required(item, "path")?,
            new,
            string(&item["checkout"]),
        )?;
    }
    Ok(())
}
pub fn apply(t: &Task, data: &Value) -> Result<Value> {
    let id = required(data, "operation_id")?;
    let ns = t.namespace("journals");
    let recover = data["recover"] == true;
    let target = &data["target"];
    let baseline = &data["baseline"];
    ensure!(
        target["task_id"] == t.id && baseline["task_id"] == t.id,
        "task owner mismatch"
    );
    let repos = target["repositories"].as_array().context("repositories")?;
    let key = digest(repos)?;
    let mut journal = if let Some(existing) = t.node.get(&ns, id)? {
        ensure!(
            existing["target_digest"] == key,
            "operation id reused with different input"
        );
        if existing["status"] == "COMPLETED" {
            return Ok(Value::Null);
        }
        ensure!(
            recover && existing["status"] == "APPLYING",
            "incomplete input requires recovery"
        );
        existing
    } else {
        let files = plan(
            t,
            baseline["repositories"]
                .as_array()
                .context("repositories")?,
            repos,
        )?;
        let value = json!({"status":"APPLYING","operation_id":id,"target_digest":key,"target":target,"files":files});
        t.node.put(&ns, id, &value)?;
        value
    };
    for item in journal["files"].as_array_mut().context("install plan")? {
        install(t, item, recover)?;
        item["status"] = json!("APPLIED");
    }
    journal["status"] = json!("COMPLETED");
    t.node.put(&ns, id, &journal)?;
    Ok(Value::Null)
}
