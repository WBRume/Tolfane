mod precheckout;
use super::*;
use ed25519_dalek::{pkcs8::EncodePublicKey, Signer, SigningKey};

fn fixture(root: &Path) -> Result<(Collaboration, Value)> {
    let dir = root.join("api");
    let head = crate::tests::repo(&dir)?;
    resources::configure(root, "collaboration")?;
    let runtime = Collaboration::new(root, None)?;
    let key = SigningKey::from_bytes(&[2u8; 32])
        .verifying_key()
        .to_public_key_der()
        .unwrap();
    let payload = json!({"task_id":"task","binding_id":"binding","directory_mode":"MAPPED","delivery_key":B64.encode(key),"repository_set_digest":"set","session_generation":1,"session_revision":1,"workspace_revision":1,
       "repositories":[{"task_repository_id":"api","repository_id":"api","repo_url":"https://example.invalid/api.git","repo_slug":"api","rel_path":"api","branch_name":"main","local_path":dir,"base_commit_sha":head}]});
    Ok((runtime, payload))
}
fn run(c: &mut Collaboration, k: &str, p: &Value) -> Result<Value> {
    c.execute(&json!({"kind":k,"payload":p}))
}
fn permit(m: &Value, purpose: &str) -> Value {
    let mut g = json!({"binding_id":"binding","expires":chrono::Utc::now().timestamp_millis()+50000,"version":"one","projections":[],"purpose":purpose});
    let sig = SigningKey::from_bytes(&[2u8; 32]).sign(&delivery::message(m, &g));
    g["signature"] = json!(B64.encode(sig.to_bytes()));
    g
}
#[test]
fn rejects_expired_wrong_task_wrong_scope_and_tampering() -> Result<()> {
    let t = tempfile::tempdir()?;
    let (_c, b) = fixture(t.path())?;
    let mut m = b.clone();
    let mut g = permit(&m, "stage");
    delivery::authorize(&b, &m, &g, "stage")?;
    assert!(delivery::authorize(&b, &m, &g, "apply").is_err());
    m["task_id"] = json!("other");
    assert!(delivery::authorize(&b, &m, &g, "stage").is_err());
    m["task_id"] = json!("task");
    m["repositories"][0]["files"] = json!([{"path":"other"}]);
    assert!(delivery::authorize(&b, &m, &g, "stage").is_err());
    g["expires"] = json!(1);
    assert!(delivery::authorize(&b, &b, &g, "stage").is_err());
    Ok(())
}
#[test]
fn rejects_dirty_repositories_wrong_head_wrong_remote_and_double_binding() -> Result<()> {
    let t = tempfile::tempdir()?;
    let (mut c, p) = fixture(t.path())?;
    for (key, val) in [
        ("base_commit_sha", json!("a".repeat(40))),
        ("repo_url", json!("https://example.invalid/wrong")),
    ] {
        let mut q = p.clone();
        q["repositories"][0][key] = val;
        assert_eq!(run(&mut c, "inspect_mappings", &q)?["ready"], false);
    }
    let path = t.path().join("api/a.txt");
    fs::write(&path, "dirty")?;
    assert_eq!(run(&mut c, "inspect_mappings", &p)?["ready"], false);
    let repo = t.path().join("api");
    crate::git::git(&repo, &["add", "a.txt"])?;
    assert_eq!(run(&mut c, "inspect_mappings", &p)?["ready"], false);
    crate::git::git(&repo, &["reset", "--", "a.txt"])?;
    fs::write(path, "first\n")?;
    let untracked = repo.join("new.txt");
    fs::write(&untracked, "untracked")?;
    assert_eq!(run(&mut c, "inspect_mappings", &p)?["ready"], false);
    fs::remove_file(untracked)?;
    let status = run(&mut c, "prepare", &p)?;
    assert_eq!(status["state"], "PREPARED");
    let mut other = p.clone();
    other["task_id"] = json!("other");
    assert!(run(&mut c, "prepare", &other).is_err());
    run(&mut c, "release", &p)?;
    run(&mut c, "prepare", &other)?;
    Ok(())
}
#[test]
fn mapping_cut_rejects_edit_between_check_and_attach() -> Result<()> {
    let t = tempfile::tempdir()?;
    let (mut c, p) = fixture(t.path())?;
    assert_eq!(run(&mut c, "stage_mappings", &p)?["ready"], true);
    fs::write(t.path().join("api/a.txt"), "other\n")?;
    assert!(run(&mut c, "prepare", &p).is_err());
    run(&mut c, "cancel_checkout", &p)?;
    assert_eq!(fs::read_to_string(t.path().join("api/a.txt"))?, "other\n");
    Ok(())
}
#[test]
fn clean_checkout_survives_transient_ide_notifications() -> Result<()> {
    let t = tempfile::tempdir()?;
    let (mut c, p) = fixture(t.path())?;
    assert_eq!(run(&mut c, "stage_mappings", &p)?["ready"], true);
    let root = t.path().join("api");
    let scratch = root.join("editor.tmp");
    fs::write(&scratch, "transient")?;
    fs::remove_file(scratch)?;
    // Deliver deterministic hints even when the OS coalesces the two writes.
    let key = format!("task:api:{}", dunce::canonicalize(&root)?.display());
    c.index.test_events(&key, &["editor.tmp", ".git/index"]);
    let status = run(&mut c, "prepare", &p)?;
    assert_eq!(status["state"], "PREPARED");
    assert_eq!(
        status["baseline"]["repositories"][0]["files"][0]["sha256"],
        sha("first\n")
    );
    Ok(())
}

#[test]
fn transient_events_cannot_hide_real_changes_in_multi_repo_checkout() -> Result<()> {
    let t = tempfile::tempdir()?;
    let (mut c, mut p) = fixture(t.path())?;
    let other = t.path().join("web");
    let mut second = p["repositories"][0].clone();
    second["base_commit_sha"] = json!(crate::tests::repo(&other)?);
    second["task_repository_id"] = json!("web");
    second["local_path"] = json!(other);
    second["rel_path"] = json!("web");
    p["repositories"].as_array_mut().unwrap().push(second);
    let root = t.path().join("api");
    let key = format!("task:api:{}", dunce::canonicalize(&root)?.display());
    for kind in ["tracked", "untracked", "index"] {
        assert_eq!(run(&mut c, "stage_mappings", &p)?["ready"], true);
        c.index.test_events(&key, &["editor.tmp", ".git/index"]);
        let file = if kind == "untracked" {
            other.join("notes.txt")
        } else {
            root.join("a.txt")
        };
        if kind == "index" {
            crate::git::git(&root, &["update-index", "--assume-unchanged", "a.txt"])?;
        } else {
            fs::write(&file, "other\n")?;
        }
        assert!(run(&mut c, "prepare", &p).is_err(), "{kind}");
        assert!(c.load("task")?.is_null());
        if kind == "index" {
            crate::git::git(&root, &["update-index", "--no-assume-unchanged", "a.txt"])?;
        } else {
            assert_eq!(fs::read(&file)?, b"other\n");
            if kind == "untracked" {
                fs::remove_file(file)?
            } else {
                fs::write(file, "first\n")?
            }
        }
    }
    Ok(())
}

#[test]
fn mapped_capture_frozen_across_restart_and_suspend_resume() -> Result<()> {
    let t = tempfile::tempdir()?;
    let (mut c, p) = fixture(t.path())?;
    let root = t.path().join("api");
    run(&mut c, "prepare", &p)?;
    fs::write(root.join("a.txt"), "second\n")?;
    fs::write(root.join(".env.local"), "secret")?;
    atomic(root.join(".workspace-meta/cache"), "internal")?;
    let q = json!({"task_id":"task","operation_id":"op"});
    let captured = run(&mut c, "capture", &q)?;
    let files = &captured["manifest"]["repositories"][0]["files"];
    assert_eq!(arr(files).len(), 1, "{files}");
    assert_eq!(files[0]["sha256"], sha("second\n"));
    fs::write(root.join("a.txt"), "third\n")?;
    drop(c);
    let mut c = Collaboration::new(t.path(), None)?;
    let again = run(&mut c, "capture", &q)?;
    assert_eq!(again["manifest"], captured["manifest"]);
    assert!(run(
        &mut c,
        "capture",
        &json!({"task_id":"task","operation_id":"op","session_generation":2})
    )
    .is_err());
    assert_eq!(run(&mut c, "suspend", &p)?["managed_roots"], json!([]));
    assert!(run(&mut c, "status", &q).is_err());
    assert_eq!(
        run(&mut c, "prepare", &p)?["manifest"]["repositories"][0]["files"][0]["sha256"],
        sha("third\n")
    );
    Ok(())
}
#[test]
fn binary_crlf_and_private_files() {
    assert_eq!(objects::checkout(b"a\r\nb\r", Some(false)), b"a\nb\n");
    assert_eq!(objects::checkout(b"x\n", Some(true)), b"x\r\n");
    assert_eq!(objects::checkout(b"x\0\r\n", Some(false)), b"x\0\r\n");
    assert!(objects::file(
        "a",
        "100644",
        b"version https://git-lfs.github.com/spec/v1\n"
    )
    .is_err());
    for p in [
        "..",
        ".git/config",
        "a/.workspace-meta/config",
        ".workspace-write-aa",
        ".workspace-sync/b",
        ".xx-collaboration/c",
        "a/NUL.txt",
        "C:bad",
        "a/../b",
        "a//b",
    ] {
        assert!(scan::safe(p).is_err(), "{p}")
    }
    assert!(scan::env("src/.env.local"));
    assert!(scan::safe(".github/workflows/test.yml").is_ok());
}
#[test]
fn watcher_metadata_identifies_same_size_and_restored_time() -> Result<()> {
    let t = tempfile::tempdir()?;
    let path = t.path().join("文件");
    fs::write(&path, "123")?;
    let names = ["文件".to_owned()];
    let prior = metadata::inventory(t.path(), names.iter())?;
    let time = path.metadata()?.modified()?;
    std::thread::sleep(Duration::from_millis(40));
    fs::write(&path, "987")?;
    fs::File::options()
        .write(true)
        .open(&path)?
        .set_modified(time)?;
    assert!(prior != metadata::inventory(t.path(), names.iter())?);
    Ok(())
}
#[test]
fn content_batch_validation_restart_and_missing() -> Result<()> {
    let t = tempfile::tempdir()?;
    let mut db = objects::Objects::open(t.path())?;
    let bytes = b"x\0\xff";
    let key = sha(bytes);
    let v = json!({"sha256":key,"content":B64.encode(bytes)});
    let keys = [json!(key)];
    assert!(db
        .receive(&json!([v,{"sha256":key,"content":"bad"}]))
        .is_err());
    assert_eq!(db.missing(&keys)?.as_slice(), std::slice::from_ref(&key));
    db.receive(&json!([v, v]))?;
    drop(db);
    let db = objects::Objects::open(t.path())?;
    assert!(db.missing(&keys)?.is_empty());
    assert!(db.missing(&[json!({"sha256":key,"size":99})]).is_err());
    assert_eq!(db.get(&key)?, bytes);
    Ok(())
}
#[test]
fn changed_tip_only_accepts_same_binding_and_signed_delivery() -> Result<()> {
    let before = json!({"task_id":"t","snapshot_id":"base","repository_set_digest":"old","repositories":[
        {"task_repository_id":"repo","base_commit_sha":"before","branch_name":"main","files":[{"path":"keep"}]}]});
    let mut delta = json!({"task_id":"t","snapshot_id":"advanced","repository_set_digest":"new","repositories":[
        {"task_repository_id":"repo","base_commit_sha":"after","branch_name":"main","files":[],"deleted":[]}],
        "delta":{"base_snapshot_id":"base","base_repository_set_digest":"old"}});
    assert!(transport::expand(&before, delta.clone()).is_err());
    let target = transport::expand_patch(&before, delta.clone(), true)?;
    assert_eq!(target["repositories"][0]["files"][0]["path"], "keep");
    assert_eq!(target["repositories"][0]["base_commit_sha"], "after");
    delta["repositories"][0]["branch_name"] = json!("other");
    assert!(transport::expand_patch(&before, delta, true).is_err());
    Ok(())
}

#[test]
fn delta_add_delete_and_wrong_base() -> Result<()> {
    let before = json!({"task_id":"t","snapshot_id":"base","repositories":[{"task_repository_id":"a","files":[{"path":"old"}]}]});
    let after = json!({"task_id":"t","snapshot_id":"new","repositories":[{"task_repository_id":"a","files":[{"path":"new","content_sha256":"a"}]}]});
    let mut patch = transport::delta(&before, &after);
    assert_eq!(transport::expand(&before, patch.clone())?, after);
    assert!(transport::expand(&after, patch.clone()).is_err());
    patch["repositories"][0]["deleted"] = json!(["old", "old"]);
    assert!(transport::expand(&before, patch).is_err());
    Ok(())
}

fn change(c: &mut Collaboration, status: &Value, name: &str, bytes: &[u8]) -> Result<Value> {
    let mut target = status["baseline"].clone();
    target["source"] = json!("FINAL");
    target["snapshot_id"] = json!(id());
    target["workspace_revision"] = json!(2);
    let meta = objects::file(name, "100644", bytes)?;
    c.objects.put(&meta, bytes.into())?;
    c.objects.flush()?;
    let list = target["repositories"][0]["files"].as_array_mut().unwrap();
    list.retain(|f| f["path"] != name);
    list.push(meta);
    Ok(target)
}
fn deliver(m: &Value) -> Value {
    json!({"task_id":"task","operation_id":id(),"target":m,"permit":permit(m,"apply")})
}
#[test]
fn preview_conflict_restart_accept_or_keep_and_read_backup() -> Result<()> {
    for decision in ["keep", "accept"] {
        let tmp = tempfile::tempdir()?;
        let (mut c, p) = fixture(tmp.path())?;
        let status = run(&mut c, "prepare", &p)?;
        let path = tmp.path().join("api/a.txt");
        let m = change(&mut c, &status, "a.txt", b"cloud\n")?;
        fs::write(&path, "local\n")?;
        let mut cmd = deliver(&m);
        cmd["preview"] = json!(true);
        let preview = run(&mut c, "reconcile", &cmd)?;
        assert_eq!(arr(&preview["preview_conflicts"]).len(), 1);
        assert_eq!(fs::read_to_string(&path)?, "local\n");
        cmd["preview"] = json!(false);
        let conflict = run(&mut c, "reconcile", &cmd)?;
        assert_eq!(conflict["state"], "CONFLICT_PENDING");
        assert!(run(&mut c, "capture", &p).is_err());
        let mut choice = json!({"task_id":"task","operation_id":id(),"selected":conflict["conflicts"],"decision":decision,"permit":permit(&m,"apply")});
        assert!(run(&mut c, "restore", &choice).is_err());
        choice["conflict_set_id"] = conflict["conflict_set_id"].clone();
        drop(c);
        let mut c = Collaboration::new(tmp.path(), None)?;
        let v = run(&mut c, "restore", &choice)?;
        assert_eq!(v["state"], "READY", "{}", v["errors"]);
        if decision == "keep" {
            assert_eq!(fs::read_to_string(&path)?, "local\n");
            assert_eq!(arr(&v["local_changes"]).len(), 1);
        } else {
            assert_eq!(fs::read_to_string(&path)?, "cloud\n");
            run(&mut c, "release", &p)?;
            let history = run(&mut c, "backups", &p)?;
            assert_eq!(history["backups"][0]["sha256"], sha("local\n"));
            let backup = run(&mut c, "read_object", &json!({"sha256":sha("local\n")}))?;
            assert_eq!(backup["content"], B64.encode("local\n"));
        }
    }
    Ok(())
}
#[test]
fn stale_confirmation_cannot_destroy_intervening_save() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (mut c, p) = fixture(tmp.path())?;
    let status = run(&mut c, "prepare", &p)?;
    let path = tmp.path().join("api/a.txt");
    let m = change(&mut c, &status, "a.txt", b"cloud\n")?;
    fs::write(&path, "mine")?;
    let conflict = run(&mut c, "reconcile", &deliver(&m))?;
    fs::write(&path, "mine again")?;
    let choice = json!({"task_id":"task","operation_id":id(),"selected":conflict["conflicts"],"decision":"accept","permit":permit(&m,"apply"),"conflict_set_id":conflict["conflict_set_id"]});
    assert_eq!(
        run(&mut c, "restore", &choice)?["state"],
        "RECOVERY_REQUIRED"
    );
    assert_eq!(fs::read_to_string(&path)?, "mine again");
    Ok(())
}
#[test]
fn cloud_only_progressive_and_final_with_checkout_conversion() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (mut c, mut p) = fixture(tmp.path())?;
    let d = tmp.path().join("api");
    fs::write(d.join(".gitattributes"), "a.txt text eol=crlf\n")?;
    crate::git::git(&d, &["add", ".gitattributes"])?;
    crate::git::git(&d, &["commit", "-m", "eol"])?;
    p["repositories"][0]["base_commit_sha"] = json!(crate::git::git(&d, &["rev-parse", "HEAD"])?);
    let status = run(&mut c, "prepare", &p)?;
    let path = d.join("a.txt");
    let m = change(&mut c, &status, "a.txt", b"cloud\n")?;
    let mut request = deliver(&m);
    request["preview"] = json!(true);
    request["progressive"] = json!(true);
    let v = run(&mut c, "reconcile", &request)?;
    assert_eq!(fs::read(&path)?, b"cloud\r\n", "{}", v["errors"]);
    fs::write(&path, b"my next edit")?;
    let receipt = run(&mut c, "reconcile", &deliver(&m))?;
    assert_eq!(receipt["state"], "READY");
    assert_eq!(arr(&receipt["local_changes"]).len(), 1);
    assert_eq!(fs::read(&path)?, b"my next edit");
    Ok(())
}
#[test]
fn targets_require_distinct_safe_paths_and_cannot_inject_link_or_private_file() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (mut c, p) = fixture(tmp.path())?;
    let b = run(&mut c, "prepare", &p)?;
    let m = change(&mut c, &b, "a.txt", b"cloud")?;
    for name in [
        "../bad",
        "a/../b",
        ".git/hooks/a",
        ".env.local",
        "folder/.workspace-sync/a",
    ] {
        let mut bad = m.clone();
        bad["repositories"][0]["files"][0]["path"] = json!(name);
        assert!(run(&mut c, "reconcile", &deliver(&bad)).is_err(), "{name}");
    }
    let mut bad = m.clone();
    bad["repositories"][0]["files"][0]["mode"] = json!("120000");
    assert!(run(&mut c, "reconcile", &deliver(&bad)).is_err());
    let mut bad = m.clone();
    bad["repositories"][0]["files"] = json!([
        m["repositories"][0]["files"][0],
        m["repositories"][0]["files"][0]
    ]);
    assert!(run(&mut c, "reconcile", &deliver(&bad)).is_err());
    let mut absent = m.clone();
    let missing = objects::file("missing.txt", "100644", b"absent")?;
    absent["repositories"][0]["files"]
        .as_array_mut()
        .unwrap()
        .push(missing);
    let result = run(&mut c, "reconcile", &deliver(&absent));
    assert!(result.is_err() || !arr(&result?["errors"]).is_empty());
    assert!(!tmp.path().join("api/missing.txt").exists());
    let mut request = deliver(&absent);
    request["permit"] = permit(&m, "apply");
    assert!(run(&mut c, "reconcile", &request).is_err());
    assert_eq!(fs::read(tmp.path().join("api/a.txt"))?, b"first\n");
    Ok(())
}
#[test]
fn dual_repository_initialize_and_repeat_receipt() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (mut c, mut p) = fixture(tmp.path())?;
    let d = tmp.path().join("app");
    let sha = crate::tests::repo(&d)?;
    let mut second = p["repositories"][0].clone();
    for k in [
        "task_repository_id",
        "repository_id",
        "rel_path",
        "repo_slug",
    ] {
        second[k] = json!("app");
    }
    second["local_path"] = json!(d);
    second["base_commit_sha"] = json!(sha);
    p["repositories"].as_array_mut().unwrap().push(second);
    let v = run(&mut c, "prepare", &p)?;
    assert_eq!(arr(&v["repositories"]).len(), 2);
    let mut rows = vec![];
    for r in arr(&p["repositories"]) {
        fs::write(Path::new(s(&r["local_path"])).join("a.txt"), "before reset")?;
        rows.push(
            json!({"task_repository_id":rid(r),"url":r["repo_url"],"target":r["base_commit_sha"]}),
        );
    }
    let q = json!({"task_id":"task","binding_id":"next","previous_binding_id":"binding","operation_id":"reset","session_generation":2,"session_revision":0,"repositories":rows});
    let result = run(&mut c, "initialize", &q)?;
    assert_eq!(result, run(&mut c, "initialize", &q)?);
    for child in ["app", "api"] {
        assert_eq!(fs::read(tmp.path().join(child).join("a.txt"))?, b"first\n")
    }
    assert!(run(&mut c, "capture", &p).is_err());
    Ok(())
}
#[test]
fn optional_reads_and_json_transport_preserve_errors() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (mut c, _) = fixture(tmp.path())?;
    assert_eq!(
        run(
            &mut c,
            "binding",
            &json!({"task_id":"unknown","optional":true,"json_transport":true})
        )?,
        "null"
    );
    assert_eq!(
        run(
            &mut c,
            "read_object",
            &json!({"sha256":sha("absent"),"optional":true})
        )?,
        Value::Null
    );
    assert!(run(
        &mut c,
        "read_object",
        &json!({"sha256":"bad","optional":true})
    )
    .is_err());
    assert_eq!(
        run(&mut c, "backups", &json!({"task_id":"unknown"}))?["backups"],
        json!([])
    );
    assert!(run(&mut c, "backups", &json!({"task_id":"../outside"})).is_err());
    atomic(c.file("unknown")?, b"{")?;
    assert!(run(
        &mut c,
        "binding",
        &json!({"task_id":"unknown","optional":true})
    )
    .is_err());
    Ok(())
}

#[test]
fn staged_files_edited_during_recovery_are_never_replaced() -> Result<()> {
    for recreate in [true, false] {
        let tmp = tempfile::tempdir()?;
        let (mut c, p) = fixture(tmp.path())?;
        let b = run(&mut c, "prepare", &p)?;
        let r = repo(&b, "api");
        let root = path(r);
        let name = "a.txt";
        let old = &b["baseline"]["repositories"][0]["files"][0];
        let target = objects::file(name, "100644", b"cloud")?;
        c.objects.put(&target, b"cloud".to_vec())?;
        c.objects.flush()?;
        let op = "recovery";
        let scratch = write::scratch(&b, r)?;
        let displaced = scratch.join("old");
        let staged = scratch.join("new");
        atomic(&staged, b"cloud")?;
        fs::rename(root.join(name), &displaced)?;
        if recreate {
            fs::write(root.join(name), "concurrent")?;
        }
        let j = c
            .dir
            .join("operations")
            .join(op)
            .join(format!("{}.json", sha("api:a.txt")));
        save(
            &j,
            &json!({"root":root,"task_repository_id":"api","relative":name,"expected":old,"target":target,"displaced":displaced,"staged":staged,"state":"STAGED"}),
        )?;
        let job = write::Change {
            key: "api".into(),
            name: name.into(),
            local: old.clone(),
            cloud: target,
        };
        let reply = job.apply(
            &parking_lot::Mutex::new(&mut c.objects),
            &b,
            op,
            &Value::Null,
            &write::Batch::default(),
        );
        if recreate {
            assert!(reply.is_err());
            assert_eq!(fs::read(root.join(name))?, b"concurrent");
            assert_eq!(read(j)?["state"], "CONCURRENT_CHANGE");
        } else {
            reply?;
            assert_eq!(fs::read(root.join(name))?, b"cloud");
            assert_eq!(read(j)?["state"], "SUCCEEDED");
        }
        assert_eq!(fs::read(displaced)?, b"first\n");
    }
    Ok(())
}
#[test]
fn no_new_upload_until_disk_change_and_status_token_rebase() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (mut c, p) = fixture(tmp.path())?;
    run(&mut c, "prepare", &p)?;
    let mut q = json!({"task_id":"task","delta_transport":true});
    let initial = run(&mut c, "status", &q)?;
    q["status_token"] = initial["transport"]["token"].clone();
    let next = run(&mut c, "status", &q)?;
    assert_eq!(next["transport"]["base_token"], q["status_token"]);
    assert_eq!(next["scan_metrics"][0]["files_read"], 0);
    fs::write(tmp.path().join("api/a.txt"), "new")?;
    let changed = run(&mut c, "status", &q)?;
    assert!(changed["transport"]["base_token"].is_null());
    assert_eq!(changed["scan_metrics"][0]["files_read"], 1);
    assert_ne!(initial["local_scan_seq"], changed["local_scan_seq"]);
    q["verify_raw"] = json!(true);
    assert_eq!(
        run(&mut c, "status", &q)?["scan_metrics"][0]["forced_content_checks"],
        1
    );
    Ok(())
}
#[test]
fn placeholder_is_text_only_never_followed_and_hardlinks_refused() -> Result<()> {
    use crate::git::{git, raw};
    let tmp = tempfile::tempdir()?;
    let (mut c, mut p) = fixture(tmp.path())?;
    let root = tmp.path().join("api");
    git(&root, &["config", "core.symlinks", "false"])?;
    let bytes = b"../sensitive";
    let oid = String::from_utf8(raw(
        &root,
        &["hash-object", "-w", "--stdin"],
        &[],
        Some(bytes),
    )?)?;
    git(
        &root,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("120000,{},link", oid.trim()),
        ],
    )?;
    git(&root, &["commit", "-m", "placeholder"])?;
    git(&root, &["checkout-index", "-f", "link"])?;
    p["repositories"][0]["base_commit_sha"] = json!(git(&root, &["rev-parse", "HEAD"])?);
    let b = run(&mut c, "prepare", &p)?;
    let v = files_of(repo(&b["baseline"], "api"))["link"];
    assert_eq!(v["sha256"], sha(bytes));
    assert_eq!(v["mode"], "120000");
    fs::hard_link(root.join("link"), tmp.path().join("alias"))?;
    assert!(run(&mut c, "capture", &p).is_err());
    Ok(())
}
#[test]
fn user_owned_branch_never_claimed_and_long_path_resume_preserves_edits() -> Result<()> {
    use crate::git::git;
    let tmp = tempfile::tempdir()?;
    let (mut c, mut p) = fixture(tmp.path())?;
    let src = tmp.path().join("api");
    p["directory_mode"] = json!("WORKTREE");
    git(&src, &["branch", "workspace/sync/task/api"])?;
    assert!(run(&mut c, "prepare", &p).is_err());
    assert_eq!(git(&src, &["branch", "--show-current"])?, "main");
    p["task_id"] = json!("other");
    let ready = run(&mut c, "prepare", &p)?;
    let target = path(repo(&ready, "api"));
    let long = "directory/".repeat(27) + "text.txt";
    atomic(target.join(&long), b"edit")?;
    let status = run(&mut c, "prepare", &p)?;
    assert_eq!(
        files_of(repo(&status["manifest"], "api"))[long.as_str()]["sha256"],
        sha("edit")
    );
    Ok(())
}
#[test]
fn assume_unchanged_cannot_hide_local_modification() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (mut c, p) = fixture(tmp.path())?;
    let dir = tmp.path().join("api");
    crate::git::git(&dir, &["update-index", "--assume-unchanged", "a.txt"])?;
    fs::write(dir.join("a.txt"), "hidden")?;
    assert!(run(&mut c, "prepare", &p).is_err());
    assert!(!c.file("task")?.exists());
    Ok(())
}
#[test]
fn accepted_input_must_match_frozen_bytes() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (mut c, p) = fixture(tmp.path())?;
    let b = run(&mut c, "prepare", &p)?;
    fs::write(tmp.path().join("api/a.txt"), "edited")?;
    let mut req = json!({"task_id":"task","operation_id":"capture"});
    let frozen = run(&mut c, "capture", &req)?;
    let mut target = frozen["manifest"].clone();
    target["snapshot_id"] = json!("accepted");
    target["source"] = json!("HUMAN_HANDOFF");
    req["target"] = b["baseline"].clone();
    req["permit"] = permit(&req["target"], "apply");
    assert!(run(&mut c, "accept_input", &req).is_err());
    req["target"] = target.clone();
    req["permit"] = permit(&target, "apply");
    assert!(run(&mut c, "accept_input", &req).is_err());
    req["permit"] = permit(&target, "input");
    assert!(delivery::authorize(&p, &target, &req["permit"], "apply").is_err());
    let mut altered = target.clone();
    altered["repositories"][0]["files"] = json!([]);
    let mut mismatch = req.clone();
    mismatch["target"] = altered.clone();
    mismatch["permit"] = permit(&altered, "input");
    assert!(run(&mut c, "accept_input", &mismatch).is_err());
    let result = run(&mut c, "accept_input", &req)?;
    assert_eq!(result["baseline"]["snapshot_id"], "accepted");
    assert_eq!(result["local_changes"], json!([]));
    Ok(())
}

#[test]
fn optional_history_is_read_only_and_corruption_is_not_a_miss() -> Result<()> {
    let t = tempfile::tempdir()?;
    let mut c = Collaboration::new(t.path(), None)?;
    let p = json!({"task_id":"cloud-only","optional":true});
    let file = c.file("cloud-only")?;
    assert!(run(&mut c, "binding", &p)?.is_null());
    assert_eq!(run(&mut c, "backups", &p)?["backups"], json!([]));
    assert!(!file.exists());
    assert!(run(&mut c, "status", &p).is_err());
    fs::create_dir_all(file.parent().unwrap())?;
    fs::write(&file, b"corrupt")?;
    for op in ["backups", "binding"] {
        assert!(run(&mut c, op, &p).is_err());
        assert!(run(&mut c, op, &json!({"task_id":"../escape","optional":true})).is_err());
    }
    assert_eq!(fs::read(file)?, b"corrupt");
    Ok(())
}

#[test]
fn optional_object_reads_distinguish_missing_empty_and_corrupt_digests() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut c = Collaboration::new(tmp.path(), None)?;
    for bytes in [b"".as_slice(), b"\0raw"] {
        let key = sha(bytes);
        let query = json!({"optional":true,"sha256":key});
        assert!(run(&mut c, "read_object", &query)?.is_null());
        run(
            &mut c,
            "cache_objects",
            &json!({"objects":[{"sha256":key,"content":B64.encode(bytes)}]}),
        )?;
        assert_eq!(
            run(&mut c, "read_object", &query)?["content"],
            B64.encode(bytes)
        );
    }
    assert!(run(
        &mut c,
        "read_object",
        &json!({"optional":true,"sha256":"invalid"})
    )
    .is_err());
    Ok(())
}

#[test]
fn cancelled_checkout_does_not_claim_the_repository_or_mutate_its_index() -> Result<()> {
    let t = tempfile::tempdir()?;
    let (mut c, p) = fixture(t.path())?;
    let gitdir = t.path().join("api/.git");
    let before = fs::read(gitdir.join("index"))?;
    let head = fs::read(gitdir.join("HEAD"))?;
    assert_eq!(run(&mut c, "stage_mappings", &p)?["ready"], true);
    run(&mut c, "cancel_checkout", &p)?;
    assert!(!c.file("task")?.exists());
    assert_eq!(before, fs::read(gitdir.join("index"))?);
    assert_eq!(head, fs::read(gitdir.join("HEAD"))?);
    let mut other = p.clone();
    other["task_id"] = json!("next");
    assert_eq!(run(&mut c, "stage_mappings", &other)?["ready"], true);
    Ok(())
}

mod advance;

mod incremental;

#[test]
fn concurrent_install_drains_successes_and_preserves_a_late_edit() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (mut c, p) = fixture(tmp.path())?;
    let mut b = run(&mut c, "prepare", &p)?;
    let root = path(repo(&b, "api")).to_owned();
    let mut rows = Vec::new();
    for i in 0..24 {
        let name = format!("item-{i}");
        let local = objects::file(&name, "100644", b"old")?;
        let cloud = objects::file(&name, "100644", b"new")?;
        c.objects.put(&local, b"old".to_vec())?;
        c.objects.put(&cloud, b"new".to_vec())?;
        fs::write(root.join(&name), b"old")?;
        rows.push(write::Change {
            key: "api".into(),
            name,
            local,
            cloud,
        });
    }
    c.objects.flush()?;
    let batch = write::Batch::prepare(&c.objects, &root, &rows)?;
    fs::write(root.join("item-18"), b"draft")?;
    let results = batch.install(&rows, &mut c.objects, &b, "many", &Value::Null)?;
    assert!(results.iter().any(|(i, r)| *i == 18 && r.is_err()));
    assert!(results.iter().any(|(_, r)| r.is_ok()));
    b["writing"] = json!({"op":"many","rows":rows.iter().map(|r|json!([r.key,r.name,r.local,r.cloud])).collect::<Vec<_>>()});
    write::recover(&c.dir, &mut b)?;
    for (i, r) in rows.iter().enumerate() {
        let installed = results
            .iter()
            .any(|(index, result)| *index == i && result.is_ok());
        let file = fs::read(root.join(&r.name))?;
        if installed {
            assert_eq!(file, b"new");
            assert_eq!(b["applied"][format!("api:{}", r.name)], r.cloud);
            let j = read(
                c.dir
                    .join("operations/many")
                    .join(format!("{}.json", sha(format!("api:{}", r.name)))),
            )?;
            assert_eq!(fs::read(s(&j["displaced"]))?, b"old");
            assert_eq!(j["actual_backup_sha256"], r.local["sha256"]);
        } else {
            assert_eq!(file, if i == 18 { "draft" } else { "old" }.as_bytes());
            assert!(b["applied"][format!("api:{}", r.name)].is_null());
        }
    }
    Ok(())
}
