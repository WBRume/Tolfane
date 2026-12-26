use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use ownership::{Contributions, Weights};
fn change(path: &str, a: &str, b: &str) -> ownership::Edits {
    Map::from([(path.into(), (body(a), body(b)))])
}
#[test]
fn dependency_order_multilanguage_and_changed_caller_analysis() -> Result<()> {
    for (path,source) in [
    ("s.py","def fee():\n    freight = 10\n    due = freight - 3\n    return due\n"),
    ("Fee.java","class Fee { int price() {\nint freight = 10;\nint due = freight - 3;\nreturn due;\n} }\n"),
    ("s.ts","function fee(){\nlet freight = 10;\nlet due = freight - 3;\nreturn due;\n}\n"),
    ("s.tsx","function Fee(){\nlet freight = 10;\nlet due = freight - 3;\nreturn <div>{due}</div>;\n}\n"),
    ("s.vue","<script setup lang=\"ts\">\nlet freight = 10;\nlet due = freight - 3;\n</script>\n"),
 ]{
   let deltas=Contributions::from([
      ("customer".into(),change(path,source,&source.replace("- 3","- 5"))),
      ("provider".into(),change(path,source,&source.replace("10","12"))),
   ]);
   let (weights,edges)=ownership::analyze(&deltas,&[])?;
   assert!(edges.contains(&("provider".into(),"customer".into(),"freight".into())),"{path} {edges:?}");
   assert_eq!(ownership::order(&weights,&edges),(vec!["provider".into(),"customer".into()],false));
 }
    let a = "def taxable(order):\n    return order.total\n";
    let b = "from price import taxable\ncharge = 0\n";
    let deltas = Contributions::from([
        (
            "supplier".into(),
            change(
                "price.py",
                a,
                &a.replace("order.total", "order.total - order.credit"),
            ),
        ),
        (
            "user".into(),
            change("checkout.py", b, &b.replace('0', "taxable(order)")),
        ),
    ]);
    let (_, edges) = ownership::analyze(&deltas, &[])?;
    assert_eq!(
        edges,
        Set::from([("supplier".into(), "user".into(), "taxable".into())])
    );
    let defined = "function backoff(n: number) { return n * 2 }";
    let edits = change("policy.ts", defined, &defined.replace("* 2", "* 3"));
    for next in ["const limit = backoff(n + 1)", "const limit = 100"] {
        let upstream = change("run.ts", "const limit = backoff(n)", next);
        assert_eq!(
            ownership::callers(&edits, &upstream)?,
            Map::from([("run.ts".into(), Set::from(["backoff".into()]))])
        );
    }
    assert!(
        ownership::callers(&edits, &change("run.ts", "const v = 0", "const v = 2"))?.is_empty()
    );
    Ok(())
}
#[test]
fn expert_first_cycles_and_atomic_multi_repository_order() -> Result<()> {
    let deltas = Contributions::from([("a".into(), Map::new()), ("b".into(), Map::new())]);
    let (_, mut edges) =
        ownership::analyze(&deltas, &[json!({"winner":"b","jobs":{"a":"x","b":"y"}})])?;
    let weights = Weights::from([("a".into(), 1), ("b".into(), 20)]);
    assert_eq!(
        ownership::order(&weights, &edges),
        (vec!["b".into(), "a".into()], false)
    );
    edges.insert(("a".into(), "b".into(), "amount".into()));
    assert!(ownership::order(&weights, &edges).1);
    let row = |a, b| json!({"weights":{"a":a,"b":b},"edges":[],"status":"ready","limited":true,"trials":[],"merged":[],"waiting":[]});
    let mut rows = [row(10, 1), row(1, 3)];
    delivery::coordinate(&mut rows, "a")?;
    for r in &rows {
        assert_eq!(r["waiting"], json!(["b"]));
        assert_eq!(r["status"], "waiting");
    }
    let mut mismatch = json!({"limited":true,"trials":[{"status":"different"}]});
    delivery::gate(&mut mismatch, &["a".into(), "b".into()], "a")?;
    assert_eq!(mismatch["status"], "failed");
    Ok(())
}
fn trial_for(lab: &Lab, name: &str, expired: bool) -> Result<Value> {
    let plan = Author::lookup(&lab.node, name)?.plan(&lab.node)?;
    let repo = &plan.owner().repositories[0];
    let end = Instant::now() + Duration::from_secs(45);
    let oid = trial::remote(&lab.node, repo, end)?;
    delivery::repository(
        &lab.node,
        &plan,
        repo,
        &oid,
        if expired { Instant::now() } else { end },
    )?
    .context("No projection")
}
fn advance(lab: &Lab, data: &str) -> Result<()> {
    fs::write(lab.source.join("price.py"), data)?;
    git(&lab.node, &lab.source, &["commit", "-am", "accepted"])?;
    Ok(())
}
#[test]
fn clean_orders_and_budget_gate_never_run_tests() -> Result<()> {
    let data = (0..25).map(|i| format!("var{i} = 0\n")).collect::<String>();
    let lab = Lab::new(&data)?;
    lab.start("abc")?;
    for (name, path, value) in [
        ("a", "test_shop.py", "raise AssertionError('agent test')\n"),
        ("b", "shop.ts", "export const x=1"),
        ("c", "web.txt", "hello"),
    ] {
        let index = match name {
            "a" => 0,
            "b" => 12,
            _ => 24,
        };
        lab.edit(name, &format!("var{index} = 0"), &format!("var{index} = 1"))?;
        lab.write(name, &format!("shop/{path}"), value)?;
        lab.cut(name)?;
    }
    let expired = trial_for(&lab, "a", true)?;
    assert_eq!(expired["status"], "budget");
    assert!(expired["patch"].is_null());
    let row = trial_for(&lab, "a", false)?;
    assert_eq!(row["status"], "ready", "{row}");
    let trials = row["trials"].as_array().unwrap();
    assert_eq!(trials.len(), 6);
    assert!(trials
        .iter()
        .all(|v| v["status"] == "clean" && v["tests"].is_null()));
    assert!(!row["patch"].is_null());
    Ok(())
}
const BASE:&str="one = 1\ntwo = 2\nthree = 3\n# other\n# other\n# other\n# other\n# other\n# other\n# other\n# other\n# other\n# other\ntail = 0\n";
#[test]
fn adjacent_order_and_reprojection_after_earlier_pr() -> Result<()> {
    let lab = Lab::new(BASE)?;
    lab.start("abc")?;
    for (task, old) in [("a", "one"), ("b", "two"), ("c", "three")] {
        lab.edit(task, old, &old.to_uppercase())?;
        lab.cut(task)?;
    }
    let initial = trial_for(&lab, "b", false)?;
    assert_eq!(initial["status"], "waiting", "{initial}");
    assert_eq!(initial["trials"].as_array().unwrap().len(), 6);
    assert_eq!(initial["waiting"], json!(["a"]));
    advance(&lab, &BASE.replace("one", "ONE"))?;
    let row = trial_for(&lab, "b", false)?;
    assert_eq!(row["status"], "ready", "{row}");
    assert_eq!(row["merged"], json!(["a"]));
    let patch = STANDARD.decode(field(&row, "patch")?)?;
    crate::storage::git_bytes(
        &lab.node,
        &lab.source,
        &["apply", "--check", "-"],
        &patch,
        &[],
    )?;
    let text = std::str::from_utf8(&patch)?;
    assert!(text.contains("+TWO"));
    assert!(!text.contains("+ONE"));
    assert_eq!(trial_for(&lab, "a", false)?["status"], "merged");
    Ok(())
}
#[test]
fn unknown_upstream_edit_conflicts_but_disjoint_changes_survive() -> Result<()> {
    let lab = Lab::new(BASE)?;
    lab.start("a")?;
    lab.edit("a", "one", "local")?;
    lab.cut("a")?;
    advance(&lab, &BASE.replace("one", "different"))?;
    let row = trial_for(&lab, "a", false)?;
    assert_eq!(row["status"], "conflict");
    assert!(row["patch"].is_null());
    advance(&lab, &BASE.replace("tail", "remote"))?;
    let row = trial_for(&lab, "a", false)?;
    assert_eq!(row["status"], "ready", "{row}");
    let patch = STANDARD.decode(field(&row, "patch")?)?;
    crate::storage::git_bytes(&lab.node, &lab.source, &["apply", "-"], &patch, &[])?;
    assert_eq!(
        fs::read_to_string(lab.source.join("price.py"))?,
        BASE.replace("one", "local").replace("tail", "remote")
    );
    Ok(())
}
#[test]
fn many_tasks_use_bounded_order_and_respect_lowest_weight() -> Result<()> {
    let data = (0..6).map(|i| format!("var{i} = 0\n")).collect::<String>();
    let lab = Lab::new(&data)?;
    lab.start("abcdef")?;
    for (i, task) in ["a", "b", "c", "d", "e", "f"].iter().enumerate() {
        lab.edit(task, &format!("var{i} = 0"), &format!("var{i} = 1"))?;
        lab.write(
            task,
            &format!("shop/change-{i}.txt"),
            &"line\n".repeat(12 - i),
        )?;
        lab.cut(task)?;
    }
    let row = trial_for(&lab, "a", false)?;
    assert_eq!(row["limited"], true);
    assert_eq!(row["trials"], json!([]));
    assert_eq!(row["status"], "waiting");
    assert_eq!(row["order"][0], "f");
    assert_eq!(trial_for(&lab, "f", false)?["status"], "ready");
    Ok(())
}
#[test]
fn stale_delivery_never_issues_an_old_patch() -> Result<()> {
    let lab = Lab::new(SOURCE)?;
    lab.start("a")?;
    lab.edit("a", "* 1", "* 2")?;
    lab.cut("a")?;
    let plan = Author::lookup(&lab.node, "a")?.plan(&lab.node)?;
    let check =
        |issue| delivery::assess(&lab.node, &plan, &json!({"vector":plan.key,"issue":issue}));
    let poll = || -> Result<Value> {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let value = check(false)?;
            if value["status"] != "checking" {
                return Ok(value);
            }
            ensure!(Instant::now() < deadline, "Delivery worker timed out");
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    let first = poll()?;
    assert_eq!(first["status"], "ready", "{first}");
    assert!(first["repositories"][0]["patch"].is_null());
    assert!(check(true)?["repositories"][0]["patch"].is_string());
    advance(&lab, &SOURCE.replace("* 1", "* 4"))?;
    let next = check(true)?;
    assert_eq!(next["status"], "checking");
    assert_ne!(first["version"], next["version"]);
    assert_eq!(next["repositories"], json!([]));
    assert_eq!(poll()?["status"], "conflict");
    assert_eq!(
        delivery::assess(&lab.node, &plan, &json!({"vector":"stale","issue":true}))?["status"],
        "checking"
    );
    Ok(())
}
#[test]
fn checkout_conversion_requires_exact_git_storage_identity() -> Result<()> {
    let lab = Lab::new(SOURCE)?;
    fs::write(
        lab.source.join(".gitattributes"),
        "*.cmd text eol=crlf\n*.bin -text\n",
    )?;
    let old = body("cmd\n");
    let next = body("cmd\r\n");
    let check = |path, after| delivery::checkout_only(&lab.node, &lab.source, path, &old, &after);
    assert!(check("thing.cmd", next.clone())?);
    assert!(!check("thing.bin", next)?);
    assert!(!check("thing.cmd", body("edit\r\n"))?);
    assert!(!check("thing.cmd", Some((b"cmd\r\n".to_vec(), true)))?);
    Ok(())
}
#[test]
fn disjoint_patch_survives_other_tasks_conflicting_in_the_same_repository() -> Result<()> {
    let lab = Lab::new(BASE)?;
    lab.start("abc")?;
    for (task, old) in [("a", "one"), ("b", "two")] {
        lab.edit(task, old, &old.to_uppercase())?;
        lab.cut(task)?;
    }
    lab.write("c", "shop/time.ts", "export const days = 7;\n")?;
    lab.cut("c")?;
    let row = trial_for(&lab, "c", false)?;
    assert_eq!(row["status"], "ready");
    assert_eq!(row["order"], json!(["c"]));
    assert_eq!(row["waiting"], json!([]));
    let patch = String::from_utf8(STANDARD.decode(field(&row, "patch")?)?)?;
    assert!(patch.contains("time.ts") && !patch.contains("price.py"));
    let other = trial_for(&lab, "b", false)?;
    assert_eq!(other["status"], "waiting");
    assert_eq!(other["waiting"], json!(["a"]));
    Ok(())
}

#[test]
fn related_tasks_include_directory_replacement_and_transitive_dependencies() {
    let edits = Contributions::from([
        ("a".into(), change("src/mod", "x", "y")),
        ("b".into(), change("src/mod/test", "x", "y")),
        ("c".into(), change("src/extra", "x", "y")),
        ("d".into(), change("src/unrelated", "x", "y")),
        ("e".into(), change("src/extra", "x", "z")),
    ]);
    let edges = Set::from([("b".into(), "c".into(), "专家验收".into())]);
    assert_eq!(
        ownership::component(&edits, &edges, "a"),
        Set::from(["a".into(), "b".into(), "c".into(), "e".into()])
    );
}
