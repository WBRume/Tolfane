use crate::{
    common::*,
    git::{branch, common, git, info, inspect, is_sha, raw, run},
};
pub fn register(
    root: &Path,
    task: &str,
    repos: &Value,
    roots: &[PathBuf],
    file: &Path,
) -> Result<Value> {
    let mut m = if file.exists() {
        read(file)?
    } else {
        ensure!(
            !root.exists() || fs::read_dir(root)?.next().is_none(),
            "TASK_DIRECTORY_ALREADY_EXISTS"
        );
        fs::create_dir_all(root)?;
        let v =
            json!({"task_id":task,"task_root":root,"repositories_input":repos,"repositories":[]});
        save(file, &v)?;
        v
    };
    ensure!(
        m["task_id"] == task && m["task_root"] == json!(root) && m["repositories_input"] == *repos,
        "TASK_BINDING_CONFLICT"
    );
    for r in arr(repos) {
        if arr(&m["repositories"])
            .iter()
            .any(|x| x["repository_id"] == r["repository_id"])
        {
            continue;
        }
        let meta = inspect(
            Path::new(s(&r["local_path"])),
            s(&r["configured_git_url"]),
            roots,
        )?;
        let base = Path::new(s(&meta["repo_root"]));
        let name = branch(s(&r["branch_name"]))?;
        git(base, &["check-ref-format", "--branch", name])?;
        git(
            base,
            &["fetch", "--no-tags", "--", s(&meta["matched_remote"]), name],
        )?;
        let mut sha = git(base, &["rev-parse", "--verify", "FETCH_HEAD^{commit}"])?;
        let target = data_path(root, s(&r["rel_path"]))?;
        let b = format!("workspace/task/{task}/{}", s(&r["repository_id"]));
        if target.exists() {
            ensure!(
                git(&target, &["branch", "--show-current"])? == b
                    && common(&target)? == common(base)?,
                "WORKTREE_OWNERSHIP_CONFLICT"
            );
            sha = git(&target, &["rev-parse", "HEAD"])?;
        } else {
            git(
                base,
                &[
                    "worktree",
                    "add",
                    "--no-checkout",
                    "-b",
                    &b,
                    &target.to_string_lossy(),
                    &sha,
                ],
            )?;
        }
        let mut item = r.clone();
        item["base_commit_sha"] = json!(sha);
        item["base_commit"] = info(&target, &sha)?;
        item["repo_root"] = json!(base);
        item["task_branch"] = json!(b);
        item["files_ready"] = json!(false);
        m["repositories"]
            .as_array_mut()
            .context("TASK_BINDING_CONFLICT")?
            .push(item);
        save(file, &m)?;
    }
    Ok(m)
}
pub fn checkout(root: &Path, mut m: Value, file: &Path, roots: &[PathBuf]) -> Result<Value> {
    ensure!(
        arr(&m["repositories_input"]).len() == arr(&m["repositories"]).len(),
        "TASK_BINDING_CONFLICT"
    );
    for i in 0..arr(&m["repositories"]).len() {
        let r = &m["repositories"][i];
        if r["files_ready"] != false {
            continue;
        }
        let path = data_path(root, s(&r["rel_path"]))?;
        ensure!(
            git(&path, &["branch", "--show-current"])? == r["task_branch"]
                && common(&path)? == common(&inside(s(&r["repo_root"]), roots)?)?
                && git(&path, &["rev-parse", "HEAD"])? == r["base_commit_sha"],
            "WORKTREE_OWNERSHIP_CONFLICT"
        );
        git(&path, &["checkout", "--force", s(&r["task_branch"]), "--"])?;
        ensure!(
            git(&path, &["rev-parse", "HEAD"])? == r["base_commit_sha"],
            "WORKTREE_PINNED_COMMIT_CHANGED"
        );
        m["repositories"][i]["files_ready"] = json!(true);
        save(file, &m)?;
    }
    Ok(m)
}
pub fn details(root: &Path, m: &Value) -> Result<Value> {
    let mut result = vec![];
    for r in arr(&m["repositories"]) {
        let mut v = json!({"repository_id":r["repository_id"]});
        if r["base_commit"].is_object() {
            v["base_commit"] = r["base_commit"].clone()
        } else if let Ok(commit) = info(
            &data_path(root, s(&r["rel_path"]))?,
            s(&r["base_commit_sha"]),
        ) {
            v["base_commit"] = commit
        }
        result.push(v)
    }
    Ok(json!({"repositories":result}))
}
pub fn release(root: &Path, t: &str, roots: &[PathBuf], file: &Path, owner: &Path) -> Result<()> {
    ensure!(
        root.ends_with(Path::new("tasks").join(t)),
        "TASK_BINDING_CONFLICT"
    );
    if file.exists() {
        let m = read(file)?;
        ensure!(
            m["task_root"] == json!(root) && m["task_id"] == t,
            "TASK_BINDING_CONFLICT"
        );
        let mut planned = vec![];
        for r in arr(&m["repositories"]) {
            let b = s(&r["task_branch"]);
            let base = inside(s(&r["repo_root"]), roots)?;
            let target = data_path(root, s(&r["rel_path"]))?;
            ensure!(
                b == format!("workspace/task/{t}/{}", s(&r["repository_id"])),
                "WORKTREE_OWNERSHIP_CONFLICT"
            );
            let registered = git(&base, &["worktree", "list", "--porcelain", "-z"])?
                .split('\0')
                .filter_map(|x| x.strip_prefix("worktree "))
                .any(|x| Path::new(x) == target);
            let pending = r["files_ready"] == false;
            if target.exists() {
                ensure!(
                    registered
                        && git(&target, &["branch", "--show-current"])? == b
                        && common(&target)? == common(&base)?,
                    "WORKTREE_OWNERSHIP_CONFLICT"
                );
                if pending {
                    ensure!(
                        git(&target, &["rev-parse", "HEAD"])? == r["base_commit_sha"],
                        "WORKTREE_OWNERSHIP_CONFLICT"
                    )
                } else {
                    ensure!(
                        git(&target, &["status", "--porcelain"])?.is_empty(),
                        "WORKTREE_HAS_CHANGES: 保留未提交修改，不能删除"
                    )
                }
            }
            planned.push((base, target, registered, b, pending))
        }
        for (base, target, registered, b, pending) in planned {
            if registered {
                let mut a = vec!["worktree", "remove"];
                if pending {
                    a.push("--force")
                }
                let path = target.to_string_lossy();
                a.push(&path);
                git(&base, &a)?;
            }
            if !git(&base, &["branch", "--list", b])?.is_empty() {
                git(&base, &["branch", "-D", b])?;
            }
        }
    } else {
        ensure!(!root.exists(), "TASK_BINDING_CONFLICT")
    }
    if root.exists() {
        if fs::read_dir(root)?.next().is_some() {
            let dest = child(root.parent().unwrap(), &format!(".delete/{t}"))?;
            ensure!(!dest.exists(), "TASK_ARCHIVE_PATH_CONFLICT");
            fs::create_dir_all(dest.parent().unwrap())?;
            fs::rename(root, dest)?
        } else {
            fs::remove_dir(root)?
        }
    }
    if owner.exists() {
        fs::remove_dir_all(owner)?
    }
    if file.exists() {
        fs::remove_file(file)?
    }
    Ok(())
}
fn clean(root: &Path, dir: &Path, keep: &[&str]) -> Result<()> {
    for e in fs::read_dir(dir)? {
        let path = e?.path();
        let rel = path
            .strip_prefix(root)?
            .to_string_lossy()
            .replace('\\', "/");
        if keep.contains(&rel.as_str()) {
            continue;
        }
        let m = path.symlink_metadata()?;
        if keep.iter().any(|v| v.starts_with(&format!("{rel}/"))) {
            ensure!(!link(&m), "INITIALIZATION_INPUT_SYMLINK");
            if m.is_dir() {
                clean(root, &path, keep)?
            }
        } else if m.is_dir() && !link(&m) {
            fs::remove_dir_all(path)?
        } else {
            fs::remove_file(path)?
        }
    }
    Ok(())
}
pub fn initialize(root: &Path, m: &Value, p: &Value) -> Result<Value> {
    if p["action"] == "clean" {
        let mut keep = vec![".git"];
        keep.extend(arr(&m["repositories"]).iter().map(|r| s(&r["rel_path"])));
        keep.extend(arr(&p["protected"]).iter().map(s));
        if !keep.contains(&".") {
            clean(root, root, &keep)?
        }
        return Ok(json!({"cleaned":true}));
    }
    let q = &p["repository"];
    let r = arr(&m["repositories"])
        .iter()
        .find(|r| {
            r["repository_id"] == q["repository_id"]
                && r["rel_path"] == q["rel_path"]
                && r["branch_name"] == q["branch"]
        })
        .context("INITIALIZATION_REPOSITORY_MISMATCH")?;
    let dir = data_path(root, s(&r["rel_path"]))?;
    let run = |args: &[&str]| {
        let mut a = vec![
            "-c",
            if cfg!(windows) {
                "core.hooksPath=NUL"
            } else {
                "core.hooksPath=/dev/null"
            },
        ];
        a.extend_from_slice(args);
        git(&dir, &a)
    };
    ensure!(
        Path::new(&run(&["rev-parse", "--show-toplevel"])?) == dir,
        "INITIALIZATION_WORKTREE_MISMATCH"
    );
    let start = Instant::now();
    if p["action"] == "fetch" {
        let from = format!(
            "refs/heads/{}",
            s(&q["branch"]).trim_start_matches("refs/heads/")
        );
        let to = format!(
            "refs/workspace/initialize/{}",
            sha(dir.to_string_lossy().as_bytes())
        );
        run(&["check-ref-format", &from])?;
        run(&[
            "fetch",
            "--no-tags",
            "--no-recurse-submodules",
            "--",
            s(&r["configured_git_url"]),
            &format!("+{from}:{to}"),
        ])?;
        let target = run(&["rev-parse", &format!("{to}^{{commit}}")])?;
        ensure!(
            !run(&["ls-tree", "-r", &target])?
                .lines()
                .any(|x| x.starts_with("160000 ")),
            "INITIALIZATION_SUBMODULE_UNSUPPORTED"
        );
        return Ok(json!({"target":target,"fetch_seconds":start.elapsed().as_secs_f64()}));
    }
    let target = s(&q["target"]);
    ensure!(
        p["action"] == "reset" && is_sha(target),
        "INITIALIZATION_TARGET_INVALID"
    );
    run(&["reset", "--hard", target])?;
    run(&["clean", "-ffdx", "--", "."])?;
    ensure!(
        run(&["rev-parse", "HEAD"])? == target
            && run(&[
                "status",
                "--porcelain",
                "--untracked-files=all",
                "--ignored"
            ])?
            .is_empty(),
        "INITIALIZATION_INCOMPLETE"
    );
    Ok(json!({"completed":true,"reset_seconds":start.elapsed().as_secs_f64()}))
}
pub fn apply(root: &Path, t: &str, p: &Value, roots: &[PathBuf]) -> Result<Value> {
    ensure!(
        !root.exists(),
        "PATCH_WORKTREE_EXISTS: inspect existing worktree before another application"
    );
    let mut inputs = vec![];
    for r in arr(&p["repositories"]) {
        inputs.push((
            r,
            decode(&json!({"content":r["patch"],"sha256":r["sha256"]}))?,
            data_path(root, s(&r["repo_slug"]))?,
        ))
    }
    fs::create_dir_all(root)?;
    let mut results = vec![];
    let mut status = "applied";
    for (r, bytes, target) in inputs {
        let meta = inspect(
            Path::new(s(&r["local_path"])),
            s(&r["configured_git_url"]),
            roots,
        )?;
        let cwd = Path::new(s(&meta["repo_root"]));
        let name = branch(s(&r["base_branch"]))?;
        let sha = s(&r["base_commit_sha"]);
        ensure!(is_sha(sha), "INVALID_PATCH_BASE");
        git(cwd, &["check-ref-format", "--branch", name])?;
        git(
            cwd,
            &["fetch", "--no-tags", "--", s(&meta["matched_remote"]), name],
        )?;
        git(
            cwd,
            &["rev-parse", "--verify", &format!("{sha}^{{commit}}")],
        )?;
        let b = format!("workspace/patch/{t}/{}", s(&r["repo_slug"]));
        git(
            cwd,
            &["worktree", "add", "-b", &b, &target.to_string_lossy(), sha],
        )?;
        let o = run(
            &target,
            &["apply", "--3way", "--whitespace=nowarn", "-"],
            &[],
            Some(&bytes),
        )?;
        let msg = String::from_utf8_lossy(&o.stderr);
        let result = if o.status.success() {
            "applied"
        } else {
            status = "conflict";
            status
        };
        results.push(json!({"repository_id":r["repository_id"],"path":target,"branch":b,"status":result,"message":msg.chars().skip(msg.chars().count().saturating_sub(2000)).collect::<String>()}))
    }
    Ok(json!({"repositories":results,"status":status}))
}
pub fn generate(root: &Path, m: &Value) -> Result<Value> {
    let mut repos = vec![];
    for r in arr(&m["repositories"]) {
        let cwd = data_path(root, s(&r["rel_path"]))?;
        let tmp = tempfile::tempdir()?;
        let index = tmp.path().join("index");
        let index = index.to_string_lossy();
        let cmd = |a: &[&str]| -> Result<String> {
            Ok(String::from_utf8_lossy(&raw(&cwd, a, &[("GIT_INDEX_FILE", &index)], None)?).into())
        };
        let base = s(&r["base_commit_sha"]);
        cmd(&["read-tree", base])?;
        let excluded = METADATA_DIRS.map(|dir| format!(":(exclude){dir}/**"));
        let mut all = vec!["."];
        all.extend(excluded.iter().map(String::as_str));
        let mut add = vec!["add", "-A", "--"];
        add.extend_from_slice(&all);
        cmd(&add)?;
        let diff = |options: &[&str], files: &[&str]| {
            let mut args = vec!["diff", "--cached", "--find-renames", base];
            args.extend_from_slice(options);
            args.push("--");
            args.extend_from_slice(files);
            cmd(&args)
        };
        let data = diff(&["--name-status", "-z"], &all)?;
        let mut list = data.split_terminator('\0');
        let mut files = vec![];
        let (mut adds, mut dels) = (0, 0);
        while let Some(code) = list.next() {
            let first = list.next().context("Invalid git status")?;
            let rename = code.starts_with(['R', 'C']);
            let mut scope = vec![first];
            let file = if rename {
                let next = list.next().context("Missing path")?;
                scope.push(next);
                next
            } else {
                first
            };
            let stats = diff(&["--numstat", "-z"], &scope)?;
            let mut fields = stats.split('\t');
            let a = fields.next().unwrap_or("");
            let d = fields.next().unwrap_or("");
            let binary = a == "-" || d == "-";
            let (a, d) = (
                a.parse::<usize>().unwrap_or(0),
                d.parse::<usize>().unwrap_or(0),
            );
            adds += a;
            dels += d;
            files.push(json!({"file_path":file,"change_type":match code.as_bytes()[0]{b'A'=>"added",b'D'=>"deleted",b'R'=>"renamed",_=>"modified"},"old_path":rename.then_some(first),"new_path":rename.then_some(file),"insertions":a,"deletions":d,"is_binary":binary,"diff_excerpt":diff(&[],&scope)?.chars().take(12000).collect::<String>()}));
        }
        if files.is_empty() {
            continue;
        }
        let patch = diff(&["--binary"], &all)?;
        repos.push(json!({"repository_id":r["repository_id"],"repo_url":r["repo_url"],"repo_name":if s(&r["repo_name"]).is_empty(){&r["rel_path"]}else{&r["repo_name"]},"repo_slug":r["rel_path"],"base_branch":r["branch_name"],"base_commit_sha":base,"cloud_task_branch":git(&cwd,&["branch","--show-current"])?,"cloud_head_sha":git(&cwd,&["rev-parse","HEAD"])?,"patch_text":patch,"sha256":sha(&patch),"changed_files_count":files.len(),"insertions":adds,"deletions":dels,"files":files}))
    }
    ensure!(!repos.is_empty(), "No changes in task worktree");
    Ok(json!({"repositories":repos}))
}
