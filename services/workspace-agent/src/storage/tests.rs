use super::*;
use tempfile::TempDir;

mod retries;

struct Setup {
    node: Node,
    _tmp: TempDir,
}
impl Setup {
    fn new() -> Result<Self> {
        Self::open(tempfile::tempdir()?, "worktree")
    }
    fn open(tmp: TempDir, kind: &str) -> Result<Self> {
        let node = Node::open(crate::Settings::testing(tmp.path().join("node"), kind))?;
        Ok(Self { node, _tmp: tmp })
    }
    fn repo(&self, name: &str) -> Result<PathBuf> {
        let path = self.node.root.join("imports").join(name);
        fs::create_dir(&path)?;
        git(&self.node, &path, &["init", "-b", "main"])?;
        fs::write(path.join("README.md"), b"stable\n")?;
        fs::write(path.join(".gitignore"), b"ignored/\n")?;
        fs::write(path.join("code.py"), b"value = 1\n")?;
        self.commit(&path, "base")?;
        Ok(path)
    }
    fn commit(&self, repo: &Path, message: &str) -> Result<String> {
        git(&self.node, repo, &["add", "-A"])?;
        git(
            &self.node,
            repo,
            &[
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "user.name=Test",
                "-c",
                "commit.gpgSign=false",
                "commit",
                "-m",
                message,
            ],
        )?;
        git::revision(&self.node, repo, "HEAD")
    }
    fn args(&self, repositories: Value) -> Value {
        json!({"workspace_path":self.node.root.join("workspaces/project"),"workspace_id":"owner","repositories":repositories,"exclusive":true})
    }
    fn start(&self, args: &Value, id: &str) -> Result<PathBuf> {
        let mut p = args.clone();
        p["task_id"] = json!(id);
        let rows = dispatch(&self.node, "task.register", &p)?;
        assert!(rows
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v.get("url").is_none() && v["sha"] == v["commit"]["sha"]));
        dispatch(&self.node, "task.materialize", &p)?;
        activate(&self.node, id)?;
        task_root(&self.node, id)
    }
    fn call(&self, op: &str, p: &Value) -> Result<Value> {
        dispatch(&self.node, op, p)
    }
}
#[test]
fn repositoryless_provision_replay_and_archive_ownership() -> Result<()> {
    let t = Setup::new()?;
    let args = t.args(json!([]));
    t.call("workspace.create", &args)?;
    t.call("workspace.create", &args)?;
    assert_eq!(
        t.call(
            "workspace.existing_dirs",
            &json!({"names":["missing","project"]})
        )?,
        json!(["project"])
    );
    let task = t.start(&args, "one")?;
    fs::write(task.join("report.md"), "body")?;
    assert_eq!(t.start(&args, "one")?, task);
    let old = t.node.root.join("trash/one");
    fs::create_dir(&old)?;
    assert_eq!(
        t.call("task.hibernate", &json!({"task_id":"one"}))?,
        json!(false)
    );
    t.call("task.release", &json!({"task_id":"one"}))?;
    t.call("task.release", &json!({"task_id":"one"}))?;
    assert!(old.is_dir() && !task.exists());
    let trash = fs::read_dir(t.node.root.join("trash"))?
        .flatten()
        .find(|e| e.path().join("report.md").exists())
        .context("Missing task archive")?;
    assert_eq!(fs::read(trash.path().join("report.md"))?, b"body");
    t.call("workspace.archive", &args)?;
    let mut newer = args.clone();
    newer["workspace_id"] = json!("other");
    t.call("workspace.create", &newer)?;
    t.call("workspace.archive", &args)?;
    assert!(Path::new(field(&args, "workspace_path")?).is_dir());
    assert!(t.call("workspace.create", &args).is_err());
    t.call("workspace.rollback_creation", &newer)?;
    let mut restore = args.clone();
    restore["restore"] = json!(true);
    t.call("workspace.archive", &restore)?;
    assert!(Path::new(field(&args, "workspace_path")?).is_dir());
    Ok(())
}
#[test]
fn refuses_unsafe_paths_remotes_and_deadlines() -> Result<()> {
    let t = Setup::new()?;
    for name in [
        "..", "../other", "a/b", "CON", "node.", "\0", ".git", "a\\..",
    ] {
        assert!(segment(name).is_err());
    }
    for name in [
        "../other",
        "--config",
        "-u",
        "ext::echo",
        "file:///outside",
        "ssh://-x/repo",
        "user@-host:data",
        "https://example.org/a\nb",
    ] {
        assert!(allowed_url(&t.node, name).is_err(), "{name}");
    }
    assert!(allowed_url(&t.node, pathstr(&t.node.root)?).is_err());
    assert!(t
        .call(
            "workspace.create",
            &json!({"workspace_path":t.node.root.join("workspaces/foo/bar")})
        )
        .is_err());
    assert_eq!(
        repo_key("https://USER@Git.EXAMPLE.org/a/"),
        repo_key("https://USER@git.example.org/a")
    );
    assert!(git_trial(
        &t.node,
        &t.node.root,
        &["version"],
        &[],
        &[],
        Instant::now()
    )
    .is_err());
    let mut cancelled = t.node.clone();
    cancelled.job = Some(std::sync::Arc::new(crate::state::Job {
        cancel: true.into(),
        events: tokio::sync::watch::channel(Value::Null).0,
    }));
    assert!(dispatch(&cancelled, "node.stats", &json!({})).is_err());
    Ok(())
}
#[test]
fn scan_fast_path_and_advancing_baselines() -> Result<()> {
    let t = Setup::new()?;
    let repo = t.repo("source")?;
    let spec = json!({"url":repo,"relative":"api","ref":"main"});
    let args = t.args(json!([spec]));
    let prepared = t.call("workspace.prepare_batch", &args)?;
    assert_eq!(prepared, t.call("workspace.prepare_batch", &args)?);
    let base = &prepared[0]["sha"];
    let mut query = json!({"workspace_path":args["workspace_path"],"repository":spec,"since":0});
    let first = t.call("workspace.scan_repository", &query)?;
    assert_eq!(&first["commit"], base);
    assert!(first["files"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["path"] == "code.py" && v["loc"] == 1));
    assert_eq!(first["commits"][0]["subject"], "base");
    query["known_commit"] = base.clone();
    assert_eq!(
        t.call("workspace.scan_repository", &query)?["unchanged"],
        true
    );
    fs::write(repo.join("code.py"), "v = 1\nw = 2\n")?;
    let tip = t.commit(&repo, "advance")?;
    let second = t.call("workspace.scan_repository", &query)?;
    assert_eq!(second["commit"], tip);
    assert!(second["files"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["path"] == "code.py" && v["loc"] == 2));
    assert_eq!(&t.call("workspace.baselines", &args)?[0]["sha"], base);
    t.start(&args, "b")?;
    assert_eq!(t.call("workspace.baselines", &args)?[0]["sha"], tip);
    query["pinned"] = base.clone();
    assert_eq!(
        t.call("workspace.scan_repository", &query)?["unchanged"],
        true
    );
    Ok(())
}
#[test]
fn rollback_unsafe_multi_repo_and_submodule() -> Result<()> {
    let t = Setup::new()?;
    let a = t.repo("safe")?;
    let b = t.repo("pointer")?;
    fs::write(b.join(".gitattributes"), "*.test filter=lfs\n")?;
    t.commit(&b, "lfs")?;
    let args = t.args(json!([{"url":a,"relative":"first"},{"url":b,"relative":"other"}]));
    let error = t.call("workspace.prepare_batch", &args).unwrap_err();
    assert_eq!(crate::failure(&error)["code"], "GIT_LFS_UNSUPPORTED");
    assert!(t.node.list("repos")?.is_empty());
    assert!(!Path::new(field(&args, "workspace_path")?).exists());
    assert_eq!(fs::read_dir(t.node.root.join("repos"))?.count(), 0);
    let head = git::revision(&t.node, &a, "HEAD")?;
    git(
        &t.node,
        &a,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            "160000",
            &head,
            "external",
        ],
    )?;
    git(
        &t.node,
        &a,
        &[
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "user.name=test",
            "-c",
            "commit.gpgSign=false",
            "commit",
            "-m",
            "gitlink",
        ],
    )?;
    let err = t.start(&t.args(json!([{"url":a}])), "bad").unwrap_err();
    assert_eq!(crate::failure(&err)["code"], "GIT_SUBMODULE_UNSUPPORTED");
    Ok(())
}
#[test]
fn rejects_cross_task_admin_and_unsafe_links() -> Result<()> {
    let t = Setup::new()?;
    let source = t.repo("source")?;
    let args = t.args(json!([{"url":source}]));
    let a = t.start(&args, "first")?;
    let b = t.start(&args, "second")?;
    let control = fs::read(a.join(".git"))?;
    fs::copy(b.join(".git"), a.join(".git"))?;
    assert!(activate(&t.node, "first").is_err());
    assert!(t.call("task.release", &json!({"task_id":"first"})).is_err());
    fs::write(a.join(".git"), control)?;
    activate(&t.node, "first")?;
    activate(&t.node, "second")?;
    let id = String::from_utf8(git_bytes(
        &t.node,
        &source,
        &["hash-object", "-w", "--stdin"],
        b"../outside",
        &[],
    )?)?;
    git(
        &t.node,
        &source,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            "120000",
            id.trim(),
            "escape",
        ],
    )?;
    git(
        &t.node,
        &source,
        &[
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "user.name=test",
            "-c",
            "commit.gpgSign=false",
            "commit",
            "-m",
            "outside",
        ],
    )?;
    let error = t.start(&args, "unsafe").unwrap_err();
    assert_eq!(crate::failure(&error)["code"], "GIT_UNSAFE_SYMLINK");
    Ok(())
}
fn lifecycle(t: &Setup) -> Result<()> {
    let source = t.repo("source")?;
    let args = t.args(json!([{"url":source,"relative":"api","ref":"main"}]));
    t.call("workspace.prepare_batch", &args)?;
    let (a, b) = std::thread::scope(|scope| {
        let first = scope.spawn(|| t.start(&args, "first"));
        let other = t.start(&args, "second");
        (first.join().unwrap(), other)
    });
    let old = a?.join("api");
    let active = b?.join("api");
    assert_eq!(git(&t.node, &old, &["status", "--short"])?, "");
    fs::write(old.join("committed.txt"), "committed\n")?;
    let head = t.commit(&old, "different task commit")?;
    fs::write(old.join("README.md"), "staged\n")?;
    git(&t.node, &old, &["add", "README.md"])?;
    fs::write(old.join("README.md"), b"working\r\n")?;
    fs::write(old.join("new.bin"), b"new\0data")?;
    fs::create_dir(old.join("ignored"))?;
    fs::write(old.join("ignored/build"), "skip")?;
    fs::write(old.parent().unwrap().join("input.md"), "task root")?;
    let index = git(&t.node, &old, &["write-tree"])?;
    let status = git(&t.node, &old, &["status", "--porcelain", "-z"])?;
    assert_eq!(t.call("task.hibernate", &json!({"task_id":"first"}))?, true);
    assert!(!old.exists());
    assert_eq!(fs::read(active.join("README.md"))?, b"stable\n");
    for i in 0..3 {
        fs::write(source.join("README.md"), format!("version {i}"))?;
        t.commit(&source, "advance")?;
        let new = t.start(&args, &format!("advance-{i}"))?;
        assert_eq!(
            fs::read_to_string(new.join("api/README.md"))?,
            format!("version {i}")
        );
        assert_eq!(git(&t.node, &new.join("api"), &["status", "--short"])?, "");
    }
    let pool = t
        .node
        .root
        .join("templates")
        .join(repo_key(pathstr(&source)?));
    let before = if xfs(&t.node) {
        Some(
            fs::read_dir(&pool)?
                .flatten()
                .map(|v| v.path())
                .collect::<BTreeSet<_>>(),
        )
    } else {
        None
    };
    activate(&t.node, "first")?;
    if let Some(before) = before {
        // The second task and three advances all still own their lower.
        // A cache limit may only evict an unmounted generation.
        assert_eq!(before.len(), 4);
        let restored = pool.join(&head);
        let mut after = fs::read_dir(pool)?
            .map(|p| p.map(|x| x.path()))
            .collect::<std::io::Result<BTreeSet<_>>>()?;
        assert!(after.remove(&restored));
        assert_eq!(after, before);
    }
    assert_eq!(git::revision(&t.node, &old, "HEAD")?, head);
    assert_eq!(git(&t.node, &old, &["write-tree"])?, index);
    assert_eq!(
        git(&t.node, &old, &["status", "--porcelain", "-z"])?,
        status
    );
    assert_eq!(fs::read(old.join("README.md"))?, b"working\r\n");
    assert_eq!(fs::read(old.join("new.bin"))?, b"new\0data");
    assert_eq!(
        fs::read(old.parent().unwrap().join("input.md"))?,
        b"task root"
    );
    assert!(!old.join("ignored").exists());
    Ok(())
}
#[test]
fn history_roundtrip_isolates_hot_checkouts() -> Result<()> {
    lifecycle(&Setup::new()?)
}
#[test]
#[cfg(target_os = "linux")]
fn xfs_history_roundtrip() -> Result<()> {
    if let Some(path) = std::env::var_os("TEST_XFS_ROOT") {
        lifecycle(&Setup::open(tempfile::tempdir_in(path)?, "xfs_reflink")?)?;
    }
    Ok(())
}

fn generations(t: &Setup) -> Result<()> {
    let node = &t.node;
    let source = t.repo("generations")?;
    let args = t.args(json!([{"url":source,"ref":"main"}]));
    t.call("workspace.prepare_batch", &args)?;
    let cold = t.start(&args, "cold")?;
    let active = t.start(&args, "active")?;
    let entry = entries(&task(node, "cold")?)?.remove(0);
    let key = &entry.key;
    let undo = "refs/workspace/undo/task-cold/history";
    fs::write(cold.join("README.md"), "changed\n")?;
    let head = t.commit(&cold, "saved task checkpoint")?;
    git(node, &entry.base, &["update-ref", undo, &head])?;
    git(
        node,
        &entry.base,
        &["update-ref", "refs/heads/user", &entry.sha],
    )?;
    fs::write(cold.join("README.md"), "unstaged\n")?;
    assert_eq!(t.call("task.hibernate", &json!({"task_id":"cold"}))?, true);
    let p = json!({"bound_urls":[source],"repo_pins":{key.clone():[entry.sha]},"references_at":100,"asset_refs":[]});
    t.call("node.collect", &p)?;
    t.call("node.collect", &json!({"bound_urls":[],"references_at":99}))?;
    let request = node.get("gc", "references")?.unwrap();
    assert_eq!(request["version"], 100);
    let extra = git(
        node,
        &entry.base,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=t@example.invalid",
            "commit-tree",
            &format!("{}^{{tree}}", entry.sha),
            "-m",
            "late",
        ],
    )?;
    let mut late = p.clone();
    late["repo_pins"][key] = json!([entry.sha, extra]);
    late["references_at"] = json!(101);
    t.call("node.collect", &late)?;
    let old_state = task(node, "cold")?;
    rotation::rotate(node, key, &entry.base, &request)?;
    let request = node.get("gc", "references")?.unwrap();
    let current = PathBuf::from(field(&node.get("repos", key)?.unwrap(), "current")?);
    assert_ne!(current, entry.base);
    assert_eq!(
        git::revision(
            node,
            &current,
            &format!("refs/workspace/maintenance/{extra}")
        )?,
        extra
    );
    git(node, &entry.base, &["update-ref", "refs/heads/user", &head])?;
    rotation::drain(node, key, &entry.base, &current, &request)?;
    // Simulate an interrupted migration after the destination refs were committed.
    node.put("tasks", "cold", &old_state)?;
    rotation::drain(node, key, &entry.base, &current, &request)?;
    assert_eq!(entries(&task(node, "active")?)?[0].base, entry.base);
    assert_eq!(entries(&task(node, "cold")?)?[0].base, current);
    assert_eq!(git::revision(node, &current, undo)?, head);
    assert_eq!(fs::read(active.join("README.md"))?, b"stable\n");
    t.call("task.release", &json!({"task_id":"active"}))?;
    rotation::drain(node, key, &entry.base, &current, &request)?;
    assert!(!entry.base.exists());
    assert_eq!(git::revision(node, &current, "refs/heads/user")?, entry.sha);
    let archived = git(
        node,
        &current,
        &[
            "for-each-ref",
            "--format=%(objectname)",
            "refs/workspace/retired",
        ],
    )?;
    assert!(archived.lines().any(|v| v == head));
    rotation::rotate(node, key, &current, &request)?;
    let next = PathBuf::from(field(&node.get("repos", key)?.unwrap(), "current")?);
    rotation::drain(node, key, &current, &next, &request)?;
    assert!(!current.exists());
    assert_eq!(git::revision(node, &next, undo)?, head);
    assert_eq!(
        git(
            node,
            &next,
            &[
                "for-each-ref",
                "--format=%(objectname)",
                "refs/workspace/retired"
            ]
        )?,
        archived
    );
    activate(node, "cold")?;
    assert_eq!(fs::read(cold.join("README.md"))?, b"unstaged\n");
    assert_eq!(git::revision(node, &cold, "HEAD")?, head);
    t.call("task.release", &json!({"task_id":"cold"}))?;
    assert!(git::revision(node, &next, undo).is_err());
    Ok(())
}
#[test]
fn preserves_undo_divergent_refs_and_hot_worktrees_through_two_generations() -> Result<()> {
    generations(&Setup::new()?)
}
#[test]
#[cfg(target_os = "linux")]
fn xfs_generations() -> Result<()> {
    if let Some(path) = std::env::var_os("TEST_XFS_ROOT") {
        generations(&Setup::open(tempfile::tempdir_in(path)?, "xfs_reflink")?)?;
    }
    Ok(())
}
#[test]
fn expired_previews_and_trash_skip_owners() -> Result<()> {
    let t = Setup::new()?;
    let n = &t.node;
    let trash = n.root.join("trash");
    for id in ["old", "fresh", "leased"] {
        let path = trash.join(id);
        fs::create_dir(&path)?;
        if id != "fresh" {
            n.put("trash", pathstr(&path)?, &json!(1))?;
        }
    }
    for (id, ready, relay) in [
        ("overdue", false, false),
        ("native", true, false),
        ("relay", true, true),
    ] {
        fs::create_dir(n.root.join("previews").join(id))?;
        n.put("previews",id,&json!({"boot_id":workspaces::boot_id(),"expires":1,"ready":ready,"entries":[],"relay":relay}))?;
    }
    let guard = n.lock("relay:relay");
    let lease = n.lock(&format!("trash:{}", pathstr(&trash.join("leased"))?));
    {
        let _g = guard.lock();
        let _leased = lease.lock();
        assert_eq!(
            t.call("node.purge_expired", &json!({}))?,
            json!({"trash":{"removed":1,"retained":1},"previews":{"removed":1,"retained":2}})
        );
    }
    let result = t.call("node.purge_expired", &json!({}))?;
    assert_eq!(result["previews"]["removed"], 1);
    assert_eq!(result["trash"]["removed"], 1);
    assert!(n.root.join("previews/native").is_dir() && trash.join("fresh").is_dir());
    assert!(!n.root.join("previews/relay").exists());
    let args = json!({"workspace_path":null,"repositories":[],"preview_id":"empty","relay":true});
    let view = t.call("workspace.preview_prepare", &args)?;
    assert!(Path::new(field(&view, "path")?).is_dir());
    t.call("workspace.preview_release", &args)?;
    assert!(t.call("workspace.preview_prepare", &args).is_err());
    Ok(())
}
#[test]
fn usage_singleflight_and_stale_asset_cleanup() -> Result<()> {
    let t = Setup::new()?;
    let n = &t.node;
    t.start(&t.args(json!([])), "a")?;
    for item in [
        "assets/a/doc/v1/readme",
        "assets/a/doc/v2/readme",
        "assets/a/doc/current/readme",
        "tasks/a/not-counted",
        "snapshots/ws_store/a_store/turn/index",
        "snapshots/collaboration/a/file",
    ] {
        let path = n.root.join(item);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(&path, vec![0x30; 4096])?;
        if item.contains("/v") {
            fs::File::options()
                .write(true)
                .open(path)?
                .set_modified(UNIX_EPOCH + Duration::from_secs(100))?;
        }
    }
    t.call("node.collect",&json!({"bound_urls":[],"repo_pins":{},"asset_refs":["workspace-asset://test-node/a/doc/v2/readme"]}))?;
    gc(n)?;
    assert!(!n.root.join("assets/a/doc/v1/readme").exists());
    assert!(n.root.join("assets/a/doc/v2/readme").exists());
    assert!(n.root.join("assets/a/doc/current/readme").exists());
    let initial = t.call("node.stats", &json!({"refresh_usage":true}))?;
    assert_eq!(initial["usage"]["status"], "scanning");
    let since = Instant::now();
    let current = loop {
        let row = t.call("node.stats", &json!({"refresh_usage":true}))?;
        if row["usage"]["status"] == "ready" {
            break row;
        }
        ensure!(
            since.elapsed() < Duration::from_secs(5),
            "Usage scan did not finish"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(current["tasks"]["hot"], 1);
    assert!(current["usage"]["retry_after_seconds"].as_u64().unwrap() > 0);
    assert_eq!(current["top_tasks"].as_array().unwrap().len(), 1);
    let task = &current["top_tasks"][0];
    assert_eq!(task["task_id"], "a");
    assert_eq!(
        task["bytes"].as_u64().unwrap(),
        ["assets", "snapshots_undo", "snapshots_collaboration"]
            .into_iter()
            .map(|k| task[k].as_u64().unwrap())
            .sum::<u64>()
    );
    assert!(task["snapshots_undo"].as_u64().unwrap() > 0);
    assert_eq!(
        current["namespaces"]["tasks"],
        json!({"item_count":1,"shared_reflink":false})
    );
    Ok(())
}
#[test]
fn multiple_repositories_restore_atomically_after_failure() -> Result<()> {
    let t = Setup::new()?;
    let a = t.repo("frontend")?;
    let b = t.repo("backend")?;
    fs::write(b.join(".gitattributes"), "README.md text eol=crlf\n")?;
    let oid = t.commit(&b, "expected CRLF checkout")?;
    git(&t.node, &b, &["tag", "pinned"])?;
    let references = t.call("workspace.refs", &json!({"url":b}))?;
    assert!(references
        .as_array()
        .unwrap()
        .contains(&json!(["TAG", "pinned", oid])));
    let args = t.args(json!([{"url":a,"relative":"web"},{"url":b,"relative":"api","ref_type":"TAG","ref":"pinned"}]));
    let root = t.start(&args, "both")?;
    assert_eq!(fs::read(root.join("api/README.md"))?, b"stable\r\n");
    fs::write(root.join("api/README.md"), b"stable\n")?;
    fs::write(root.join("api/中文.txt"), b"working bytes\r\n")?;
    let pending = t.node.root.join("snapshots/repository-updates/both/op");
    fs::create_dir_all(pending.join("candidate"))?;
    assert_eq!(t.call("task.hibernate", &json!({"task_id":"both"}))?, false);
    fs::remove_dir(pending.join("candidate"))?;
    fs::write(pending.join("journal"), b"completed")?;
    fs::write(root.join("web/extra"), "frontend")?;
    fs::write(root.join("api/extra"), "backend")?;
    let p = json!({"task_id":"both"});
    assert_eq!(t.call("task.hibernate", &p)?, true);
    let state = task(&t.node, "both")?;
    let mut broken = state.clone();
    broken["cold"]["api"]["commit"] = json!("bad");
    t.node.put("tasks", "both", &broken)?;
    assert!(activate(&t.node, "both").is_err());
    assert!(!root.exists());
    assert_eq!(task(&t.node, "both")?["cold_phase"], "COLD");
    t.node.put("tasks", "both", &state)?;
    activate(&t.node, "both")?;
    assert_eq!(fs::read(root.join("api/README.md"))?, b"stable\n");
    assert_eq!(fs::read(root.join("api/中文.txt"))?, b"working bytes\r\n");
    assert_eq!(fs::read(root.join("web/extra"))?, b"frontend");
    assert_eq!(fs::read(root.join("api/extra"))?, b"backend");
    Ok(())
}

#[test]
fn preview_owner_revocation_survives_failed_cleanup() -> Result<()> {
    let t = Setup::new()?;
    let source = t.repo("view")?;
    let commit = git::revision(&t.node, &source, "HEAD")?;
    let mut p = t.args(json!([{"url":source,"relative":"app"}]));
    p["preview_id"] = json!("review");
    p["pins"] = json!({"app":commit});
    let result = t.call("workspace.preview_prepare", &p)?;
    let root = Path::new(field(&result, "path")?);
    let control = root.join("app/.git");
    let original = fs::read(&control)?;
    assert_eq!(fs::read(root.join("app/README.md"))?, b"stable\n");
    fs::write(&control, "invalid")?;
    assert!(t.call("workspace.preview_release", &p).is_err());
    let state = t.node.get("previews", "review")?.unwrap();
    assert_eq!(state["ready"], false);
    assert_eq!(state["expires"], 0);
    assert!(t.call("workspace.preview_prepare", &p).is_err());
    fs::write(&control, original)?;
    assert_eq!(
        t.call("node.purge_expired", &json!({}))?["previews"]["removed"],
        1
    );
    assert!(!root.exists());
    assert!(t.node.get("previews", "review")?.is_none());
    Ok(())
}
#[test]
fn xfs_selection_refuses_unsupported_storage() -> Result<()> {
    #[cfg(target_os = "linux")]
    let temp = tempfile::tempdir_in("/dev/shm")?;
    #[cfg(not(target_os = "linux"))]
    let temp = tempfile::tempdir()?;
    assert!(Setup::open(temp, "xfs_reflink").is_err());
    Ok(())
}
