use super::*;

fn execute_json(c: &mut Collaboration, kind: &str, payload: &Value) -> Result<(Value, usize)> {
    let out = c.execute(&json!({"kind": kind, "payload": payload}))?;
    match out {
        Value::String(text) => {
            let bytes = text.len();
            Ok((serde_json::from_str(&text)?, bytes))
        }
        value => Ok((value, 0)),
    }
}

#[test]
#[ignore = "requires TOLFANE_BENCH_REPO pointing at a disposable clean worktree"]
fn bench_r26_hot_empty_receive() -> Result<()> {
    let repo = PathBuf::from(std::env::var("TOLFANE_BENCH_REPO")?);
    let rounds: usize = std::env::var("TOLFANE_BENCH_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2);
    let tmp = tempfile::tempdir()?;
    resources::configure(tmp.path(), "collaboration")?;
    let mut c = Collaboration::new(tmp.path(), None)?;
    let key = SigningKey::from_bytes(&[2u8; 32]);
    let head = crate::git::git(&repo, &["rev-parse", "HEAD"])?;
    let branch = crate::git::git(&repo, &["branch", "--show-current"])?;
    let remote = crate::git::git(&repo, &["config", "--get", "remote.origin.url"])?;
    let common = crate::git::git(
        &repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let state_dir = resources::state(tmp.path(), "collaboration");
    resources::grant(
        &state_dir,
        &[repo.to_string_lossy().into_owned(), common],
        false,
    )?;
    let public = key.verifying_key().to_public_key_der().unwrap();
    let task_id = format!("bench{}", id().replace('-', ""));
    let p = json!({
        "task_id": task_id.as_str(), "binding_id": "binding", "directory_mode": "MAPPED",
        "delivery_key": B64.encode(public),
        "repository_set_digest": "set", "session_generation": 1, "session_revision": 1, "workspace_revision": 1,
        "repositories": [{
            "task_repository_id": "api", "repository_id": "api", "repo_url": remote,
            "repo_slug": "api", "rel_path": "api", "branch_name": branch, "local_path": repo,
            "base_commit_sha": head
        }]
    });
    let mut prep = p.clone();
    prep["operation_id"] = json!(format!("bench-init-{}", id()));
    let init_start = Instant::now();
    let initial = run(&mut c, "prepare", &prep)?;
    assert_eq!(initial["state"], "PREPARED", "{}", initial["errors"]);
    println!("init_prepare_ms={}", init_start.elapsed().as_millis());
    let _metrics = MetricsEnv::enable();
    let mut baseline = initial["baseline"].clone();
    let mut status_token: Option<String> = None;
    for round in 0..rounds {
        let mut m = baseline.clone();
        m["snapshot_id"] = json!(id());
        m["source"] = json!("FINAL");
        m["workspace_revision"] = json!(m["workspace_revision"].as_u64().unwrap_or(1) + 1);
        let wire = transport::delta(&baseline, &m);
        let tag = format!("bench-r{round}-{}", id());
        let trace = format!("web:receiveOnce:{}", id());
        let binding = json!({
            "task_id": task_id.as_str(), "operation_id": format!("{tag}-binding"), "optional": true,
            "summary": true, "trace_id": trace, "json_transport": true, "delta_transport": true,
            "large_manifest": true, "status_token": status_token,
        });
        let t0 = Instant::now();
        let (b, b_bytes) = execute_json(&mut c, "binding", &binding)?;
        assert!(b["baseline"].is_object());
        let d_binding = t0.elapsed().as_millis();
        let mut prepare = p.clone();
        prepare["operation_id"] = json!(format!("{tag}-prepare"));
        prepare["trace_id"] = json!(trace);
        prepare["json_transport"] = json!(true);
        prepare["delta_transport"] = json!(true);
        prepare["large_manifest"] = json!(true);
        prepare["status_token"] = json!(status_token);
        let t1 = Instant::now();
        let (prepared, p_bytes) = execute_json(&mut c, "prepare", &prepare)?;
        assert!(
            prepared["state"] == "PREPARED" || prepared["state"] == "READY",
            "{}",
            prepared["errors"]
        );
        status_token = prepared["transport"]["token"].as_str().map(str::to_owned);
        let d_prepare = t1.elapsed().as_millis();
        let stage = json!({
            "task_id": task_id.as_str(), "operation_id": format!("{tag}-stage"), "target": wire,
            "permit": permit(&m, "stage"), "json_transport": true, "trace_id": trace,
        });
        let t2 = Instant::now();
        let (_, s_bytes) = execute_json(&mut c, "stage_delivery", &stage)?;
        let d_stage = t2.elapsed().as_millis();
        let rec = json!({
            "task_id": task_id.as_str(), "operation_id": format!("{tag}-reconcile"), "target": wire,
            "permit": permit(&m, "apply"), "json_transport": true, "delta_transport": true,
            "status_token": status_token, "large_manifest": true, "trace_id": trace,
        });
        let t3 = Instant::now();
        let (receipt, r_bytes) = execute_json(&mut c, "reconcile", &rec)?;
        assert_eq!(receipt["state"], "READY", "{}", receipt["errors"]);
        status_token = receipt["transport"]["token"].as_str().map(str::to_owned);
        let d_reconcile = t3.elapsed().as_millis();
        baseline = m;
        let suspend = json!({
            "task_id": task_id.as_str(), "binding_id": "binding",
            "operation_id": format!("{tag}-suspend"), "json_transport": true, "delta_transport": true,
            "status_token": status_token, "large_manifest": true, "trace_id": trace,
        });
        let t4 = Instant::now();
        let _ = execute_json(&mut c, "suspend", &suspend)?;
        let d_suspend = t4.elapsed().as_millis();
        println!(
            "round={round} wall_ms={} binding={d_binding} prepare={d_prepare} stage={d_stage} reconcile={d_reconcile} suspend={d_suspend} bytes={b_bytes}/{p_bytes}/{s_bytes}/{r_bytes}",
            t0.elapsed().as_millis()
        );
        let text = fs::read_to_string(c.dir.join("timings.jsonl")).unwrap_or_default();
        for line in text.lines() {
            let row: Value = serde_json::from_str(line)?;
            let op = s(&row["operation_id"]).to_owned();
            if op.starts_with(&tag) {
                println!("  {} us={} phases={}", row["op"], row["us"], row["phases"]);
            }
        }
    }
    Ok(())
}
