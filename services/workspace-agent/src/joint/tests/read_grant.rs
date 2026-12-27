use super::*;

fn pending(lab: &Lab) -> Result<(Value, Value, Value)> {
    let mut data = lab.input("a", "first")?;
    data["session"] = json!("early");
    for action in ["reserve", "hold", "grant_read"] {
        let _: crate::protocol::Command = serde_json::from_value(json!({
            "op":"task.joint","params":{"task_id":"a","action":action,"data":data}
        }))?;
        dispatch(&lab.node, "a", action, &data)?;
    }
    let binding = lab.node.get(SESSION, "early")?.unwrap();
    let read = json!({"call":"once","tool":"read","sid":"early","input":{"path":FILE}});
    Ok((data, binding, read))
}
fn xfs(root: std::ffi::OsString) -> Result<Lab> {
    let dir = tempfile::tempdir_in(root)?;
    let node = Node::open(Settings::testing(dir.path().to_owned(), "xfs_reflink"))?;
    Lab::with_node(SOURCE, dir, node)
}
#[test]
fn one_native_read_then_require_verified_handoff() -> Result<()> {
    let Some(root) = std::env::var_os("TEST_XFS_ROOT") else {
        return Ok(());
    };
    let lab = xfs(root)?;
    let (data, binding, read) = pending(&lab)?;
    let n = &lab.node;
    let work = lab.work("a");
    let mut wrong = data.clone();
    wrong["epoch"] = json!(2);
    assert!(dispatch(n, "a", "grant_read", &wrong).is_err());
    for name in [
        "shop/.git",
        "shop/../other",
        "shop/.env",
        "shop/opencode.json",
        "shop",
        "/etc/passwd",
        "shop/not-tracked",
    ] {
        let mut bad = read.clone();
        bad["input"]["path"] = json!(name);
        assert!(preview::begin(n, &binding, &bad)?.is_none());
    }
    for kind in ["shell", "write", "edit", "glob", "grep"] {
        let mut bad = read.clone();
        bad["tool"] = json!(kind);
        assert!(preview::begin(n, &binding, &bad)?.is_none());
        assert!(tool(n, "begin", &bad).is_err());
    }
    assert!(fs::read_dir(&work)?.next().is_none());
    assert!(preview::begin(n, &binding, &read)?.is_some());
    assert!(preview::begin(n, &binding, &read)?.is_some());
    assert_eq!(fs::read_to_string(work.join(FILE))?, SOURCE);
    assert!(!work.join("shop/.git").exists());
    assert!(n.get(AUTHOR, "a")?.is_none());
    assert!(tool(n, "exec", &read).is_err());
    let response = tool(n, "end", &read)?;
    assert!(fs::read_dir(&work)?.next().is_none());
    assert_eq!(response, tool(n, "end", &read)?);
    assert!(preview::begin(n, &binding, &read)?.is_none());
    dispatch(n, "a", "prepare", &data)?;
    dispatch(n, "a", "bind", &data)?;
    assert_eq!(response, tool(n, "end", &read)?);
    assert!(Author::lookup(n, "a")?.seen.contains_key(FILE));
    let (edit, _) = lab.begin("a", "edit", json!({"path":FILE}))?;
    fs::write(work.join(FILE), SOURCE.replace("* 1", "* 2"))?;
    lab.finish(&edit)?;
    lab.cut("a")?;
    assert_eq!(
        fs::read_to_string(lab.task("a").join(FILE))?,
        SOURCE.replace("* 1", "* 2")
    );
    Ok(())
}
#[test]
fn read_grant_refuses_mutation_and_revocation() -> Result<()> {
    let Some(root) = std::env::var_os("TEST_XFS_ROOT") else {
        return Ok(());
    };
    let lab = xfs(root)?;
    let (data, binding, read) = pending(&lab)?;
    let n = &lab.node;
    assert!(preview::begin(n, &binding, &read)?.is_some());
    let path = lab.work("a").join(FILE);
    fs::remove_file(&path)?;
    fs::write(&path, "replacement")?;
    assert!(tool(n, "end", &read).is_err());
    dispatch(n, "a", "withdraw", &data)?;
    assert!(!path.exists());
    assert!(preview::begin(n, &binding, &read)?.is_none());
    assert!(tool(n, "end", &read).is_err());
    assert_eq!(fs::read_to_string(lab.task("a").join(FILE))?, SOURCE);
    Ok(())
}
#[test]
fn dirty_task_or_published_peer_requires_the_real_joint_view() -> Result<()> {
    let Some(root) = std::env::var_os("TEST_XFS_ROOT") else {
        return Ok(());
    };
    let lab = xfs(root)?;
    let (data, binding, read) = pending(&lab)?;
    lab.start("b")?;
    lab.edit("b", "* 1", "* 7")?;
    assert!(preview::begin(&lab.node, &binding, &read)?.is_none());
    dispatch(&lab.node, "a", "prepare", &data)?;
    dispatch(&lab.node, "a", "bind", &data)?;
    assert!(lab.read("a", FILE)?.contains("* 7"));
    Ok(())
}

#[test]
fn first_read_cannot_cover_later_local_changes_or_tampered_index() -> Result<()> {
    let Some(root) = std::env::var_os("TEST_XFS_ROOT") else {
        return Ok(());
    };
    let lab = xfs(root.clone())?;
    let (data, binding, read) = pending(&lab)?;
    let n = &lab.node;
    assert!(preview::begin(n, &binding, &read)?.is_some());
    tool(n, "end", &read)?;
    fs::write(lab.task("a").join(FILE), "draft")?;
    let mut changed = data;
    changed["inventory"] = lab.input("a", "first")?["inventory"].clone();
    assert!(dispatch(n, "a", "prepare", &changed).is_err());
    assert!(n.get(AUTHOR, "a")?.is_none());
    let fresh = xfs(root)?;
    let (_, binding, read) = pending(&fresh)?;
    git(
        &fresh.node,
        &fresh.task("a").join("shop"),
        &["rm", "--cached", "price.py"],
    )?;
    assert!(preview::begin(&fresh.node, &binding, &read)?.is_none());
    Ok(())
}
#[test]
fn pending_first_read_and_prepare_do_not_race_mounts() -> Result<()> {
    let Some(root) = std::env::var_os("TEST_XFS_ROOT") else {
        return Ok(());
    };
    let lab = xfs(root)?;
    let (data, binding, read) = pending(&lab)?;
    let n = &lab.node;
    let mut absolute = read.clone();
    absolute["input"]["path"] = json!(lab.work("a").join(FILE));
    assert!(preview::begin(n, &binding, &absolute)?.is_some());
    std::thread::scope(|s| -> Result<()> {
        let prepare = s.spawn(|| dispatch(n, "a", "prepare", &data));
        std::thread::sleep(Duration::from_millis(75));
        assert!(!prepare.is_finished());
        assert_eq!(fs::read_to_string(lab.work("a").join(FILE))?, SOURCE);
        tool(n, "end", &absolute)?;
        prepare.join().unwrap()?;
        Ok(())
    })?;
    dispatch(n, "a", "bind", &data)?;
    assert_eq!(lab.read("a", FILE)?, SOURCE);
    Ok(())
}
