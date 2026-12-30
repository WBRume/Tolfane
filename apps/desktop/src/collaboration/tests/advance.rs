use super::super::advance as install;
use super::*;
use crate::git::{git, raw};

fn proof(m: &Value, purpose: &str, tip: &str, tree: &str, patch: &[u8]) -> Value {
    let mut g = permit(m, purpose);
    g["projections"] = json!([["api", tip, tree, B64.encode(patch)]]);
    let sig = SigningKey::from_bytes(&[2u8; 32]).sign(&delivery::message(m, &g));
    g["signature"] = json!(B64.encode(sig.to_bytes()));
    g
}

#[test]
fn real_git_keeps_branch_folder_partial_index_and_private_file() -> Result<()> {
    let lab = tempfile::tempdir()?;
    let (mut c, mut p) = fixture(lab.path())?;
    let root = lab.path().join("api");
    let original = "header\n1\n2\n3\n4\n5\n6\n7\nbackoff(2)\n";
    let owner = original.replace("backoff(2)", "ceil(backoff(2))");
    let upstream = original.replace("(2)", "(3)");
    let result = owner.replace("(2)", "(3)");
    let file = root.join("a.txt");
    fs::write(root.join("unchanged.txt"), "same")?;
    git(&root, &["add", "unchanged.txt"])?;
    fs::write(&file, original)?;
    git(&root, &["commit", "-am", "fixture"])?;
    let start = git(&root, &["rev-parse", "HEAD"])?;
    p["repositories"][0]["base_commit_sha"] = json!(start);
    let peer = lab.path().join("shared");
    git(&root, &["clone", "-q", "--", ".", &peer.to_string_lossy()])?;
    fs::write(peer.join("a.txt"), &upstream)?;
    git(
        &peer,
        &[
            "-c",
            "user.name=peer",
            "-c",
            "user.email=peer@example.invalid",
            "commit",
            "-am",
            "B",
        ],
    )?;
    let tip = git(&peer, &["rev-parse", "HEAD"])?;
    fs::write(peer.join("a.txt"), &result)?;
    git(&peer, &["add", "a.txt"])?;
    let tree = git(&peer, &["write-tree"])?;
    let patch = raw(
        &peer,
        &["diff", "--cached", "--binary", "--full-index"],
        &[],
        None,
    )?;
    let setup = run(&mut c, "prepare", &p)?;
    let mut b = c.load("task")?;
    b["repositories"][0]["configured_git_url"] = json!(peer);
    c.persist(&b)?;
    let m = change(&mut c, &setup, "a.txt", owner.as_bytes())?;
    run(&mut c, "reconcile", &deliver(&m))?;
    let branch = git(&root, &["branch", "--show-current"])?;
    assert!(branch.starts_with("task/"));
    fs::write(&file, original.replace("header", "stage"))?;
    git(&root, &["add", "a.txt"])?;
    fs::write(
        &file,
        owner.replace("header", "draft").replace("(2)", "(99)"),
    )?;
    fs::write(root.join("notes.txt"), "personal")?;
    let receive = |c: &mut Collaboration| -> Result<Value> {
        run(
            c,
            "stage_delivery",
            &json!({"task_id":"task","target":m,"permit":proof(&m,"stage",&tip,&tree,&patch)}),
        )?;
        run(
            c,
            "reconcile",
            &json!({"task_id":"task","operation_id":id(),"target":m,"permit":proof(&m,"apply",&tip,&tree,&patch)}),
        )
    };
    let conflict = receive(&mut c)?;
    assert_eq!(conflict["state"], "CONFLICT_PENDING");
    assert_eq!(git(&root, &["rev-parse", "HEAD"])?, start);
    assert!(fs::read_to_string(&file)?.contains("99"));
    fs::write(&file, owner.replace("header", "draft"))?;
    let success = receive(&mut c)?;
    assert_eq!(success["state"], "READY", "{}", success["errors"]);
    assert_eq!(git(&root, &["branch", "--show-current"])?, branch);
    assert_eq!(git(&root, &["rev-parse", "main"])?, start);
    assert_eq!(git(&root, &["rev-parse", "HEAD"])?, tip);
    assert_eq!(
        git(&root, &["show", ":a.txt"])?,
        upstream.replace("header", "stage").trim()
    );
    assert_eq!(
        fs::read_to_string(&file)?,
        result.replace("header", "draft")
    );
    assert_eq!(fs::read_to_string(root.join("notes.txt"))?, "personal");
    drop(c);
    let mut c = Collaboration::new(lab.path(), None)?;
    let checked = run(&mut c, "status", &json!({"task_id":"task"}))?;
    assert!(checked["scan_metrics"][0]["restored"].as_u64().unwrap() >= 1);
    assert!(checked["scan_metrics"][0]["files_read"].as_u64().unwrap() >= 2);
    let out = run(
        &mut c,
        "capture",
        &json!({"task_id":"task","operation_id":"next","include_objects":false}),
    )?;
    assert_eq!(
        out["manifest"]["repositories"][0]["files"],
        m["repositories"][0]["files"]
    );
    let handoff = run(
        &mut c,
        "capture",
        &json!({"task_id":"task","operation_id":"manual","include_objects":false,"include_drafts":true}),
    )?;
    let v = files_of(repo(&handoff["manifest"], "api"))["a.txt"];
    assert_eq!(
        c.objects.get(s(&v["sha256"]))?,
        owner.replace("header", "draft").as_bytes()
    );
    // Even a zero-write delivery must not issue a receipt for owner bytes
    // that changed between stage and apply, with no watcher to protect us.
    let draft = fs::read(&file)?;
    assert_eq!(receive(&mut c)?["state"], "READY");
    run(
        &mut c,
        "stage_delivery",
        &json!({"task_id":"task","target":m,"permit":proof(&m,"stage",&tip,&tree,&patch)}),
    )?;
    fs::write(&file, "saved by the IDE")?;
    let race = run(&mut c, "reconcile",
        &json!({"task_id":"task","operation_id":id(),"target":m,"permit":proof(&m,"apply",&tip,&tree,&patch)}))
        .unwrap_err();
    assert!(
        race.to_string().contains("本地文件在核对后发生变化"),
        "{race}"
    );
    assert_eq!(fs::read(&file)?, b"saved by the IDE");
    assert!(!root.join(".git/index.lock").exists());
    fs::write(&file, draft)?;
    assert_eq!(receive(&mut c)?["state"], "READY");
    git(&root, &["commit", "-m", "developer"])?;
    let user = git(&root, &["rev-parse", "HEAD"])?;
    assert!(receive(&mut c).is_err());
    assert_eq!(git(&root, &["rev-parse", "HEAD"])?, user);
    assert_eq!(
        git(&root, &["worktree", "list", "--porcelain"])?
            .matches("worktree ")
            .count(),
        1
    );
    Ok(())
}

#[test]
fn busy_first_checkout_is_dedicated_once_without_touching_original() -> Result<()> {
    let lab = tempfile::tempdir()?;
    let (mut c, mut p) = fixture(lab.path())?;
    let root = lab.path().join("api");
    fs::write(root.join("a.txt"), "draft")?;
    assert_eq!(run(&mut c, "inspect_mappings", &p)?["ready"], false);
    let dir = run(&mut c, "dedicate", &p)?;
    assert!(run(&mut c, "dedicate", &p).is_err());
    p["repositories"][0]["local_path"] = dir.clone();
    let first = run(&mut c, "prepare", &p)?;
    assert_eq!(first["repositories"][0]["local_worktree_path"], dir);
    assert_eq!(fs::read_to_string(root.join("a.txt"))?, "draft");
    assert_eq!(git(&root, &["branch", "--show-current"])?, "main");
    assert_eq!(
        run(&mut c, "prepare", &p)?["repositories"][0]["generation"],
        first["repositories"][0]["generation"]
    );
    Ok(())
}

#[test]
fn interrupted_receipt_preserves_existing_commit_and_foreign_lock() -> Result<()> {
    let lab = tempfile::tempdir()?;
    let (mut c, p) = fixture(lab.path())?;
    run(&mut c, "prepare", &p)?;
    let mut b = c.load("task")?;
    let root = lab.path().join("api");
    fs::write(root.join("a.txt"), "owner\n")?;
    git(&root, &["commit", "-am", "local work"])?;
    let current = git(&root, &["rev-parse", "HEAD"])?;
    let tree = git(&root, &["rev-parse", "HEAD^{tree}"])?;
    let r = &mut b["repositories"][0];
    r["owner_tree"] = json!(tree);
    let plan = install::prepare(r, projection::head(r), &tree, &c.dir)?;
    let file = Path::new(s(&r["git_dir"])).join("index.lock");
    let lock = install::lock(r, &plan, &c.dir)?;
    b["installing"] = json!({"api":{"plan":plan, "tree":tree}});
    c.persist(&b)?;
    // Simulate a stopped writer. Only the uniquely marked lock may be reclaimed.
    fs::write(&file, b"foreign")?;
    assert!(c.recover_advance(&mut b).is_err());
    assert_eq!(fs::read(&file)?, b"foreign");
    fs::write(&file, s(&plan["marker"]))?;
    c.recover_advance(&mut b)?;
    drop(lock);
    assert!(!file.exists());
    assert_eq!(git(&root, &["rev-parse", "HEAD"])?, current);
    assert!(b["installing"].is_null());
    Ok(())
}

#[test]
fn interrupted_after_ref_update_recovers_only_proven_staged_index() -> Result<()> {
    let lab = tempfile::tempdir()?;
    let (mut c, p) = fixture(lab.path())?;
    run(&mut c, "prepare", &p)?;
    let mut b = c.load("task")?;
    let root = lab.path().join("api");
    let peer = lab.path().join("peer");
    git(&root, &["clone", "-q", "--", ".", &peer.to_string_lossy()])?;
    fs::write(peer.join("upstream.txt"), "B")?;
    git(&peer, &["add", "upstream.txt"])?;
    git(
        &peer,
        &[
            "-c",
            "user.name=Peer",
            "-c",
            "user.email=peer@example.invalid",
            "commit",
            "-qm",
            "B",
        ],
    )?;
    let tip = git(&peer, &["rev-parse", "HEAD"])?;
    let owner = git(&peer, &["rev-parse", "HEAD^{tree}"])?;
    git(&root, &["fetch", "--", &peer.to_string_lossy(), &tip])?;
    fs::write(root.join("a.txt"), "staged\n")?;
    git(&root, &["add", "a.txt"])?;
    fs::write(root.join("a.txt"), "private\n")?;
    let r = &mut b["repositories"][0];
    r["configured_git_url"] = json!(peer);
    // The peer was cloned after binding, so it initially advertises the same
    // branch. Refuse a published task branch, then use a distinct target.
    let published = install::prepare(r, &tip, &owner, &c.dir).unwrap_err();
    assert!(published.to_string().contains("已推送"));
    git(&peer, &["branch", "-m", "peer-tip"])?;
    let plan = install::prepare(r, &tip, &owner, &c.dir)?;
    b["installing"] = json!({"api":{"plan":plan,"tree":owner}});
    c.persist(&b)?;
    fs::write(root.join("upstream.txt"), "B")?;
    git(&root, &["update-ref", "HEAD", &tip, s(&plan["from"])])?;
    // The interrupted rename lost the lock, the candidate index is still journaled.
    c.recover_advance(&mut b)?;
    c.recover_advance(&mut b)?;
    assert_eq!(b["repositories"][0]["installed_head"], tip);
    assert_eq!(b["repositories"][0]["owner_tree"], owner);
    assert_eq!(git(&root, &["show", ":upstream.txt"])?, "B");
    assert_eq!(git(&root, &["show", ":a.txt"])?, "staged");
    assert_eq!(fs::read_to_string(root.join("a.txt"))?, "private\n");
    Ok(())
}
