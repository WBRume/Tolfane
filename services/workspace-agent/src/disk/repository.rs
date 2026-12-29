//! Repository controls always resolve the checkout through the node's task registry.
use super::*;
use std::time::Instant;
pub fn oid(s: &str) -> Result<&str> {
    ensure!(
        matches!(s.len(), 40 | 64)
            && s.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
        "invalid commit id"
    );
    Ok(s)
}
pub fn inspect(t: &Task) -> Result<Value> {
    let mut result = json!({});
    for e in t.entries()? {
        let name = required(e, "relative")?;
        let repo = t.repo(name)?;
        let info = repo.git(&[
            "show",
            "-s",
            "--no-show-signature",
            "--format=%H%x00%an%x00%ae%x00%aI%x00%cn%x00%ce%x00%cI%x00%B",
            "HEAD",
            "--",
        ])?;
        let fields: Vec<_> = info.splitn(8, '\0').collect();
        ensure!(fields.len() == 8, "invalid commit");
        result[name] = json!({"branch":repo.git(&["rev-parse","--abbrev-ref","HEAD"])?,"head":{
            "sha":fields[0],"author_name":fields[1],"author_email":fields[2],"authored_at":fields[3],
            "committer_name":fields[4],"committer_email":fields[5],"committed_at":fields[6],"message":fields[7].trim()
        }});
    }
    Ok(result)
}

fn clean(root: &Path, dir: &Path, keep: &BTreeSet<String>) -> Result<()> {
    for e in fs::read_dir(absolute(dir)?)? {
        let path = e?.path();
        let name = portable(path.strip_prefix(root)?)?;
        if keep.contains(&name) {
            continue;
        }
        if keep.iter().any(|k| k.starts_with(&format!("{name}/"))) {
            if absolute(&path)?.is_dir() {
                clean(root, &path, keep)?
            }
        } else {
            absolute(dir)?;
            remove(&path)?;
        }
    }
    Ok(())
}
pub fn fetch(repo: &Repo, r: &Value) -> Result<String> {
    let url = storage::allowed_url(repo.node, required(r, "url")?)?;
    ensure!(
        storage::repo_key(&url) == storage::repo_key(required(repo.entry, "url")?),
        "repository URL mismatch"
    );
    let ns = if r["ref_type"] == "TAG" {
        "refs/tags/"
    } else {
        "refs/heads/"
    };
    let branch = required(r, "branch")?;
    let source = format!("{ns}{}", branch.strip_prefix(ns).unwrap_or(branch));
    repo.git(&["check-ref-format", &source])?;
    let dest = format!("refs/workspace/initialize/{}", sha(portable(&repo.path)?));
    repo.git(&[
        "fetch",
        "--no-tags",
        "--no-recurse-submodules",
        "--no-write-fetch-head",
        "--",
        &url,
        &format!("+{source}:{dest}"),
    ])?;
    let target = repo.git(&["rev-parse", "--verify", &format!("{dest}^{{commit}}")])?;
    storage::validate_commit(repo.node, &repo.base, &target)?;
    Ok(target)
}
pub fn initialize(t: &Task, p: &Value) -> Result<Value> {
    let names = strings(&p["repositories"])?;
    for name in &names {
        ensure!(t.repo(name)?.path.is_dir(), "missing repository");
    }
    let action = required(p, "action")?;
    if action == "verify" {
        return Ok(Value::Null);
    }
    if action == "clean" {
        let mut keep = BTreeSet::from([".git".to_string()]);
        for entry in t.entries()? {
            let name = required(entry, "relative")?;
            if name == "." {
                return Ok(Value::Null);
            }
            keep.insert(rel(name)?);
        }
        for name in strings(&p["protected"])? {
            keep.insert(rel(name)?);
        }
        clean(&t.root, &t.root, &keep)?;
        return Ok(Value::Null);
    }
    let entry = &p["repository"];
    let name = required(entry, "rel_path")?;
    ensure!(names.contains(&name), "repository not selected");
    let repo = t.repo(name)?;
    let lock = repo.gate()?;
    let _guard = lock.maintenance.write();
    let start = Instant::now();
    if action == "fetch" {
        let target = fetch(&repo, entry)?;
        return Ok(json!({"target":target,"fetch_seconds":start.elapsed().as_secs_f64()}));
    }
    ensure!(action == "reset", "unknown initialization");
    let target = oid(required(entry, "target")?)?;
    storage::validate_commit(t.node, &repo.base, target)?;
    repo.git(&["reset", "--hard", target])?;
    repo.git(&["clean", "-ffdx", "--", "."])?;
    ensure!(
        repo.git(&["rev-parse", "HEAD"])? == target
            && repo
                .git(&[
                    "status",
                    "--porcelain",
                    "--untracked-files=all",
                    "--ignored"
                ])?
                .is_empty(),
        "checkout is not clean"
    );
    Ok(json!({"completed":true,"reset_seconds":start.elapsed().as_secs_f64()}))
}
pub fn delta(t: &Task, p: &Value) -> Result<Value> {
    let repo = t.repo(required(p, "repository")?)?;
    let base = required(p, "baseline")?;
    let mut refs = vec![base];
    let files = match required(p, "source_type")? {
        "FILE_PATH" => true,
        "COMMIT" | "MR" => {
            refs.push(required(p, "source_ref")?);
            false
        }
        _ => bail!("invalid evidence type"),
    };
    ensure!(
        refs.iter()
            .all(|s| (4..=64).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_hexdigit())),
        "invalid evidence ref"
    );
    let resolve = |s: &str| {
        storage::git(
            t.node,
            &repo.base,
            &["rev-parse", "--verify", &format!("{s}^{{commit}}")],
        )
    };
    let lock = repo.gate()?;
    let _guard = lock.maintenance.write();
    if refs.iter().any(|s| resolve(s).is_err()) {
        let url = storage::allowed_url(t.node, required(repo.entry, "url")?)?;
        storage::git(
            t.node,
            &repo.base,
            &[
                "fetch",
                "--no-tags",
                "--no-recurse-submodules",
                "--no-write-fetch-head",
                "--refmap=",
                "--",
                &url,
                "+refs/heads/*:refs/workspace/fetch/delta/*",
            ],
        )?;
    }
    let commits = refs.into_iter().map(resolve).collect::<Result<Vec<_>>>()?;
    let bytes = if files {
        let names = strings(&p["paths"])?;
        ensure!(!names.is_empty(), "empty evidence paths");
        for s in &names {
            data_path(&repo.path, s)?;
        }
        let mut args = vec![
            "--literal-pathspecs",
            "diff",
            "--binary",
            "--find-renames",
            &commits[0],
            "--",
        ];
        args.extend(names);
        repo.bytes(&args)?
    } else {
        storage::git_bytes(
            t.node,
            &repo.base,
            &[
                "diff",
                "--binary",
                "--find-renames",
                &format!("{}..{}", commits[0], commits[1]),
                "--",
            ],
            &[],
            &[],
        )?
    };
    Ok(json!(String::from_utf8_lossy(&bytes)))
}

const EXCLUDE: &str = ":(exclude).workspace-meta/**";
/// An isolated index leaves staged changes untouched even if a command fails.
pub fn tree(repo: &Repo, base: Option<&str>) -> Result<String> {
    let dir = tempfile::tempdir()?;
    let index = portable(&dir.path().join("index"))?;
    let git = |args: &[&str]| {
        storage::git_bytes(
            repo.node,
            &repo.path,
            args,
            &[],
            &[("GIT_INDEX_FILE", &index)],
        )
    };
    if let Some(revision) = base {
        git(&["read-tree", oid(revision)?])?;
    } else {
        // Preserve index-only tracked paths (e.g. git add -f ignored files).
        fs::copy(inventory::index(repo)?, &index)?;
    }
    git(&["add", "-A", "--", ".", EXCLUDE])?;
    let tree = String::from_utf8(git(&["write-tree"])?)?;
    Ok(oid(tree.trim())?.to_string())
}
pub fn patch(t: &Task, p: &Value) -> Result<Value> {
    let repo = t.repo(required(p, "path")?)?;
    let head = repo.git(&["rev-parse", "HEAD"])?;
    let branch = repo.git(&["rev-parse", "--abbrev-ref", "HEAD"])?;
    let task = if branch == "HEAD" {
        format!("task/{}", t.id)
    } else {
        branch
    };
    let base = oid(p["baseline"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(required(repo.entry, "sha")?))?;
    let tree = tree(&repo, Some(base))?;
    let diff = |flag: &str| {
        repo.bytes(&[
            "diff",
            "--find-renames",
            flag,
            "-z",
            base,
            &tree,
            "--",
            ".",
            EXCLUDE,
        ])
    };
    let statuses = String::from_utf8(diff("--name-status")?)?;
    if statuses.is_empty() {
        return Ok(Value::Null);
    }
    let stats = String::from_utf8(diff("--numstat")?)?;
    let bytes = repo.bytes(&[
        "diff",
        "--binary",
        "--find-renames",
        base,
        &tree,
        "--",
        ".",
        EXCLUDE,
    ])?;
    let patch = String::from_utf8_lossy(&bytes);
    let mut it = statuses.split_terminator('\0');
    let mut nums = stats.split_terminator('\0');
    let mut hunks = patch.split("\ndiff --git ");
    let mut files = vec![];
    let (mut insertions, mut deletions) = (0u64, 0u64);
    while let Some(status) = it.next() {
        let first = it.next().context("missing file name")?;
        let rename = status.starts_with('R');
        let path = if rename {
            it.next().context("missing destination")?
        } else {
            first
        };
        let mut line = nums.next().context("missing stats")?.splitn(3, '\t');
        let a = line.next().context("additions")?;
        let d = line.next().context("deletions")?;
        if line.next() == Some("") {
            nums.next();
            nums.next();
        }
        let binary = a == "-" || d == "-";
        let add = if binary { 0 } else { a.parse::<u64>()? };
        let del = if binary { 0 } else { d.parse::<u64>()? };
        insertions += add;
        deletions += del;
        let change = match &status[..1] {
            "A" => "added",
            "D" => "deleted",
            "R" => "renamed",
            _ => "modified",
        };
        let mut excerpt = if files.is_empty() {
            String::new()
        } else {
            "diff --git ".to_owned()
        };
        if !binary {
            let part = hunks.next().unwrap_or_default();
            excerpt.extend(part.chars().take(12000));
            if part.chars().nth(12000).is_some() {
                excerpt.push_str("\n...<diff excerpt truncated>...");
            }
        } else {
            hunks.next();
            excerpt.clear();
        }
        files.push(json!({"file_path":path,"old_path":(rename||status=="D").then_some(first),"new_path":rename.then_some(path),"change_type":change,
    "insertions":add,"deletions":del,"is_binary":binary,"diff_excerpt":excerpt}));
    }
    Ok(
        json!({"base_repo_url":p["url"].as_str().or(repo.entry["url"].as_str()),"base_branch":p["branch"].as_str().filter(|s|!s.is_empty()).unwrap_or(string(&repo.entry["ref"])),
 "base_commit_sha":base,"cloud_task_branch":task,"cloud_head_sha":head,"patch_text":patch,"changed_files_count":files.len(),
 "insertions":insertions,"deletions":deletions,"files":files}),
    )
}
