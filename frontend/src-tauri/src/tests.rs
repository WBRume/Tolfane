use crate::{
    common::*,
    git::{self, git},
    profile_migration, system,
};
pub fn repo(root: &Path) -> Result<String> {
    fs::create_dir_all(root)?;
    git(root, &["init", "-b", "main"])?;
    for (key, value) in [
        ("user.name", "test"),
        ("user.email", "test@example.invalid"),
        ("commit.gpgSign", "false"),
        ("core.autocrlf", "false"),
    ] {
        git(root, &["config", key, value])?;
    }
    git(
        root,
        &["remote", "add", "origin", "https://example.invalid/api.git"],
    )?;
    fs::write(root.join("a.txt"), "first\n")?;
    git(root, &["add", "a.txt"])?;
    git(root, &["commit", "-m", "base"])?;
    git(root, &["rev-parse", "HEAD"])
}
#[test]
fn urls_and_remotes() {
    for url in [
        "file:///a",
        "javascript:alert(1)",
        "vscode:foo",
        "https://user:pw@example.org",
        "data:,a",
    ] {
        assert!(system::http(url).is_err())
    }
    assert!(system::http("https://example.org:8888").is_ok());
    for url in [
        "ssh://git@HOST:22/a/B.git",
        "git@Host:a/B.git",
        "https://host/a/B.git/",
    ] {
        assert_eq!(git::remote(url).unwrap(), "host/a/B");
    }
    assert_ne!(
        git::mapping_key("ssh://host:123/a"),
        git::mapping_key("https://host/a")
    );
    assert!(git::remote("file:///repo").is_err());
}
#[test]
fn settings_are_merged_and_scoped() -> Result<()> {
    let t = tempfile::tempdir()?;
    let cmd = |k, p: Value| system::config(t.path(), k, &p);
    cmd(
        "set",
        json!({"token":"t","serverUrl":"https://example.invalid/","onboardingCompleted":true}),
    )?;
    let c = cmd("set", json!({"ide":{"editor":"pycharm","executable":"c"}}))?;
    assert_eq!(c["serverUrl"], "https://example.invalid");
    assert_eq!(c["token"], "t");
    let q = json!({"workspaceId":"w","remoteUrl":"git@host:a.git","localPath":"repo"});
    cmd("set-repo-mapping", q.clone())?;
    assert_eq!(
        cmd(
            "get-repo-mapping",
            json!({"workspaceId":"w","remoteUrl":"https://host/a"})
        )?["localPath"],
        "repo"
    );
    assert!(cmd(
        "get-repo-mapping",
        json!({"workspaceId":"v","remoteUrl":"git@host:a.git"})
    )?
    .is_null());
    cmd("remove-repo-mapping", q.clone())?;
    assert!(cmd("get-repo-mapping", q)?.is_null());
    assert!(cmd("set-repo-mapping", json!({})).is_err());
    Ok(())
}
#[test]
fn migration_preserves_sqlite_identity_and_new_preferences() -> Result<()> {
    let t = tempfile::tempdir()?;
    let src = t.path().join("Tolfane");
    let h = t.path().join("new");
    let dir = "local-resources/old";
    save(src.join("config.json"), &json!({"token":"old"}))?;
    save(
        src.join(dir).join("identity.json"),
        &json!({"host_id":"original"}),
    )?;
    let conn = rusqlite::Connection::open(src.join(dir).join("journal.sqlite3"))?;
    conn.execute_batch(
        "PRAGMA journal_mode=WAL;CREATE TABLE old(value TEXT);INSERT INTO old VALUES('ok');",
    )?;
    let resources = profile_migration::migrate(&h)?;
    assert_eq!(resources, src);
    assert_eq!(read(h.join("config.json"))?["token"], "old");
    assert_eq!(
        read(resources.join(dir).join("identity.json"))?["host_id"],
        "original"
    );
    let conn = rusqlite::Connection::open(resources.join(dir).join("journal.sqlite3"))?;
    assert_eq!(
        conn.query_row("SELECT value FROM old", [], |r| r.get::<_, String>(0))?,
        "ok"
    );
    system::config(&h, "set", &json!({"token":"edited"}))?;
    let resources = profile_migration::migrate(&h)?;
    assert_eq!(resources, src);
    assert_eq!(read(h.join("config.json"))?["token"], "edited");
    Ok(())
}
#[test]
fn sandbox_does_not_accept_prefix_traversal_or_git_control_paths() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path().join("app");
    for p in [
        "../b",
        "./a",
        "a/../b",
        "/c",
        "C:/z",
        "x:y",
        "a//b",
        ".git/index",
        "a/GIT~1/HEAD",
        "a\\.Git\\objects",
    ] {
        assert!(data_path(&root, p).is_err(), "{p}");
    }
    assert!(inside(t.path().join("apple"), &[root]).is_err());
    assert!(absolute(Path::new("relative")).is_err());
    Ok(())
}
#[test]
fn symlink_or_junction_cannot_expand_the_grant() -> Result<()> {
    let t = tempfile::tempdir()?;
    let link = t.path().join("alias");
    let dir = t.path().join("other");
    fs::create_dir(&dir)?;
    #[cfg(windows)]
    assert!(crate::process::program("cmd.exe")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(&link)
        .arg(&dir)
        .output()?
        .status
        .success());
    #[cfg(unix)]
    std::os::unix::fs::symlink(&dir, &link)?;
    assert!(child(t.path(), "alias/file").is_err());
    assert!(walk(t.path()).is_err());
    Ok(())
}
#[test]
fn validate_all_before_materialization() -> Result<()> {
    let t = tempfile::tempdir()?;
    let mut file = json!({"path":"安全.md","content":B64.encode("中"),"sha256":sha("中")});
    let mut other = file.clone();
    other["path"] = json!("bin");
    other["content"] = json!("!!!!");
    assert!(write_files(t.path(), &json!([file, other])).is_err());
    assert_eq!(walk(t.path())?.len(), 0);
    write_files(t.path(), &json!([file]))?;
    file["sha256"] = json!("bad");
    assert!(write_files(t.path(), &json!([file])).is_err());
    assert_eq!(fs::read_to_string(t.path().join("安全.md"))?, "中");
    Ok(())
}
#[test]
fn desktop_git_status_and_patch_worktree() -> Result<()> {
    let t = tempfile::tempdir()?;
    let dir = t.path().join("source");
    let head = repo(&dir)?;
    let cmd = |k, p: Value| git::execute(t.path(), k, &p);
    let mut p =
        json!({"repoPath":dir,"baseSha":head,"baseBranch":"main","branch":"task-patch/task/v2-a"});
    assert_eq!(cmd("get-head-sha", p.clone())?["headSha"], head);
    assert_eq!(cmd("get-remotes", p.clone())?[0]["name"], "origin");
    assert_eq!(cmd("get-status", p.clone())?["isClean"], true);
    let target = cmd("prepare-patch-worktree", p.clone())?["path"].clone();
    fs::write(dir.join("a.txt"), "second\n")?;
    let patch = git(&dir, &["diff", "--binary"])?;
    assert_eq!(cmd("get-status", p.clone())?["isClean"], false);
    p["repoPath"] = target.clone();
    p["patchText"] = json!(patch + "\n");
    cmd("apply-patch-with-three-way", p.clone())?;
    assert_eq!(
        fs::read_to_string(Path::new(s(&target)).join("a.txt"))?,
        "second\n"
    );
    p["branch"] = json!("-f");
    assert!(cmd("create-local-branch", p.clone()).is_err());
    assert!(cmd("prepare-patch-worktree", p).is_err());
    Ok(())
}
#[test]
fn protected_git_rejects_checkout() -> Result<()> {
    let t = tempfile::tempdir()?;
    let dir = t.path().join("source");
    repo(&dir)?;
    let p = json!({"repoPath":dir,"branch":"feature"});
    git::execute(t.path(), "create-local-branch", &p)?;
    save(registry(t.path()), &json!([dir]))?;
    assert!(git::execute(
        t.path(),
        "checkout-branch",
        &json!({"repoPath":dir,"branch":"main"})
    )
    .is_err());
    assert_eq!(git(&dir, &["branch", "--show-current"])?, "feature");
    Ok(())
}

#[test]
fn patch_worktree_fetches_missing_commit_from_fork_without_touching_dirty_source() -> Result<()> {
    let t = tempfile::tempdir()?;
    let src = t.path().join("source");
    let fork = t.path().join("personal");
    let origin = t.path().join("upstream");
    let first = repo(&src)?;
    for root in [&origin, &fork] {
        git(&src, &["clone", "--no-local", ".", &root.to_string_lossy()])?;
    }
    git(
        &src,
        &["remote", "set-url", "origin", &origin.to_string_lossy()],
    )?;
    git(
        &src,
        &["remote", "add", "personal", &fork.to_string_lossy()],
    )?;
    fs::write(src.join("a.txt"), "unsaved changes\n")?;
    fs::write(fork.join("a.txt"), "new version\n")?;
    git(
        &fork,
        &[
            "-c",
            "user.email=tests@example.invalid",
            "-c",
            "user.name=tests",
            "commit",
            "--no-gpg-sign",
            "-am",
            "fork",
        ],
    )?;
    let sha = git(&fork, &["rev-parse", "HEAD"])?;
    let mut args = json!({"repoPath":src,"baseBranch":"main","branch":"task-patch/task/v3","baseSha":"a".repeat(40)});
    assert!(git::execute(t.path(), "prepare-patch-worktree", &args).is_err());
    assert!(git(
        &src,
        &["rev-parse", "--verify", "refs/heads/task-patch/task/v3"]
    )
    .is_err());
    assert!(!t.path().join(".workspace-patch-worktrees").exists());
    args["baseSha"] = json!(sha);
    let out = git::execute(t.path(), "prepare-patch-worktree", &args)?;
    let result = Path::new(s(&out["path"]));
    assert_eq!(git(result, &["rev-parse", "HEAD"])?, sha);
    assert_eq!(git(&src, &["rev-parse", "HEAD"])?, first);
    assert_eq!(fs::read_to_string(src.join("a.txt"))?, "unsaved changes\n");
    Ok(())
}

#[test]
fn active_offline_decoder_cancel_and_application_exit() -> Result<()> {
    use crate::{process, speech};
    use std::thread;
    if option_env!("SPEECH_BUILD_MODE") != Some("offline")
        || std::env::var_os("SPEECH_TEST_WAV").is_none()
    {
        return Ok(());
    }
    // Run exit in a dedicated test process. Its STOP flag and temporary files
    // must never affect other tests, including a concurrent model inference.
    let Ok(action) = std::env::var("TOLFANE_TEST_DECODER_ACTION") else {
        for mode in ["cancel", "exit"] {
            let dir = tempfile::tempdir()?;
            let result = process::program(std::env::current_exe()?)
                .args([
                    "--exact",
                    "tests::active_offline_decoder_cancel_and_application_exit",
                    "--nocapture",
                ])
                .env("TOLFANE_TEST_DECODER_ACTION", mode)
                .env("TEMP", dir.path())
                .env("TMP", dir.path())
                .env("TMPDIR", dir.path())
                .output()?;
            ensure!(
                result.status.success(),
                "{} {}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
            assert!(fs::read_dir(dir.path())?.next().is_none());
        }
        return Ok(());
    };
    let input = fs::read(std::env::var_os("SPEECH_TEST_WAV").unwrap())?;
    let payload = json!({"id":"active","wavBase64":B64.encode(input)});
    let resources = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let worker = thread::spawn(move || {
        let _work = process::Work::start()?;
        speech::execute(resources, "transcribe", &payload)
    });
    let start = Instant::now();
    let dir = loop {
        if let Some(dir) = fs::read_dir(std::env::temp_dir())?.flatten().find(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("speech-recorder-")
                && e.path().join("input.wav").is_file()
        }) {
            break dir.path();
        }
        ensure!(
            !worker.is_finished() && start.elapsed().as_secs() < 60,
            "Recording was not materialized"
        );
        thread::sleep(Duration::from_millis(10));
    };
    thread::sleep(Duration::from_millis(60));
    assert!(!worker.is_finished());
    assert!(
        speech::execute(resources, "transcribe", &json!({"id":"second"}))
            .unwrap_err()
            .to_string()
            .contains("busy")
    );
    if action == "exit" {
        process::shutdown();
    } else {
        speech::execute(resources, "cancel", &json!({"id":"active"}))?;
    }
    let err = worker.join().unwrap().unwrap_err();
    assert!(err.to_string().contains("cancel"), "{err}");
    assert!(!dir.exists());
    Ok(())
}
