use super::*;

fn bulk_fixture(root: &Path, count: usize) -> Result<(Collaboration, Value)> {
    let dir = root.join("api");
    crate::tests::repo(&dir)?;
    for i in 0..count {
        let d = dir.join("bulk").join(format!("d{}", i % 37));
        fs::create_dir_all(&d)?;
        fs::write(d.join(format!("f{i}.txt")), format!("file {i}\n"))?;
    }
    crate::git::git(&dir, &["add", "bulk"])?;
    crate::git::git(&dir, &["commit", "-q", "-m", "bulk"])?;
    let head = crate::git::git(&dir, &["rev-parse", "HEAD"])?;
    resources::configure(root, "collaboration")?;
    let runtime = Collaboration::new(root, None)?;
    let key = SigningKey::from_bytes(&[2u8; 32])
        .verifying_key()
        .to_public_key_der()
        .unwrap();
    let payload = json!({"task_id":"task","binding_id":"binding","directory_mode":"MAPPED","delivery_key":B64.encode(key),"repository_set_digest":"set","session_generation":1,"session_revision":1,"workspace_revision":1, "repositories":[{"task_repository_id":"api","repository_id":"api","repo_url":"https://example.invalid/api.git","repo_slug":"api","rel_path":"api","branch_name":"main","local_path":dir,"base_commit_sha":head}]});
    Ok((runtime, payload))
}

fn op(tag: &str, suffix: &str) -> String {
    format!("{tag}{suffix}")
}

fn timing_row(c: &Collaboration, tag: &str, suffix: &str) -> Value {
    timing_rows(c, tag)
        .into_iter()
        .find(|row| row["operation_id"] == op(tag, suffix))
        .unwrap()
}

#[test]
fn hot_snapshot_reuse_invalidates_immediately_for_every_change() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (mut c, p) = bulk_fixture(tmp.path(), 1200)?;
    let initial = run(&mut c, "prepare", &p)?;
    assert_eq!(initial["state"], "PREPARED");
    // First non-clean scan captures the watcher/index/ignore snapshot.
    let mut payload = p.clone();
    payload["operation_id"] = json!(op("w", "prepare"));
    assert_eq!(run(&mut c, "prepare", &payload)?["state"], "PREPARED");
    let tag = format!("hot-{}", id());
    let prepare = |c: &mut Collaboration, suffix: &str| {
        let mut payload = p.clone();
        payload["operation_id"] = json!(op(&tag, suffix));
        run(c, "prepare", &payload)
    };
    let status = |c: &mut Collaboration, suffix: &str| {
        run(
            c,
            "status",
            &json!({"task_id":"task","operation_id":op(&tag, suffix)}),
        )
    };
    let _metrics = MetricsEnv::enable();
    assert_eq!(prepare(&mut c, "warm")?["state"], "PREPARED");
    let warm = prepare(&mut c, "hot")?;
    assert_eq!(warm["state"], "PREPARED");
    let hot = timing_row(&c, &tag, "hot");
    assert_eq!(phase_u64(&hot, "n_scan_snapshot_reused"), 1, "{hot}");
    assert_eq!(phase_u64(&hot, "n_others_cache_hit"), 1, "{hot}");
    assert_eq!(phase_u64(&hot, "n_git_calls"), 0, "{hot}");
    assert_eq!(phase_u64(&hot, "n_files"), 1201, "{hot}");
    assert_eq!(phase_u64(&hot, "n_binding_cache_hit"), 1, "{hot}");

    // Immediate tracked-file edit between commands must never reuse the snapshot.
    let root = tmp.path().join("api");
    fs::write(root.join("a.txt"), "edited-immediate")?;
    let edited = status(&mut c, "edit")?;
    assert_eq!(
        files_of(repo(&edited["manifest"], "api"))["a.txt"]["sha256"],
        json!(sha("edited-immediate"))
    );
    assert_eq!(
        phase_u64(&timing_row(&c, &tag, "edit"), "n_scan_snapshot_reused"),
        0
    );

    // New untracked file created immediately before the next scan.
    fs::write(root.join("new-untracked.txt"), "new\n")?;
    let created = status(&mut c, "new")?;
    assert!(files_of(repo(&created["manifest"], "api")).contains_key("new-untracked.txt"));
    assert_eq!(
        phase_u64(&timing_row(&c, &tag, "new"), "n_scan_snapshot_reused"),
        0
    );

    // Changed ignore rules invalidate even without touching tracked files.
    fs::write(root.join(".gitignore"), "*.log\nsecret/\n")?;
    fs::write(root.join("ignored.log"), "ignored\n")?;
    std::thread::sleep(Duration::from_millis(30));
    let ignored = status(&mut c, "ignore")?;
    assert!(!files_of(repo(&ignored["manifest"], "api")).contains_key("ignored.log"));
    assert_eq!(
        phase_u64(&timing_row(&c, &tag, "ignore"), "n_scan_snapshot_reused"),
        0
    );

    // A changed Git index invalidates the cached snapshot.
    crate::git::git(&root, &["update-index", "--assume-unchanged", "a.txt"])?;
    let indexed = status(&mut c, "index")?;
    assert!(
        indexed["state"] == "READY" || indexed["state"] == "PREPARED",
        "{}",
        indexed["errors"]
    );
    assert_eq!(
        phase_u64(&timing_row(&c, &tag, "index"), "n_scan_snapshot_reused"),
        0
    );
    crate::git::git(&root, &["update-index", "--no-assume-unchanged", "a.txt"])?;
    status(&mut c, "settle")?;

    // Cross-process external binding rewrite (even with restored mtime) drops the cache.
    let file = c.file("task")?;
    let original_bytes = fs::read(&file)?;
    let original_stamp = fs::metadata(&file)?.modified()?;
    let mut binding: Value = serde_json::from_slice(&original_bytes)?;
    binding["errors"] = json!(["EXTERNAL-BINDING-MARKER"]);
    let changed_bytes = serde_json::to_vec(&binding)?;
    assert_ne!(changed_bytes, original_bytes);
    fs::write(&file, &changed_bytes)?;
    fs::OpenOptions::new()
        .write(true)
        .open(&file)?
        .set_modified(original_stamp)?;
    let external = run(
        &mut c,
        "binding",
        &json!({"task_id":"task","operation_id":op(&tag, "external")}),
    )?;
    assert_eq!(external["errors"], json!(["EXTERNAL-BINDING-MARKER"]));
    assert!(phase_u64(&timing_row(&c, &tag, "external"), "n_binding_cache_hit") == 0);
    fs::write(&file, b"{")?;
    assert!(run(
        &mut c,
        "binding",
        &json!({"task_id":"task","optional":true})
    )
    .is_err());
    fs::write(&file, &original_bytes)?;
    let restored = run(
        &mut c,
        "binding",
        &json!({"task_id":"task","operation_id":op(&tag, "restored")}),
    )?;
    assert_eq!(restored["errors"], json!([]));
    Ok(())
}

#[test]
fn sequence_digest_tracks_only_repository_files() -> Result<()> {
    let files = json!([
        {"path":"dir/中文 file.txt","mode":"100644","sha256":"a".repeat(64),"content_sha256":"b".repeat(64),"size":3},
        {"path":"quote\"slash\\tab\t.txt","mode":"100755","sha256":"c".repeat(64),"content_sha256":"d".repeat(64),"size":17},
    ]);
    let m =
        json!({"snapshot_id":"one","repositories":[{"task_repository_id":"api","files":files}]});
    let baseline = sequence_digest(&m)?;
    let mut bumped = m.clone();
    bumped["snapshot_id"] = json!("two");
    assert_eq!(sequence_digest(&bumped)?, baseline);
    let mut changed = m.clone();
    changed["repositories"][0]["files"][0]["sha256"] = json!("e".repeat(64));
    assert_ne!(sequence_digest(&changed)?, baseline);
    Ok(())
}
