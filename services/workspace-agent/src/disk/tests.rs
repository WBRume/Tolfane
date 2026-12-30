use super::*;
struct Fixture {
    node: Node,
    root: PathBuf,
    upstream: PathBuf,
    repo: PathBuf,
    baseline: String,
    _dir: tempfile::TempDir,
}
fn commit(n: &Node, dir: &Path) -> Result<String> {
    storage::git(n, dir, &["add", "-A"])?;
    storage::git(
        n,
        dir,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            "baseline",
        ],
    )?;
    storage::git(n, dir, &["rev-parse", "HEAD"])
}
impl Fixture {
    fn new(git: bool) -> Result<Self> {
        Self::open(tempfile::tempdir()?, "worktree", git)
    }
    fn open(dir: tempfile::TempDir, strategy: &str, git: bool) -> Result<Self> {
        let node = Node::open(crate::Settings::testing(dir.path().join("node"), strategy))?;
        let upstream = node.root.join("imports/origin");
        let root = node.root.join("tasks/task");
        let repo = root.join("app");
        let mut repos = vec![];
        let mut baseline = String::new();
        if git {
            fs::create_dir_all(&upstream)?;
            storage::git(&node, &upstream, &["init", "-b", "main"])?;
            fs::write(upstream.join("README.md"), b"baseline\n")?;
            fs::write(upstream.join(".gitignore"), b"ignored/\n")?;
            fs::write(upstream.join(".gitattributes"), b"*.md text eol=lf\n")?;
            baseline = commit(&node, &upstream)?;
            repos.push(json!({"relative":"app","url":upstream,"ref":"main","ref_type":"BRANCH"}));
        }
        let p = json!({"task_id":"task","workspace_path":node.root.join("workspaces/demo"),"repositories":repos});
        storage::dispatch(&node, "task.register", &p)?;
        storage::dispatch(&node, "task.materialize", &p)?;
        Ok(Self {
            node,
            root,
            repo,
            upstream,
            baseline,
            _dir: dir,
        })
    }
    fn call(&self, op: &str, mut p: Value) -> Result<Value> {
        p["task_id"] = json!("task");
        dispatch(&self.node, &format!("task.{op}"), &p)
    }
    fn collab(&self, action: &str, data: Value) -> Result<Value> {
        self.call("collaboration", json!({"action":action,"data":data}))
    }
    fn snapshot(&self) -> Result<Value> {
        self.call(
            "snapshot_create",
            json!({"workspace_id":"workspace","provider":"none","seed_initial":true}),
        )
    }
    fn repositories(&self) -> Value {
        json!([{"task_repository_id":"repo","base_commit_sha":self.baseline,"rel_path":"app"}])
    }
    fn put(&self, path: &str, bytes: &[u8]) -> Result<Value> {
        let id = sha(bytes);
        atomic(binary::object(&self.node, "task", &id)?, bytes)?;
        let hash = blobs::process(bytes, std::io::sink(), "", blobs::MAX)?;
        Ok(
            json!({"path":path,"sha256":id,"content_sha256":hash.content,"size":hash.size,"mode":"100644"}),
        )
    }
}
#[test]
fn private_turn_and_compensation_preserve_repository_free_files() -> Result<()> {
    let f = Fixture::new(false)?;
    atomic(f.root.join("docs/a.md"), "draft")?;
    atomic(f.root.join(".env"), "secret")?;
    let snap = f.snapshot()?;
    let checkpoint = required(&snap, "root")?;
    let path = Path::new(checkpoint);
    let apply = |p: &Path| f.call("snapshot", json!({"action":"restore","checkpoint":p}));
    assert!(apply(&path.join("recovery-worktree-invalid")).is_err());
    assert!(apply(&path.join("../other")).is_err());
    atomic(f.root.join("docs/a.md"), "finished")?;
    atomic(f.root.join("docs/new.txt"), "temporary")?;
    fs::remove_file(f.root.join(".env"))?;
    apply(path)?;
    assert_eq!(fs::read(f.root.join(".env"))?, b"secret");
    assert_eq!(fs::read(f.root.join("docs/a.md"))?, b"draft");
    assert!(!f.root.join("docs/new.txt").exists());
    f.call("snapshot",json!({"action":"restore","checkpoint":path.join("current-worktree"),"backup":path.join("current-recovery-worktree")}))?;
    assert_eq!(fs::read(f.root.join("docs/a.md"))?, b"finished");
    assert!(!f.root.join(".env").exists());
    assert!(f.call("snapshot_create",json!({"provider":"none","workspace_id":"workspace","pinned":{"key":sha("forged"),"task_root":f.root}})).is_err());
    f.call("prune", json!({"workspace_id":"workspace","keep":[path]}))?;
    assert_eq!(
        f.call("snapshot", json!({"action":"exists","checkpoint":path}))?,
        true
    );
    f.call("snapshot", json!({"action":"cleanup","checkpoint":path}))?;
    assert_eq!(
        f.call("snapshot", json!({"action":"exists","checkpoint":path}))?,
        false
    );
    f.node.delete("tasks", "task")?;
    f.call("archive_snapshots", json!({"workspace_id":"workspace"}))?;
    assert!(!f.node.root.join("snapshots/blobs/task").exists());
    Ok(())
}
#[test]
fn changed_documents_scope_and_workspace_review() -> Result<()> {
    let f = Fixture::new(false)?;
    atomic(f.root.join("docs/old.md"), "old")?;
    let snap = f.snapshot()?;
    let documents = |action: &str, path: &str, section: &str| {
        f.call("documents",json!({"action":action,"roots":["docs","docs/specs"],"initial":snap["root"],"path":path,"section":section,"content":"# spec"}))
    };
    let spec = "docs/specs/one.markdown";
    documents("save", spec, "specs")?;
    assert_eq!(documents("read", spec, "specs")?["content"], "# spec");
    assert!(documents("read", spec, "plans").is_err());
    assert!(documents("read", "else/foo.md", "plans").is_err());
    assert!(documents("save", "docs/../x.md", "plans").is_err());
    assert!(documents("save", "docs/file.bin", "plans").is_err());
    let docs = documents("list", "", "")?;
    assert_eq!(docs["specs"].as_array().unwrap().len(), 1);
    assert_eq!(docs["plans"], json!([]));
    let rules = f.call("rules", json!({"entries":["docs","docs/specs"]}))?;
    assert_eq!(rules.as_array().unwrap().len(), 2);
    atomic(f.root.join("dist/demo.html"), "demo")?;
    atomic(f.root.join(".env"), "secret")?;
    let review = |running, generation| {
        f.collab("workspace_review",json!({"checkpoint":snap["root"],"generation":generation,"revision":3,"running":running,"repository_paths":[]}))
    };
    let rows = review(false, 1)?;
    assert_eq!(rows[0].as_array().unwrap().len(), 2);
    fs::remove_file(f.root.join(spec))?;
    assert_eq!(review(true, 1)?[0], rows[0]);
    assert_eq!(review(true, 2)?, json!([[], true]));
    assert_eq!(review(false, 2)?[0].as_array().unwrap().len(), 1);
    Ok(())
}
#[test]
fn spec_version_is_immutable_and_task_scoped() -> Result<()> {
    let f = Fixture::new(false)?;
    let source = binary::asset(&f.node, "task", "asset", "v1", "plan.md")?;
    atomic(&source, "v1")?;
    let request = json!({"asset_id":"asset","version_id":"v1","name":"plan.md"});
    let path = f.call("spec_materialize", request.clone())?;
    assert_eq!(f.call("spec_materialize", request.clone())?, path);
    atomic(&source, "v2")?;
    assert!(f.call("spec_materialize", request.clone()).is_err());
    f.call("asset_remove", request)?;
    assert_eq!(fs::read(path.as_str().unwrap())?, b"v1");
    assert!(!source.exists());
    Ok(())
}
#[test]
fn runtime_skills_preserved_and_rejected_writes_are_atomic() -> Result<()> {
    let f = Fixture::new(false)?;
    let entry = |path: &str, bytes: &[u8]| json!({"path":format!(".agents/skills/{path}"),"sha256":sha(bytes),"content":STANDARD.encode(bytes)});
    let manifest = |items: Value| {
        entry(
            ".workspace-runtime-skills.json",
            json!({"version":1,"items":items}).to_string().as_bytes(),
        )
    };
    let item = json!({"skill_id":"one","materialized_dir":"demo","name":"Demo"});
    let replace = |files: Value| {
        f.call(
            "skills",
            json!({"root":".agents/skills","preserve":true,"files":files}),
        )
    };
    let view = || {
        f.call(
            "skill_file",
            json!({"root":".agents/skills","action":"manifest"}),
        )
    };
    replace(json!([
        manifest(json!([item])),
        entry("demo/SKILL.md", b"local knowledge")
    ]))?;
    assert_eq!(view()?, json!({"folders":["demo"],"items":[item]}));
    assert!(replace(json!([entry("../escape", b"bad")])).is_err());
    replace(json!([manifest(json!([]))]))?;
    assert_eq!(view()?["items"][0]["skill_id"], "one");
    assert_eq!(
        fs::read(f.root.join(".agents/skills/demo/SKILL.md"))?,
        b"local knowledge"
    );
    Ok(())
}
#[test]
fn captured_delivery_excludes_private_files_and_undo_restores_index_after_hibernation() -> Result<()>
{
    let f = Fixture::new(true)?;
    let readme = f.repo.join("README.md");
    atomic(&readme, "staged\n")?;
    storage::git(&f.node, &f.repo, &["add", "README.md"])?;
    atomic(&readme, "working\n")?;
    for path in [
        "ignored/secret",
        ".env.local",
        ".workspace-meta/restricted",
        ".foo-sync/excluded",
    ] {
        atomic(f.repo.join(path), "secret")?;
    }
    atomic(f.root.join("only.txt"), "private")?;
    let data = json!({"repositories":f.repositories(),"snapshot_id":"one"});
    let delivery = f.collab("capture_initial", data.clone())?;
    let raw = zstd::decode_all(&STANDARD.decode(required(&delivery, "packed")?)?[..])?;
    assert_eq!(sha(&raw), delivery["digest"]);
    assert_eq!(delivery["changes"][0]["files"].as_array().unwrap().len(), 1);
    let files: Value = serde_json::from_slice(&raw)?;
    assert_eq!(files[0]["files"].as_array().unwrap().len(), 3);
    let descriptor = f.collab("record", json!({"snapshot_id":"one"}))?;
    let snap = f.call(
        "snapshot_create",
        json!({"workspace_id":"workspace","provider":"none","pinned":descriptor["worktree"]}),
    )?;
    let before = f.collab(
        "checkpoint",
        json!({"repositories":f.repositories(),"checkpoint":snap["root"]}),
    )?;
    assert_eq!(files, before);
    let committed = f.collab("committed", data.clone())?;
    assert_eq!(committed, f.collab("committed", data)?);
    let id = &committed[0]["files"][2]["sha256"];
    atomic(&readme, "changed\n")?;
    fs::remove_file(f.root.join("only.txt"))?;
    storage::git(&f.node, &f.repo, &["reset", "--hard", "HEAD"])?;
    storage::dispatch(&f.node, "task.hibernate", &json!({"task_id":"task"}))?;
    assert!(!f.repo.exists());
    assert_eq!(
        fs::read(binary::object(&f.node, "task", string(id))?)?,
        b"baseline\n"
    );
    assert!(!f.repo.exists());
    storage::dispatch(&f.node, "task.activate", &json!({"task_id":"task"}))?;
    f.call(
        "snapshot",
        json!({"action":"restore","checkpoint":snap["root"]}),
    )?;
    assert_eq!(fs::read(&readme)?, b"working\n");
    assert_eq!(fs::read(f.root.join("only.txt"))?, b"private");
    assert_eq!(
        storage::git(&f.node, &f.repo, &["show", ":README.md"])?,
        "staged"
    );
    Ok(())
}
#[test]
fn handoff_checks_entire_input_before_install_and_replays_once() -> Result<()> {
    let f = Fixture::new(true)?;
    let before = f.put("README.md", b"baseline\r\n")?;
    let after = f.put("README.md", b"updated\r\n")?;
    let new = f.put("a/b.txt", b"new")?;
    let manifest = |files: Value| json!({"task_id":"task","submission_id":"submission","repositories":[{"rel_path":"app","task_repository_id":"repo","files":files}]});
    let baseline = manifest(json!([before]));
    let target = manifest(json!([after, new]));
    let apply = |target: &Value, recover: bool| {
        f.collab(
            "apply",
            json!({"baseline":baseline,"target":target,"operation_id":"handoff","recover":recover}),
        )
    };
    let readme = f.repo.join("README.md");
    atomic(&readme, "external edit")?;
    assert!(apply(&target, false).is_err());
    assert!(!f.repo.join("a/b.txt").exists());
    atomic(&readme, "baseline\n")?;
    let mut bad = target.clone();
    bad["repositories"][0]["files"][1]["sha256"] = json!(sha("missing"));
    assert!(apply(&bad, false).is_err());
    assert_eq!(fs::read(&readme)?, b"baseline\n");
    apply(&target, false)?;
    assert_eq!(fs::read(&readme)?, b"updated\n");
    let journal = f.collab("read_journal", json!({"operation_id":"handoff"}))?;
    assert_eq!(journal["status"], "COMPLETED");
    let mut interrupted = journal.clone();
    interrupted["status"] = json!("APPLYING");
    f.node.put("disk:task:journals", "handoff", &interrupted)?;
    fs::remove_file(f.repo.join("a/b.txt"))?;
    assert!(apply(&target, false).is_err());
    apply(&target, true)?;
    assert_eq!(fs::read(f.repo.join("a/b.txt"))?, b"new");
    assert!(apply(&baseline, true).is_err());
    assert_eq!(
        f.collab("input_journals", json!({"submission_id":"submission"}))?,
        json!([journal])
    );
    Ok(())
}
#[test]
fn patch_evidence_and_initialization_leave_index_untouched() -> Result<()> {
    let f = Fixture::new(true)?;
    let p = json!({"path":"app","branch":"main","baseline":f.baseline});
    assert!(f.call("patch", p.clone())?.is_null());
    atomic(f.repo.join("README.md"), "my edits\n")?;
    atomic(f.repo.join("bin.dat"), [0, 1, 2])?;
    atomic(f.repo.join(".workspace-meta/state"), "not delivered")?;
    let patch = f.call("patch", p)?;
    assert_eq!(patch["changed_files_count"], 2);
    assert!(patch["patch_text"]
        .as_str()
        .unwrap()
        .contains("GIT binary patch"));
    assert_eq!(storage::git(&f.node, &f.repo, &["diff", "--cached"])?, "");
    let evidence=f.call("human_delta",json!({"repository":"app","source_type":"FILE_PATH","baseline":f.baseline,"paths":["README.md"]}))?;
    assert!(evidence.as_str().unwrap().contains("+my edits"));
    assert_eq!(
        f.call("inspect", json!({}))?["app"]["head"]["sha"],
        f.baseline
    );
    let init = |action: &str| {
        f.call("initialize",json!({"action":action,"repositories":["app"],"protected":["docs/keep"],"repository":{"rel_path":"app","target":f.baseline,"url":f.upstream,"branch":"main"}}))
    };
    atomic(f.root.join("docs/keep"), "pin")?;
    atomic(f.root.join("docs/remove"), "delete")?;
    init("clean")?;
    assert!(f.root.join("docs/keep").is_file() && !f.root.join("docs/remove").exists());
    assert_eq!(init("fetch")?["target"], f.baseline);
    init("reset")?;
    assert_eq!(fs::read(f.repo.join("README.md"))?, b"baseline\n");
    Ok(())
}
#[test]
fn linked_conflict_review_and_adaptation_install_only_after_confirmation() -> Result<()> {
    let f = Fixture::new(true)?;
    atomic(f.repo.join("README.md"), "task\n")?;
    atomic(f.upstream.join("README.md"), "remote\n")?;
    let head = commit(&f.node, &f.upstream)?;
    let id = uuid::Uuid::new_v4();
    let update = |action: &str, r: &Value, name: &str, options: Value| {
        f.call("repository_update",json!({"operation_id":id,"candidate":name,"action":action,"repository":r,"options":options}))
    };
    let mut r = json!({"rel_path":"app","url":f.upstream,"branch":"main","baseline":f.baseline});
    let prepared = update("prepare", &r, "candidate", json!({}))?;
    assert_eq!(prepared["target"], head);
    r.as_object_mut()
        .unwrap()
        .extend(prepared.as_object().unwrap().clone());
    let review = |action: &str, r: &Value| {
        update(
            action,
            r,
            "candidate",
            json!({"path":"README.md","choice":"edit","text":"combined\n"}),
        )
    };
    assert_eq!(review("list", &r)?[0]["conflict"], true);
    let versions = review("detail", &r)?;
    assert_eq!(versions["versions"]["task"]["text"], "task\n");
    assert_eq!(versions["versions"]["remote"]["text"], "remote\n");
    assert!(review("finish", &r).is_err());
    let name = format!("a-{}", uuid::Uuid::new_v4().simple());
    let path = update("adapt_create", &r, &name, json!({}))?;
    assert_eq!(update("adapt_inspect", &r, &name, json!({}))?, path);
    update("adapt_check", &r, &name, json!({}))?;
    r = review("resolve", &r)?;
    assert_eq!(review("conflicts", &r)?, false);
    r["candidate"] = review("finish", &r)?;
    assert_eq!(fs::read(f.repo.join("README.md"))?, b"task\n");
    assert_eq!(review("compare", &r)?, true);
    review("install", &r)?;
    assert_eq!(fs::read(f.repo.join("README.md"))?, b"combined\n");
    assert_eq!(
        storage::git(&f.node, &f.repo, &["rev-parse", "HEAD"])?,
        head
    );
    review("discard", &r)?;
    assert!(!Path::new(path.as_str().unwrap()).exists());
    Ok(())
}
#[test]
fn private_names_and_portability_guards() {
    for name in [
        "../escape",
        ".git/HEAD",
        "data/.workspace-meta/state",
        "CON.txt",
        "folder/a.",
        ".app-sync/cache",
        ".app-sync-barrier-123",
        "link\\file",
    ] {
        assert!(inventory::safe(name).is_err(), "{name}");
    }
    assert!(inventory::safe("docs/方案.md").is_ok());
}

#[test]
fn cancelled_request_does_not_cancel_compensation() -> Result<()> {
    let f = Fixture::new(false)?;
    let path = f.root.join("partial.md");
    atomic(&path, "original")?;
    let mut cancelled = f.node.clone();
    cancelled.job = Some(std::sync::Arc::new(crate::state::Job {
        cancel: true.into(),
        events: tokio::sync::watch::channel(Value::Null).0,
    }));
    let task = Task {
        id: "task",
        root: f.root.clone(),
        node: &f.node,
        state: f.node.get("tasks", "task")?.context("state")?,
    };
    let before = inventory::scan(&task, false)?;
    atomic(&path, "partial mutation")?;
    let interrupted = Task {
        node: &cancelled,
        ..task
    };
    assert!(inventory::scan(&interrupted, false).is_err());
    snapshot::compensate(&interrupted, &before)?;
    assert_eq!(fs::read(path)?, b"original");
    assert!(interrupted.node.cancelled());
    Ok(())
}

#[test]
fn batch_isolation_recovery_and_immutable_names() -> Result<()> {
    let f = Fixture::new(false)?;
    let t = Task {
        id: "task",
        root: f.root.clone(),
        node: &f.node,
        state: f.node.get("tasks", "task")?.context("state")?,
    };
    let stage = t.snapshots()?.join("pending/task");
    // Simulate an abrupt stop with an incomplete file still on the volume.
    atomic(stage.join("partial"), "incomplete")?;
    let file = f.root.join("report");
    fs::write(&file, "first")?;
    let digest = sha(b"first");
    let dest = blobs::private(&t, &digest)?;
    {
        let mut pending = batch::Batch::new(&t, batch::Store::Private)?;
        assert!(!stage.join("partial").exists());
        pending.capture(&t, &file)?;
        pending.ingest(&t, &b"first"[..])?;
        assert_eq!(fs::read_dir(&stage)?.count(), 1);
        assert!(!dest.exists());
        // Drop the uncommitted batch during error unwinding.
    }
    assert!(!stage.exists() && !dest.exists());
    let mut pending = batch::Batch::new(&t, batch::Store::Private)?;
    pending.capture(&t, &file)?;
    fs::write(&file, "second")?;
    pending.finish(&t)?;
    assert_eq!(fs::read(&dest)?, b"first");
    assert!(!stage.exists());
    let mut pending = batch::Batch::new(&t, batch::Store::Private)?;
    let second = pending.capture(&t, &file)?;
    let conflict = blobs::private(&t, &second.raw)?;
    fs::write(&conflict, "corrupted at publication")?;
    assert!(pending.finish(&t).is_err());
    assert_eq!(fs::read(&conflict)?, b"corrupted at publication");
    assert!(f.snapshot().is_err());
    assert!(t.node.get(&t.namespace("inventory"), "stamp")?.is_none());
    fs::remove_file(conflict)?;
    f.snapshot()?;
    assert!(!stage.exists());
    Ok(())
}

#[test]
fn batched_snapshot_deduplicates_and_restores() -> Result<()> {
    fn exercise(f: Fixture) -> Result<()> {
        let dir = f.root.join("notes");
        fs::create_dir(&dir)?;
        for i in 0..96 {
            fs::write(
                dir.join(format!("{i}.md")),
                format!("Report {}\r\n", i % 48),
            )?;
        }
        let first = f.snapshot()?;
        let second = f.snapshot()?;
        assert_eq!(first["worktree"]["key"], second["worktree"]["key"]);
        let store = f.node.root.join("snapshots/blobs/task");
        assert_eq!(
            walkdir::WalkDir::new(store)
                .into_iter()
                .filter(|e| e.as_ref().is_ok_and(|f| f.file_type().is_file()))
                .count(),
            if f.node.strategy == "xfs_reflink" {
                2
            } else {
                48
            }
        );
        fs::write(dir.join("1.md"), b"changed")?;
        fs::remove_file(dir.join("49.md"))?;
        f.call(
            "snapshot",
            json!({"action":"restore","checkpoint":first["root"]}),
        )?;
        for i in 0..96 {
            assert_eq!(
                fs::read_to_string(dir.join(format!("{i}.md")))?,
                format!("Report {}\r\n", i % 48)
            );
        }
        Ok(())
    }
    exercise(Fixture::new(false)?)?;
    #[cfg(target_os = "linux")]
    if let Some(path) = std::env::var_os("TEST_XFS_ROOT") {
        exercise(Fixture::open(
            tempfile::tempdir_in(path)?,
            "xfs_reflink",
            false,
        )?)?;
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn reject_redirected_blob_shard_at_publication() -> Result<()> {
    let f = Fixture::new(false)?;
    let t = Task {
        id: "task",
        node: &f.node,
        root: f.root.clone(),
        state: f.node.get("tasks", "task")?.context("task")?,
    };
    let mut batch = batch::Batch::new(&t, batch::Store::Private)?;
    let hash = batch.ingest(&t, &b"private"[..])?;
    let dest = blobs::private(&t, &hash.raw)?;
    let shard = dest.parent().context("shard")?;
    fs::remove_dir(shard)?;
    std::os::unix::fs::symlink(&f.root, shard)?;
    assert!(batch.finish(&t).is_err());
    assert!(!f.root.join(hash.raw).exists());
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn initial_store_is_all_or_nothing_and_never_clobbers_a_racing_directory() -> Result<()> {
    let Some(path) = std::env::var_os("TEST_XFS_ROOT") else {
        return Ok(());
    };
    let f = Fixture::open(tempfile::tempdir_in(path)?, "xfs_reflink", false)?;
    let t = Task {
        id: "task",
        root: f.root.clone(),
        node: &f.node,
        state: f.node.get("tasks", "task")?.context("task")?,
    };
    let root = blobs::private_root(&t)?;
    let file = t.root.join("draft");
    fs::write(&file, b"alpha")?;
    let build = || -> Result<batch::Batch> {
        let mut pending = batch::Batch::new(&t, batch::Store::Private)?;
        pending.start_initial(&t)?;
        let (tmp, hash) = pending.small(&fs::File::open(&file)?, 5)?;
        assert!(tmp.is_none());
        assert_eq!(hash.raw, sha(b"alpha"));
        assert!(!pending.staged(&t, &hash.raw)?.exists());
        pending.ingest(&t, &b"alpha"[..])?;
        pending.ingest(&t, &b"beta"[..])?;
        assert!(!root.exists());
        Ok(pending)
    };
    drop(build()?);
    assert!(!root.exists() && !t.snapshots()?.join("pending/task").exists());
    let batch = build()?;
    fs::create_dir(&root)?;
    assert!(batch.finish(&t).is_err());
    assert_eq!(fs::read_dir(&root)?.count(), 0);
    fs::remove_dir(&root)?;
    build()?.finish(&t)?;
    fs::write(&file, b"new")?;
    let key = sha(b"alpha");
    let mut pack = pack::Reader::open(t.node, t.id)?.unwrap();
    assert!(pack.read(&key, true)?.is_none());
    assert_eq!(pack.read(&key, false)?.unwrap(), b"alpha");
    assert!(!blobs::public(&t, &key)?.exists());
    let files = [json!({"sha256":key,"size":5})];
    assert!(super::pack::publish(&t, &files)?.is_empty());
    assert_eq!(pack.read(&key, true)?.unwrap(), b"alpha");
    assert_eq!(fs::read(blobs::public(&t, &key)?)?, b"alpha");
    assert_eq!(fs::read(blobs::private(&t, &key)?)?, b"alpha");
    let reuse = || -> Result<_> {
        let mut delta = batch::Batch::new(&t, batch::Store::Private)?;
        delta.index_delta(&t)?;
        fs::write(&file, b"alpha")?;
        delta.small(&fs::File::open(&file)?, 5)?;
        delta.ingest(&t, &b"new loose object"[..])?;
        Ok(delta)
    };
    reuse()?.finish(&t)?;
    assert_eq!(fs::read(root.join("initial.data"))?, b"alpha");
    let pending = reuse()?;
    fs::write(root.join("initial.data"), b"other")?;
    assert!(pending.finish(&t).is_err());
    assert!(pack.read(&key, true).is_err());
    assert_eq!(fs::read(blobs::private(&t, &sha(b"beta"))?)?, b"beta");
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn committed_preview_authorizes_only_matching_git_bytes_in_the_initial_pack() -> Result<()> {
    let Some(path) = std::env::var_os("TEST_XFS_ROOT") else {
        return Ok(());
    };
    let f = Fixture::open(tempfile::tempdir_in(path)?, "xfs_reflink", true)?;
    atomic(f.repo.join(".env.local"), "secret")?;
    atomic(f.repo.join(".gitignore"), "private change")?;
    let boundary = vec![b'x'; pack::LIMIT as usize];
    atomic(f.repo.join("boundary.txt"), &boundary)?;
    let mut larger = boundary.clone();
    larger.push(b'x');
    atomic(f.repo.join("large.txt"), &larger)?;
    f.snapshot()?;
    let t = Task {
        id: "task",
        root: f.root.clone(),
        node: &f.node,
        state: f.node.get("tasks", "task")?.context("task")?,
    };
    let public = sha(b"baseline\n");
    let mut reader = pack::Reader::open(&f.node, "task")?.context("no pack")?;
    assert_eq!(reader.read(&sha(&boundary), false)?.unwrap(), boundary);
    assert!(reader.read(&sha(&larger), false)?.is_none());
    assert_eq!(fs::read(blobs::private(&t, &sha(&larger))?)?, larger);
    assert!(reader.read(&public, true)?.is_none());
    for _ in 0..2 {
        let result = committed::inventory(&t, f.repositories().as_array().unwrap(), true)?;
        assert_eq!(result[0]["files"].as_array().unwrap().len(), 3);
        assert_eq!(reader.read(&public, true)?.unwrap(), b"baseline\n");
        assert!(!binary::object(&f.node, "task", &public)?.exists());
        for bytes in ["secret", "private change"] {
            assert_eq!(reader.read(&sha(bytes), false)?.unwrap(), bytes.as_bytes());
            assert!(reader.read(&sha(bytes), true)?.is_none());
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn private_delta_pack_restarts_without_exposing_or_replacing_bytes() -> Result<()> {
    let Some(path) = std::env::var_os("TEST_XFS_ROOT") else {
        return Ok(());
    };
    let f = Fixture::open(tempfile::tempdir_in(path)?, "xfs_reflink", true)?;
    let file = f.repo.join("delta.txt");
    atomic(&file, b"first")?;
    f.snapshot()?;
    let task = Task {
        id: "task",
        root: f.root.clone(),
        node: &f.node,
        state: f.node.get("tasks", "task")?.context("task")?,
    };
    let root = blobs::private_root(&task)?;
    let data = root.join("initial.data");
    let before = data.metadata()?.len();
    use std::io::Write;
    fs::OpenOptions::new()
        .append(true)
        .open(&data)?
        .write_all(b"unpublished")?;
    atomic(&file, b"second")?;
    f.snapshot()?;
    ensure!(data.metadata()?.len() == before + 6, "stale suffix");
    let hash = sha(b"second");
    ensure!(
        !blobs::loose(&task, &hash)?.try_exists()?,
        "unexpected loose object"
    );
    let mut packed = pack::Reader::open(&f.node, "task")?.context("pack")?;
    assert_eq!(packed.read(&sha(b"first"), false)?.unwrap(), b"first");
    assert_eq!(packed.read(&hash, false)?.unwrap(), b"second");
    assert!(packed.read(&hash, true)?.is_none());
    atomic(&file, b"first")?;
    f.snapshot()?;
    assert_eq!(data.metadata()?.len(), before + 6);
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn exact_pack_reuse_checks_every_byte_and_keeps_visibility_private() -> Result<()> {
    use std::os::unix::fs::{FileExt, MetadataExt};
    let Some(path) = std::env::var_os("TEST_XFS_ROOT") else {
        return Ok(());
    };
    let f = Fixture::open(tempfile::tempdir_in(path)?, "xfs_reflink", true)?;
    let task = Task {
        id: "peer",
        root: f.root.clone(),
        node: &f.node,
        state: f.node.get("tasks", "task")?.context("task")?,
    };
    let source = f.node.root.join("snapshots/blobs/task");
    fs::create_dir_all(&source)?;
    let mut writer = pack::Writer::new(&source)?;
    writer.append(&sha(b"a"), b"a")?;
    writer.append(&sha(b"bb"), b"bb")?;
    writer.seal(&source, &task)?;
    rusqlite::Connection::open(source.join("initial.sqlite3"))?
        .execute("UPDATE files SET visible=1", [])?;
    *f.node.last_pack.lock() = Some("task".into());
    let original = source.join("initial.data");
    for corrupt in [false, true] {
        let dest = source.with_file_name(if corrupt { "third" } else { "peer" });
        fs::create_dir(&dest)?;
        if corrupt {
            fs::OpenOptions::new()
                .write(true)
                .open(&original)?
                .write_all_at(b"z", 0)?;
        }
        let mut next = pack::Writer::new(&dest)?;
        next.append(&sha(b"bb"), b"bb")?;
        next.append(&sha(b"a"), b"a")?;
        next.seal(&dest, &task)?;
        let new = dest.join("initial.data");
        assert_ne!(original.metadata()?.ino(), new.metadata()?.ino());
        assert_eq!(fs::read(&new)?, if corrupt { b"bba" } else { b"abb" });
        let mut r = pack::Reader::open(&f.node, "peer")?.context("pack")?;
        assert!(r.read(&sha(b"a"), true)?.is_none());
        assert_eq!(r.read(&sha(b"a"), false)?.unwrap(), b"a");
    }
    Ok(())
}

#[test]
fn independent_cut_during_preview_keeps_repository_maintenance_exclusive() -> Result<()> {
    let test = Fixture::new(true)?;
    let state = test.node.get("tasks", "task")?.unwrap();
    let task = Task {
        id: "task",
        node: &test.node,
        root: test.root.clone(),
        state,
    };
    let repo = task.repo("app")?;
    let gate = repo.gate()?;
    let preview = gate.update.lock();
    let lease = gate.maintenance.read();
    let peer = test.node.repository(required(repo.entry, "key")?);
    assert!(peer.update.try_lock().is_none());
    assert!(peer.maintenance.try_write().is_none());
    let cut = inventory::scan(&task, false)?;
    assert_eq!(cut["repositories"][0]["head"], test.baseline);
    drop(lease);
    drop(preview);
    let _gc = peer.maintenance.try_write().expect("release pins");
    assert!(gate.maintenance.try_read().is_none());
    Ok(())
}
