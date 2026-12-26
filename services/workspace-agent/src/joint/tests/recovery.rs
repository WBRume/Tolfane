use super::*;

#[test]
fn lost_tool_reply_replays_receipt_and_rejects_different_input() -> Result<()> {
    let lab = Lab::new(SOURCE)?;
    lab.start("a")?;
    lab.read("a", FILE)?;
    let (call, reply) = lab.begin("a", "edit", json!({"filePath":FILE}))?;
    assert_eq!(tool(&lab.node, "begin", &call)?, reply);
    let mut spoof = call.clone();
    spoof["input"]["filePath"] = json!("shop/other.py");
    assert!(tool(&lab.node, "begin", &spoof).is_err());
    fs::write(lab.work("a").join(FILE), SOURCE.replace("* 1", "* 2"))?;
    let end = lab.finish(&call)?;
    let saved = Author::lookup(&lab.node, "a")?.head;
    let Lab { node, source, _dir } = lab;
    drop(node);
    let node = Node::open(Settings::testing(_dir.path().to_owned(), "worktree"))?;
    let lab = Lab { node, source, _dir };
    assert_eq!(lab.finish(&call)?, end);
    assert_eq!(Author::lookup(&lab.node, "a")?.head, saved);
    assert!(tool(&lab.node, "begin", &call).is_err());
    assert!(tool(&lab.node, "abort", &call).is_err());
    assert!(lab.finish(&spoof).is_err());
    let late = json!({"sid":call["sid"],"call":"late","tool":"shell","input":{"command":"false"}});
    assert_eq!(tool(&lab.node, "abort", &late)?, json!({}));
    assert!(tool(&lab.node, "begin", &late).is_err());
    release(&lab.node, "a")?;
    assert!(lab.node.list("joint.receipts.a")?.is_empty());
    Ok(())
}

#[test]
fn interrupted_shell_cannot_repeat_or_publish_partial_output() -> Result<()> {
    let lab = Lab::new(SOURCE)?;
    lab.start("a")?;
    let (call, _) = lab.begin("a", "shell", json!({"command":"never-executed"}))?;
    let mut a = Author::lookup(&lab.node, "a")?;
    // Crash after persisting the execution claim, before capturing exit.
    a.call.as_mut().unwrap().outputs = Some(Set::new());
    a.save(&lab.node)?;
    fs::write(lab.work("a").join(FILE), "unexpected")?;
    assert!(tool(&lab.node, "begin", &call).is_err());
    assert!(tool(
        &lab.node,
        "exec",
        &json!({"sid":call["sid"],"cmd":"never-executed"})
    )
    .is_err());
    let error = lab.finish(&call).unwrap_err().to_string();
    assert_eq!(lab.finish(&call).unwrap_err().to_string(), error);
    assert_eq!(lab.read("a", FILE)?, SOURCE);
    assert!(Author::lookup(&lab.node, "a")?.delta.is_empty());
    Ok(())
}

#[test]
fn abort_restores_changed_files_and_preserves_unrelated_inodes() -> Result<()> {
    let lab = Lab::new(SOURCE)?;
    lab.start("a")?;
    let work = lab.work("a");
    let (call, _) = lab.begin("a", "write", json!({"path":"shop/new.txt"}))?;
    let before = fs::metadata(work.join(FILE))?;
    fs::write(work.join("shop/new.txt"), "draft")?;
    let reply = tool(&lab.node, "abort", &call)?;
    assert_eq!(tool(&lab.node, "abort", &call)?, reply);
    assert!(!work.join("shop/new.txt").exists());
    let after = fs::metadata(work.join(FILE))?;
    assert_eq!(before.modified()?, after.modified()?);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(before.ino(), after.ino());
    }
    Ok(())
}

#[test]
fn crlf_gitattributes_checkout_is_not_a_private_change() -> Result<()> {
    let lab = Lab::new(SOURCE)?;
    fs::write(lab.source.join(".gitattributes"), "*.cmd text eol=crlf\n")?;
    fs::write(lab.source.join("launch.cmd"), "echo ok\n")?;
    git(
        &lab.node,
        &lab.source,
        &["add", ".gitattributes", "launch.cmd"],
    )?;
    git(&lab.node, &lab.source, &["commit", "-m", "eol"])?;
    lab.input("a", "first")?;
    let checkout = lab.task("a").join("shop/launch.cmd");
    fs::write(&checkout, b"echo ok\r\n")?;
    lab.start("a")?;
    let a = Author::lookup(&lab.node, "a")?;
    assert!(a.delta.is_empty() && a.private.is_empty());
    assert_eq!(lab.read("a", "shop/launch.cmd")?, "echo ok\r\n");
    lab.input("b", "first")?;
    fs::write(lab.task("b").join("shop/launch.cmd"), b"echo changed\r\n")?;
    lab.start("b")?;
    let b = Author::lookup(&lab.node, "b")?;
    assert!(b.private.contains("shop/launch.cmd"));
    Ok(())
}

#[test]
fn read_only_shell_error_does_not_poison_prior_delivery() -> Result<()> {
    let lab = Lab::new(SOURCE)?;
    lab.start("ab")?;
    lab.edit("a", "* 1", "* 3")?;
    lab.edit("b", "+ 0", "+ 2")?;
    let (call, _) = lab.begin("a", "shell", json!({"command":"git diff"}))?;
    assert!(lab.finish(&call).is_err());
    assert!(Author::lookup(&lab.node, "a")?.failed.is_empty());
    assert_eq!(lab.cut("a")?["status"], "verified");
    lab.prepare("a", "recheck", &[])?;
    assert!(lab.read("a", FILE)?.contains("* 3 + 2"));
    let checked = checkpoint(
        &lab.node,
        "a",
        &json!({"job":"recheck","epoch":1,"stop":true}),
    )?;
    assert_eq!(checked["status"], "verified");
    assert_eq!(
        fs::read_to_string(lab.task("a").join(FILE))?,
        SOURCE.replace("* 1", "* 3")
    );
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn journal_detects_in_place_changes_and_rescans_on_directory_replacement() -> Result<()> {
    let lab = Lab::new(SOURCE)?;
    lab.start("a")?;
    let a = Author::lookup(&lab.node, "a")?;
    let root = lab.work("a");
    let known = trees::scan(&lab.node, &a, None)?;
    let path = root.join(FILE);
    fs::write(&path, SOURCE.replace("* 1", "* 2"))?;
    let changed = trees::scan(&lab.node, &a, Some(&known))?;
    assert_ne!(changed, known);
    assert_eq!(changed, trees::full_scan(&lab.node, &a, None)?);
    fs::rename(root.join("shop"), root.join("renamed"))?;
    let moved = trees::scan(&lab.node, &a, None)?;
    assert!(moved.contains_key("renamed/price.py") && !moved.contains_key(FILE));
    assert_eq!(moved, trees::full_scan(&lab.node, &a, None)?);
    Ok(())
}
