use super::*;
use crate::git::git;

#[test]
fn restart_reads_only_unknown_and_changed_bytes_without_watcher_events() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path().join("api");
    let (mut c, mut p) = fixture(t.path())?;
    atomic(root.join("docs/deep/kept.txt"), "unchanged")?;
    atomic(root.join("docs/deep/removed.txt"), "gone")?;
    atomic(root.join("docs/sibling.txt"), "old")?;
    git(&root, &["add", "docs"])?;
    git(&root, &["commit", "-m", "nested files"])?;
    p["repositories"][0]["base_commit_sha"] = json!(git(&root, &["rev-parse", "HEAD"])?);
    run(&mut c, "prepare", &p)?;
    let q = json!({"task_id":"task"});
    let first = run(
        &mut c,
        "status",
        &json!({"task_id":"task","verify_raw":true}),
    )?;
    assert_eq!(first["scan_metrics"][0]["files_read"], 4);
    drop(c);

    let mut c = Collaboration::new(t.path(), None)?;
    let restored = run(&mut c, "status", &q)?;
    assert_eq!(restored["scan_metrics"][0]["restored"], 4);
    assert_eq!(restored["scan_metrics"][0]["files_read"], 0);
    assert_eq!(restored["manifest"], first["manifest"]);
    drop(c);

    let a = root.join("a.txt");
    let time = a.metadata()?.modified()?;
    std::thread::sleep(Duration::from_millis(35));
    fs::write(&a, b"other\n")?;
    fs::OpenOptions::new()
        .write(true)
        .open(&a)?
        .set_modified(time)?;
    // Atomic replacement with identical size and write time.
    let file = root.join("docs/sibling.txt");
    let time = file.metadata()?.modified()?;
    atomic(&file, b"new")?;
    fs::OpenOptions::new()
        .write(true)
        .open(&file)?
        .set_modified(time)?;
    fs::remove_file(root.join("docs/deep/removed.txt"))?;
    fs::write(root.join("scratch.txt"), "personal")?;
    let mut c = Collaboration::new(t.path(), None)?;
    let actual = run(&mut c, "status", &q)?;
    assert_eq!(actual["scan_metrics"][0]["restored"], 1);
    assert_eq!(actual["scan_metrics"][0]["files_read"], 3);
    assert_eq!(arr(&actual["local_changes"]).len(), 4);
    let full = run(
        &mut c,
        "status",
        &json!({"task_id":"task","verify_raw":true}),
    )?;
    assert_eq!(full["manifest"], actual["manifest"]);
    assert_eq!(full["local_scan_seq"], actual["local_scan_seq"]);
    Ok(())
}

#[test]
fn corrupt_or_rebound_checkpoint_cannot_hide_edits() -> Result<()> {
    let t = tempfile::tempdir()?;
    let (mut c, p) = fixture(t.path())?;
    run(&mut c, "prepare", &p)?;
    let q = json!({"task_id":"task"});
    run(
        &mut c,
        "status",
        &json!({"task_id":"task","verify_raw":true}),
    )?;
    let file = fs::read_dir(c.dir.join("indexes"))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|p| p.extension().is_some_and(|v| v == "inventory"))
        .unwrap();
    drop(c);
    let mut bytes = fs::read(&file)?;
    bytes[0] ^= 1;
    fs::write(&file, bytes)?;
    let mut c = Collaboration::new(t.path(), None)?;
    let status = run(&mut c, "status", &q)?;
    assert_eq!(status["scan_metrics"][0]["files_read"], 1);
    let mut b = c.load("task")?;
    b["repositories"][0]["generation"] = json!(id());
    c.persist(&b)?;
    drop(c);
    let mut c = Collaboration::new(t.path(), None)?;
    let status = run(&mut c, "status", &q)?;
    assert_eq!(status["scan_metrics"][0]["files_read"], 1);
    Ok(())
}

#[test]
fn checkout_seeds_the_first_restart_and_warm_scan_accounts_for_new_paths() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path().join("api");
    let (mut c, mut p) = fixture(t.path())?;
    let dir = root.join("many");
    fs::create_dir(&dir)?;
    for i in 0..1024 {
        fs::write(dir.join(i.to_string()), "same\n")?;
    }
    git(&root, &["add", "many"])?;
    git(&root, &["commit", "-m", "many"])?;
    p["repositories"][0]["base_commit_sha"] = json!(git(&root, &["rev-parse", "HEAD"])?);
    run(&mut c, "prepare", &p)?;
    drop(c);
    let mut c = Collaboration::new(t.path(), None)?;
    let q = json!({"task_id":"task"});
    let cold = run(&mut c, "status", &q)?;
    assert_eq!(cold["scan_metrics"][0]["restored"], 1025);
    fs::remove_file(dir.join("0"))?;
    fs::write(dir.join("new.txt"), "draft")?;
    fs::write(dir.join(".env.local"), "private")?;
    let delta = run(&mut c, "status", &q)?;
    assert_eq!(arr(&delta["local_changes"]).len(), 2);
    assert_eq!(delta["scan_metrics"][0]["files_read"], 1);
    let full = run(
        &mut c,
        "status",
        &json!({"task_id":"task","verify_raw":true}),
    )?;
    assert_eq!(delta["manifest"], full["manifest"]);
    Ok(())
}
