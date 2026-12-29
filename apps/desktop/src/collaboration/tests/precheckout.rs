use super::*;

fn warm(c: &mut Collaboration, p: &Value) -> Result<Value> {
    let mut plan = c.plan_precheckout(p)?;
    plan.materialize()?;
    let mut ticket = p.clone();
    ticket["ticket"] = c.stage_precheckout(plan)?["ticket"].clone();
    Ok(ticket)
}
#[test]
fn dirty_source_is_untouched_and_claim_is_single_use() -> Result<()> {
    let t = tempfile::tempdir()?;
    let (mut c, p) = fixture(t.path())?;
    let source = t.path().join("api/a.txt");
    fs::write(&source, "mine")?;
    let mut ticket = warm(&mut c, &p)?;
    assert!(c.load("task")?.is_null());
    for field in [
        "base_commit_sha",
        "repo_url",
        "local_path",
        "task_repository_id",
        "branch_name",
    ] {
        let mut stale = ticket.clone();
        stale["repositories"][0][field] = json!("stale");
        assert!(run(&mut c, "claim_precheckout", &stale).is_err());
    }
    let rows = run(&mut c, "claim_precheckout", &ticket)?["repositories"].clone();
    assert!(run(&mut c, "claim_precheckout", &ticket).is_err());
    assert_ne!(rows[0]["local_path"], p["repositories"][0]["local_path"]);
    ticket["repositories"] = rows;
    assert_eq!(run(&mut c, "prepare", &ticket)?["state"], "PREPARED");
    assert_eq!(fs::read_to_string(source)?, "mine");
    Ok(())
}
#[test]
fn edit_after_warming_rejects_attach_and_preserves_file() -> Result<()> {
    let t = tempfile::tempdir()?;
    let (mut c, p) = fixture(t.path())?;
    let ticket = warm(&mut c, &p)?;
    let file = t.path().join("api/a.txt");
    fs::write(&file, "changed")?;
    let rows = run(&mut c, "claim_precheckout", &ticket)?["repositories"].clone();
    assert_eq!(rows, p["repositories"]);
    assert!(run(&mut c, "prepare", &p).is_err());
    assert_eq!(fs::read_to_string(file)?, "changed");
    Ok(())
}
#[test]
fn discard_removes_only_owned_unmodified_tree() -> Result<()> {
    for edit in [false, true] {
        let t = tempfile::tempdir()?;
        let (mut c, p) = fixture(t.path())?;
        fs::write(t.path().join("api/a.txt"), "mine")?;
        let ticket = warm(&mut c, &p)?;
        let root = t
            .path()
            .read_dir()?
            .flatten()
            .find(|e| e.file_name().to_string_lossy().starts_with("api-task-"))
            .unwrap()
            .path();
        if edit {
            fs::write(root.join("notes.txt"), "keep")?
        }
        let mut wrong = ticket.clone();
        wrong["ticket"] = json!("other");
        assert!(run(&mut c, "discard_precheckout", &wrong).is_err());
        run(&mut c, "discard_precheckout", &ticket)?;
        assert_eq!(root.exists(), edit);
        if edit {
            assert_eq!(fs::read_to_string(root.join("notes.txt"))?, "keep");
        }
        assert!(c.cuts.is_empty() && c.candidates.is_empty());
    }
    Ok(())
}

#[test]
fn different_head_only_supplies_objects_and_partial_index_is_untouched() -> Result<()> {
    use crate::git::git;
    let t = tempfile::tempdir()?;
    let (mut c, p) = fixture(t.path())?;
    let root = t.path().join("api");
    let file = root.join("a.txt");
    git(&root, &["commit", "--allow-empty", "-m", "local history"])?;
    let head = git(&root, &["rev-parse", "HEAD"])?;
    fs::write(&file, "staged\n")?;
    git(&root, &["add", "a.txt"])?;
    fs::write(&file, "unstaged\n")?;
    let mut ticket = warm(&mut c, &p)?;
    let rows = run(&mut c, "claim_precheckout", &ticket)?["repositories"].clone();
    let task_root = PathBuf::from(s(&rows[0]["local_path"]));
    assert_ne!(task_root, root);
    assert_eq!(
        git(&task_root, &["rev-parse", "HEAD"])?,
        p["repositories"][0]["base_commit_sha"]
    );
    ticket["repositories"] = rows;
    assert_eq!(run(&mut c, "prepare", &ticket)?["state"], "PREPARED");
    assert_eq!(git(&root, &["rev-parse", "HEAD"])?, head);
    assert_eq!(git(&root, &["show", ":a.txt"])?, "staged");
    assert_eq!(fs::read_to_string(file)?, "unstaged\n");
    Ok(())
}

#[test]
fn task_repository_supplies_unpublished_baseline_without_touching_dirty_source() -> Result<()> {
    use crate::collaboration::precheckout::Worktree;
    use crate::git::git;

    let t = tempfile::tempdir()?;
    let (c, mut p) = fixture(t.path())?;
    let source = t.path().join("api");
    let task_repo = t.path().join("task.git");
    fs::create_dir_all(&task_repo)?;
    git(&task_repo, &["init", "--bare"])?;

    let peer = t.path().join("peer");
    git(
        t.path(),
        &[
            "clone",
            "--",
            &source.to_string_lossy(),
            &peer.to_string_lossy(),
        ],
    )?;
    fs::write(peer.join("a.txt"), "task baseline\n")?;
    git(&peer, &["add", "a.txt"])?;
    git(&peer, &["commit", "-m", "task baseline"])?;
    let task_head = git(&peer, &["rev-parse", "HEAD"])?;
    git(
        &peer,
        &["remote", "add", "task", &task_repo.to_string_lossy()],
    )?;
    git(&peer, &["push", "task", "HEAD:task-baseline"])?;

    fs::write(source.join("local.txt"), "keep me\n")?;
    p["repositories"][0]["configured_git_url"] = json!("https://example.invalid/api.git");
    p["repositories"][0]["repo_url"] = json!(task_repo.to_string_lossy());
    p["repositories"][0]["base_commit_sha"] = json!(task_head.clone());
    let row = &p["repositories"][0];
    let tree = Worktree::create(&source, row, "task-baseline")?;
    let root = tree.publish();
    assert_eq!(git(&root, &["rev-parse", "HEAD"])?, task_head);
    assert_eq!(fs::read_to_string(source.join("local.txt"))?, "keep me\n");
    git(
        &source,
        &["worktree", "remove", "--", &root.to_string_lossy()],
    )?;
    assert!(!root.exists());
    drop(c);
    Ok(())
}

#[test]
fn remote_repointed_during_clean_checkout_invalidates_ticket() -> Result<()> {
    let t = tempfile::tempdir()?;
    let (mut c, p) = fixture(t.path())?;
    let ticket = warm(&mut c, &p)?;
    crate::git::git(
        &t.path().join("api"),
        &[
            "remote",
            "set-url",
            "origin",
            "https://example.invalid/wrong",
        ],
    )?;
    assert!(run(&mut c, "claim_precheckout", &ticket).is_err());
    assert!(c.load("task")?.is_null());
    run(&mut c, "discard_precheckout", &ticket)?;
    Ok(())
}

#[test]
fn parallel_owner_reads_reject_new_suspended_and_invalid_bindings() -> Result<()> {
    let t = tempfile::tempdir()?;
    let (mut c, p) = fixture(t.path())?;
    let row = |i: usize, suspended: bool| {
        json!({
            "task_id":format!("other{i}"),
            "task_root":t.path(),
            "released":true,
            "suspended":suspended,
            "repositories":[{"local_worktree_path":p["repositories"][0]["local_path"]}]
        })
    };
    for i in 0..9 {
        c.persist(&row(i, false))?;
    }
    let ticket = warm(&mut c, &p)?;
    for i in [0, 4, 8] {
        c.persist(&row(i, true))?;
        assert!(run(&mut c, "claim_precheckout", &ticket).is_err());
        c.persist(&row(i, false))?;
    }
    fs::write(c.file("other3")?, b"{")?;
    assert!(run(&mut c, "claim_precheckout", &ticket).is_err());
    c.persist(&row(3, false))?;
    assert_eq!(
        run(&mut c, "claim_precheckout", &ticket)?["repositories"],
        p["repositories"]
    );
    Ok(())
}

// Run only against a disposable lab checkout, never a user's directory.
#[test]
#[ignore = "requires the isolated workspace-engine fixture"]
fn external_engine_uses_production_checks() -> Result<()> {
    let root = PathBuf::from(std::env::var("LAB_SLOT")?);
    let name = root.file_name().unwrap().to_str().unwrap();
    ensure!(name.starts_with("slot-") && root.parent().unwrap().ends_with("bench"));
    let t = tempfile::tempdir()?;
    let (mut c, mut p) = fixture(t.path())?;
    resources::grant(
        c.dir.parent().unwrap(),
        &[root.with_file_name("source").to_string_lossy().to_string()],
        false,
    )?;
    p["task_id"] = json!(id());
    let row = &mut p["repositories"][0];
    row["local_path"] = json!(root);
    row["base_commit_sha"] = json!(std::env::var("LAB_SHA")?);
    row["branch_name"] = json!(format!("workspace/checkout/{}", &name[5..]));
    let start = std::time::Instant::now();
    let plan = c.plan_precheckout(&p)?;
    // Materialization is external. A rejected checkout must never be
    // substituted with a second worktree created by the built-in CLI.
    p["ticket"] = c.stage_precheckout(plan)?["ticket"].clone();
    let scanned = start.elapsed().as_secs_f64();
    let rows = run(&mut c, "claim_precheckout", &p)?["repositories"].clone();
    ensure!(run(&mut c, "claim_precheckout", &p).is_err());
    ensure!(dunce::canonicalize(s(&rows[0]["local_path"]))? == root);
    p["repositories"] = rows;
    let claimed = start.elapsed().as_secs_f64();
    ensure!(run(&mut c, "prepare", &p)?["state"] == "PREPARED");
    println!(
        "slot={name} scan={scanned} claim={} prepare={}",
        claimed - scanned,
        start.elapsed().as_secs_f64() - claimed
    );
    Ok(())
}

#[test]
fn reservation_only_transfers_matching_branch_and_runs_full_staging() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (mut c, mut p) = fixture(temp.path())?;
    let root = temp.path().join("api");
    crate::git::git(&root, &["commit", "--allow-empty", "-m", "my own commit"])?;
    fs::write(root.join("a.txt"), "mine")?;
    let mut provisional = c.plan_precheckout(&p)?;
    let ticket = provisional.reserve()?.unwrap();
    ensure!(provisional.matches(&ticket["ticket"]));
    ensure!(!provisional.matches(&json!("foreign")));
    p["repositories"][0]["branch_name"] = json!("changed");
    let mut other = c.plan_precheckout(&p)?;
    ensure!(!other.consume(&mut provisional)?);
    p["repositories"][0]["branch_name"] = json!("main");
    let mut actual = c.plan_precheckout(&p)?;
    ensure!(actual.consume(&mut provisional)?);
    ensure!(!other.consume(&mut provisional)?);
    actual.materialize()?;
    p["ticket"] = c.stage_precheckout(actual)?["ticket"].clone();
    let mapped = run(&mut c, "claim_precheckout", &p)?;
    ensure!(run(&mut c, "claim_precheckout", &p).is_err());
    p["repositories"] = mapped["repositories"].clone();
    assert_eq!(run(&mut c, "prepare", &p)?["state"], "PREPARED");
    assert_eq!(fs::read(temp.path().join("api/a.txt"))?, b"mine");
    Ok(())
}
#[test]
fn dirty_reservation_cannot_be_claimed_or_erased() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (mut c, p) = fixture(temp.path())?;
    fs::write(temp.path().join("api/a.txt"), "mine")?;
    let mut draft = c.plan_precheckout(&p)?;
    draft.reserve()?;
    let folder = temp
        .path()
        .read_dir()?
        .flatten()
        .find(|e| e.file_name().to_string_lossy().starts_with("api-task-"))
        .unwrap()
        .path();
    fs::write(folder.join("a.txt"), "local edit")?;
    let mut actual = c.plan_precheckout(&p)?;
    ensure!(actual.consume(&mut draft)?);
    ensure!(c.stage_precheckout(actual).is_err());
    assert_eq!(fs::read(folder.join("a.txt"))?, b"local edit");
    Ok(())
}
