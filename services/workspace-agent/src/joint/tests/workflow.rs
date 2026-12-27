use super::*;
#[test]
fn stale_edit_retargets_exact_unique_and_attested_selection() -> Result<()> {
    let lab = Lab::new(SOURCE)?;
    lab.start("abc")?;
    for task in ["a", "b", "c"] {
        assert_eq!(lab.read(task, FILE)?, SOURCE);
    }
    lab.edit("a", "* 1", "* 2")?;
    assert!(lab.begin("c", "write", json!({"path":FILE})).is_err());
    for (original, next) in [(0, 3), (3, 5)] {
        let row = |factor: i32, add: i32| format!("    return x * {factor} + {add}");
        let (call, result) = lab.begin(
            "b",
            "edit",
            json!({"path":FILE,"oldString":row(1,original),"newString":row(1,next)}),
        )?;
        assert_eq!(
            result["replacement"],
            json!({"oldString":row(2,original),"newString":row(2,next)})
        );
        let content = SOURCE.replace(&row(1, 0), &row(2, next));
        fs::write(lab.work("b").join(FILE), &content)?;
        let out = lab.finish(&call)?;
        let feedback = field(&out, "feedback")?;
        assert!(feedback.contains(&format!("Combined: return x * 2 + {next}")));
        assert!(feedback.contains(&format!("This task alone: return x * 1 + {next}")));
        assert_eq!(lab.read("a", FILE)?, content);
        assert_eq!(lab.read("c", FILE)?, content);
    }
    withdraw(&lab.node, "a")?;
    assert_eq!(lab.read("b", FILE)?, SOURCE.replace("+ 0", "+ 5"));
    Ok(())
}
#[test]
fn concurrent_edits_recompose_immediately_and_install_only_the_owner() -> Result<()> {
    let lab = Lab::new(SOURCE)?;
    lab.start("ab")?;
    let mut calls = vec![];
    for task in ["a", "b"] {
        lab.read(task, FILE)?;
        calls.push(lab.begin(task, "edit", json!({"path":FILE}))?.0);
    }
    fs::write(lab.work("a").join(FILE), SOURCE.replace("* 1", "* 2"))?;
    fs::write(lab.work("b").join(FILE), SOURCE.replace("+ 0", "+ 3"))?;
    lab.finish(&calls[0])?;
    lab.finish(&calls[1])?;
    let path = lab.work("b").join(FILE);
    assert_eq!(
        fs::read_to_string(&path)?,
        SOURCE.replace("* 1 + 0", "* 2 + 3")
    );
    let (call, _) = lab.begin(
        "b",
        "edit",
        json!({"path":FILE,"oldString":"* 2 + 3","newString":"* 2 + 4"}),
    )?;
    fs::write(&path, fs::read_to_string(&path)?.replace("+ 3", "+ 4"))?;
    lab.finish(&call)?;
    assert_eq!(lab.read("a", FILE)?, SOURCE.replace("* 1 + 0", "* 2 + 4"));
    let cut = lab.cut("b")?;
    assert_eq!(cut["status"], "verified");
    assert_eq!(cut["runs"][0]["label"], "replay");
    assert_eq!(cut["runs"][1]["label"], "composition");
    assert_eq!(
        fs::read_to_string(lab.task("b").join(FILE))?,
        SOURCE.replace("+ 0", "+ 4")
    );
    assert_eq!(
        git(
            &lab.node,
            &lab.task("b").join("shop"),
            &["diff", "--cached"]
        )?,
        ""
    );
    Ok(())
}
#[test]
fn repeated_overwrite_held_no_lost_edit() -> Result<()> {
    let lab = Lab::new(SOURCE)?;
    lab.start("ab")?;
    lab.edit("a", "* 1", "* 2")?;
    let before = Author::lookup(&lab.node, "b")?.head;
    assert!(lab.edit("b", "* 2", "* 3").is_err());
    assert!(lab
        .edit("b", "* 2", "* 3")
        .unwrap_err()
        .to_string()
        .contains("Stop writing"));
    assert!(lab
        .begin(
            "b",
            "shell",
            json!({"command":"echo replace > shop/price.py"})
        )
        .is_err());
    assert_eq!(Author::lookup(&lab.node, "b")?.head, before);
    assert_eq!(lab.read("b", FILE)?, SOURCE.replace("* 1", "* 2"));
    assert_eq!(lab.cut("b")?["status"], "unfinished");
    assert_eq!(fs::read_to_string(lab.task("b").join(FILE))?, SOURCE);
    Ok(())
}
#[test]
fn expert_projection_before_peer_resumes_and_stale_decision_rejected() -> Result<()> {
    let lab = Lab::new(SOURCE)?;
    lab.start("abc")?;
    lab.edit("a", "x * 1 + 0", "x ** 2")?;
    for (task, next) in [("b", "x - 3"), ("c", "x / 4")] {
        assert!(lab.edit(task, "x ** 2", next).is_err());
    }
    for task in ["a", "b", "c"] {
        lab.cut(task)?;
    }
    let disputes = lab.facts("a")?["disputes"].clone();
    assert_eq!(lab.facts("b")?["disputes"], disputes);
    assert_eq!(lab.facts("c")?["disputes"], disputes);
    let item = &disputes[0];
    let choices = item["choices"].as_object().context("Missing conflict")?;
    assert_eq!(choices.len(), 3);
    assert_eq!(choices["a"]["isolated"], false);
    for task in ["b", "c"] {
        assert_eq!(choices[task]["isolated"], true);
        assert_eq!(fs::read_to_string(lab.task(task).join(FILE))?, SOURCE);
    }
    let heads: Map<_, _> = choices.iter().map(|(k, v)| (k, &v["head"])).collect();
    let rule = json!({"version":"v","path":item["path"],"line":2,"slot":item["slot"],"winner":"b","source":choices["b"]["source"],
   "projections":choices["b"]["projections"],"heads":heads,"jobs":{"a":"first","b":"first","c":"first"}});
    let mut bad = rule.clone();
    bad["heads"]["a"] = json!("stale");
    assert!(lab.prepare("a", "next", &[bad]).is_err());
    for task in ["a", "c", "b"] {
        lab.prepare(task, "next", std::slice::from_ref(&rule))?;
        assert!(lab
            .begin(task, "shell", json!({"command":"true"}))
            .unwrap_err()
            .to_string()
            .contains("Read the approved"));
        assert!(lab.read(task, FILE)?.contains("x - 3"));
    }
    assert!(lab.edit("a", "x - 3", "x * 9").is_err());
    for task in ["a", "b", "c"] {
        let result = lab.cut(task)?;
        assert_eq!(result["aligned"], json!(["v"]));
        if task == "c" {
            assert_eq!(result["status"], "covered");
        }
        let expected = if task == "b" {
            SOURCE.replace("x * 1 + 0", "x - 3")
        } else {
            SOURCE.into()
        };
        assert_eq!(fs::read_to_string(lab.task(task).join(FILE))?, expected);
    }
    Ok(())
}
#[test]
fn cancellation_partial_landing_new_baseline_and_epoch_fence() -> Result<()> {
    let lab = Lab::new(SOURCE)?;
    lab.start("abc")?;
    lab.edit("a", "* 1", "* 0.5")?;
    assert!(lab.read("b", FILE)?.contains("* 0.5"));
    lab.edit("b", "+ 0", "+ 7")?;
    assert!(lab.read("c", FILE)?.contains("* 0.5 + 7"));
    assert!(lab.edit("c", "* 0.5", "* 2").is_err());
    assert_eq!(lab.facts("c")?["status"], "unfinished");
    checkpoint(
        &lab.node,
        "c",
        &json!({"job":"first","epoch":1,"stop":true,"cancel":true}),
    )?;
    lab.edit("b", "+ 7", "+ -7")?;
    let first = lab.facts("a")?;
    assert_eq!(first["status"], "verified");
    assert!(lab.read("a", FILE)?.contains("* 0.5 + -7"));
    lab.edit("b", "+ -7", "+ -2")?;
    let later = lab.facts("a")?;
    assert_eq!(later["status"], "verified");
    assert_ne!(first["key"], later["key"]);
    assert_eq!(first["runs"][0], later["runs"][0]);
    for task in ["a", "b"] {
        lab.cut(task)?;
        let expected = if task == "a" {
            SOURCE.replace("* 1", "* 0.5")
        } else {
            SOURCE.replace("+ 0", "+ -2")
        };
        assert_eq!(fs::read_to_string(lab.task(task).join(FILE))?, expected);
    }
    fs::copy(lab.task("a").join(FILE), lab.source.join("price.py"))?;
    git(&lab.node, &lab.source, &["commit", "-am", "accepted"])?;
    withdraw(&lab.node, "a")?;
    let repo = lab.task("b").join("shop");
    git(&lab.node, &repo, &["fetch", "origin", "refs/heads/main"])?;
    git(&lab.node, &repo, &["checkout", "-f", "FETCH_HEAD"])?;
    fs::write(
        repo.join("price.py"),
        SOURCE.replace("* 1 + 0", "* 0.5 + -2"),
    )?;
    lab.prepare("b", "next", &[])?;
    let fresh = lab.facts("b")?;
    assert_eq!(fresh["status"], "verified");
    assert_eq!(fresh["members"].as_object().unwrap().len(), 1);
    assert!(checkpoint(&lab.node, "b", &json!({"job":"first","epoch":1})).is_err());
    Ok(())
}
#[test]
fn handoff_is_private_and_empty_task_cannot_publish() -> Result<()> {
    let lab = Lab::new(SOURCE)?;
    lab.start("a")?;
    lab.cut("a")?;
    fs::write(lab.task("a").join(FILE), format!("{SOURCE}# local only\n"))?;
    let mut input = lab.input("a", "second")?;
    input["inventory"] = json!("stale");
    assert!(dispatch(&lab.node, "a", "prepare", &input).is_err());
    lab.prepare("a", "second", &[])?;
    lab.start("b")?;
    assert!(lab.read("a", FILE)?.contains("local only"));
    assert_eq!(lab.read("b", FILE)?, SOURCE);
    lab.cut("b")?;
    withdraw(&lab.node, "a")?;
    assert_eq!(lab.facts("b")?["status"], "unfinished");
    Ok(())
}
#[test]
fn peer_symbols_and_full_copy_are_not_independent() -> Result<()> {
    let lab = Lab::new(SOURCE)?;
    lab.start("ab")?;
    lab.edit("a", "return", "fee = 10\n    return")?;
    let err = lab.edit("b", "+ 0", "+ fee").unwrap_err();
    assert!(err.to_string().contains("peer definition"), "{err}");
    let joint = lab.read("b", FILE)?;
    assert!(lab
        .write("b", "shop/other.py", &joint)
        .unwrap_err()
        .to_string()
        .contains("Copied joint"));
    assert_eq!(lab.cut("b")?["status"], "unfinished");
    assert!(!lab.task("b").join("shop/other.py").exists());
    Ok(())
}
#[test]
fn test_files_are_owned_and_multi_file_install_verifies_before_write() -> Result<()> {
    let lab = Lab::new(SOURCE)?;
    lab.start("a")?;
    lab.write("a", "shop/test_price.py", "assert False\n")?;
    lab.edit("a", "* 1", "* 2")?;
    assert_eq!(lab.facts("a")?["status"], "verified");
    fs::write(lab.task("a").join("shop/test_price.py"), "# human\n")?;
    assert!(lab.cut("a").is_err());
    assert_eq!(fs::read_to_string(lab.task("a").join(FILE))?, SOURCE);
    Ok(())
}

#[test]
fn expert_preserves_nested_rounding_and_count_for_either_choice() -> Result<()> {
    let row = |round: bool, ratio: u32, count: bool| {
        let mut delay = format!("state.delayMs * {ratio}");
        if round {
            delay = format!("Math.max(1, Math.ceil({delay}))");
        }
        let attempt = if count {
            "Math.max(0, state.attempt)"
        } else {
            "state.attempt"
        };
        format!("  return {{ delayMs: Math.min({delay}, maxDelayMs), attempt: {attempt} + 1 }}")
    };
    let code =
        |line: &str| format!("function backoff(state: State, maxDelayMs: number) {{\n{line}\n}}\n");
    let path = "shop/backoff.ts";
    for winner in ["a", "b"] {
        let lab = Lab::new(SOURCE)?;
        fs::write(lab.source.join("backoff.ts"), code(&row(false, 2, false)))?;
        git(&lab.node, &lab.source, &["add", "backoff.ts"])?;
        git(&lab.node, &lab.source, &["commit", "-m", "backoff"])?;
        lab.start("ab")?;
        let replace = |task: &str, line: String| -> Result<()> {
            lab.read(task, path)?;
            let (call, _) = lab.begin(task, "edit", json!({"filePath":path}))?;
            fs::write(lab.work(task).join(path), code(&line))?;
            lab.finish(&call)?;
            Ok(())
        };
        replace("a", row(true, 2, false))?;
        replace("b", row(true, 4, true))?;
        assert!(replace("a", row(true, 3, true)).is_err());
        lab.cut("a")?;
        lab.cut("b")?;
        let item = lab.facts("a")?["disputes"][0].clone();
        let choice = &item["choices"][winner];
        let a = row(true, if winner == "a" { 3 } else { 2 }, false);
        let b = row(false, if winner == "a" { 2 } else { 4 }, true);
        let joint = row(true, if winner == "a" { 3 } else { 4 }, true);
        assert_eq!(choice["stale"], false, "{item}");
        assert_eq!(choice["source"], joint);
        assert_eq!(choice["projections"], json!({"a":a,"b":b}));
        let rule = json!({"version":"v","path":item["path"],"line":2,"slot":item["slot"],"winner":winner,
            "source":choice["source"],"projections":choice["projections"],"jobs":{"a":"first","b":"first"},
            "heads":{"a":item["choices"]["a"]["head"],"b":item["choices"]["b"]["head"]}});
        let mut bad = rule.clone();
        bad["projections"]["a"] = json!(joint);
        bad["projections"]["b"] = json!(row(false, 2, false));
        assert!(lab.prepare("a", "resume", &[bad]).is_err());
        for task in ["b", "a"] {
            lab.prepare(task, "resume", std::slice::from_ref(&rule))?;
            assert_eq!(lab.read(task, path)?, code(&joint));
        }
        for (task, expected) in [("a", a), ("b", b)] {
            let state = lab.cut(task)?;
            assert_eq!(state["aligned"], json!(["v"]), "{state}");
            assert_eq!(
                fs::read_to_string(lab.task(task).join(path))?,
                code(&expected)
            );
        }
    }
    Ok(())
}

#[test]
fn last_writer_refreshes_earlier_closed_and_idle_views_without_reopening() -> Result<()> {
    let lab = Lab::new(SOURCE)?;
    lab.start("abc")?;
    lab.edit("b", "+ 0", "+ 7")?;
    lab.cut("b")?;
    lab.edit("c", "* 1", "* 2")?;
    let last = lab.read("c", FILE)?;
    assert!(last.contains("x * 2 + 7"));
    let early = Author::lookup(&lab.node, "b")?;
    lab.edit("a", "x *", "(x - 3) *")?;
    lab.cut("c")?;
    lab.cut("a")?;
    let expect = SOURCE.replace("x * 1 + 0", "(x - 3) * 2 + 7");
    for (name, old, new) in [
        ("b", "+ 0", "+ 7"),
        ("c", "* 1", "* 2"),
        ("a", "x *", "(x - 3) *"),
    ] {
        assert_eq!(fs::read_to_string(lab.work(name).join(FILE))?, expect);
        assert_eq!(
            fs::read_to_string(lab.task(name).join(FILE))?,
            SOURCE.replace(old, new)
        );
        assert!(lab.read(name, FILE).is_err());
    }
    let closed = Author::lookup(&lab.node, "b")?;
    assert!(closed.seen.keys().eq(early.seen.keys()));
    assert_eq!(early.head, closed.head);
    assert_eq!(early.installed_delta, closed.installed_delta);
    Ok(())
}
