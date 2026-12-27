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
