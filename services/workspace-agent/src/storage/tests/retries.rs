use super::*;

#[test]
fn interrupted_multi_repo_checkout_retains_pins_without_visible_partial_files() -> Result<()> {
    let t = Setup::new()?;
    let a = t.repo("client")?;
    let b = t.repo("server")?;
    let mut p = t.args(json!([{"url":a,"relative":"web"},{"url":b,"relative":"api"}]));
    p["task_id"] = json!("provision");
    let rows = t.call("task.register", &p)?;
    let pinned = rows[1]["sha"].as_str().unwrap();
    let root = task_root(&t.node, "provision")?;
    // Git refuses a reset when another writer holds the index lock.
    let work = root.join("api");
    let admin = PathBuf::from(git(&t.node, &work, &["rev-parse", "--absolute-git-dir"])?);
    fs::write(admin.join("index.lock"), b"busy")?;
    assert!(t.call("task.materialize", &p).is_err());
    assert!(!root.exists());
    assert!(activate(&t.node, "provision").is_err());
    let state = task(&t.node, "provision")?;
    assert_eq!(state["ready"], false);
    assert_eq!(state["entries"][1]["sha"], pinned);
    fs::write(b.join("README.md"), b"new upstream\n")?;
    assert_ne!(t.commit(&b, "advance remote")?, pinned);
    t.call("task.materialize", &p)?;
    assert_eq!(git::revision(&t.node, &work, "HEAD")?, pinned);
    assert_eq!(fs::read(work.join("README.md"))?, b"stable\n");
    assert_eq!(fs::read(root.join("web/README.md"))?, b"stable\n");
    fs::write(work.join("README.md"), b"user edit")?;
    assert_eq!(t.call("task.register", &p)?[1]["sha"], pinned);
    t.call("task.materialize", &p)?;
    assert_eq!(fs::read(work.join("README.md"))?, b"user edit");
    t.call("task.release", &p)?;
    assert!(t.node.get("tasks", "provision")?.is_none());
    Ok(())
}

#[test]
fn cancelled_waiter_exits_while_owner_still_holds_workspace() -> Result<()> {
    let t = Setup::new()?;
    let args = t.args(json!([]));
    let key = workspaces::name(&workspace(&t.node, &args)?)?;
    let lock = t.node.lock(&format!("workspace:{key}"));
    let guard = lock.lock();
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = t.node.clone();
    let handle = std::thread::spawn(move || {
        tx.send(dispatch(&worker, "workspace.create", &args)).ok();
    });
    assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
    t.node.shutdown.send_replace(true);
    let result = rx.recv_timeout(Duration::from_secs(2));
    drop(guard);
    handle.join().unwrap();
    assert!(result?.is_err());
    assert!(t.node.list("workspaces")?.is_empty());
    Ok(())
}
