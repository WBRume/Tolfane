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
fn add(layer: &mut compose::Layer, who: &str, value: &str) -> Result<compose::Projection> {
    let p = layer.extract(&mut contributor(who), &None, &md(value))?;
    layer.apply(who, &p.body, p.positions.as_ref())?;
    Ok(p)
}
#[test]
fn shared_title_distinct_chapters_and_withdrawal() -> Result<()> {
    let mut layer = compose::Layer::new(DOC, None)?;
    let a = add(&mut layer, "a", A)?;
    assert_eq!(a.body, md(A));
    let b = add(&mut layer, "b", &format!("{A}{B}"))?;
    assert_eq!(b.body, md(B));
    let c = add(&mut layer, "c", &format!("{A}{C}{B}"))?;
    assert_eq!(c.body, md(C));
    assert_eq!(layer.value, md(&format!("{A}{C}{B}")));
    let fixed = B.replace("14", "7");
    let update = layer.extract(
        &mut contributor("b"),
        &b.body,
        &md(&format!("{A}{C}{fixed}")),
    )?;
    assert_eq!(update.body, md(&fixed));
    let mut remaining = compose::Layer::new(DOC, None)?;
    remaining.apply("b", &update.body, update.positions.as_ref())?;
    remaining.apply("a", &a.body, a.positions.as_ref())?;
    assert_eq!(remaining.value, md(&format!("{A}{fixed}")));
    Ok(())
}
#[test]
fn sections_fences_copy_and_title_validation() -> Result<()> {
    let mut layer = compose::Layer::new(DOC, None)?;
    add(&mut layer, "a", A)?;
    for attempt in [
        B.to_owned(),
        format!("{A}{A}"),
        format!("{A}\n## 期限\n改写\n"),
        format!("{A}\n~~~\n## 运费"),
        format!("{A}{}", A.replace("期限", "细则")),
    ] {
        assert!(
            layer
                .extract(&mut contributor("b"), &None, &md(&attempt))
                .is_err(),
            "{attempt}"
        );
    }
    assert!(layer
        .extract(&mut contributor("b"), &None, &body(&format!("# X\n{A}{B}")))
        .is_err());
    let first = "\n## 费用\n|商品|价格|\n|---|---|\n|衣服|29|\n~~~md\n## 示例\n~~~\n";
    let mut layer = compose::Layer::new(DOC, None)?;
    add(&mut layer, "a", first)?;
    add(&mut layer, "b", &format!("{first}{B}"))?;
    assert_eq!(layer.chapters.unwrap().parts.len(), 2);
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
    let mut layer = compose::Layer::new(DOC, None)?;
    add(&mut layer, "a", A)?;
    let mut members = [contributor("a"), contributor("b"), contributor("c")];
    for (i, days, tail) in [(1, "6", B), (2, "8", "")] {
        let p = layer.extract(
            &mut members[i],
            &None,
            &md(&format!("{}{tail}", A.replace('7', days))),
        )?;
        assert_eq!(p.expected, md(&format!("{A}{tail}")));
        assert_eq!(p.body, if tail.is_empty() { None } else { md(tail) });
    }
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
    let p = layer.extract(&mut author("a"), &base, &md(&edited))?;
    layer.apply("a", &p.body, p.positions.as_ref())?;
    assert_eq!(
        layer
            .extract(&mut author("b"), &base, &md(&format!("{edited}{C}")))?
            .body,
        md(&format!("{A}{B}{C}"))
    );
    let mut binary = compose::Layer::new("a.docx", None)?;
    binary.apply("a", &body("PK\0x"), None)?;
    assert!(binary
        .extract(&mut author("b"), &None, &body("PK\0b"))
        .is_err());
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
    lab.write("a", DOC, &format!("{TITLE}{A}"))?;
    lab.read("b", DOC)?;
    lab.write("b", DOC, &format!("{TITLE}{A}{B}"))?;
    lab.read("c", DOC)?;
    lab.write("c", DOC, &format!("{TITLE}{A}{C}{B}"))?;
    let preview = dispatch(
        &lab.node,
        "a",
        "document",
        &json!({"key":DOC,"workspace":"space"}),
    )?;
    assert_eq!(preview["status"], "writing");
    assert_eq!(preview["text"], format!("{TITLE}{A}{C}{B}"));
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
    assert_eq!(lab.read("b", DOC)?, format!("{TITLE}{A}{B}"));
    Ok(())
}
