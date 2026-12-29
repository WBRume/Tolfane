use super::*;
const DOC: &str = "售后.md";
const TITLE: &str = "# 售后\n";
const A: &str = "\n## 期限\n退货限7天。\n";
const B: &str = "\n## 服务承诺\n支持14天退货。\n";
const C: &str = "\n## 运费\n由平台承担。\n";
fn md(s: &str) -> Body {
    body(&format!("{TITLE}{s}"))
}
fn contributor(id: &str) -> Author {
    Author {
        workspace: "space".into(),
        document: Some(DOC.into()),
        participating: true,
        ..author(id)
    }
}
#[test]
fn shared_title_distinct_chapters_and_withdrawal() -> Result<()> {
    let mut layer = compose::Layer::new(DOC, None)?;
    for (i, (name, text)) in [("a", A), ("b", B), ("c", C)].iter().enumerate() {
        layer.apply(name, &md(text), Some(&vec![i as u64 + 1]))?;
    }
    assert_eq!(layer.value, md(&format!("{A}{B}{C}")));
    let mut remaining = compose::Layer::new(DOC, None)?;
    remaining.apply("b", &md(B), Some(&vec![2]))?;
    remaining.apply("a", &md(A), Some(&vec![1]))?;
    assert_eq!(remaining.value, md(&format!("{A}{B}")));
    Ok(())
}
#[test]
fn sections_fences_and_title_validation() -> Result<()> {
    for attempt in [
        body(B),
        md(&format!("{A}{A}")),
        md(&format!("{A}\n~~~\n## 运费")),
    ] {
        assert!(document::independent(&contributor("b"), &None, &attempt).is_err());
    }
    let first = "\n## 费用\n|商品|价格|\n|---|---|\n|衣服|29|\n~~~md\n## 示例\n~~~\n";
    assert_eq!(
        document::independent(&contributor("a"), &None, &md(first))?,
        Some(vec![STEP])
    );
    let mut layer = compose::Layer::new(DOC, None)?;
    layer.apply("a", &md(A), Some(&vec![1]))?;
    assert!(layer
        .apply("b", &body(&format!("# X\n{B}")), Some(&vec![2]))
        .is_err());
    let parts = editorial::sections(
        &editorial::Part::default(),
        "# 售后\n## 期限\n### 线上\n7天\n### 线下\n14天\n",
    )?;
    assert_eq!(parts[0].title, "期限 / 线上");
    assert_eq!(parts[1].title, "期限 / 线下");
    Ok(())
}
#[test]
fn proposals_are_separate_read_only_observers_cannot_rewrite() -> Result<()> {
    let (_dir, node) = setup()?;
    let mut members = [contributor("a"), contributor("b"), contributor("c")];
    let empty = Inventory::new();
    let hash = digest(&empty);
    node.put("joint.anchor", &hash, &json!(empty))?;
    for (i, days, tail) in [(0, "7", ""), (1, "6", B), (2, "8", "")] {
        let m = &mut members[i];
        m.base = hash.clone();
        let body = md(&format!("{}{tail}", A.replace('7', days)));
        m.delta
            .insert(DOC.into(), trees::seal(&node, &m.id, &body)?);
        m.positions
            .insert(DOC.into(), document::independent(m, &None, &body)?.unwrap());
    }
    document::drafts(&node, &mut members)?;
    let mut layer = compose::Layer::new(DOC, None)?;
    layer.apply("a", &md(A), Some(&vec![1]))?;
    layer.apply("b", &md(B), Some(&vec![2]))?;
    let items = editorial::parts(&members, &Map::from([(DOC.into(), layer)]))?;
    let issues = editorial::proposals(&members, &items)?;
    let issue = &issues[0];
    assert_eq!(issue["editorial"]["leaders"], json!(["a"]));
    assert_eq!(issue["editorial"]["writes"]["c"], json!([]));
    for (name, n) in [("a", 7), ("b", 6), ("c", 8)] {
        assert_eq!(issue["choices"][name]["source"], format!("退货限{n}天。"));
    }
    members[2].rules.push(issue.clone());
    let required = Set::from([DOC.into()]);
    assert_eq!(review::reads(&members[2])?, required);
    assert!(review::check_writes(&members[2], &required).is_err());
    Ok(())
}
#[test]
fn existing_markdown_uses_rows_and_binary_is_exclusive() -> Result<()> {
    let base = md(&format!("{A}{B}"));
    let mut layer = compose::Layer::new(DOC, base.clone())?;
    let edited = format!("{}{B}", A.replace('7', "14"));
    layer.apply("a", &md(&edited), None)?;
    layer.apply("b", &md(&format!("{A}{B}{C}")), None)?;
    assert_eq!(layer.value, md(&format!("{edited}{C}")));
    let mut binary = compose::Layer::new("a.docx", None)?;
    binary.apply("a", &body("PK\0x"), None)?;
    assert!(binary.apply("b", &body("PK\0b"), None).is_err());
    Ok(())
}
#[test]
fn exact_quotations_and_proof_across_every_file() -> Result<()> {
    let mut parts = editorial::sections(&editorial::Part::default(), &format!("{TITLE}{A}{B}"))?;
    let answer = json!({"status":"conflict","issues":[{"left":0,"right":1,"a":"限7天","b":"14天","reason":"第8天能否退货"}]});
    let findings = opinion::verify(&parts, &answer)?;
    assert_eq!(findings[0]["passages"][0]["line"], 3);
    assert_eq!(findings[0]["passages"][1]["line"], 6);
    for (k, v) in [
        ("right", json!(0)),
        ("right", json!(-1)),
        ("a", json!("不在原文")),
        ("left", json!(true)),
    ] {
        let mut invalid = answer.clone();
        invalid["issues"][0][k] = v;
        assert!(opinion::verify(&parts, &invalid).is_err());
    }
    assert!(opinion::verify(&parts, &json!({"status":"unknown","issues":[]})).is_err());
    parts[0].key = "policy.ts".into();
    parts[0].body = "return days <= 9".into();
    parts[0].code = true;
    parts[0].authors.insert("a".into());
    parts[1].key = "policy.md".into();
    parts[1].body = "9天内".into();
    parts[1].authors.insert("b".into());
    let required = Set::from(["policy.ts".into(), "policy.md".into()]);
    let mut response = json!({"pass":true,"proof":[{"index":0,"quote":"days <= 9"}]});
    assert!(opinion::proof(&parts, &response, &required).is_err());
    response["proof"]
        .as_array_mut()
        .unwrap()
        .push(json!({"index":1,"quote":"10天"}));
    assert!(opinion::proof(&parts, &response, &required).is_err());
    response["proof"][1]["quote"] = json!("9天内");
    assert_eq!(opinion::proof(&parts, &response, &required)?.len(), 2);
    let mut members = [author("a"), author("b")];
    for m in &mut members {
        m.repositories.push(Repo {
            task_repository_id: "r".into(),
            repository_id: Some("repo".into()),
            branch_name: "main".into(),
            base_commit_sha: "sha".into(),
            rel_path: ".".into(),
            repo_url: "origin".into(),
        });
    }
    let issue = editorial::issue(
        &members,
        &parts,
        response["proof"].as_array().unwrap(),
        "期限",
        "mixed",
        &Map::new(),
    )?;
    assert_eq!(issue["editorial"]["leaders"], json!(["a"]));
    assert_eq!(issue["editorial"]["writes"]["b"], json!(["policy.md"]));
    assert_eq!(
        issue["editorial"]["reads"]["a"],
        json!(["policy.md", "policy.ts"])
    );
    Ok(())
}
#[test]
fn repository_free_coauthoring_checkpoint_and_version_fence() -> Result<()> {
    let lab = Lab::new(SOURCE)?;
    for name in ["a", "b", "c"] {
        lab.register(name, json!([]))?;
        let mut args = json!({"workspace":"space","job":"first","epoch":1,"generation":1,"input_id":"turn","document":"../bad.md","repositories":[]});
        assert!(dispatch(&lab.node, name, "prepare", &args).is_err());
        args["document"] = json!(DOC);
        dispatch(&lab.node, name, "prepare", &args)?;
        dispatch(
            &lab.node,
            name,
            "bind",
            &json!({"session":name,"epoch":1,"job":"first"}),
        )?;
    }
    for (id, section) in [("a", A), ("b", B), ("c", C)] {
        lab.write(id, DOC, &format!("{TITLE}{section}"))?;
        checkpoint(&lab.node, id, &json!({"epoch":1,"job":"first"}))?;
    }
    let preview = dispatch(
        &lab.node,
        "a",
        "document",
        &json!({"key":DOC,"workspace":"space"}),
    )?;
    assert_eq!(preview["status"], "writing");
    assert_eq!(preview["text"], format!("{TITLE}{A}{B}{C}"));
    assert!(dispatch(
        &lab.node,
        "a",
        "document",
        &json!({"key":DOC,"expected":preview["version"]})
    )
    .is_err());
    assert!(dispatch(
        &lab.node,
        "a",
        "document",
        &json!({"key":DOC,"job":"stale"})
    )
    .is_err());
    // Save independently while editing. A preview must never replace own content.
    for (name, section) in [("a", A), ("b", B), ("c", C)] {
        checkpoint(&lab.node, name, &json!({"epoch":1,"job":"first"}))?;
        assert_eq!(
            fs::read_to_string(lab.task(name).join(DOC))?,
            format!("{TITLE}{section}")
        );
    }
    withdraw(&lab.node, "c")?;
    assert_eq!(lab.read("b", DOC)?, format!("{TITLE}{B}"));
    Ok(())
}
