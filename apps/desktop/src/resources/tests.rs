use super::*;
use journal::{canonical, Journal};
use std::path::Path;

struct Lab {
    root: PathBuf,
    svc: Journal,
    _temp: tempfile::TempDir,
}
fn command(kind: &str, p: Value) -> Value {
    let mut v = json!({"contract_version":2,"operation_id":id(),"resource_id":"resource","task_id":"task","kind":kind,"payload":p});
    v["payload_hash"] = json!(sha(canonical(&v)));
    v
}
impl Lab {
    fn new() -> Result<Self> {
        let t = tempfile::tempdir()?;
        let root = t.path().join("work");
        configure(t.path(), "opencode")?;
        let dir = state(t.path(), "opencode");
        grant(&dir, &[root.to_string_lossy().into_owned()], true)?;
        let svc = Journal::open(&dir)?;
        Ok(Self {
            root,
            svc,
            _temp: t,
        })
    }
    fn provision(&self) -> Value {
        command(
            "provision",
            json!({"workspace_root":self.root,"repositories":[]}),
        )
    }
    fn task(&self) -> Result<PathBuf> {
        let v = self.svc.execute(self.provision())?;
        assert_eq!(v["state"], "SUCCEEDED");
        Ok(PathBuf::from(s(&v["result"]["task_root"])))
    }
    fn apply(&self, k: &str, p: Value) -> Result<Value> {
        Ok(self.svc.execute(command(k, p))?["result"].clone())
    }
}
fn file(path: &str, bytes: &[u8]) -> Value {
    json!({"path":path,"content":B64.encode(bytes),"sha256":sha(bytes)})
}

#[test]
fn http_authentication_identity_roots_lookup_and_close() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let service = Services::default();
    let options = json!({"backend":"opencode"});
    let first = service.execute(tmp.path(), "ensure", &options)?;
    let cfg = read(state(tmp.path(), "opencode").join("host.json"))?;
    let base = format!("http://127.0.0.1:{}/v1", cfg["port"]);
    let client = crate::network::client(5)?;
    let identity = || client.get(format!("{base}/identity"));
    for key in ["", "invalid"] {
        assert_eq!(identity().bearer_auth(key).send()?.status(), 401);
    }
    let token = s(&first["host_token"]);
    let host = identity().bearer_auth(token).send()?.json::<Value>()?;
    assert_eq!(host["protocol_version"], 2);
    let post = |k: &str, p: Value| {
        client
            .post(format!("{base}/{k}"))
            .bearer_auth(token)
            .json(&p)
            .send()
    };
    assert_eq!(
        post("roots/grant", json!({"roots":["relative"]}))?.status(),
        400
    );
    for path in [
        "/",
        "/dashboard",
        "/v1/status",
        "/v1/system/open-folder",
        "/v1/system/shutdown",
        "/v1/collaboration",
    ] {
        let url = format!("{}{path}", base.trim_end_matches("/v1"));
        let req = || {
            if path.starts_with("/v1/") && path != "/v1/status" {
                client.post(&url)
            } else {
                client.get(&url)
            }
        };
        assert_eq!(req().send()?.status(), 401, "{path}");
        assert_eq!(req().bearer_auth(token).send()?.status(), 404, "{path}");
    }
    let root = tmp.path().join("repo");
    fs::create_dir(&root)?;
    let inspect = || {
        post(
            "repositories/inspect",
            json!({"workspace_root":root,"repositories":[]}),
        )
    };
    assert_eq!(inspect()?.status(), 409);
    let volume = root.ancestors().last().unwrap();
    assert_eq!(
        post("roots/grant", json!({"roots":[volume]}))?.status(),
        400
    );
    let dir = state(tmp.path(), "opencode");
    let config = dir.join("host.json");
    let mut next = cfg.clone();
    next["allowed_roots"] = json!([root]);
    save(&config, &next)?;
    assert_eq!(inspect()?.status(), 200);
    assert_eq!(identity().bearer_auth(token).send()?.json::<Value>()?, host);
    save(&config, &cfg)?;
    assert_eq!(inspect()?.status(), 409);
    let granted = post("roots/grant", json!({"roots":[root]}))?.json::<Value>()?;
    assert_eq!(
        granted["allowed_roots"],
        json!([dunce::canonicalize(&root)?])
    );
    assert_eq!(read(&config)?["allowed_roots"], granted["allowed_roots"]);
    thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| assert_eq!(inspect().unwrap().status(), 200));
        }
    });
    let p = command(
        "provision",
        json!({"workspace_root":root,"repositories":[]}),
    );
    let response = post("operations", p.clone())?.json::<Value>()?;
    assert_eq!(response["state"], "SUCCEEDED", "{response}");
    let op = s(&p["operation_id"]);
    let get = |task| {
        client
            .get(format!(
                "{base}/operations/{op}?task_id={task}&resource_id=resource"
            ))
            .bearer_auth(token)
            .send()
    };
    assert_eq!(get("wrong")?.status(), 404);
    assert_eq!(get("task")?.json::<Value>()?, response);
    service.close();
    assert!(identity().send().is_err());
    service.execute(tmp.path(), "ensure", &options)?;
    assert_eq!(
        identity().bearer_auth(token).send()?.json::<Value>()?["host_id"],
        host["host_id"]
    );
    assert_eq!(get("task")?.json::<Value>()?, response);
    service.close();
    Ok(())
}
#[test]
fn profiles_isolated_and_concurrent_start_is_singleton() -> Result<()> {
    let t = tempfile::tempdir()?;
    let svc = Services::default();
    let ensure = |k| svc.execute(t.path(), "ensure", &json!({"backend":k}));
    thread::scope(|scope| {
        let a = scope.spawn(|| ensure("opencode").unwrap());
        let b = ensure("opencode").unwrap();
        assert!(a.join().unwrap() == b);
        let d = ensure("dsh").unwrap();
        assert!(b["host_token"] != d["host_token"]);
        assert_ne!(b["resource_service_url"], d["resource_service_url"]);
    });
    assert!(ensure("unknown").is_err());
    svc.close();
    Ok(())
}
#[test]
fn configured_port_collision_is_not_silently_accepted() -> Result<()> {
    let t = tempfile::tempdir()?;
    let mut c = configure(t.path(), "opencode")?;
    let port = listen(0)?;
    c["port"] = json!(port.local_addr()?.port());
    save(state(t.path(), "opencode").join("host.json"), &c)?;
    let service = Services::default();
    assert!(service
        .execute(t.path(), "ensure", &json!({"backend":"opencode"}))
        .is_err());
    drop(port);
    service.execute(t.path(), "ensure", &json!({"backend":"opencode"}))?;
    Ok(())
}
#[test]
fn schema_digest_and_idempotency_under_concurrency() -> Result<()> {
    let l = Lab::new()?;
    let mut q = l.provision();
    let mut wrong = q.clone();
    wrong["payload_hash"] = json!("0".repeat(64));
    assert!(l
        .svc
        .execute(wrong)
        .unwrap_err()
        .to_string()
        .contains("HASH_MISMATCH"));
    wrong = q.clone();
    wrong["new"] = json!(1);
    assert!(l.svc.execute(wrong).is_err());
    thread::scope(|scope| -> Result<()> {
        let other = scope.spawn(|| l.svc.execute(q.clone()));
        let first = l.svc.execute(q.clone())?;
        assert_eq!(other.join().unwrap()?, first);
        Ok(())
    })?;
    q["task_id"] = json!("other");
    q.as_object_mut().unwrap().remove("payload_hash");
    q["payload_hash"] = json!(sha(canonical(&q)));
    assert!(l
        .svc
        .execute(q)
        .unwrap_err()
        .to_string()
        .contains("ID_CONFLICT"));
    Ok(())
}
#[test]
fn unknown_write_is_fenced_and_release_is_repeatable() -> Result<()> {
    let l = Lab::new()?;
    let root = l.task()?;
    let p = command("materialize", json!({"files":[file("../outside",b"x")]}));
    assert!(l.svc.execute(p.clone()).is_err());
    assert!(l
        .svc
        .execute(p)
        .unwrap_err()
        .to_string()
        .contains("EXECUTION_UNKNOWN"));
    l.apply("release", json!({}))?;
    l.apply("release", json!({}))?;
    assert!(!root.exists());
    Ok(())
}
#[test]
fn plan_baseline_edit_skills_and_materialization() -> Result<()> {
    let l = Lab::new()?;
    let root = l.task()?;
    let docs = |action, content: &str| {
        let mut p =
            json!({"action":action,"roots":["docs"],"path":"docs/specs/任务.md","section":"specs"});
        if action == "save" {
            p["content"] = json!(content)
        }
        l.apply("documents", p)
    };
    l.apply(
        "materialize",
        json!({"files":[file("docs/old.md",b"base"),file("src/a.bin",b"\0\xff")]}),
    )?;
    let checkpoint = l.apply("snapshot", json!({"action":"create"}))?;
    docs("save", "方案")?;
    assert_eq!(docs("read", "")?["content"], "方案");
    let list = l.apply(
        "documents",
        json!({"action":"list","roots":["docs"],"initial_checkpoint":checkpoint["root"]}),
    )?;
    assert_eq!(arr(&list["specs"]).len(), 1);
    assert_eq!(arr(&list["plans"]).len(), 0);
    assert!(l
        .apply(
            "documents",
            json!({"action":"read","section":"plans","path":"src/a.bin","roots":["docs"]})
        )
        .is_err());
    assert_eq!(fs::read(root.join("src/a.bin"))?, b"\0\xff");
    let replace = |files, preserve| {
        l.apply(
            "skills",
            json!({"action":"replace","files":files,"preserve":preserve}),
        )
    };
    replace(
        json!([file(".agents/skills/tool/SKILL.md", b"test")]),
        false,
    )?;
    l.apply(
        "skills",
        json!({"action":"write","folder":"tool","path":"SKILL.md","content":"edit"}),
    )?;
    replace(json!([]), true)?;
    for p in [
        json!({"action":"manifest"}),
        json!({"action":"tree","folder":"tool"}),
        json!({"action":"read","folder":"tool","path":"SKILL.md"}),
    ] {
        l.apply("skills", p)?;
    }
    assert_eq!(
        fs::read_to_string(root.join(".agents/skills/tool/SKILL.md"))?,
        "edit"
    );
    Ok(())
}
#[test]
fn task_binding_and_managed_roots_block_writes() -> Result<()> {
    let l = Lab::new()?;
    let root = l.task()?;
    save(registry(l._temp.path()), &json!([root]))?;
    assert!(l
        .apply("materialize", json!({"files":[file("a",b"x")]}))
        .is_err());
    assert!(!root.join("a").exists());
    assert!(l.apply("release", json!({})).is_err());
    assert!(l
        .apply(
            "provision",
            json!({"workspace_root":l._temp.path(),"repositories":[]})
        )
        .is_err());
    Ok(())
}
#[test]
fn checkpoint_roundtrip_restores_bytes_git_index_and_excluded_files() -> Result<()> {
    let l = Lab::new()?;
    let root = l.task()?;
    let source = root.join("git");
    crate::tests::repo(&source)?;
    fs::write(source.join("a.txt"), "staged")?;
    crate::git::git(&source, &["add", "a.txt"])?;
    fs::write(source.join("a.txt"), "unstaged")?;
    atomic(root.join("data/file.bin"), b"\xff\x00")?;
    let snap = |p| l.apply("snapshot", p);
    let cp = snap(json!({"action":"create"}))?["root"].clone();
    let backup = Path::new(s(&cp)).join("rollback");
    fs::write(source.join("a.txt"), "now")?;
    crate::git::git(&source, &["add", "a.txt"])?;
    fs::write(root.join("temp.txt"), "delete")?;
    atomic(root.join("node_modules/tool.js"), "excluded")?;
    fs::remove_file(root.join("data/file.bin"))?;
    snap(json!({"action":"restore_worktree","checkpoint_root":cp,"backup_path":backup}))?;
    assert_eq!(fs::read_to_string(source.join("a.txt"))?, "unstaged");
    assert_eq!(crate::git::git(&source, &["show", ":a.txt"])?, "staged");
    assert_eq!(fs::read(root.join("data/file.bin"))?, b"\xff\x00");
    assert!(root.join("node_modules/tool.js").exists());
    assert!(!root.join("temp.txt").exists());
    snap(json!({"action":"cleanup","checkpoint_root":cp}))?;
    assert!(!Path::new(s(&cp)).exists());
    Ok(())
}
#[test]
fn compressed_and_plain_provider_fork_preserves_contiguous_records() -> Result<()> {
    for compressed in [false, true] {
        let t = tempfile::tempdir()?;
        let name = if compressed {
            "session.jsonl.zstd"
        } else {
            "session.jsonl"
        };
        let dir = t.path().join("--original--/session");
        let head = b"{\"type\":\"session\",\"id\":\"session\"}\n";
        let body = b"{\"seq\":0}\n{\"seq0\":1,\"data\":{\"dt\":[1]}}\n{\"seq\":9}\n";
        let data = if compressed {
            [
                zstd::encode_all(&head[..], 1)?,
                zstd::encode_all(&body[..], 1)?,
            ]
            .concat()
        } else {
            [&head[..], &body[..]].concat()
        };
        atomic(dir.join(name), &data)?;
        atomic(dir.join("meta"), "ok")?;
        let key = provider::fork(t.path(), "session", t.path())?;
        let path = walk(t.path())?
            .into_iter()
            .find(|p| p.contains(&key) && p.ends_with(name))
            .unwrap();
        let b = fs::read(t.path().join(path))?;
        let text = String::from_utf8(if compressed {
            zstd::decode_all(&b[..])?
        } else {
            b
        })?;
        assert!(text.contains(&key) && text.contains("seq0") && !text.contains(":9"));
        provider::cleanup(t.path(), &key)?;
        assert_eq!(fs::read(dir.join(name))?, data);
    }
    Ok(())
}

#[test]
fn installed_agents_when_requested() -> Result<()> {
    let Ok(name) = std::env::var("TOLFANE_TEST_AGENT") else {
        return Ok(());
    };
    let tmp = tempfile::tempdir()?;
    let home = tmp.path();
    let mut cfg = configure(home, &name)?;
    let address =
        std::env::var("TOLFANE_TEST_AGENT_HOST").unwrap_or_else(|_| "127.0.0.1".to_owned());
    cfg["advertised_host"] = json!(address);
    save(state(home, &name).join("host.json"), &cfg)?;
    let service = Services::default();
    let opts = json!({"backend":name});
    let start = service.execute(home, "start", &opts)?;
    let next = service.execute(home, "start", &opts)?;
    assert!(start == next);
    service.close();
    for k in ["port", "agent_port"] {
        assert!(
            std::net::TcpStream::connect((address.as_str(), cfg[k].as_u64().unwrap() as u16))
                .is_err()
        );
    }
    Ok(())
}

#[test]
fn fetch_personal_remote_provision_binary_patch_initialize_release() -> Result<()> {
    use crate::git::git;
    let l = Lab::new()?;
    let source = l.root.join("source");
    let upstream = l.root.join("upstream");
    let sha = crate::tests::repo(&source)?;
    git(&l.root, &["clone", "--bare", "source", "upstream"])?;
    let port = TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port();
    let mut cmd = process::program("git");
    cmd.current_dir(&l.root)
        .stderr(std::process::Stdio::null())
        .args([
            "daemon",
            "--listen=127.0.0.1",
            &format!("--port={port}"),
            "--export-all",
            "--base-path=.",
            "--strict-paths",
            "./upstream",
        ]);
    let mut server = Managed::spawn(&mut cmd)?;
    for _ in 0..100 {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            break;
        }
        ensure!(
            server.child.try_wait()?.is_none(),
            "Git fixture unavailable"
        );
        thread::sleep(Duration::from_millis(30))
    }
    let url = format!("git://127.0.0.1:{port}/upstream");
    git(&source, &["remote", "add", "personal", &url])?;
    fs::write(source.join("a.txt"), "my change")?;
    let repo = json!({"repository_id":"api","local_path":source,"configured_git_url":url,"repo_url":"https://example.invalid/api.git","repo_name":"api","rel_path":"api","branch_name":"main"});
    let input = json!({"workspace_root":l.root,"repositories":[repo]});
    assert_eq!(
        l.svc.inspect(&input)?["repositories"][0]["matched_remote"],
        "personal"
    );
    let v = l.apply("provision", input)?;
    let work = Path::new(s(&v["task_root"])).join("api");
    assert_eq!(git(&work, &["rev-parse", "HEAD"])?, sha);
    l.apply("repository_details", json!({}))?;
    atomic(work.join("img.bin"), b"\0\xff\0")?;
    fs::write(work.join("a.txt"), "edited\n")?;
    atomic(
        work.join(METADATA_DIR).join("private.txt"),
        "not part of the patch",
    )?;
    let index = git(&work, &["write-tree"])?;
    let patch = l.apply("generate_patch", json!({}))?["repositories"][0].clone();
    assert_eq!(patch["changed_files_count"], 2);
    assert_eq!(git(&work, &["write-tree"])?, index);
    let applied=l.apply("apply_patch",json!({"workspace_root":l.root,"repositories":[{"repository_id":"api","local_path":source,"configured_git_url":url,"repo_slug":"api","base_branch":"main","base_commit_sha":sha,"patch":B64.encode(s(&patch["patch_text"])),"sha256":patch["sha256"]}]}))?;
    assert_eq!(applied["status"], "applied");
    let target = Path::new(s(&applied["repositories"][0]["path"]));
    assert_eq!(fs::read(target.join("img.bin"))?, b"\0\xff\0");
    assert!(l.apply("release", json!({})).is_err());
    let mut r = json!({"repository_id":"api","rel_path":"api","branch":"main"});
    let got = l.apply("initialize", json!({"action":"fetch","repository":r}))?;
    r["target"] = got["target"].clone();
    l.apply("initialize", json!({"action":"reset","repository":r}))?;
    assert_eq!(fs::read(work.join("a.txt"))?, b"first\n");
    l.apply("release", json!({}))?;
    assert!(upstream.exists());
    assert_eq!(fs::read(source.join("a.txt"))?, b"my change");
    Ok(())
}
#[test]
fn restore_rejects_versioned_snapshots_and_retains_other_turns() -> Result<()> {
    let l = Lab::new()?;
    let root = l.task()?;
    fs::write(root.join("x"), "initial")?;
    let snap = |p| l.apply("snapshot", p);
    let first = snap(json!({"action":"create"}))?["root"].clone();
    let other = snap(json!({"action":"create","initial_checkpoint":first}))?["root"].clone();
    let path = Path::new(s(&first)).join("worktree.json");
    let mut saved = read(&path)?;
    saved["version"] = json!(3);
    save(&path, &saved)?;
    fs::write(root.join("x"), "changed")?;
    let restore = |cp: &Value| {
        snap(
            json!({"action":"restore_worktree","checkpoint_root":cp,"backup_path":Path::new(s(cp)).join("recovery")}),
        )
    };
    assert!(restore(&first).is_err());
    assert_eq!(fs::read(root.join("x"))?, b"changed");
    snap(json!({"action":"cleanup","checkpoint_root":first}))?;
    restore(&other)?;
    assert_eq!(fs::read(root.join("x"))?, b"initial");
    assert!(snap(json!({"action":"cleanup","checkpoint_root":Path::new(s(&other)).parent().unwrap().join("shadow")})).is_err());
    Ok(())
}
#[test]
fn unversioned_journal_archived_once_and_active_tasks_unchanged() -> Result<()> {
    let t = tempfile::tempdir()?;
    let path = t.path().join("journal.sqlite3");
    let db = rusqlite::Connection::open(&path)?;
    db.execute_batch("CREATE TABLE operations(id TEXT);INSERT INTO operations VALUES('old');CREATE TABLE operations_v2(id TEXT);CREATE TABLE tasks(id TEXT PRIMARY KEY,resource TEXT NOT NULL,root TEXT NOT NULL);INSERT INTO tasks VALUES('task','resource','root');")?;
    for _ in 0..2 {
        Journal::open(t.path())?;
        assert_eq!(
            db.query_row("SELECT id FROM archived_operations_v0", [], |r| r
                .get::<_, String>(0))?,
            "old"
        );
        assert_eq!(
            db.query_row("SELECT resource FROM tasks", [], |r| r.get::<_, String>(0))?,
            "resource"
        );
    }
    Ok(())
}

#[test]
fn checkpoint_then_git_init_can_be_compensated() -> Result<()> {
    let l = Lab::new()?;
    let root = l.task()?;
    fs::create_dir(root.join("empty"))?;
    let cp = l.apply("snapshot", json!({"action":"create"}))?["root"].clone();
    let head = crate::tests::repo(&root)?;
    fs::remove_dir(root.join("empty"))?;
    let backup = Path::new(s(&cp)).join("backup");
    l.apply(
        "snapshot",
        json!({"action":"restore_worktree","checkpoint_root":cp,"backup_path":backup}),
    )?;
    assert!(!root.join(".git").exists());
    assert!(root.join("empty").is_dir());
    l.apply("snapshot",json!({"action":"restore_worktree","checkpoint_root":backup,"backup_path":Path::new(s(&cp)).join("recovery")}))?;
    assert_eq!(crate::git::git(&root, &["rev-parse", "HEAD"])?, head);
    Ok(())
}
#[test]
fn session_backup_restore_and_ambiguous_fork_denied() -> Result<()> {
    let t = tempfile::tempdir()?;
    let dir = t.path().join("sessions");
    let cp = t.path().join("cp");
    let source = dir.join("--repo--/id/session.jsonl");
    let data = b"{\"type\":\"session\",\"id\":\"id\"}\n";
    atomic(&source, data)?;
    let opts = json!({"provider":"dsh","session_id":"id"});
    provider::backup(&dir, &cp, &opts, false)?;
    fs::write(&source, b"new")?;
    provider::backup(&dir, &cp, &opts, true)?;
    provider::restore(&dir, &cp, false)?;
    assert_eq!(fs::read(&source)?, data);
    provider::restore(&dir, &cp, true)?;
    assert_eq!(fs::read(&source)?, b"new");
    atomic(dir.join("--other--/id/session.jsonl"), data)?;
    assert!(provider::fork(&dir, "id", t.path()).is_err());
    assert!(provider::cleanup(&dir, "id").is_err());
    Ok(())
}
#[test]
fn stale_snapshot_lock_and_missing_partition_index() -> Result<()> {
    let l = Lab::new()?;
    let root = l.task()?;
    let owner = l.svc.dir.join("snapshots/resource_resource/task_task");
    atomic(owner.join(".snapshot.lock"), "stale")?;
    crate::git::git(&root, &["init", "-b", "main"])?;
    fs::write(root.join(".gitignore"), ".env\n")?;
    fs::write(root.join(".env"), vec![42; 3 * 1024 * 1024])?;
    let cp = l.apply("snapshot", json!({"action":"create"}))?;
    let dir = Path::new(s(&cp["worktree"]["partitions"][0]["git_dir"]));
    fs::remove_file(root.join(".env"))?;
    let turn = Path::new(s(&cp["root"]));
    l.apply("snapshot",json!({"action":"restore_worktree","checkpoint_root":turn,"backup_path":turn.join("rollback")}))?;
    assert_eq!(root.join(".env").metadata()?.len(), 3 * 1024 * 1024);
    fs::remove_file(dir.join("index"))?;
    assert!(l
        .apply(
            "snapshot",
            json!({"action":"create","initial_checkpoint":turn})
        )
        .is_err());
    assert!(!owner.join(".snapshot.lock").exists());
    Ok(())
}

#[test]
fn lan_warning_and_split_lines_before_pairing_token() {
    let host = "http://192.0.2.1:9011";
    let partial="dsh web: listening on 192.0.2.1 over plain HTTP\r\ndsh web: http://192.0.2.2:9011/?token=other\ndsh web: http://192.0.2.1:9011/?token=part";
    assert!(pairing_token(partial, host).is_none());
    let lines = format!("{partial}%2Brest\r\n");
    assert_eq!(pairing_token(&lines, host).as_deref(), Some("part+rest"));
    assert!(pairing_token(&lines, "http://192.0.2.1:9012").is_none());
}
