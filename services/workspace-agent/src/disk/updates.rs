//! Object-library merge-tree candidates. Only explicit adaptation creates a
//! disposable linked checkout; ordinary review never materializes files.
use super::*;
use serde_json::Map;
use std::time::{Duration, Instant};

type Rows = BTreeMap<String, Value>;
const PREVIEW: u64 = 2 * 1024 * 1024;
const SAFE: [&str; 3] = ["--no-replace-objects", "-c", "core.hooksPath=/dev/null"];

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
fn safe_args<'a>(extra: &[&'a str]) -> Vec<&'a str> {
    SAFE.iter().copied().chain(extra.iter().copied()).collect()
}
fn git_at(node: &Node, root: &Path, extra: &[&str]) -> Result<String> {
    storage::git(node, root, &safe_args(extra))
}
fn bytes_at(
    node: &Node,
    root: &Path,
    extra: &[&str],
    data: &[u8],
    env: &[(&str, &str)],
) -> Result<Vec<u8>> {
    storage::git_bytes(node, root, &safe_args(extra), data, env)
}
fn trial_at(
    node: &Node,
    root: &Path,
    extra: &[&str],
    deadline: Instant,
) -> Result<(bool, Vec<u8>)> {
    storage::git_trial(node, root, &safe_args(extra), &[], &[], deadline)
}
fn git(repo: &Repo, extra: &[&str]) -> Result<String> {
    git_at(repo.node, &repo.path, extra)
}
fn bytes(repo: &Repo, extra: &[&str], data: &[u8], env: &[(&str, &str)]) -> Result<Vec<u8>> {
    bytes_at(repo.node, &repo.path, extra, data, env)
}
fn bare<'a>(o: &'a Repo<'a>) -> &'a Repo<'a> {
    o
}
fn oid_string(value: &str) -> Result<String> {
    Ok(repository::oid(value.trim())?.to_owned())
}
fn state_fault(message: &str) -> anyhow::Error {
    fault(409, "UPDATE_STATE_INVALID", message)
}
fn kind(mode: &str) -> &'static str {
    if mode == "160000" {
        "commit"
    } else {
        "blob"
    }
}
fn safe_path(path: &str) -> Result<()> {
    ensure!(
        rel(path)? == path
            && !path
                .split('/')
                .any(|s| s.eq_ignore_ascii_case(".git") || s.eq_ignore_ascii_case("git~1")),
        "invalid path"
    );
    Ok(())
}
fn op_prefix(op: &str, relative: &str) -> Result<String> {
    ensure!(
        !op.is_empty()
            && op
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "invalid operation id"
    );
    let key = sha(relative);
    ensure!(key.len() >= 16, "invalid repository key");
    Ok(format!("refs/workspace/ops/{op}/{}", &key[..16]))
}
fn op_ref(op: &str, relative: &str, name: &str) -> Result<String> {
    ensure!(
        matches!(name, "base" | "task" | "remote" | "result"),
        "invalid operation reference"
    );
    Ok(format!("{}/{}", op_prefix(op, relative)?, name))
}
fn rev_parse_ref(repo: &Repo, reference: &str, peel: &str) -> Result<String> {
    let expression = format!("{reference}{peel}");
    let value = git(
        repo,
        &["rev-parse", "--verify", "--end-of-options", &expression],
    )
    .map_err(|_| state_fault("更新操作状态已失效，请重新检查。"))?;
    oid_string(&value)
}
fn set_op_ref(repo: &Repo, reference: &str, value: &str) -> Result<()> {
    git(repo, &["update-ref", reference, repository::oid(value)?])?;
    Ok(())
}
fn verify_op_refs(repo: &Repo, op: &str, relative: &str, r: &Value) -> Result<()> {
    for (name, field) in [
        ("base", "base"),
        ("task", "task_commit"),
        ("remote", "target"),
    ] {
        let expected = oid_string(required(r, field)?)?;
        let actual = rev_parse_ref(repo, &op_ref(op, relative, name)?, "^{commit}")?;
        if actual != expected {
            return Err(state_fault("更新操作输入已变化，请重新检查。"));
        }
    }
    Ok(())
}
fn verify_result_ref(repo: &Repo, op: &str, relative: &str, r: &Value) -> Result<String> {
    let expected = oid_string(required(r, "result_tree")?)?;
    let stored = rev_parse_ref(repo, &op_ref(op, relative, "result")?, "^{tree}")?;
    if stored != expected {
        return Err(state_fault("更新操作结果已变化，请重新检查。"));
    }
    Ok(stored)
}
fn delete_ref_prefix(node: &Node, root: &Path, prefix: &str) -> Result<()> {
    let listed = git_at(node, root, &["for-each-ref", "--format=%(refname)", prefix])?;
    let mut edits = String::new();
    for line in listed.lines() {
        ensure!(
            line.starts_with(prefix) && !line.chars().any(char::is_whitespace),
            "unexpected operation reference"
        );
        edits.push_str(&format!("delete {line}\n"));
    }
    if !edits.is_empty() {
        bytes_at(
            node,
            root,
            &["update-ref", "--stdin"],
            edits.as_bytes(),
            &[],
        )?;
    }
    Ok(())
}
fn delete_op_refs(t: &Task, op: &str) -> Result<()> {
    let prefix = format!("refs/workspace/ops/{op}/");
    if t.state["entries"].is_array() {
        for e in t.entries()? {
            let repo = t.repo(required(e, "relative")?)?;
            let lock = repo.gate()?;
            let _update = lock.update.lock();
            let _guard = lock.maintenance.read();
            if repo.path.is_dir() {
                let _ = delete_ref_prefix(t.node, &repo.path, &prefix);
            }
            delete_ref_prefix(t.node, &repo.base, &prefix)?;
        }
        return Ok(());
    }
    for entry in fs::read_dir(t.node.root.join("repos"))? {
        let path = absolute(&entry?.path())?;
        if path.is_dir() {
            delete_ref_prefix(t.node, &path, &prefix)?;
        }
    }
    Ok(())
}

fn detach(repo: &Repo, staging: &Path) -> Result<()> {
    if !staging.try_exists()? {
        return Ok(());
    }
    if child(staging, ".git")?.is_file() {
        storage::verify(repo.node, &repo.base, staging)?;
        git_at(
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
    let op_id = path
        .file_name()
        .and_then(|s| s.to_str())
        .and_then(|s| uuid::Uuid::parse_str(s).ok())
        .map(|id| id.to_string());
    if path.is_dir() {
        for entry in fs::read_dir(path)? {
            let root = absolute(&entry?.path())?;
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
    }
    if let Some(op) = op_id {
        delete_op_refs(t, &op)?;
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
    let reference = format!("refs/worktree/workspace/{name}");
    git(repo, &["update-ref", &reference, repository::oid(oid)?])?;
    Ok(())
}
fn verify_pin(repo: &Repo, name: &str, expected: &str) -> Result<()> {
    let reference = format!("refs/worktree/workspace/{name}");
    let actual = git(repo, &["rev-parse", "--verify", &reference])?;
    ensure!(
        actual == repository::oid(expected)?,
        "candidate input changed"
    );
    Ok(())
}
fn commit(repo: &Repo, tree: &str, parent: &str) -> Result<String> {
    let id = git(
        repo,
        &[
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
        ],
    )?;
    storage::validate_commit(repo.node, &repo.path, &id)?;
    Ok(id)
}
fn checkout(original: &Repo, staging: &Repo, target: &str, task: &str, base: &str) -> Result<()> {
    let target = repository::oid(target)?;
    let root = &staging.path;
    detach(original, root)?;
    fs::create_dir_all(root.parent().context("candidate parent")?)?;
    let path = portable(root)?;
    let args = [
        "worktree",
        "add",
        "--detach",
        "--no-checkout",
        "--",
        &path,
        target,
    ];
    git(original, &args)?;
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

struct Parsed {
    result_tree: String,
    conflicts: Map<String, Value>,
    messages: Vec<String>,
}
fn parse_merge(raw: &[u8], clean: bool) -> Result<Parsed> {
    let mut segments = raw.split(|b| *b == 0);
    let first = segments.next().context("missing merge-tree result tree")?;
    let result_tree = oid_string(std::str::from_utf8(first)?)?;
    let mut conflicts = Map::new();
    let mut messages = Vec::new();
    if clean {
        return Ok(Parsed {
            result_tree,
            conflicts,
            messages,
        });
    }
    let mut separated = false;
    for segment in segments.by_ref() {
        if segment.is_empty() {
            separated = true;
            break;
        }
        let split = segment
            .iter()
            .position(|b| *b == b'\t')
            .context("invalid conflict record")?;
        let header = std::str::from_utf8(&segment[..split])?;
        let path = std::str::from_utf8(&segment[split + 1..])?;
        safe_path(path)?;
        let cols: Vec<_> = header.split_ascii_whitespace().collect();
        ensure!(cols.len() == 3, "invalid conflict record");
        ensure!(
            cols[0].len() == 6 && cols[0].bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid conflict mode"
        );
        let oid = oid_string(cols[1])?;
        let side = match cols[2] {
            "1" => "base",
            "2" => "remote",
            "3" => "task",
            _ => bail!("invalid conflict stage"),
        };
        let sides = conflicts
            .entry(path.to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        let sides = sides.as_object_mut().context("conflict sides")?;
        ensure!(
            sides
                .insert(
                    side.to_owned(),
                    json!({"mode": cols[0], "oid": oid, "kind": kind(cols[0])})
                )
                .is_none(),
            "duplicate conflict stage"
        );
    }
    ensure!(separated, "invalid conflict output");
    for segment in segments {
        if !segment.is_empty() {
            messages.push(String::from_utf8_lossy(segment).into_owned());
        }
    }
    Ok(Parsed {
        result_tree,
        conflicts,
        messages,
    })
}
fn verify_changes(repo: &Repo, target_tree: &str, result_tree: &str) -> Result<()> {
    let raw = bytes(
        repo,
        &[
            "diff-tree",
            "-r",
            "--raw",
            "-z",
            "--no-renames",
            target_tree,
            result_tree,
        ],
        &[],
        &[],
    )?;
    let mut parts = raw.split(|b| *b == 0);
    while let Some(header) = parts.next() {
        if header.is_empty() {
            ensure!(parts.all(|p| p.is_empty()), "unexpected diff-tree output");
            break;
        }
        let path = std::str::from_utf8(parts.next().context("truncated diff-tree output")?)?;
        safe_path(path)?;
        let header = std::str::from_utf8(header)?
            .strip_prefix(':')
            .context("invalid diff-tree header")?;
        let cols: Vec<_> = header.split_ascii_whitespace().collect();
        ensure!(cols.len() == 5, "invalid diff-tree header");
        let (old_mode, new_mode, status) = (cols[0], cols[1], cols[4]);
        let allowed = |mode: &str| matches!(mode, "000000" | "100644" | "100755" | "120000");
        ensure!(
            allowed(old_mode) && allowed(new_mode),
            "unexpected file type in merge result"
        );
        match status {
            "A" => ensure!(
                old_mode == "000000" && new_mode != "000000",
                "unexpected merge change"
            ),
            "D" => ensure!(
                new_mode == "000000" && old_mode != "000000",
                "unexpected merge change"
            ),
            "M" => ensure!(
                old_mode != "000000" && new_mode != "000000",
                "unexpected merge change"
            ),
            "T" => ensure!(
                old_mode != "000000" && new_mode != "000000" && old_mode != new_mode,
                "unexpected merge change"
            ),
            _ => bail!("unexpected merge change type"),
        }
    }
    Ok(())
}
fn prepare(original: &Repo, op: &str, path: &Path, r: &Value) -> Result<Value> {
    let baseline = oid_string(required(r, "baseline")?)?;
    let head = oid_string(&git(original, &["rev-parse", "HEAD"])?)?;
    let base = bare(original);
    let source = repository::tree(original, None)?;
    let task_commit = commit(base, &source, &head)?;
    let target = repository::fetch(original, r)?;
    let before_tree = oid_string(&git(base, &["rev-parse", &format!("{baseline}^{{tree}}")])?)?;
    let target_tree = oid_string(&git(base, &["rev-parse", &format!("{target}^{{tree}}")])?)?;
    if head != baseline {
        return Err(fault(
            409,
            "BASELINE_CHANGED",
            "Target branch was rewritten or source HEAD changed",
        ));
    }
    let (ok, raw_base) = trial_at(
        base.node,
        &base.path,
        &["merge-base", "--all", &target, &task_commit],
        Instant::now() + Duration::from_secs(600),
    )?;
    let no_base = || {
        fault(
            409,
            "NO_COMMON_BASE",
            "远端与任务没有共同 Git 基线，请检查任务绑定的分支和仓库。",
        )
    };
    if !ok {
        return Err(no_base());
    }
    let base_text = std::str::from_utf8(&raw_base)?;
    let bases: Vec<_> = base_text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if bases.is_empty() {
        return Err(no_base());
    }
    if bases.len() != 1 || bases[0] != baseline {
        return Err(fault(
            409,
            "BASELINE_CHANGED",
            "远端与任务的共同基线不唯一或已发生变化，请重新检查。",
        ));
    }
    let (clean, raw_merge) = trial_at(
        base.node,
        &base.path,
        &[
            "merge-tree",
            "--write-tree",
            "-z",
            "--messages",
            &target,
            &task_commit,
        ],
        Instant::now() + Duration::from_secs(600),
    )?;
    let parsed = parse_merge(&raw_merge, clean)?;
    let mut absorbed = false;
    let mut conflicts = Value::Object(Map::new());
    let mut messages = Vec::new();
    if clean {
        verify_changes(base, &target_tree, &parsed.result_tree)?;
        absorbed = parsed.result_tree == target_tree && source != before_tree;
    } else {
        conflicts = Value::Object(parsed.conflicts);
        messages = parsed.messages;
    }
    let has_conflicts = !clean;
    let result_commit = commit(base, &parsed.result_tree, &target)?;
    let prefix = op_prefix(op, required(r, "rel_path")?)?;
    fs::create_dir_all(path)?;
    let refs = format!(
        "update {prefix}/base {baseline}\nupdate {prefix}/task {task_commit}\nupdate {prefix}/remote {target}\nupdate {prefix}/result {result_commit}\n"
    );
    bytes(base, &["update-ref", "--stdin"], refs.as_bytes(), &[])?;
    crate::trace::add_counter("materialized_files", 0);
    Ok(json!({
        "object_candidate": true,
        "source_head": head,
        "source_tree": source,
        "task_commit": task_commit,
        "target": target,
        "base": baseline,
        "baseline": baseline,
        "result_tree": parsed.result_tree,
        "has_output": source != before_tree,
        "absorbed": absorbed,
        "has_conflicts": has_conflicts,
        "conflicts": conflicts,
        "conflict_messages": messages,
        "resolved": [],
        "mode": "OBJECT_MERGE"
    }))
}

fn entries(repo: &Repo, id: &str) -> Result<Rows> {
    let mut rows = Rows::new();
    let raw = bytes(repo, &["ls-tree", "-rz", repository::oid(id)?], &[], &[])?;
    for line in std::str::from_utf8(&raw)?.split_terminator('\0') {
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
    let raw = bytes(repo, &["ls-files", "-s", "-z"], &[], &[])?;
    let (mut current, mut unresolved) = (Rows::new(), Rows::new());
    for line in std::str::from_utf8(&raw)?.split_terminator('\0') {
        let (header, path) = line.split_once('\t').context("invalid index row")?;
        let cols: Vec<_> = header.split_whitespace().collect();
        ensure!(cols.len() == 3, "invalid index header");
        let row = json!({"mode":cols[0],"oid":cols[1],"kind":kind(cols[0])});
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
        let sides = unresolved
            .entry(path.to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        sides[stage] = row;
    }
    Ok((current, unresolved))
}
fn has_unresolved(r: &Value) -> Result<bool> {
    let conflicts = r["conflicts"].as_object().context("conflicts")?;
    let resolved: BTreeSet<_> = strings(&r["resolved"])?.into_iter().collect();
    let recorded = conflicts
        .keys()
        .any(|name| !resolved.contains(name.as_str()));
    if r["has_conflicts"] == true {
        Ok(conflicts.is_empty() || recorded)
    } else {
        Ok(recorded)
    }
}
fn list_rows(repo: &Repo, r: &Value, current: Rows, pending: Option<&Rows>) -> Result<Vec<Value>> {
    let base = entries(repo, required(r, "base")?)?;
    let task = entries(repo, required(r, "task_commit")?)?;
    let remote = entries(repo, required(r, "target")?)?;
    let conflicts = r["conflicts"].as_object().context("conflicts")?;
    let resolved: BTreeSet<_> = strings(&r["resolved"])?.into_iter().collect();
    let unresolved = has_unresolved(r)?;
    let names = base
        .keys()
        .chain(task.keys())
        .chain(remote.keys())
        .chain(current.keys())
        .chain(conflicts.keys())
        .chain(pending.into_iter().flat_map(|rows| rows.keys()))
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
        let conflict = pending.map_or(
            was && unresolved && !resolved.contains(name.as_str()),
            |rows| rows.contains_key(name),
        );
        output.push(json!({"path":name,"versions":versions,"conflict":conflict,"was_conflict":was,"resolved":resolved.contains(name.as_str())}));
    }
    output.sort_by_key(|item| item["conflict"] != true);
    Ok(output)
}
fn list_worktree(repo: &Repo, r: &Value) -> Result<Vec<Value>> {
    let (current, pending) = index(repo)?;
    list_rows(repo, r, current, Some(&pending))
}
fn list_objects(repo: &Repo, r: &Value) -> Result<Vec<Value>> {
    let current = entries(repo, required(r, "result_tree")?)?;
    list_rows(repo, r, current, None)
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
                ids.insert(oid_string(required(item, "oid")?)?);
            }
        }
    }
    if ids.is_empty() {
        return Ok(out);
    }
    let run = |mode: &str, data: &str| bytes(repo, &["cat-file", mode], data.as_bytes(), &[]);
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
fn detail(repo: &Repo, r: &Value, path: &str, worktree: bool) -> Result<Value> {
    let rows = if worktree {
        list_worktree(repo, r)?
    } else {
        list_objects(repo, r)?
    };
    let mut item = rows
        .into_iter()
        .find(|v| v["path"] == path)
        .context("file missing")?;
    item["versions"] = versions(repo, &item["versions"])?;
    if worktree && item["conflict"] == true {
        if let Ok(bytes) = data_path(&repo.path, path).and_then(|p| blobs::read(&p, PREVIEW)) {
            let text = version_text(&json!("100644"), &bytes);
            if text["binary"] == false {
                item["versions"]["result"] = text;
            }
        }
    }
    Ok(item)
}
fn choose(repo: &Repo, item: &Value, options: &Value, choice: &str) -> Result<Value> {
    let sides = &item["versions"];
    match choice {
        "task" | "base" | "remote" => Ok(sides[choice].clone()),
        "edit" => edit_selection(repo, sides, options),
        _ => bail!("unsupported conflict resolution"),
    }
}
fn edit_selection(repo: &Repo, sides: &Value, options: &Value) -> Result<Value> {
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
    let hash = bytes(
        repo,
        &["hash-object", "-w", "--stdin"],
        text.as_bytes(),
        &[],
    )?;
    let oid = oid_string(std::str::from_utf8(&hash)?)?;
    Ok(
        json!({"mode":sides["task"]["mode"].as_str().or(sides["remote"]["mode"].as_str()).unwrap_or("100644"),"oid":oid}),
    )
}
fn validate_selection(repo: &Repo, path: &str, selection: &Value) -> Result<()> {
    if selection.is_null() {
        return Ok(());
    }
    let id = repository::oid(required(selection, "oid")?)?;
    match required(selection, "mode")? {
        "100644" | "100755" => (),
        "120000" => {
            let target = bytes(repo, &["cat-file", "blob", id], &[], &[])?;
            blobs::safe_target(path, &target)?;
        }
        _ => bail!("unsupported mode"),
    }
    Ok(())
}
fn mark_resolved(next: &mut Value, path: &str) -> Result<()> {
    if !strings(&next["resolved"])?.contains(&path) {
        next["resolved"]
            .as_array_mut()
            .context("resolved")?
            .push(json!(path));
    }
    let resolved: BTreeSet<String> = strings(&next["resolved"])?
        .into_iter()
        .map(str::to_owned)
        .collect();
    let conflicts = next["conflicts"].as_object().context("conflicts")?;
    let all = !conflicts.is_empty()
        && conflicts
            .keys()
            .all(|name| resolved.contains(name.as_str()));
    next["has_conflicts"] = json!(!all);
    Ok(())
}
fn resolve_worktree(repo: &Repo, r: &Value, options: &Value) -> Result<Value> {
    let path = required(options, "path")?;
    let choice = required(options, "choice")?;
    let item = list_worktree(repo, r)?
        .into_iter()
        .find(|v| v["path"] == path && v["was_conflict"] == true)
        .context("not a conflicted file")?;
    let selection = choose(repo, &item, options, choice)?;
    safe_path(path)?;
    let dest = repo.path.join(path);
    absolute(dest.parent().context("parent")?)?;
    validate_selection(repo, path, &selection)?;
    if dest.symlink_metadata().is_ok() {
        fs::remove_file(&dest)?;
    }
    git(repo, &["update-index", "--force-remove", "--", path])?;
    if !selection.is_null() {
        let (mode, oid) = (required(&selection, "mode")?, required(&selection, "oid")?);
        git(
            repo,
            &["update-index", "--add", "--cacheinfo", mode, oid, path],
        )?;
        git(repo, &["checkout-index", "-f", "--", path])?;
    }
    let mut next = r.clone();
    mark_resolved(&mut next, path)?;
    Ok(next)
}
fn resolve_object(
    original: &Repo,
    op: &str,
    relative: &str,
    r: &Value,
    options: &Value,
) -> Result<Value> {
    let repo = bare(original);
    let path = required(options, "path")?;
    let choice = required(options, "choice")?;
    let current_tree = verify_result_ref(repo, op, relative, r)?;
    let item = list_objects(repo, r)?
        .into_iter()
        .find(|v| v["path"] == path && v["was_conflict"] == true)
        .context("not a conflicted file")?;
    let selection = choose(repo, &item, options, choice)?;
    safe_path(path)?;
    validate_selection(repo, path, &selection)?;
    let dir = tempfile::tempdir()?;
    let index = portable(&dir.path().join("index"))?;
    let env = [("GIT_INDEX_FILE", index.as_str())];
    bytes(original, &["read-tree", &current_tree], &[], &env)?;
    bytes(
        original,
        &["update-index", "--force-remove", "--", path],
        &[],
        &env,
    )?;
    if !selection.is_null() {
        let (mode, oid) = (required(&selection, "mode")?, required(&selection, "oid")?);
        let args = ["update-index", "--add", "--cacheinfo", mode, oid, path];
        bytes(original, &args, &[], &env)?;
    }
    let tree = bytes(original, &["write-tree"], &[], &env)?;
    let next_tree = oid_string(std::str::from_utf8(&tree)?)?;
    let target = repository::oid(required(r, "target")?)?;
    let result_commit = commit(repo, &next_tree, target)?;
    set_op_ref(repo, &op_ref(op, relative, "result")?, &result_commit)?;
    let mut next = r.clone();
    next["result_tree"] = json!(next_tree);
    mark_resolved(&mut next, path)?;
    Ok(next)
}
fn clean(repo: &Repo) -> Result<()> {
    if !index(repo)?.1.is_empty() {
        return Err(fault(409, "CONFLICTS_REMAIN", "请先处理全部仓库的冲突。"));
    }
    Ok(())
}
fn compare(original: &Repo, r: &Value) -> Result<bool> {
    Ok(
        r["source_head"] == json!(git(original, &["rev-parse", "HEAD"])?)
            && r["source_tree"] == json!(repository::tree(original, None)?),
    )
}
fn ensure_untracked_free(root: &Path, path: &str) -> Result<()> {
    data_path(root, path)?;
    let parts: Vec<_> = path.split('/').collect();
    let mut cursor = root.to_path_buf();
    for (index, part) in parts.iter().enumerate() {
        cursor.push(part);
        match cursor.symlink_metadata() {
            Ok(meta) => {
                if index + 1 == parts.len() {
                    bail!("untracked file would be overwritten");
                }
                ensure!(
                    meta.is_dir() && !link(&meta),
                    "untracked file would be overwritten"
                );
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}
fn check_untracked(repo: &Repo, original: &Repo, r: &Value, candidate: &str) -> Result<()> {
    let before = entries(repo, required(r, "task_commit")?)?;
    for path in entries(repo, candidate)?
        .keys()
        .filter(|name| !before.contains_key(*name))
    {
        ensure_untracked_free(&original.path, path)?;
    }
    Ok(())
}
fn finish_worktree(original: &Repo, repo: &Repo, r: &Value) -> Result<Value> {
    clean(repo)?;
    let candidate = commit(repo, &git(repo, &["write-tree"])?, required(r, "target")?)?;
    check_untracked(repo, original, r, &candidate)?;
    pin(repo, "result", &candidate)?;
    Ok(json!(candidate))
}
fn finish_object(original: &Repo, op: &str, relative: &str, r: &Value) -> Result<Value> {
    let base = bare(original);
    verify_op_refs(base, op, relative, r)?;
    if has_unresolved(r)? {
        return Err(fault(409, "CONFLICTS_REMAIN", "请先处理全部仓库的冲突。"));
    }
    let tree = verify_result_ref(base, op, relative, r)?;
    let candidate = commit(base, &tree, required(r, "target")?)?;
    check_untracked(base, original, r, &candidate)?;
    set_op_ref(base, &op_ref(op, relative, "result")?, &candidate)?;
    Ok(json!(candidate))
}
fn apply_install(t: &Task, original: &Repo, candidate: &str, r: &Value) -> Result<()> {
    let before = repository::oid(required(r, "source_head")?)?;
    let target = repository::oid(required(r, "target")?)?;
    let refs = format!(
        "update refs/workspace/undo/task-{}/updates/{candidate}/before {before}\nupdate refs/workspace/undo/task-{}/updates/{candidate}/result {candidate}\n",
        t.id, t.id
    );
    bytes(original, &["update-ref", "--stdin"], refs.as_bytes(), &[])?;
    git(original, &["read-tree", "--reset", "-u", candidate])?;
    git(original, &["update-ref", "HEAD", target, before])?;
    git(original, &["read-tree", target])?;
    Ok(())
}
fn install_worktree(t: &Task, original: &Repo, repo: &Repo, r: &Value) -> Result<Value> {
    let candidate = oid_string(required(r, "candidate")?)?;
    verify_pin(repo, "result", &candidate)?;
    storage::validate_commit(repo.node, &repo.path, &candidate)?;
    ensure!(compare(original, r)?, "task changed during review");
    ensure!(
        repository::fetch(original, r)? == required(r, "target")?,
        "Target advanced during review"
    );
    apply_install(t, original, &candidate, r)?;
    Ok(Value::Null)
}
fn install_object(t: &Task, original: &Repo, op: &str, relative: &str, r: &Value) -> Result<Value> {
    let base = bare(original);
    let candidate = oid_string(required(r, "candidate")?)?;
    verify_op_refs(base, op, relative, r)?;
    let stored = rev_parse_ref(base, &op_ref(op, relative, "result")?, "^{commit}")?;
    if stored != candidate {
        return Err(state_fault("候选结果已被修改，请重新检查。"));
    }
    if let Some(tree) = r["result_tree"].as_str().filter(|value| !value.is_empty()) {
        let expected = oid_string(tree)?;
        let actual = rev_parse_ref(base, &candidate, "^{tree}")?;
        if actual != expected {
            return Err(state_fault("候选结果已被修改，请重新检查。"));
        }
    }
    storage::validate_commit(original.node, &original.path, &candidate)?;
    ensure!(compare(original, r)?, "task changed during review");
    ensure!(
        repository::fetch(original, r)? == required(r, "target")?,
        "Target advanced during review"
    );
    apply_install(t, original, &candidate, r)?;
    Ok(Value::Null)
}
pub fn execute(t: &Task, p: &Value) -> Result<Value> {
    let operation = uuid::Uuid::parse_str(required(p, "operation_id")?)?;
    let op = operation.to_string();
    let path = child(&directory(t)?, &op)?;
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
    let lock = original.gate()?;
    let _update = lock.update.lock();
    let _guard = lock.maintenance.read();
    match action {
        "prepare" => return prepare(&original, &op, &path, r),
        "compare" => return Ok(json!(compare(&original, r)?)),
        "adapt_create" => {
            ensure!(name != "candidate", "cannot adapt in the preview checkout");
            let base = bare(&original);
            verify_op_refs(base, &op, relative, r)?;
            let staging = Repo {
                node: t.node,
                entry: original.entry,
                base: original.base.clone(),
                path: join(&root, relative)?,
            };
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
    let base = bare(&original);
    if action == "adapt_check" || r["mode"] == "ADAPTED" {
        ensure!(name != "candidate", "missing adapted candidate");
        ensure!(root.is_dir(), "missing adapted candidate");
        let staging = Repo {
            node: t.node,
            entry: original.entry,
            base: original.base.clone(),
            path: join(&root, relative)?,
        };
        verify_op_refs(base, &op, relative, r)?;
        storage::verify(t.node, &staging.base, &staging.path)?;
        let pins = [
            ("task", "task_commit"),
            ("base", "base"),
            ("remote", "target"),
        ];
        for (pin, field) in pins {
            verify_pin(&staging, pin, required(r, field)?)?;
        }
        return match action {
            "list" => Ok(Value::Array(list_worktree(&staging, r)?)),
            "detail" => detail(&staging, r, required(options, "path")?, true),
            "resolve" => resolve_worktree(&staging, r, options),
            "conflicts" => Ok(json!(!index(&staging)?.1.is_empty())),
            "finish" => finish_worktree(&original, &staging, r),
            "install" => install_worktree(t, &original, &staging, r),
            "adapt_check" => {
                clean(&staging)?;
                git(&staging, &["add", "-A", "--", "."])?;
                let args = [
                    "-c",
                    "core.whitespace=-blank-at-eol,-blank-at-eof,-space-before-tab",
                    "diff",
                    "--cached",
                    "--check",
                    required(r, "target")?,
                ];
                git(&staging, &args)
                    .map_err(|_| fault(409, "CONFLICTS_REMAIN", "适配结果仍有冲突标记。"))?;
                Ok(Value::Null)
            }
            _ => bail!("unknown repository update action"),
        };
    }
    verify_op_refs(base, &op, relative, r)?;
    match action {
        "list" => {
            verify_result_ref(base, &op, relative, r)?;
            Ok(Value::Array(list_objects(base, r)?))
        }
        "detail" => {
            verify_result_ref(base, &op, relative, r)?;
            detail(base, r, required(options, "path")?, false)
        }
        "resolve" => resolve_object(&original, &op, relative, r, options),
        "conflicts" => Ok(json!(has_unresolved(r)?)),
        "finish" => finish_object(&original, &op, relative, r),
        "install" => install_object(t, &original, &op, relative, r),
        _ => bail!("unknown repository update action"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct F {
        node: Node,
        repo: PathBuf,
        work: PathBuf,
        url: String,
        baseline: String,
        op: String,
        _dir: tempfile::TempDir,
    }
    fn commit_all(node: &Node, root: &Path, msg: &str) -> Result<String> {
        storage::git(node, root, &["add", "-A"])?;
        storage::git(node, root, &["commit", "-q", "-m", msg])?;
        storage::git(node, root, &["rev-parse", "HEAD"])
    }
    fn fail(error: anyhow::Error) -> (u64, String) {
        let issue = crate::failure(&error);
        (
            issue["status_code"].as_u64().unwrap(),
            issue["code"].as_str().unwrap().to_owned(),
        )
    }
    impl F {
        fn git(&self, root: &Path, args: &[&str]) -> Result<String> {
            storage::git(&self.node, root, args)
        }
        fn new() -> Result<Self> {
            let dir = tempfile::tempdir()?;
            let node = Node::open(crate::Settings::testing(
                dir.path().join("node"),
                "worktree",
            ))?;
            let work = node.root.join("imports/work");
            fs::create_dir_all(&work)?;
            storage::git(&node, &work, &["init", "-q", "-b", "main"])?;
            for (k, v) in [
                ("user.name", "T"),
                ("user.email", "t@e"),
                ("commit.gpgsign", "false"),
            ] {
                storage::git(&node, &work, &["config", k, v])?;
            }
            atomic(work.join("history.txt"), "one\n")?;
            commit_all(&node, &work, "initial")?;
            for (name, body) in [
                ("README.md", "base\n"),
                ("keep.txt", "keep\n"),
                ("del.txt", "delete\n"),
                ("oldname.txt", "moved\n"),
                ("mode.sh", "#!/bin/sh\n"),
                ("other.txt", "other\n"),
                ("edit.txt", "base edit\n"),
                ("task.txt", "base task\n"),
                ("remote.txt", "base remote\n"),
            ] {
                atomic(work.join(name), body)?;
            }
            let baseline = commit_all(&node, &work, "baseline")?;
            let remote = node.root.join("imports/origin.git");
            storage::git(
                &node,
                &node.root,
                &["init", "-q", "--bare", "-b", "main", &portable(&remote)?],
            )?;
            let url = portable(&remote)?;
            storage::git(&node, &work, &["remote", "add", "origin", &url])?;
            storage::git(&node, &work, &["push", "-q", "-u", "origin", "main"])?;
            let p = json!({"task_id":"task","workspace_path":node.root.join("workspaces/demo"),
                "repositories":[{"relative":"app","url":url,"ref":"main","ref_type":"BRANCH"}]});
            storage::dispatch(&node, "task.register", &p)?;
            storage::dispatch(&node, "task.materialize", &p)?;
            Ok(Self {
                repo: node.root.join("tasks/task/app"),
                node,
                work,
                url,
                baseline,
                op: uuid::Uuid::new_v4().to_string(),
                _dir: dir,
            })
        }
        fn r(&self) -> Value {
            json!({"rel_path":"app","url":self.url,"branch":"main","ref_type":"BRANCH","baseline":self.baseline})
        }
        fn call_named(&self, action: &str, r: &Value, name: &str, options: Value) -> Result<Value> {
            super::super::dispatch(
                &self.node,
                "task.repository_update",
                &json!({"task_id":"task","operation_id":self.op,"candidate":name,"action":action,"repository":r,"options":options}),
            )
        }
        fn call(&self, action: &str, r: &Value, options: Value) -> Result<Value> {
            self.call_named(action, r, "candidate", options)
        }
        fn put(&self, path: &str, body: &str) -> Result<()> {
            atomic(self.repo.join(path), body)?;
            Ok(())
        }
        fn remote_put(&self, path: &str, body: &str) -> Result<()> {
            atomic(self.work.join(path), body)?;
            Ok(())
        }
        fn push(&self, msg: &str) -> Result<String> {
            let id = commit_all(&self.node, &self.work, msg)?;
            self.git(&self.work, &["push", "-q", "origin", "main"])?;
            Ok(id)
        }
        fn prepare(&self, r: &mut Value) -> Result<Value> {
            let out = self.call("prepare", r, json!({}))?;
            r.as_object_mut()
                .unwrap()
                .extend(out.as_object().unwrap().clone());
            Ok(out)
        }
        fn op_dir(&self) -> PathBuf {
            self.node
                .root
                .join("snapshots/repository-updates/task")
                .join(&self.op)
        }
        fn refs(&self) -> Result<Vec<String>> {
            let args = [
                "for-each-ref",
                "--format=%(refname)",
                &format!("refs/workspace/ops/{}/", self.op),
            ];
            Ok(self
                .git(&self.repo, &args)?
                .lines()
                .map(str::to_owned)
                .collect())
        }
        fn finish_install(&self, r: &mut Value) -> Result<()> {
            let candidate = self.call("finish", r, json!({}))?;
            r["candidate"] = candidate;
            self.call("install", r, json!({}))?;
            Ok(())
        }
        fn discard(&self) -> Result<()> {
            self.call("discard", &json!({}), json!({}))?;
            assert!(!self.op_dir().exists());
            assert!(self.refs()?.is_empty());
            Ok(())
        }
        fn head(&self) -> Result<String> {
            self.git(&self.repo, &["rev-parse", "HEAD"])
        }
    }
    #[test]
    fn object_clean_merge_install_and_discard_leave_no_refs() -> Result<()> {
        let f = F::new()?;
        f.put("README.md", "task\n")?;
        f.put("new.txt", "new\n")?;
        f.remote_put("keep.txt", "remote\n")?;
        f.remote_put("remote.txt", "remote file\n")?;
        let target = f.push("remote")?;
        let mut r = f.r();
        let ctx = crate::trace::TraceContext {
            trace_id: "t".into(),
            op_id: "o".into(),
            parent_op_id: None,
            request_id: "r".into(),
        };
        let (result, counters) = crate::trace::with_scope(ctx, || f.prepare(&mut r));
        let prepared = result?;
        assert_eq!(counters.materialized_files, 0);
        assert_eq!(prepared["object_candidate"], true);
        assert_eq!(prepared["mode"], "OBJECT_MERGE");
        assert_eq!(prepared["has_conflicts"], false);
        assert_eq!(prepared["absorbed"], false);
        assert_eq!(prepared["has_output"], true);
        assert_eq!(prepared["target"], target);
        assert!(!f.op_dir().join("candidate").exists());
        let key = &sha("app")[..16];
        let refs = ["base", "remote", "result", "task"]
            .map(|name| format!("refs/workspace/ops/{}/{key}/{name}", f.op));
        assert_eq!(f.refs()?, refs);
        f.finish_install(&mut r)?;
        for (name, body) in [
            ("README.md", "task\n"),
            ("new.txt", "new\n"),
            ("keep.txt", "remote\n"),
            ("remote.txt", "remote file\n"),
        ] {
            assert_eq!(fs::read(f.repo.join(name))?, body.as_bytes());
        }
        assert_eq!(f.head()?, target);
        f.discard()?;
        Ok(())
    }
    #[test]
    fn object_conflicts_resolve_edit_task_remote_without_worktree() -> Result<()> {
        let f = F::new()?;
        for (name, body) in [
            ("edit.txt", "task edit\n"),
            ("task.txt", "task task\n"),
            ("remote.txt", "task remote\n"),
        ] {
            f.put(name, body)?;
        }
        f.remote_put("edit.txt", "remote edit\n")?;
        f.remote_put("task.txt", "remote task\n")?;
        f.remote_put("remote.txt", "remote remote\n")?;
        let target = f.push("remote")?;
        let mut r = f.r();
        let prepared = f.prepare(&mut r)?;
        assert!(!f.op_dir().join("candidate").exists());
        assert_eq!(prepared["has_conflicts"], true);
        assert_eq!(prepared["absorbed"], false);
        assert!(!prepared["conflict_messages"].as_array().unwrap().is_empty());
        for name in ["edit.txt", "task.txt", "remote.txt"] {
            for side in ["base", "remote", "task"] {
                let entry = &prepared["conflicts"][name][side];
                assert!(entry["mode"].is_string() && entry["oid"].is_string());
                assert_eq!(entry["kind"], "blob");
            }
        }
        let list = f.call("list", &r, json!({}))?;
        let items = list.as_array().unwrap();
        assert_eq!(items.iter().filter(|v| v["conflict"] == true).count(), 3);
        let detail = f.call("detail", &r, json!({"path":"edit.txt"}))?;
        assert_eq!(detail["versions"]["base"]["text"], "base edit\n");
        assert_eq!(detail["versions"]["task"]["text"], "task edit\n");
        assert_eq!(detail["versions"]["remote"]["text"], "remote edit\n");
        assert_eq!(detail["versions"]["result"]["exists"], true);
        assert_eq!(f.call("conflicts", &r, json!({}))?, true);
        let (status, code) = fail(f.call("finish", &r, json!({})).unwrap_err());
        assert_eq!((status, code.as_str()), (409, "CONFLICTS_REMAIN"));
        let first = r["result_tree"].clone();
        r = f.call(
            "resolve",
            &r,
            json!({"path":"edit.txt","choice":"edit","text":"combined\n"}),
        )?;
        assert_ne!(r["result_tree"], first);
        assert_eq!(r["resolved"], json!(["edit.txt"]));
        assert_eq!(r["has_conflicts"], true);
        assert_eq!(f.call("conflicts", &r, json!({}))?, true);
        assert_eq!(
            f.call("detail", &r, json!({"path":"edit.txt"}))?["versions"]["result"]["text"],
            "combined\n"
        );
        r = f.call("resolve", &r, json!({"path":"task.txt","choice":"task"}))?;
        r = f.call(
            "resolve",
            &r,
            json!({"path":"remote.txt","choice":"remote"}),
        )?;
        assert_eq!(r["has_conflicts"], false);
        assert_eq!(f.call("conflicts", &r, json!({}))?, false);
        let list = f.call("list", &r, json!({}))?;
        assert!(list
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v["conflict"] == false && v["resolved"] == true));
        assert!(!f.op_dir().join("candidate").exists());
        f.finish_install(&mut r)?;
        assert_eq!(fs::read(f.repo.join("edit.txt"))?, b"combined\n");
        assert_eq!(fs::read(f.repo.join("task.txt"))?, b"task task\n");
        assert_eq!(fs::read(f.repo.join("remote.txt"))?, b"remote remote\n");
        assert_eq!(f.head()?, target);
        assert!(!f.op_dir().join("candidate").exists());
        f.discard()?;
        Ok(())
    }
    #[test]
    fn object_directory_file_conflict_blocks_finish() -> Result<()> {
        let f = F::new()?;
        f.put("dir", "task file\n")?;
        f.remote_put("dir/inner.txt", "remote nested\n")?;
        f.push("remote dir")?;
        let mut r = f.r();
        let prepared = f.prepare(&mut r)?;
        assert!(!f.op_dir().join("candidate").exists());
        assert_eq!(prepared["has_conflicts"], true);
        assert!(prepared["conflict_messages"]
            .to_string()
            .contains("CONFLICT"));
        assert!(!prepared["conflicts"].as_object().unwrap().is_empty());
        assert_eq!(f.call("conflicts", &r, json!({}))?, true);
        let (status, code) = fail(f.call("finish", &r, json!({})).unwrap_err());
        assert_eq!((status, code.as_str()), (409, "CONFLICTS_REMAIN"));
        assert_eq!(fs::read(f.repo.join("dir"))?, b"task file\n");
        f.discard()?;
        Ok(())
    }
    #[test]
    fn object_merge_handles_delete_rename_and_mode_change() -> Result<()> {
        let f = F::new()?;
        fs::remove_file(f.repo.join("del.txt"))?;
        fs::rename(f.repo.join("oldname.txt"), f.repo.join("moved.txt"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(f.repo.join("mode.sh"), fs::Permissions::from_mode(0o755))?;
        }
        f.git(&f.repo, &["update-index", "--chmod=+x", "mode.sh"])?;
        f.remote_put("other.txt", "remote other\n")?;
        let target = f.push("remote other")?;
        let mut r = f.r();
        let prepared = f.prepare(&mut r)?;
        assert_eq!(prepared["has_conflicts"], false);
        let tree = f.git(
            &f.repo,
            &["ls-tree", "-r", prepared["result_tree"].as_str().unwrap()],
        )?;
        assert!(!tree.contains("\tdel.txt") && !tree.contains("\toldname.txt"));
        assert!(tree.contains("\tmoved.txt") && tree.contains("\tother.txt"));
        assert!(tree
            .lines()
            .any(|l| l.starts_with("100755 ") && l.ends_with("\tmode.sh")));
        f.finish_install(&mut r)?;
        assert!(!f.repo.join("del.txt").exists());
        assert!(!f.repo.join("oldname.txt").exists());
        assert_eq!(fs::read(f.repo.join("moved.txt"))?, b"moved\n");
        assert_eq!(fs::read(f.repo.join("other.txt"))?, b"remote other\n");
        assert_eq!(f.head()?, target);
        f.discard()?;
        Ok(())
    }
    #[test]
    fn object_merge_detects_absorbed_and_empty_output() -> Result<()> {
        let f = F::new()?;
        f.put("README.md", "same\n")?;
        f.remote_put("README.md", "same\n")?;
        f.push("same change")?;
        let mut r = f.r();
        let prepared = f.prepare(&mut r)?;
        assert_eq!(prepared["has_conflicts"], false);
        assert_eq!(prepared["has_output"], true);
        assert_eq!(prepared["absorbed"], true);
        f.discard()?;
        let g = F::new()?;
        g.remote_put("keep.txt", "remote keep\n")?;
        g.push("remote only")?;
        let mut r = g.r();
        let prepared = g.prepare(&mut r)?;
        assert_eq!(prepared["has_output"], false);
        assert_eq!(prepared["absorbed"], false);
        g.discard()?;
        Ok(())
    }
    #[test]
    fn object_merge_rejects_rewrites_divergence_and_changed_source() -> Result<()> {
        let f = F::new()?;
        f.git(&f.work, &["checkout", "-q", "--orphan", "fresh"])?;
        f.git(&f.work, &["rm", "-rf", "-q", "."])?;
        atomic(f.work.join("orphan.txt"), "orphan\n")?;
        commit_all(&f.node, &f.work, "orphan")?;
        f.git(&f.work, &["push", "-q", "--force", "origin", "HEAD:main"])?;
        let (status, code) = fail(f.call("prepare", &f.r(), json!({})).unwrap_err());
        assert_eq!((status, code.as_str()), (409, "NO_COMMON_BASE"));
        let g = F::new()?;
        g.git(&g.work, &["checkout", "-q", "-b", "fork", "HEAD~1"])?;
        atomic(g.work.join("fork.txt"), "fork\n")?;
        commit_all(&g.node, &g.work, "fork")?;
        g.git(&g.work, &["push", "-q", "--force", "origin", "HEAD:main"])?;
        let (status, code) = fail(g.call("prepare", &g.r(), json!({})).unwrap_err());
        assert_eq!((status, code.as_str()), (409, "BASELINE_CHANGED"));
        let c = F::new()?;
        let mut r = c.r();
        c.prepare(&mut r)?;
        assert_eq!(c.call("compare", &r, json!({}))?, true);
        c.put("README.md", "changed after preview\n")?;
        assert_eq!(c.call("compare", &r, json!({}))?, false);
        c.discard()?;
        Ok(())
    }
    #[test]
    fn adapt_create_needs_only_operation_refs_and_discard_cleans_it() -> Result<()> {
        let f = F::new()?;
        f.put("README.md", "task\n")?;
        f.remote_put("README.md", "remote\n")?;
        f.push("remote conflict")?;
        let mut r = f.r();
        f.prepare(&mut r)?;
        assert!(!f.op_dir().join("candidate").exists());
        let name = format!("a-{}", uuid::Uuid::new_v4().simple());
        let path = f.call_named("adapt_create", &r, &name, json!({}))?;
        let root = PathBuf::from(path.as_str().context("path")?);
        let app = root.join("app");
        assert!(app.is_dir());
        assert_eq!(fs::read(app.join("README.md"))?, b"remote\n");
        for (pin, field) in [
            ("remote", "target"),
            ("task", "task_commit"),
            ("base", "base"),
        ] {
            let reference = format!("refs/worktree/workspace/{pin}");
            assert_eq!(
                f.git(&app, &["rev-parse", &reference])?,
                r[field].as_str().unwrap()
            );
        }
        assert_eq!(f.call_named("adapt_inspect", &r, &name, json!({}))?, path);
        f.call_named("adapt_check", &r, &name, json!({}))?;
        f.call("discard", &json!({}), json!({}))?;
        assert!(!root.exists());
        assert!(!f.op_dir().exists());
        assert!(f.refs()?.is_empty());
        assert!(!f
            .git(&f.repo, &["worktree", "list", "--porcelain"])?
            .contains(&name));
        Ok(())
    }
}
