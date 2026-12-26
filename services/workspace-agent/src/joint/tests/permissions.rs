use super::*;
#[test]
fn forged_scope_repository_and_directory_are_rejected() -> Result<()> {
    let lab = Lab::new(SOURCE)?;
    let mut input = lab.input("a", "first")?;
    for (field, spoof) in [
        ("repo_url", "https://foreign.invalid/repo"),
        ("branch_name", "private"),
        ("rel_path", "other"),
    ] {
        let mut request = input.clone();
        request["repositories"][0][field] = json!(spoof);
        assert!(dispatch(&lab.node, "a", "prepare", &request).is_err());
    }
    input["workspace"] = json!("other");
    assert!(dispatch(&lab.node, "a", "prepare", &input).is_err());
    lab.start("a")?;
    for (kind, args) in [
        ("read", json!({"filePath":"../outside"})),
        ("write", json!({"filePath":"shop/.git/config"})),
        ("read", json!({"filePath":FILE,"path":"../invalid"})),
        ("shell", json!({"command":"echo test","background":true})),
        ("shell", json!({"command":"cat secrets","cwd":"../escape"})),
        ("glob", json!({"pattern":"../**/*.rs"})),
        ("grep", json!({"path":lab.task("a")})),
        ("other", json!({})),
    ] {
        assert!(lab.begin("a", kind, args).is_err(), "{kind}");
    }
    let (call, _) = lab.begin("a", "read", json!({"path":FILE}))?;
    assert!(lab.begin("a", "glob", json!({"pattern":"**/*"})).is_err());
    let mut stale = call.clone();
    stale["call"] = json!("unrelated");
    assert!(lab.finish(&stale).is_err());
    let outcome = lab.finish(&call)?;
    assert_eq!(lab.finish(&call)?, outcome);
    let (shell, _) = lab.begin("a", "shell", json!({"command":"true"}))?;
    assert!(tool(
        &lab.node,
        "exec",
        &json!({"sid":shell["sid"],"cmd":"false"})
    )
    .is_err());
    assert!(lab.finish(&shell).is_err());
    Ok(())
}
#[test]
fn abort_session_epoch_and_release_remove_private_state() -> Result<()> {
    let lab = Lab::new(SOURCE)?;
    lab.start("ab")?;
    let (call, _) = lab.begin("a", "read", json!({"filePath":FILE}))?;
    fs::write(lab.work("a").join(FILE), "untrusted")?;
    tool(&lab.node, "abort", &call)?;
    assert_eq!(lab.read("a", FILE)?, SOURCE);
    let mut input = lab.input("a", "first")?;
    input["epoch"] = json!(2);
    dispatch(&lab.node, "a", "prepare", &input)?;
    assert!(tool(&lab.node, "begin", &call).is_err());
    assert!(dispatch(
        &lab.node,
        "a",
        "bind",
        &json!({"job":"first","epoch":2,"session":"bfirst"})
    )
    .is_err());
    dispatch(
        &lab.node,
        "a",
        "bind",
        &json!({"job":"first","epoch":2,"session":"renewed"}),
    )?;
    assert_eq!(lab.read("a", FILE)?, SOURCE);
    let (call, _) = lab.begin("a", "read", json!({"filePath":FILE}))?;
    fs::write(lab.work("a").join("shop/secret"), "rejected")?;
    assert!(lab.finish(&call).is_err());
    assert!(!lab.work("a").join("shop/secret").exists());
    release(&lab.node, "a")?;
    release(&lab.node, "a")?;
    assert!(!lab.work("a").exists());
    assert!(lab.node.list("joint.anchor.a")?.is_empty());
    assert!(lab.node.get(SESSION, "renewed")?.is_none());
    assert!(lab.node.get(SESSION, "afirst")?.is_none());
    assert_eq!(lab.read("b", FILE)?, SOURCE);
    Ok(())
}
#[test]
fn mutable_files_cannot_replace_the_git_anchor() -> Result<()> {
    let lab = Lab::new(SOURCE)?;
    fs::write(lab.source.join("deleted"), b"binary\0")?;
    git(&lab.node, &lab.source, &["add", "deleted"])?;
    git(&lab.node, &lab.source, &["commit", "-m", "binary"])?;
    lab.input("a", "first")?;
    fs::remove_file(lab.task("a").join("shop/deleted"))?;
    fs::write(lab.task("a").join(FILE), "# editor\n")?;
    lab.prepare("a", "first", &[])?;
    let a = Author::lookup(&lab.node, "a")?;
    let base = a.baseline(&lab.node)?;
    assert_eq!(trees::read(&lab.node, "a", base.get(FILE))?, body(SOURCE));
    assert_eq!(
        trees::read(&lab.node, "a", base.get("shop/deleted"))?,
        body("binary\0")
    );
    assert!(a.private.contains(FILE) && a.private.contains("shop/deleted"));
    lab.cut("a")?;
    let live = lab.task("a").join(FILE);
    fs::write(&live, SOURCE)?;
    let pinned = lab.node.root.join("node/joint/a").join(&base[FILE].0);
    fs::write(&pinned, "broken")?;
    assert!(lab.prepare("a", "next", &[]).is_err());
    assert_eq!(fs::read_to_string(live)?, SOURCE);
    Ok(())
}
#[test]
fn sparse_replay_checks_additions_removals_binary_and_modes() -> Result<()> {
    let (_dir, node) = setup()?;
    let mut a = author("owner");
    let mut base = Inventory::new();
    for (key, data) in [("mode", "content"), ("deleted", "remove")] {
        base.insert(key.into(), trees::seal(&node, &a.id, &body(data))?.unwrap());
    }
    a.delta.insert("deleted".into(), None);
    a.delta.insert(
        "中文 dir/add".into(),
        trees::seal(&node, &a.id, &body("binary\0"))?,
    );
    #[cfg(unix)]
    a.delta
        .insert("mode".into(), Some(Blob(base["mode"].0.clone(), true)));
    proof::replay(&node, &a, &base)?;
    a.delta
        .insert("missing".into(), Some(Blob("0".repeat(64), false)));
    assert!(proof::replay(&node, &a, &base).is_err());
    Ok(())
}
#[test]
fn private_loop_names_do_not_own_properties_in_other_modules() -> Result<()> {
    let lab = Lab::new(SOURCE)?;
    lab.start("ab")?;
    lab.write(
        "a",
        "shop/start.test.ts",
        "import test from 'node:test'; for(let attempt=0;attempt<3;attempt++){}",
    )?;
    lab.write("b", "shop/growth.test.ts", "console.log(state.attempt)")?;
    lab.write("a", "shop/policy.ts", "export const limit = 10")?;
    let err = lab
        .write(
            "b",
            "shop/policy.test.ts",
            "import {limit} from './policy.ts'",
        )
        .unwrap_err();
    assert!(err.to_string().contains("peer definition"), "{err}");
    Ok(())
}
#[test]
fn superseded_evidence_and_corrupt_replay_are_never_published() -> Result<()> {
    let lab = Lab::new(SOURCE)?;
    lab.start("a")?;
    let old = Author::lookup(&lab.node, "a")?.plan(&lab.node)?;
    lab.edit("a", "* 1", "* 2")?;
    assert!(!old.fresh(&lab.node)?);
    let a = Author::lookup(&lab.node, "a")?;
    let blob = a.delta[FILE].as_ref().unwrap();
    fs::write(lab.node.root.join("node/joint/a").join(&blob.0), "corrupt")?;
    let result = lab.facts("a")?;
    assert_eq!(result["status"], "independent_failed");
    assert_eq!(result["runs"][0]["status"], "failed");
    Ok(())
}
#[cfg(unix)]
#[test]
fn unsafe_links_are_never_published() -> Result<()> {
    use std::os::unix::fs::symlink;
    let lab = Lab::new(SOURCE)?;
    lab.start("a")?;
    for hard in [false, true] {
        let alias = lab.work("a").join("shop/linked");
        let (call, _) = lab.begin("a", "write", json!({"path":"shop/linked"}))?;
        if hard {
            fs::hard_link(lab.work("a").join(FILE), &alias)?;
        } else {
            symlink(lab.task("a").join(FILE), &alias)?;
        }
        assert!(lab.finish(&call).is_err());
        assert!(!alias.is_symlink() && !alias.exists());
        assert_eq!(lab.read("a", FILE)?, SOURCE);
    }
    Ok(())
}
#[test]
fn background_checks_are_version_bounded_and_drain_deterministically() -> Result<()> {
    use std::sync::mpsc;
    let (_dir, node) = setup()?;
    let (send, recv) = mpsc::channel();
    let (stop, blocked) = mpsc::channel();
    let done = send.clone();
    schedule(&node, "proof:v1", move || {
        done.send(1)?;
        blocked.recv_timeout(Duration::from_secs(5))?;
        done.send(2)?;
        Ok(())
    })?;
    assert_eq!(recv.recv_timeout(Duration::from_secs(5))?, 1);
    let duplicate = send.clone();
    schedule(&node, "proof:v1", move || {
        duplicate.send(3)?;
        Ok(())
    })?;
    stop.send(())?;
    drain(&node);
    assert_eq!(recv.try_recv()?, 2);
    assert!(recv.try_recv().is_err());
    schedule(&node, "proof:v2", move || {
        send.send(4)?;
        Ok(())
    })?;
    assert!(node.checks.active.lock().keys.is_empty());
    assert!(node.checks.pool.lock().is_none());
    assert!(recv.try_recv().is_err());
    Ok(())
}
