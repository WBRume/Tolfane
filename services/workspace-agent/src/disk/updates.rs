//! Disposable linked checkouts for baseline updates. Pins are worktree-local,
//! so simultaneous reviews in the same bare repository cannot overwrite them.
use super::*;
type Rows = BTreeMap<String, Value>;
const PREVIEW: u64 = 2 * 1024 * 1024;
fn directory(t: &Task) -> Result<PathBuf> {
    child(&t.snapshots()?, &format!("repository-updates/{}", t.id))
}
fn candidate(name: &str) -> bool {
    name == "candidate"
        || name.strip_prefix("a-").is_some_and(|id| {
            id.len() == 32
                && id
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        })
}
fn detach(repo: &Repo, staging: &Path) -> Result<()> {
    if !staging.try_exists()? {
        return Ok(());
    }
    if child(staging, ".git")?.is_file() {
        storage::verify(repo.node, &repo.base, staging)?;
        storage::git(
            repo.node,
            &repo.base,
            &["worktree", "remove", "--force", "--", &portable(staging)?],
        )?;
    } else {
        remove(staging)?;
    }
    Ok(())
}
pub fn discard(t: &Task, path: &Path, keep: bool) -> Result<()> {
    ensure!(
        path.parent() == Some(directory(t)?.as_path()),
        "operation scope"
    );
    if !path.is_dir() {
        return Ok(());
    }
    for child in fs::read_dir(path)? {
        let root = absolute(&child?.path())?;
        if !root.is_dir()
            || !candidate(
                root.file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default(),
            )
        {
            continue;
        }
        for e in t.state["entries"].as_array().into_iter().flatten() {
            let name = required(e, "relative")?;
            let repo = t.repo(name)?;
            let lock = repo.gate()?;
            let _update = lock.update.lock();
            let _guard = lock.maintenance.read();
            detach(&repo, &join(&root, name)?)?;
        }
        remove(&root)?;
    }
    if !keep {
        remove(path)?;
    }
    Ok(())
}
pub fn discard_all(t: &Task) -> Result<()> {
    let dir = directory(t)?;
    if dir.is_dir() {
        for entry in fs::read_dir(&dir)? {
            let path = absolute(&entry?.path())?;
            if path.is_dir() {
                discard(t, &path, false)?;
            }
        }
        remove(&dir)?;
    }
    Ok(())
}
fn pin(repo: &Repo, name: &str, oid: &str) -> Result<()> {
    repo.git(&[
        "update-ref",
        &format!("refs/worktree/workspace/{name}"),
        repository::oid(oid)?,
    ])?;
    Ok(())
}
fn verify_pin(repo: &Repo, name: &str, expected: &str) -> Result<()> {
    ensure!(
        repo.git(&[
            "rev-parse",
            "--verify",
            &format!("refs/worktree/workspace/{name}")
        ])? == repository::oid(expected)?,
        "candidate input changed"
    );
    Ok(())
}
fn commit(repo: &Repo, tree: &str, parent: &str) -> Result<String> {
    let args = [
        "-c",
        "user.name=Tolfane",
        "-c",
        "user.email=workspace@localhost",
        "commit-tree",
        repository::oid(tree)?,
        "-p",
        repository::oid(parent)?,
        "-m",
        "Workspace review",
    ];
    let id = repo.git(&args)?;
    storage::validate_commit(repo.node, &repo.base, &id)?;
    Ok(id)
}
fn checkout(original: &Repo, staging: &Repo, target: &str, task: &str, base: &str) -> Result<()> {
    let target = repository::oid(target)?;
    let root = &staging.path;
    detach(original, root)?;
    fs::create_dir_all(root.parent().context("candidate parent")?)?;
    original.git(&[
        "worktree",
        "add",
        "--detach",
        "--no-checkout",
        "--",
        &portable(root)?,
        target,
    ])?;
    let result = (|| {
        storage::populate(original.node, &original.base, root, target)?;
        pin(staging, "remote", target)?;
        pin(staging, "task", task)?;
        pin(staging, "base", base)?;
        Ok(())
    })();
    if result.is_err() {
        detach(original, root)?;
    }
    result
}
fn prepare(original: &Repo, staging: &Repo, r: &Value) -> Result<Value> {
    let baseline = repository::oid(required(r, "baseline")?)?;
    let head = original.git(&["rev-parse", "HEAD"])?;
    let source = repository::tree(original, None)?;
    let task = commit(original, &source, &head)?;
    let target = repository::fetch(original, r)?;
    let base = original.git(&["merge-base", &task, &target]).map_err(|_| {
        fault(
            409,
            "NO_COMMON_BASE",
            "远端与任务没有共同 Git 基线，请检查任务绑定的分支和仓库。",
        )
    })?;
    let before = original.git(&["rev-parse", &format!("{baseline}^{{tree}}")])?;
    ensure!(
        head == baseline && base == baseline,
        "Target branch was rewritten or source HEAD changed"
    );
    checkout(original, staging, &target, &task, &base)?;
    let result = staging.git(&[
        "-c",
        "user.name=Tolfane",
        "-c",
        "user.email=workspace@localhost",
        "rebase",
        "--onto",
        &target,
        baseline,
        &task,
    ]);
    let (_, conflicts) = index(staging)?;
    if conflicts.is_empty() {
        result?;
    }
    Ok(
        json!({"linked_candidate":true,"source_head":head,"source_tree":source,"task_commit":task,"target":target,
    "base":base,"baseline":baseline,"has_output":source!=before,"conflicts":conflicts,"resolved":[],"mode":"REBASE"}),
    )
}

fn entries(repo: &Repo, id: &str) -> Result<Rows> {
    let mut rows = Rows::new();
    for line in std::str::from_utf8(&repo.bytes(&["ls-tree", "-rz", repository::oid(id)?])?)?
        .split_terminator('\0')
    {
        let (header, path) = line.split_once('\t').context("invalid tree row")?;
        let cols: Vec<_> = header.split_whitespace().collect();
        ensure!(cols.len() == 3, "invalid tree header");
        rows.insert(
            path.to_owned(),
            json!({"mode":cols[0],"kind":cols[1],"oid":cols[2]}),
        );
    }
    Ok(rows)
}
fn index(repo: &Repo) -> Result<(Rows, Rows)> {
    let (mut current, mut unresolved) = (Rows::new(), Rows::new());
    for line in std::str::from_utf8(&repo.bytes(&["ls-files", "-s", "-z"])?)?.split_terminator('\0')
    {
        let (header, path) = line.split_once('\t').context("invalid index row")?;
        let cols: Vec<_> = header.split_whitespace().collect();
        ensure!(cols.len() == 3, "invalid index header");
        let row =
            json!({"mode":cols[0],"oid":cols[1],"kind":if cols[0]=="160000"{"commit"}else{"blob"}});
        let stage = match cols[2] {
            "0" => {
                current.insert(path.to_owned(), row);
                continue;
            }
            "1" => "base",
            "2" => "remote",
            "3" => "task",
            _ => bail!("invalid Git stage"),
        };
        unresolved.entry(path.to_owned()).or_default()[stage] = row;
    }
    Ok((current, unresolved))
}
fn list(repo: &Repo, r: &Value) -> Result<Vec<Value>> {
    let (current, pending) = index(repo)?;
    let base = entries(repo, required(r, "base")?)?;
    let task = entries(repo, required(r, "task_commit")?)?;
    let remote = entries(repo, required(r, "target")?)?;
    let conflicts = r["conflicts"].as_object().context("conflicts")?;
    let resolved: BTreeSet<_> = strings(&r["resolved"])?.into_iter().collect();
    let names = base
        .keys()
        .chain(task.keys())
        .chain(remote.keys())
        .chain(current.keys())
        .chain(conflicts.keys())
        .chain(pending.keys())
        .collect::<BTreeSet<_>>();
    let mut output = vec![];
    for name in names {
        let was = conflicts.contains_key(name);
        if !was
            && [&current, &task, &remote]
                .iter()
                .all(|rows| rows.get(name) == base.get(name))
        {
            continue;
        }
        let mut versions = json!({"base":base.get(name),"task":task.get(name),"remote":remote.get(name),"result":current.get(name)});
        if let Some(changes) = conflicts.get(name).and_then(Value::as_object) {
            for (side, v) in changes {
                ensure!(
                    matches!(side.as_str(), "base" | "task" | "remote"),
                    "invalid version"
                );
                versions[side] = v.clone();
            }
        }
        output.push(json!({"path":name,"versions":versions,"conflict":pending.contains_key(name),"was_conflict":was,"resolved":resolved.contains(name.as_str())}));
    }
    output.sort_by_key(|item| item["conflict"] != true);
    Ok(output)
}
fn version_text(mode: &Value, bytes: &[u8]) -> Value {
    let text = std::str::from_utf8(bytes)
        .ok()
        .filter(|s| !s.contains('\0'));
    json!({"exists":true,"mode":mode,"text":text.unwrap_or_default(),"binary":text.is_none()})
}
fn versions(repo: &Repo, input: &Value) -> Result<Value> {
    let rows = input.as_object().context("versions")?;
    let mut out = json!({});
    let mut ids = BTreeSet::new();
    for (side, item) in rows {
        out[side] = json!({"exists":!item.is_null(),"text":"","binary":!item.is_null(),"mode":item["mode"]});
        if !item.is_null() {
            if item["mode"] == "160000" {
                out[side]["text"] = item["oid"].clone();
            } else {
                ids.insert(repository::oid(required(item, "oid")?)?);
            }
        }
    }
    if ids.is_empty() {
        return Ok(out);
    }
    let run = |mode: &str, data: &str| {
        storage::git_bytes(
            repo.node,
            &repo.path,
            &["cat-file", mode],
            data.as_bytes(),
            &[],
        )
    };
    let input = ids.iter().map(|id| format!("{id}\n")).collect::<String>();
    let sizes = run("--batch-check", &input)?;
    let mut query = String::new();
    let mut selected = vec![];
    let lines = std::str::from_utf8(&sizes)?.lines();
    ensure!(lines.clone().count() == ids.len(), "missing object");
    for (id, line) in ids.into_iter().zip(lines) {
        let size = line
            .strip_prefix(&format!("{id} blob "))
            .context("invalid Git blob")?
            .parse::<usize>()?;
        if size <= PREVIEW as usize {
            query.push_str(&format!("{id}\n"));
            selected.push((id, size));
        }
    }
    if !selected.is_empty() {
        let data = run("--batch", &query)?;
        let mut body = data.as_slice();
        for (id, size) in selected {
            body = body
                .strip_prefix(format!("{id} blob {size}\n").as_bytes())
                .context("invalid blob response")?;
            let bytes = body.get(..size).context("truncated blob")?;
            for (side, item) in rows {
                if item["oid"] == id {
                    out[side] = version_text(&item["mode"], bytes);
                }
            }
            body = body.get(size + 1..).context("invalid batch")?;
        }
        ensure!(body.is_empty(), "unexpected Git output");
    }
    Ok(out)
}
fn detail(repo: &Repo, r: &Value, path: &str) -> Result<Value> {
    let mut item = list(repo, r)?
        .into_iter()
        .find(|v| v["path"] == path)
        .context("file missing")?;
    item["versions"] = versions(repo, &item["versions"])?;
    if item["conflict"] == true {
        if let Ok(bytes) = data_path(&repo.path, path).and_then(|p| blobs::read(&p, PREVIEW)) {
            let text = version_text(&json!("100644"), &bytes);
            if text["binary"] == false {
                item["versions"]["result"] = text;
            }
        }
    }
    Ok(item)
}
fn resolve(repo: &Repo, r: &Value, options: &Value) -> Result<Value> {
    let path = required(options, "path")?;
    let choice = required(options, "choice")?;
    let item = list(repo, r)?
        .into_iter()
        .find(|v| v["path"] == path && v["was_conflict"] == true)
        .context("not a conflicted file")?;
    let sides = &item["versions"];
    let selection = match choice {
        "task" | "base" | "remote" => sides[choice].clone(),
        "edit" => {
            let text = options["text"].as_str().context("text")?;
            ensure!(
                !text.contains('\0') && text.len() <= PREVIEW as usize,
                "invalid edit"
            );
            ensure!(
                !(text.lines().any(|s| s.starts_with("<<<<<<< "))
                    && text.lines().any(|s| s.starts_with(">>>>>>> "))),
                "unresolved markers"
            );
            let previews = versions(repo, sides)?;
            ensure!(
                previews
                    .as_object()
                    .context("previews")?
                    .values()
                    .all(|v| v["binary"] != true && v["mode"] != "120000"),
                "binary conflict"
            );
            let hash = storage::git_bytes(
                repo.node,
                &repo.path,
                &["hash-object", "-w", "--stdin"],
                text.as_bytes(),
                &[],
            )?;
            let oid = repository::oid(std::str::from_utf8(&hash)?.trim())?;
            json!({"mode":sides["task"]["mode"].as_str().or(sides["remote"]["mode"].as_str()).unwrap_or("100644"),"oid":oid})
        }
        _ => bail!("unsupported conflict resolution"),
    };
    ensure!(
        rel(path)? == path
            && !path
                .split('/')
                .any(|s| s.eq_ignore_ascii_case(".git") || s.eq_ignore_ascii_case("git~1")),
        "invalid path"
    );
    let dest = repo.path.join(path);
    absolute(dest.parent().context("parent")?)?;
    if !selection.is_null() {
        let id = repository::oid(required(&selection, "oid")?)?;
        match required(&selection, "mode")? {
            "100644" | "100755" => (),
            "120000" => blobs::safe_target(path, &repo.bytes(&["cat-file", "blob", id])?)?,
            _ => bail!("unsupported mode"),
        }
    }
    if dest.symlink_metadata().is_ok() {
        fs::remove_file(&dest)?;
    }
    repo.git(&["update-index", "--force-remove", "--", path])?;
    if !selection.is_null() {
        repo.git(&[
            "update-index",
            "--add",
            "--cacheinfo",
            required(&selection, "mode")?,
            required(&selection, "oid")?,
            path,
        ])?;
        repo.git(&["checkout-index", "-f", "--", path])?;
    }
    let mut next = r.clone();
    if !strings(&next["resolved"])?.contains(&path) {
        next["resolved"]
            .as_array_mut()
            .context("resolved")?
            .push(json!(path));
    }
    Ok(next)
}
fn clean(repo: &Repo) -> Result<()> {
    if !index(repo)?.1.is_empty() {
        return Err(fault(409, "CONFLICTS_REMAIN", "请先处理全部仓库的冲突。"));
    }
    Ok(())
}
fn compare(original: &Repo, r: &Value) -> Result<bool> {
    Ok(original.git(&["rev-parse", "HEAD"])? == r["source_head"]
        && repository::tree(original, None)? == r["source_tree"])
}
fn finish(original: &Repo, repo: &Repo, r: &Value) -> Result<Value> {
    clean(repo)?;
    let candidate = commit(repo, &repo.git(&["write-tree"])?, required(r, "target")?)?;
    let before = entries(repo, required(r, "task_commit")?)?;
    for path in entries(repo, &candidate)?
        .keys()
        .filter(|name| !before.contains_key(*name))
    {
        let dest = data_path(&original.path, path)?;
        ensure!(!dest.try_exists()?, "untracked file would be overwritten");
    }
    pin(repo, "result", &candidate)?;
    Ok(json!(candidate))
}
fn install(t: &Task, original: &Repo, repo: &Repo, r: &Value) -> Result<Value> {
    let candidate = repository::oid(required(r, "candidate")?)?;
    verify_pin(repo, "result", candidate)?;
    storage::validate_commit(repo.node, &original.base, candidate)?;
    ensure!(compare(original, r)?, "task changed during review");
    ensure!(
        repository::fetch(original, r)? == required(r, "target")?,
        "Target advanced during review"
    );
    let before = repository::oid(required(r, "source_head")?)?;
    let target = repository::oid(required(r, "target")?)?;
    let refs=format!("update refs/workspace/undo/task-{}/updates/{candidate}/before {before}\nupdate refs/workspace/undo/task-{}/updates/{candidate}/result {candidate}\n",t.id,t.id);
    storage::git_bytes(
        repo.node,
        &original.path,
        &["update-ref", "--stdin"],
        refs.as_bytes(),
        &[],
    )?;
    original.git(&["read-tree", "--reset", "-u", candidate])?;
    original.git(&["update-ref", "HEAD", target, before])?;
    original.git(&["read-tree", target])?;
    Ok(Value::Null)
}
pub fn execute(t: &Task, p: &Value) -> Result<Value> {
    let operation = uuid::Uuid::parse_str(required(p, "operation_id")?)?;
    let path = child(&directory(t)?, &operation.to_string())?;
    let action = required(p, "action")?;
    let options = &p["options"];
    if action == "discard" {
        discard(t, &path, options["keep_journal"] == true)?;
        return Ok(Value::Null);
    }
    let name = p["candidate"].as_str().unwrap_or("candidate");
    ensure!(candidate(name), "invalid candidate id");
    let root = child(&path, name)?;
    if action == "adapt_inspect" {
        ensure!(root.is_dir(), "missing candidate");
        return Ok(json!(portable(&root)?));
    }
    let r = &p["repository"];
    let relative = required(r, "rel_path")?;
    let original = t.repo(relative)?;
    let staging = Repo {
        node: t.node,
        entry: original.entry,
        base: original.base.clone(),
        path: join(&root, relative)?,
    };
    let lock = original.gate()?;
    let _update = lock.update.lock();
    let _guard = lock.maintenance.read();
    match action {
        "prepare" => return prepare(&original, &staging, r),
        "compare" => return Ok(json!(compare(&original, r)?)),
        "adapt_create" => {
            ensure!(name != "candidate", "cannot adapt in the preview checkout");
            let preview = Repo {
                node: t.node,
                entry: original.entry,
                base: original.base.clone(),
                path: join(&child(&path, "candidate")?, relative)?,
            };
            storage::verify(t.node, &preview.base, &preview.path)?;
            for (pin, field) in [
                ("task", "task_commit"),
                ("base", "base"),
                ("remote", "target"),
            ] {
                verify_pin(&preview, pin, required(r, field)?)?;
            }
            checkout(
                &original,
                &staging,
                required(r, "target")?,
                required(r, "task_commit")?,
                required(r, "base")?,
            )?;
            return Ok(json!(portable(&root)?));
        }
        _ => (),
    }
    storage::verify(t.node, &staging.base, &staging.path)?;
    for (pin, field) in [
        ("task", "task_commit"),
        ("base", "base"),
        ("remote", "target"),
    ] {
        verify_pin(&staging, pin, required(r, field)?)?;
    }
    match action {
        "list" => Ok(Value::Array(list(&staging, r)?)),
        "detail" => detail(&staging, r, required(options, "path")?),
        "resolve" => resolve(&staging, r, options),
        "conflicts" => Ok(json!(!index(&staging)?.1.is_empty())),
        "finish" => finish(&original, &staging, r),
        "install" => install(t, &original, &staging, r),
        "adapt_check" => {
            clean(&staging)?;
            staging.git(&["add", "-A", "--", "."])?;
            staging
                .git(&[
                    "-c",
                    "core.whitespace=-blank-at-eol,-blank-at-eof,-space-before-tab",
                    "diff",
                    "--cached",
                    "--check",
                    required(r, "target")?,
                ])
                .map_err(|_| fault(409, "CONFLICTS_REMAIN", "适配结果仍有冲突标记。"))?;
            Ok(Value::Null)
        }
        _ => bail!("unknown repository update action"),
    }
}
