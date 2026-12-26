//! Capture branch/HEAD, index and raw working bytes independently, before removing any files.
use super::*;
use std::io::{BufRead, BufReader, Write};

pub(super) fn reference(id: &str) -> String {
    format!("refs/workspace/hibernated/{id}")
}
fn preflight(node: &Node, work: &Path) -> Result<()> {
    let admin = PathBuf::from(git(node, work, &["rev-parse", "--absolute-git-dir"])?);
    for name in [
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "rebase-merge",
        "rebase-apply",
        "sequencer",
        "index.lock",
    ] {
        ensure!(
            !child(&admin, name)?.exists(),
            "Active repository operation"
        )
    }
    ensure!(
        git(node, work, &["ls-files", "-u"])?.is_empty(),
        "Unmerged paths"
    );
    Ok(())
}
fn commit(node: &Node, base: &Path, tree: &str, parents: &[&str]) -> Result<String> {
    let mut args = vec![
        "-c",
        "user.name=Workspace",
        "-c",
        "user.email=workspace@example.invalid",
        "-c",
        "commit.gpgSign=false",
        "commit-tree",
        tree,
    ];
    for parent in parents {
        args.extend(["-p", *parent]);
    }
    args.extend(["-m", "Workspace cold checkout"]);
    git(node, base, &args)
}
/// A separate index and highest-priority attributes ensure raw bytes survive EOL and filter rules.
fn shadow<T>(
    node: &Node,
    base: &Path,
    work: &Path,
    action: impl FnOnce(&[(&str, &str)]) -> Result<T>,
) -> Result<T> {
    let tmp = tempfile::tempdir_in(node.root.join("transfers"))?;
    let algo = git(node, base, &["rev-parse", "--show-object-format"])?;
    let shadow = tmp.path();
    git(
        node,
        shadow,
        &["init", "--bare", &format!("--object-format={algo}")],
    )?;
    let objects = child(base, "objects")?;
    fs::write(
        shadow.join("info/attributes"),
        b"* -text -filter -crlf -eol -ident -working-tree-encoding\n",
    )?;
    let ignore = child(base, "info/exclude")?;
    if ignore.is_file() {
        fs::copy(ignore, shadow.join("info/exclude"))?;
    }
    let env = [
        ("GIT_DIR", pathstr(shadow)?),
        ("GIT_WORK_TREE", pathstr(work)?),
        ("GIT_OBJECT_DIRECTORY", pathstr(&objects)?),
    ];
    action(&env)
}
fn capture(node: &Node, id: &str, e: &Entry, root: &Path) -> Result<Value> {
    let work = checkout(root, &e.relative)?;
    let base = e.base(node)?;
    let head = git::revision(node, &work, "HEAD")?;
    let branch = git::optional(node, &work, &["symbolic-ref", "--quiet", "HEAD"])?;
    let index = git(node, &work, &["write-tree"])?;
    let tree = shadow(node, base, &work, |env| {
        git_bytes(node, &work, &["read-tree", &index], &[], env)?;
        git_bytes(node, &work, &["add", "-A", "--", "."], &[], env)?;
        let result = git_bytes(node, &work, &["write-tree"], &[], env)?;
        Ok(String::from_utf8(result)?.trim().to_owned())
    })?;
    let staged = commit(node, base, &index, &[&head])?;
    let snapshot = commit(node, base, &tree, &[&head, &staged])?;
    validate_commit(node, base, &snapshot)?;
    validate_commit(node, base, &staged)?;
    git(node, base, &["update-ref", &reference(id), &snapshot])?;
    Ok(json!({"head":head,"commit":snapshot,"index":index,"ref":branch}))
}
fn extras(node: &Node, id: &str, root: &Path, list: &[Entry]) -> Result<()> {
    let directory = scoped(node, "cold", id)?;
    let tmp = tempfile::tempdir_in(node.root.join("transfers"))?;
    if !list.iter().any(|e| e.relative == ".") {
        let stream = walkdir::WalkDir::new(root)
            .min_depth(1)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| {
                let n = e.file_name().to_string_lossy();
                !(matches!(
                    n.as_ref(),
                    ".git" | "node_modules" | ".venv" | "__pycache__" | ".pytest_cache"
                ) || e.depth() == 1 && list.iter().any(|entry| entry.relative == n))
            });
        for item in stream {
            checkpoint(node)?;
            let item = item?;
            let path = absolute(item.path())?;
            let destination = tmp.path().join(path.strip_prefix(root)?);
            if item.file_type().is_dir() {
                fs::create_dir(&destination)?
            } else {
                ensure!(item.file_type().is_file(), "Unsupported task-root entry");
                let mut file = fs::File::open(&path)?;
                let target = fs::File::create_new(destination)?;
                let mut encoder = zstd::Encoder::new(target, 3)?;
                encoder.include_checksum(true)?;
                std::io::copy(&mut file, &mut encoder)?;
                let out = encoder.finish()?;
                out.set_permissions(file.metadata()?.permissions())?;
                out.sync_all()?;
            }
        }
    }
    if directory.exists() {
        fs::remove_dir_all(&directory)?
    }
    fs::rename(tmp.path(), directory)?;
    Ok(())
}
fn restore_extras(node: &Node, id: &str, root: &Path) -> Result<()> {
    let directory = scoped(node, "cold", id)?;
    for item in walkdir::WalkDir::new(&directory)
        .min_depth(1)
        .follow_links(false)
    {
        checkpoint(node)?;
        let item = item?;
        let path = absolute(item.path())?;
        let target = absolute(&root.join(path.strip_prefix(&directory)?))?;
        if item.file_type().is_dir() {
            fs::create_dir(&target)?;
        } else {
            ensure!(item.file_type().is_file(), "Invalid task archive");
            let mut file = fs::File::create_new(target)?;
            zstd::stream::copy_decode(fs::File::open(&path)?, &mut file)?;
            file.flush()?;
            file.set_permissions(path.metadata()?.permissions())?;
        }
    }
    Ok(())
}
fn clear(node: &Node, root: &Path, list: &[Entry]) -> Result<()> {
    for e in list {
        let work = checkout(root, &e.relative)?;
        tasks::remove(node, e.base(node)?, &work)?;
    }
    if root.exists() {
        fs::remove_dir_all(root)?
    }
    Ok(())
}
fn cool(node: &Node, id: &str, root: &Path, state: &mut Value, list: &[Entry]) -> Result<()> {
    if state["cold"].is_null() {
        for e in list {
            let work = checkout(root, &e.relative)?;
            verify(node, e.base(node)?, &work)?;
            preflight(node, &work)?;
        }
        let mut copies = json!({});
        for e in list {
            copies[&e.relative] = capture(node, id, e, root)?;
        }
        extras(node, id, root, list)?;
        state["cold"] = copies;
        state["cold_phase"] = json!("COOLING");
        node.put("tasks", id, state)?;
    }
    clear(node, root, list)?;
    state["cold_phase"] = json!("COLD");
    state["retry_count"] = json!(0);
    state["next_retry_at"] = json!(0);
    node.put("tasks", id, state)
}
pub(super) fn hibernate(node: &Node, id: &str, idle: f64) -> Result<Value> {
    let mut state = task(node, id)?;
    let list = entries(&state)?;
    let pending = child(&node.root, &format!("snapshots/repository-updates/{id}"))?;
    if pending.is_dir() {
        // A discarded candidate may leave its operation journal behind.
        for item in walkdir::WalkDir::new(&pending)
            .min_depth(2)
            .max_depth(2)
            .follow_links(false)
        {
            let item = item?;
            if item.file_type().is_dir() {
                return Ok(json!(false));
            }
        }
    }
    if !bool_field(&state, "ready")
        || list.is_empty()
        || state["next_retry_at"].as_u64().unwrap_or(0) > now()
    {
        return Ok(json!(false));
    }
    if state["cold"].is_null()
        && (now().saturating_sub(state["last_active_at"].as_u64().unwrap_or(0))
            < (idle.ceil() as u64)
            || now().saturating_sub(state["woke_at"].as_u64().unwrap_or(0)) < 60)
    {
        return Ok(json!(false));
    }
    let root = task_root(node, id)?;
    with_repos(node, list.iter().map(|e| e.key.clone()), || {
        if let Err(e) = cool(node, id, &root, &mut state, &list) {
            let retry = state["retry_count"].as_u64().unwrap_or(0).min(5) + 1;
            state["retry_count"] = json!(retry);
            state["next_retry_at"] = json!(now() + 60 * (1u64 << retry));
            node.put("tasks", id, &state)?;
            return Err(e);
        }
        Ok(json!(true))
    })
}
// Git repeats the full path for every requested attribute. Keep both the input
// and output bounded independently of the number of files in the checkout.
fn batches(
    mut files: impl BufRead,
    limit: usize,
    mut visit: impl FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    let mut names = Vec::new();
    loop {
        let n = files.read_until(0, &mut names)?;
        if n == 0 {
            if !names.is_empty() {
                visit(&names)?;
            }
            return Ok(());
        }
        ensure!(n > 1 && names.last() == Some(&0), "Invalid tracked path");
        if names.len() >= limit {
            visit(&names)?;
            names.clear();
        }
    }
}
fn restore_attributes(node: &Node, work: &Path, raw: &str, env: &[(&str, &str)]) -> Result<()> {
    let tracked = git_output(node, work, &["ls-files", "-z"], &[], env)?;
    let mut fresh = false;
    batches(BufReader::new(tracked), 2 * 1024 * 1024, |names| {
        checkpoint(node)?;
        let attrs = git_output(
            node,
            work,
            &[
                "check-attr",
                "-z",
                "--stdin",
                "text",
                "eol",
                "filter",
                "ident",
                "working-tree-encoding",
                "crlf",
            ],
            names,
            &[],
        )?;
        let mut fields = BufReader::new(attrs);
        let mut bytes = Vec::new();
        let mut rewrite = Vec::new();
        for name in names.split_inclusive(|b| *b == 0) {
            let mut restore = false;
            for _ in 0..6 {
                bytes.clear();
                fields.read_until(0, &mut bytes)?;
                ensure!(bytes == name, "Mismatched checkout attribute path");
                bytes.clear();
                ensure!(
                    fields.read_until(0, &mut bytes)? > 1,
                    "Missing Git attribute"
                );
                bytes.clear();
                fields.read_until(0, &mut bytes)?;
                ensure!(bytes.last() == Some(&0), "Missing Git attribute value");
                restore |= bytes != b"unset\0" && bytes != b"unspecified\0";
            }
            if restore {
                rewrite.extend_from_slice(name);
            }
        }
        ensure!(
            fields.fill_buf()?.is_empty(),
            "Trailing checkout attributes"
        );
        if !rewrite.is_empty() {
            if !fresh {
                git_bytes(node, work, &["read-tree", "--empty"], &[], env)?;
                git_bytes(node, work, &["read-tree", raw], &[], env)?;
                fresh = true;
            }
            git_bytes(
                node,
                work,
                &["checkout-index", "--force", "-z", "--stdin"],
                &rewrite,
                env,
            )?;
        }
        Ok(())
    })
}
fn restore(node: &Node, id: &str, root: &Path, state: &Value, list: &[Entry]) -> Result<()> {
    if !list.iter().any(|v| v.relative == ".") {
        fs::create_dir(root)?;
    }
    for e in list {
        let base = e.base(node)?;
        let work = checkout(root, &e.relative)?;
        let cold = &state["cold"][&e.relative];
        let head = field(cold, "head")?;
        let staged = field(cold, "index")?;
        let raw = field(cold, "commit")?;
        ensure!(
            git::oid(head) && git::oid(staged) && git::oid(raw),
            "Invalid cold snapshot"
        );
        let branch = format!("refs/heads/task/{id}");
        let detached = cold["ref"] != branch || git::revision(node, base, &branch)? != head;
        validate_commit(node, base, head)?;
        validate_commit(node, base, raw)?;
        tasks::add(node, id, base, &work, head, detached)?;
        pool::prepare(node, base, head, Some(&work), true)?;
        shadow(node, base, &work, |env| {
            // Index stat data is temporary. Compare the pre-populated checkout against the raw tree before installing it.
            let shadow = Path::new(env[0].1);
            let live = git(
                node,
                &work,
                &["rev-parse", "--path-format=absolute", "--git-path", "index"],
            )?;
            fs::copy(absolute(Path::new(&live))?, shadow.join("index"))?;
            git_bytes(node, &work, &["read-tree", "--reset", "-u", raw], &[], env)?;
            // Paths subject to checkout attributes can have different bytes even if the Git object stayed identical.
            restore_attributes(node, &work, raw, env)
        })?;
        git(node, &work, &["read-tree", staged])?;
    }
    restore_extras(node, id, root)
}
pub(super) fn wake(
    node: &Node,
    id: &str,
    root: &Path,
    state: &mut Value,
    list: &[Entry],
) -> Result<()> {
    state["cold_phase"] = json!("WAKING");
    node.put("tasks", id, state)?;
    clear(node, root, list)?;
    if let Err(e) = restore(node, id, root, state, list) {
        let mut cleanup = node.clone();
        cleanup.job = None;
        clear(&cleanup, root, list)?;
        state["cold_phase"] = json!("COLD");
        node.put("tasks", id, state)?;
        return Err(e);
    }
    state["cold_phase"] = json!("HOT");
    state["cold"] = Value::Null;
    state["woke_at"] = json!(now());
    state["last_active_at"] = json!(now());
    node.put("tasks", id, state)?;
    let _ = fs::remove_dir_all(scoped(node, "cold", id)?);
    Ok(())
}

#[test]
fn checkout_batches_are_binary_safe_and_preserve_whole_paths() -> Result<()> {
    let input = b"x\0y\0one\nlong\tname\0\xff\0";
    let mut calls = vec![];
    batches(&input[..], 4, |v| {
        calls.push(v.to_vec());
        Ok(())
    })?;
    assert_eq!(calls.len(), 3);
    assert_eq!(calls.concat(), input);
    assert_eq!(calls[1], b"one\nlong\tname\0");
    assert!(batches(&b"unterminated"[..], 2, |_| Ok(())).is_err());
    Ok(())
}
