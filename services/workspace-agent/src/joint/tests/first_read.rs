use super::*;
use crate::{disk, overlay};
use std::os::unix::fs::{FileExt, MetadataExt};

fn init(lab: &Lab, name: &str) -> Result<()> {
    lab.register(
        name,
        json!([{"relative":"shop","url":lab.source,"ref":"main"}]),
    )
}
fn cut(lab: &Lab, name: &str) -> Result<()> {
    disk::dispatch(
        &lab.node,
        "task.snapshot_create",
        &json!({
            "task_id":name,"workspace_id":"space","provider":"none","seed_initial":true
        }),
    )?;
    Ok(())
}
fn template(lab: &Lab, name: &str) -> Result<PathBuf> {
    let k = format!("tasks/{name}/shop");
    let rec = lab.node.get("overlay", &k)?.context("No task overlay")?;
    Ok(lab.node.root.join(field(&rec, "lower")?))
}
fn read_private(lab: &Lab, name: &str, content: &str) -> Result<()> {
    let mut pack = disk::pack::Reader::open(&lab.node, name)?.context("Missing private pack")?;
    assert_eq!(
        pack.read(&workspace_core::sha(content), false)?.as_deref(),
        Some(content.as_bytes())
    );
    assert!(pack.read(&workspace_core::sha(content), true)?.is_none());
    Ok(())
}
#[test]
fn private_seed_does_not_transfer_visibility_or_follow_donor_mutations() -> Result<()> {
    let Some(root) = std::env::var_os("TEST_XFS_ROOT") else {
        return Ok(());
    };
    let dir = tempfile::tempdir_in(root)?;
    let node = Node::open(Settings::testing(dir.path().to_owned(), "xfs_reflink"))?;
    let lab = Lab::with_node(SOURCE, dir, node)?;
    let data = |n: &str| {
        lab.node
            .root
            .join(format!("snapshots/blobs/{n}/initial.data"))
    };
    init(&lab, "a")?;
    cut(&lab, "a")?;
    assert!(lab.node.seed.cached());
    assert!(overlay::untouched(
        &lab.node,
        &lab.task("a").join("shop"),
        &template(&lab, "a")?
    ));
    rusqlite::Connection::open(data("a").with_file_name("initial.sqlite3"))?
        .execute("UPDATE files SET visible=1", [])?;
    init(&lab, "b")?;
    cut(&lab, "b")?;
    assert_ne!(data("a").metadata()?.ino(), data("b").metadata()?.ino());
    read_private(&lab, "b", SOURCE)?;
    fs::OpenOptions::new()
        .write(true)
        .open(data("b"))?
        .write_all_at(b"!", 0)?;
    init(&lab, "c")?;
    cut(&lab, "c")?;
    read_private(&lab, "c", SOURCE)?;
    Ok(())
}

#[test]
fn dirty_upper_whiteout_and_replaced_lower_cannot_use_pristine_input() -> Result<()> {
    let Some(root) = std::env::var_os("TEST_XFS_ROOT") else {
        return Ok(());
    };
    let dir = tempfile::tempdir_in(root)?;
    let node = Node::open(Settings::testing(dir.path().to_owned(), "xfs_reflink"))?;
    let lab = Lab::with_node(SOURCE, dir, node)?;
    init(&lab, "a")?;
    cut(&lab, "a")?;
    init(&lab, "b")?;
    let lower = template(&lab, "b")?;
    let checkout = lab.task("b").join("shop");
    assert!(overlay::untouched(&lab.node, &checkout, &lower));
    let changed = SOURCE.replace("x * 1", "x * 7");
    fs::write(lab.task("b").join(FILE), &changed)?;
    assert!(!overlay::untouched(&lab.node, &checkout, &lower));
    cut(&lab, "b")?;
    read_private(&lab, "b", &changed)?;
    init(&lab, "c")?;
    fs::remove_file(lab.task("c").join(FILE))?;
    assert!(!overlay::untouched(
        &lab.node,
        &lab.task("c").join("shop"),
        &lower
    ));
    init(&lab, "d")?;
    fs::write(lower.join("price.py"), changed)?;
    assert!(cut(&lab, "d").is_err());
    Ok(())
}

#[test]
fn unobserved_write_before_first_read_is_never_accepted() -> Result<()> {
    let Some(root) = std::env::var_os("TEST_XFS_ROOT") else {
        return Ok(());
    };
    let dir = tempfile::tempdir_in(root)?;
    let node = Node::open(Settings::testing(dir.path().to_owned(), "xfs_reflink"))?;
    let lab = Lab::with_node(SOURCE, dir, node)?;
    lab.start("ab")?;
    fs::write(lab.work("a").join(FILE), SOURCE.replace("x * 1", "x * 7"))?;
    assert!(lab.read("a", FILE).is_err());
    assert_eq!(lab.read("b", FILE)?, SOURCE);
    assert_eq!(fs::read_to_string(lab.task("a").join(FILE))?, SOURCE);
    Ok(())
}

#[test]
fn handoff_rechecks_copy_up_and_git_index_after_initial_cut() -> Result<()> {
    let Some(root) = std::env::var_os("TEST_XFS_ROOT") else {
        return Ok(());
    };
    let dir = tempfile::tempdir_in(root)?;
    let node = Node::open(Settings::testing(dir.path().to_owned(), "xfs_reflink"))?;
    let lab = Lab::with_node(SOURCE, dir, node)?;
    for id in ["a", "b", "c"] {
        init(&lab, id)?;
        cut(&lab, id)?;
        let path = lab.task(id).join("shop");
        let head = git(&lab.node, &path, &["rev-parse", "HEAD"])?;
        let changed = SOURCE.replace("x * 1", "x * 3");
        if id == "b" {
            fs::write(path.join("price.py"), &changed)?;
        }
        if id == "c" {
            git(&lab.node, &path, &["rm", "--cached", "price.py"])?;
        }
        let result = disk::dispatch(
            &lab.node,
            "task.collaboration",
            &json!({"task_id":id,"action":"capture_initial","data":{
                "repositories":[{"task_repository_id":id,"base_commit_sha":head,"rel_path":"shop"}],
                "snapshot_id":format!("input-{id}")}}),
        )?;
        let expected = if id == "b" { changed.as_str() } else { SOURCE };
        let mut pack = disk::pack::Reader::open(&lab.node, id)?.context("Missing pack")?;
        assert_eq!(
            pack.read(&sha(expected), true)?.as_deref(),
            Some(expected.as_bytes())
        );
        assert_eq!(
            result["changes"][0]["files"].as_array().unwrap().is_empty(),
            id != "b"
        );
        if id == "c" {
            assert!(git(&lab.node, &path, &["ls-files"])?.is_empty());
        }
    }
    Ok(())
}
