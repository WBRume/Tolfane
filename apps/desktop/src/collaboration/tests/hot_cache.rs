use super::*;

fn bulk_fixture(root: &Path, count: usize) -> Result<(Collaboration, Value)> {
    let dir = root.join("api");
    crate::tests::repo(&dir)?;
    for i in 0..count {
        let d = dir.join("bulk").join(format!("d{}", i % 37));
        fs::create_dir_all(&d)?;
        fs::write(d.join(format!("f{i}.txt")), format!("file {i}\n"))?;
    }
    crate::git::git(&dir, &["add", "bulk"])?;
    crate::git::git(&dir, &["commit", "-q", "-m", "bulk"])?;
    let head = crate::git::git(&dir, &["rev-parse", "HEAD"])?;
    resources::configure(root, "collaboration")?;
    let runtime = Collaboration::new(root, None)?;
    let key = SigningKey::from_bytes(&[2u8; 32])
        .verifying_key()
        .to_public_key_der()
        .unwrap();
    let payload = json!({"task_id":"task","binding_id":"binding","directory_mode":"MAPPED","delivery_key":B64.encode(key),"repository_set_digest":"set","session_generation":1,"session_revision":1,"workspace_revision":1, "repositories":[{"task_repository_id":"api","repository_id":"api","repo_url":"https://example.invalid/api.git","repo_slug":"api","rel_path":"api","branch_name":"main","local_path":dir,"base_commit_sha":head}]});
    Ok((runtime, payload))
}

fn op(tag: &str, suffix: &str) -> String {
    format!("{tag}{suffix}")
}

fn timing_row(c: &Collaboration, tag: &str, suffix: &str) -> Value {
    timing_rows(c, tag)
        .into_iter()
        .find(|row| row["operation_id"] == op(tag, suffix))
        .unwrap()
}

#[test]
fn hot_snapshot_reuse_invalidates_immediately_for_every_change() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (mut c, p) = bulk_fixture(tmp.path(), 1200)?;
    let initial = run(&mut c, "prepare", &p)?;
    assert_eq!(initial["state"], "PREPARED");
    // First non-clean scan captures the watcher/index/ignore snapshot.
    let mut payload = p.clone();
    payload["operation_id"] = json!(op("w", "prepare"));
    assert_eq!(run(&mut c, "prepare", &payload)?["state"], "PREPARED");
    let tag = format!("hot-{}", id());
    let prepare = |c: &mut Collaboration, suffix: &str| {
        let mut payload = p.clone();
        payload["operation_id"] = json!(op(&tag, suffix));
        run(c, "prepare", &payload)
    };
    let status = |c: &mut Collaboration, suffix: &str| {
        run(
            c,
            "status",
            &json!({"task_id":"task","operation_id":op(&tag, suffix)}),
        )
    };
    let _metrics = MetricsEnv::enable();
    assert_eq!(prepare(&mut c, "warm")?["state"], "PREPARED");
    let warm = prepare(&mut c, "hot")?;
    assert_eq!(warm["state"], "PREPARED");
    let hot = timing_row(&c, &tag, "hot");
    assert_eq!(phase_u64(&hot, "n_scan_snapshot_reused"), 1, "{hot}");
    assert_eq!(phase_u64(&hot, "n_others_cache_hit"), 1, "{hot}");
    assert_eq!(phase_u64(&hot, "n_git_calls"), 0, "{hot}");
    assert_eq!(phase_u64(&hot, "n_files"), 1201, "{hot}");
    assert_eq!(phase_u64(&hot, "n_binding_cache_hit"), 1, "{hot}");

    // Immediate tracked-file edit between commands must never reuse the snapshot.
    let root = tmp.path().join("api");
    fs::write(root.join("a.txt"), "edited-immediate")?;
    let edited = status(&mut c, "edit")?;
    assert_eq!(
        files_of(repo(&edited["manifest"], "api"))["a.txt"]["sha256"],
        json!(sha("edited-immediate"))
    );
    assert_eq!(
        phase_u64(&timing_row(&c, &tag, "edit"), "n_scan_snapshot_reused"),
        0
    );

    // New untracked file created immediately before the next scan.
    fs::write(root.join("new-untracked.txt"), "new\n")?;
    let created = status(&mut c, "new")?;
    assert!(files_of(repo(&created["manifest"], "api")).contains_key("new-untracked.txt"));
    assert_eq!(
        phase_u64(&timing_row(&c, &tag, "new"), "n_scan_snapshot_reused"),
        0
    );

    // Changed ignore rules invalidate even without touching tracked files.
    fs::write(root.join(".gitignore"), "*.log\nsecret/\n")?;
    fs::write(root.join("ignored.log"), "ignored\n")?;
    std::thread::sleep(Duration::from_millis(30));
    let ignored = status(&mut c, "ignore")?;
    assert!(!files_of(repo(&ignored["manifest"], "api")).contains_key("ignored.log"));
    assert_eq!(
        phase_u64(&timing_row(&c, &tag, "ignore"), "n_scan_snapshot_reused"),
        0
    );

    // A changed Git index invalidates the cached snapshot.
    crate::git::git(&root, &["update-index", "--assume-unchanged", "a.txt"])?;
    let indexed = status(&mut c, "index")?;
    assert!(
        indexed["state"] == "READY" || indexed["state"] == "PREPARED",
        "{}",
        indexed["errors"]
    );
    assert_eq!(
        phase_u64(&timing_row(&c, &tag, "index"), "n_scan_snapshot_reused"),
        0
    );
    crate::git::git(&root, &["update-index", "--no-assume-unchanged", "a.txt"])?;
    status(&mut c, "settle")?;

    // Cross-process external binding rewrite (even with restored mtime) drops the cache.
    let file = c.file("task")?;
    let original_bytes = fs::read(&file)?;
    let original_stamp = fs::metadata(&file)?.modified()?;
    let mut binding: Value = serde_json::from_slice(&original_bytes)?;
    binding["errors"] = json!(["EXTERNAL-BINDING-MARKER"]);
    let changed_bytes = serde_json::to_vec(&binding)?;
    assert_ne!(changed_bytes, original_bytes);
    fs::write(&file, &changed_bytes)?;
    fs::OpenOptions::new()
        .write(true)
        .open(&file)?
        .set_modified(original_stamp)?;
    let external = run(
        &mut c,
        "binding",
        &json!({"task_id":"task","operation_id":op(&tag, "external")}),
    )?;
    assert_eq!(external["errors"], json!(["EXTERNAL-BINDING-MARKER"]));
    assert!(phase_u64(&timing_row(&c, &tag, "external"), "n_binding_cache_hit") == 0);
    fs::write(&file, b"{")?;
    assert!(run(
        &mut c,
        "binding",
        &json!({"task_id":"task","optional":true})
    )
    .is_err());
    fs::write(&file, &original_bytes)?;
    let restored = run(
        &mut c,
        "binding",
        &json!({"task_id":"task","operation_id":op(&tag, "restored")}),
    )?;
    assert_eq!(restored["errors"], json!([]));
    Ok(())
}

#[test]
fn sequence_digest_tracks_only_repository_files() -> Result<()> {
    let files = json!([
        {"path":"dir/中文 file.txt","mode":"100644","sha256":"a".repeat(64),"content_sha256":"b".repeat(64),"size":3},
        {"path":"quote\"slash\\tab\t.txt","mode":"100755","sha256":"c".repeat(64),"content_sha256":"d".repeat(64),"size":17},
    ]);
    let m =
        json!({"snapshot_id":"one","repositories":[{"task_repository_id":"api","files":files}]});
    let baseline = sequence_digest(&m)?;
    let mut bumped = m.clone();
    bumped["snapshot_id"] = json!("two");
    assert_eq!(sequence_digest(&bumped)?, baseline);
    let mut changed = m.clone();
    changed["repositories"][0]["files"][0]["sha256"] = json!("e".repeat(64));
    assert_ne!(sequence_digest(&changed)?, baseline);
    Ok(())
}

#[test]
fn stage_remote_probe_never_authorizes_apply_after_remote_advances() -> Result<()> {
    use crate::git::git;
    for mode in ["trace", "operation_id"] {
        let tmp = tempfile::tempdir()?;
        let (mut c, mut p) = fixture(tmp.path())?;
        let (root, tip, tree, patch, m) = projected(&mut c, &mut p, tmp.path())?;
        let before_head = git(&root, &["rev-parse", "HEAD"])?;
        assert_eq!(fs::read(root.join("a.txt"))?, b"first\n");
        let peer = tmp.path().join("peer");
        let shared = format!("shared-{}", id());
        let mut stage = json!({"task_id":"task", "operation_id":format!("stage-{}", id()), "target":m, "permit":fresh_permit(&m, "stage", &tip, &tree, &patch)});
        let mut apply = json!({"task_id":"task", "operation_id":format!("apply-{}", id()), "target":m, "permit":fresh_permit(&m, "apply", &tip, &tree, &patch)});
        if mode == "trace" {
            stage["trace_id"] = json!(shared);
            apply["trace_id"] = json!(shared);
        } else {
            stage["operation_id"] = json!(shared);
            apply["operation_id"] = json!(shared);
        }
        run(&mut c, "stage_delivery", &stage)?;
        // A real temporary remote branch advances after the stage probe succeeded.
        fs::write(peer.join("a.txt"), "upstream moved\n")?;
        git(
            &peer,
            &[
                "-c",
                "user.name=Peer",
                "-c",
                "user.email=peer@example.invalid",
                "commit",
                "-qam",
                "C",
            ],
        )?;
        let moved = git(&peer, &["rev-parse", "HEAD"])?;
        assert_ne!(moved, tip);
        assert_eq!(git(&peer, &["rev-parse", "refs/heads/main"])?, moved);
        let result = run(&mut c, "reconcile", &apply);
        assert!(
            result
                .as_ref()
                .is_err_and(|error| error.to_string().contains("目标分支已更新")),
            "{mode}: remote advanced from {tip} to {moved} after stage, apply must fail: {result:?}"
        );
        assert_eq!(git(&root, &["rev-parse", "HEAD"])?, before_head, "{mode}");
        assert_eq!(fs::read(root.join("a.txt"))?, b"first\n", "{mode}");
    }
    Ok(())
}

#[test]
fn hot_receive_reuses_proof_others_and_dedupes_remote_within_command() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (mut c, mut p) = fixture(tmp.path())?;
    let (_, tip, tree, patch, m) = projected(&mut c, &mut p, tmp.path())?;
    let stage = |c: &mut Collaboration, trace: Option<&str>| -> Result<()> {
        let mut v = json!({"task_id":"task","operation_id":format!("op:{}", id()),"target":m,"permit":fresh_permit(&m,"stage",&tip,&tree,&patch)});
        v["trace_id"] = trace.map_or(Value::Null, |t| json!(t));
        run(c, "stage_delivery", &v)?;
        Ok(())
    };
    let apply = |c: &mut Collaboration, trace: Option<&str>| -> Result<Value> {
        let mut v = json!({"task_id":"task","operation_id":format!("receive-{}", id()),"target":m,"permit":fresh_permit(&m,"apply",&tip,&tree,&patch)});
        v["trace_id"] = trace.map_or(Value::Null, |t| json!(t));
        run(c, "reconcile", &v)
    };
    stage(&mut c, None)?;
    assert_eq!(apply(&mut c, None)?["state"], "READY");
    assert!(c.proof_cache.len() >= 1);
    let round = |c: &mut Collaboration| -> Result<String> {
        let trace = format!("web:receiveOnce:{}", id());
        let mut prep = p.clone();
        prep["trace_id"] = json!(trace);
        prep["operation_id"] = json!(format!("op:{}", id()));
        assert_eq!(run(c, "prepare", &prep)?["state"], "READY");
        stage(c, Some(&trace))?;
        assert_eq!(apply(c, Some(&trace))?["state"], "READY");
        let mut suspend = p.clone();
        suspend["trace_id"] = json!(trace);
        run(c, "suspend", &suspend)?;
        Ok(trace)
    };
    round(&mut c)?;
    assert_eq!(c.proof_cache.len(), 1);
    let _metrics = MetricsEnv::enable();
    let trace = round(&mut c)?;
    drop(_metrics);
    let rows = trace_rows(&c, &trace);
    assert_eq!(rows.len(), 4);
    assert!(phase_sum(&rows, "n_git_calls") <= 2, "{rows:?}");
    assert!(phase_sum(&rows, "n_proof_cache_hit") >= 1);
    assert_eq!(phase_sum(&rows, "n_read"), 0);
    assert_eq!(phase_sum(&rows, "n_git_ls-remote"), 2, "{rows:?}");
    assert_eq!(phase_sum(&rows, "n_git_ls-files"), 0, "{rows:?}");
    let prepare = rows.iter().find(|row| row["op"] == "prepare").unwrap();
    let stage = rows
        .iter()
        .find(|row| row["op"] == "stage_delivery")
        .unwrap();
    let reconcile = rows.iter().find(|row| row["op"] == "reconcile").unwrap();
    assert_eq!(prepare["phases"]["n_others_cache_hit"], 1);
    assert_eq!(phase_u64(prepare, "n_git_calls"), 0);
    // Each command probes the remote live; duplicate verification inside one
    // reconcile reuses only that reconcile's own probe.
    assert_eq!(phase_u64(stage, "n_git_ls-remote"), 1, "{stage}");
    assert_eq!(phase_u64(reconcile, "n_git_ls-remote"), 1, "{reconcile}");
    assert_eq!(phase_u64(stage, "n_remote_cache_hit"), 0, "{stage}");
    assert_eq!(phase_u64(reconcile, "n_remote_cache_hit"), 1, "{reconcile}");
    assert!(phase_u64(stage, "n_proof_cache_hit") >= 1, "{stage}");
    run(&mut c, "release", &p)?;
    assert_eq!(c.proof_cache.len(), 0);
    Ok(())
}

fn synth_file(path: &str, content: &str, mode: &str, git_tag: &str, size: u64) -> Value {
    json!({
        "path": path,
        "mode": mode,
        "sha256": sha(format!("{git_tag}:{content}")),
        "content_sha256": sha(content),
        "size": size,
    })
}

fn synth_manifest(snapshot: &str, digest: &str, files: &Value, revision: u64) -> Value {
    json!({
        "protocol_version": 2,
        "task_id": "task",
        "snapshot_id": snapshot,
        "source": "FINAL",
        "workspace_revision": revision,
        "repository_set_digest": digest,
        "repositories": [{
            "task_repository_id": "api",
            "repository_id": "api",
            "branch_name": "main",
            "rel_path": "api",
            "base_commit_sha": "a".repeat(40),
            "files": files,
        }],
    })
}

fn legacy_status(cache: &mut HashMap<String, Value>, p: &Value, status: &mut Value) -> Value {
    let task = s(&status["task_id"]).to_owned();
    let previous = cache
        .get(&task)
        .filter(|v| v["transport"]["token"] == p["status_token"]);
    let token = id();
    let mut wire = json!({"token": token, "bases": {}});
    let mut current = vec![];
    let keys = ["baseline", "manifest", "target", "received", "preview"];
    let mut out = transport::without(status, &keys);
    {
        let active: Vec<&'static str> = keys
            .iter()
            .copied()
            .filter(|k| !status[*k].is_null())
            .collect();
        for &k in &active {
            let value;
            let base_key;
            let is_current;
            if let Some(prev) = previous {
                let key = if prev[k].is_object() { k } else { "baseline" };
                if prev[key].is_object() {
                    value = transport::delta(&prev[key], &status[k]);
                    base_key = Some(key);
                } else {
                    value = status[k].clone();
                    base_key = None;
                }
                is_current = false;
            } else if k != "baseline" && status["baseline"].is_object() {
                value = transport::delta(&status["baseline"], &status[k]);
                base_key = None;
                is_current = true;
            } else {
                value = status[k].clone();
                base_key = None;
                is_current = false;
            }
            out[k] = value;
            if let Some(base) = base_key {
                wire["bases"][k] = json!(base);
            }
            if is_current {
                current.push(k);
            }
        }
        for k in keys {
            if status[k].is_null() && status.get(k).is_some() {
                out[k] = Value::Null;
            }
        }
    }
    if previous.is_some() {
        wire["base_token"] = p["status_token"].clone();
    } else {
        wire["current_baseline"] = json!(current);
    }
    out["transport"] = wire;
    status["transport"] = json!({"token": token});
    let previous = cache.insert(task, std::mem::replace(status, out));
    drop(previous);
    status.clone()
}

fn encode_for_test(
    cache: &mut HashMap<String, transport::CacheEntry>,
    request: &Value,
    status: &Value,
) -> Value {
    let light = transport::without(
        status,
        &["baseline", "manifest", "target", "received", "preview"],
    );
    let mut b = json!({});
    if let Some(v) = status.get("baseline") {
        b["baseline"] = v.clone();
    }
    if let Some(v) = status.get("target") {
        b["target"] = v.clone();
    }
    let manifest = status.get("manifest").filter(|v| v.is_object());
    let received = status.get("received").filter(|v| v.is_object());
    let preview = status.get("preview").filter(|v| v.is_object());
    let current = transport::StatusCurrent::new(&b, manifest, received, preview);
    transport::encode_status(cache, request, light, &current)
}

fn masked_status(mut value: Value) -> Value {
    if value["transport"]["token"].is_string() {
        value["transport"]["token"] = json!("TOKEN");
    }
    if value["transport"]["base_token"].is_string() {
        value["transport"]["base_token"] = json!("TOKEN");
    }
    value
}

#[test]
fn compact_delta_transport_matches_legacy_wire_for_expiry_preview_and_edge_files() -> Result<()> {
    let a = synth_file("a.txt", "one", "100644", "git1", 3);
    let b = synth_file("b.txt", "two", "100755", "git2", 3);
    let dir = synth_file("dir/中文.txt", "three", "100644", "git3", 5);
    let unsorted = json!([b.clone(), a.clone(), dir.clone()]);
    let sorted = json!([a.clone(), b.clone(), dir.clone()]);
    let a_mode = synth_file("a.txt", "one", "100755", "git1", 3);
    let added = synth_file("new.txt", "new", "100644", "git4", 3);
    let changed = json!([a_mode.clone(), added.clone(), b.clone()]);
    let reordered = json!([a_mode.clone(), b.clone(), added.clone()]);
    let sha_only = json!([
        a_mode.clone(),
        added.clone(),
        synth_file("b.txt", "two", "100755", "git2-new", 99),
    ]);
    let base = |name: &str, files: &Value| -> Value {
        let mut v = json!({
            "state": "READY",
            "task_id": "task",
            "errors": [],
            "conflicts": [],
            "local_changes": [],
            "repositories": [{"task_repository_id": "api", "generation": "g"}],
            "baseline": synth_manifest("s0", "set", files, 1),
            "manifest": synth_manifest("s0", "set", files, 1),
            "target": null,
        });
        v["snapshot_label"] = json!(name);
        v
    };
    let mut s1 = base("s1", &unsorted);
    s1["manifest"] = synth_manifest("s0", "set", &sorted, 1);
    let mut s2 = base("s2", &unsorted);
    s2["manifest"] = synth_manifest("s1", "set", &changed, 2);
    s2["received"] = synth_manifest("s1", "set", &reordered, 2);
    s2["target"] = synth_manifest("s2", "set", &changed, 2);
    s2["preview"] = synth_manifest("s3", "set", &json!([a_mode.clone(), added.clone()]), 2);
    s2["deliveries"] = json!({"api": {"tree": "t"}});
    let mut s3 = base("s3", &changed);
    s3["manifest"] = synth_manifest("s2", "set", &reordered, 2);
    let mut s4 = base("s4", &changed);
    s4["manifest"] = synth_manifest("s2", "set", &reordered, 2);
    let mut s5 = base("s5", &sha_only);
    s5["manifest"] = synth_manifest(
        "s4",
        "set",
        &json!([
            a_mode.clone(),
            added.clone(),
            synth_file("b.txt", "two", "100755", "git2", 3)
        ]),
        3,
    );
    let mut s6 = base("s6", &changed);
    s6["manifest"] = synth_manifest("s6", "set2", &changed, 4);
    s6["baseline"]["repository_set_digest"] = json!("set2");
    let mut s7 = base("s7", &unsorted);
    s7["manifest"] = synth_manifest("s7", "set", &changed, 2);
    s7["received"] = synth_manifest("s7", "set", &reordered, 2);
    s7["target"] = synth_manifest("s8", "set", &changed, 2);
    s7["preview"] = synth_manifest("s9", "set", &sorted, 2);
    let steps = [
        (0u8, s1),
        (1, s2),
        (1, s3),
        (2, s4),
        (1, s5),
        (1, s6),
        (0, s7),
    ];
    let mut legacy_cache: HashMap<String, Value> = HashMap::new();
    let mut new_cache: HashMap<String, transport::CacheEntry> = HashMap::new();
    let mut legacy_token = Value::Null;
    let mut new_token = Value::Null;
    for (index, (mode, status)) in steps.iter().enumerate() {
        let token = |current: &Value| -> Value {
            match mode {
                0 => Value::Null,
                1 => current.clone(),
                _ => json!("expired-token"),
            }
        };
        let legacy_request = json!({"task_id": "task", "status_token": token(&legacy_token)});
        let mut legacy_input = status.clone();
        let legacy_out = legacy_status(&mut legacy_cache, &legacy_request, &mut legacy_input);
        let new_request = json!({"task_id": "task", "status_token": token(&new_token)});
        let new_out = encode_for_test(&mut new_cache, &new_request, status);
        assert_eq!(
            masked_status(legacy_out.clone()),
            masked_status(new_out.clone()),
            "step {index} diverged from legacy wire"
        );
        assert_eq!(
            legacy_out["transport"]["base_token"].is_null(),
            new_out["transport"]["base_token"].is_null(),
            "step {index} base_token presence"
        );
        legacy_token = legacy_out["transport"]["token"].clone();
        new_token = new_out["transport"]["token"].clone();
        if *mode == 2 {
            assert!(new_out["transport"]["base_token"].is_null());
            assert!(new_out["transport"]["current_baseline"].is_array());
            assert!(new_out["baseline"]["delta"].is_null());
        }
    }
    Ok(())
}

#[test]
fn overlay_noop_detection_ignores_order_and_only_skips_unchanged_content() -> Result<()> {
    let a = synth_file("a", "one", "100644", "g1", 3);
    let b = synth_file("b", "two", "100755", "g2", 3);
    let manifest =
        json!({"repositories": [{"task_repository_id": "api", "files": [b.clone(), a.clone()]}]});
    let noop = json!({"api": {"files": {"a": a.clone(), "absent": null}}});
    assert!(!projection::overlay_changes(&manifest, &noop));
    assert!(projection::materialize_if_changed(&manifest, &noop).is_none());
    let empty = json!({"api": {"files": {}}});
    assert!(projection::materialize_if_changed(&manifest, &empty).is_none());
    let delete = json!({"api": {"files": {"a": null}}});
    assert!(projection::overlay_changes(&manifest, &delete));
    let materialized = projection::materialize_if_changed(&manifest, &delete).unwrap();
    assert!(!arr(&materialized["repositories"][0]["files"])
        .iter()
        .any(|f| s(&f["path"]) == "a"));
    let mode_change = json!({"api": {"files": {"a": synth_file("a", "one", "100755", "g1", 3)}}});
    assert!(projection::overlay_changes(&manifest, &mode_change));
    let added = json!({"api": {"files": {"c": synth_file("c", "new", "100644", "g3", 3)}}});
    assert!(projection::overlay_changes(&manifest, &added));
    let next = projection::materialize_if_changed(&manifest, &added).unwrap();
    assert_eq!(arr(&next["repositories"][0]["files"]).len(), 3);
    Ok(())
}

#[test]
fn noop_delivery_on_unsorted_baseline_skips_received_and_reuses_token_across_suspend() -> Result<()>
{
    let tmp = tempfile::tempdir()?;
    let (mut c, p) = bulk_fixture(tmp.path(), 80)?;
    let initial = run(&mut c, "prepare", &p)?;
    assert_eq!(initial["state"], "PREPARED");
    let mut b = c.load("task")?;
    let repo_key = rid(&b["repositories"][0]).to_owned();
    let files = b["baseline"]["repositories"][0]["files"]
        .as_array_mut()
        .unwrap();
    let count = files.len();
    let moved = files.remove(0);
    files.push(moved.clone());
    let name = s(&moved["path"]).to_owned();
    b["deliveries"] = json!({repo_key.clone(): {"files": {name.clone(): moved}}});
    c.persist(&b)?;
    let tag = format!("re{}-", id());
    let mut prep = p.clone();
    prep["operation_id"] = json!(op(&tag, "noop"));
    prep["delta_transport"] = json!(true);
    let _metrics = MetricsEnv::enable();
    let status = run(&mut c, "prepare", &prep)?;
    assert_eq!(status["local_changes"], json!([]));
    assert_eq!(
        arr(&status["baseline"]["repositories"][0]["files"]).len(),
        count
    );
    assert!(status.get("received").is_none(), "{status}");
    let row = timing_row(&c, &tag, "noop");
    assert_eq!(phase_u64(&row, "status_received"), 0, "{row}");
    let token = status["transport"]["token"].clone();
    let mut changed = b["deliveries"][&repo_key]["files"][&name].clone();
    changed["sha256"] = json!(sha("changed"));
    changed["content_sha256"] = json!(sha("changed"));
    changed["size"] = json!(7);
    let mut b = c.load("task")?;
    b["deliveries"][&repo_key]["files"][&name] = changed;
    c.persist(&b)?;
    let request = json!({
        "task_id": "task",
        "operation_id": op(&tag, "changed"),
        "delta_transport": true,
        "status_token": token,
    });
    let next = run(&mut c, "status", &request)?;
    let row = timing_row(&c, &tag, "changed");
    assert!(row["phases"]["status_received"].as_u64().is_some(), "{row}");
    assert_eq!(
        arr(&next["local_changes"]).len(),
        1,
        "{}",
        next["local_changes"]
    );
    assert_eq!(next["transport"]["base_token"], token);
    assert!(next["received"]["delta"].is_object());
    assert!(arr(&next["received"]["repositories"][0]["files"])
        .iter()
        .any(|f| s(&f["path"]) == name));
    let next_token = next["transport"]["token"].clone();
    let mut suspend = p.clone();
    suspend["operation_id"] = json!(op(&tag, "suspend"));
    run(&mut c, "suspend", &suspend)?;
    let mut resumed = p.clone();
    resumed["operation_id"] = json!(op(&tag, "resumed"));
    resumed["delta_transport"] = json!(true);
    resumed["status_token"] = next_token.clone();
    let resumed = run(&mut c, "prepare", &resumed)?;
    assert_eq!(resumed["transport"]["base_token"], next_token);
    Ok(())
}

#[test]
fn taken_scan_never_reuses_null_manifest_and_sequence_digest_stays_scoped() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (mut c, p) = fixture(tmp.path())?;
    run(&mut c, "prepare", &p)?;
    let mut warm = p.clone();
    warm["operation_id"] = json!(format!("warm-{}", id()));
    run(&mut c, "prepare", &warm)?;
    let b = c.load("task")?;
    let ctx = c.op.as_ref().and_then(|op| op.scan.as_ref()).unwrap();
    assert!(ctx.manifest.is_object());
    let original = ctx
        .sequence_digest
        .clone()
        .expect("digest stored for context");
    assert_eq!(original, sequence_digest(&ctx.manifest)?);
    let mut other = ctx.manifest.clone();
    other["repositories"][0]["files"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "path": "other.txt",
            "mode": "100644",
            "sha256": sha("other"),
            "content_sha256": sha("other"),
            "size": 5,
        }));
    let request = json!({"task_id": "task", "delta_transport": true, "status_token": null});
    let response = c.status_with_preview(&b, Some(other), false, Some(&request), None)?;
    assert!(response["local_scan_seq"].is_number());
    assert_eq!(
        c.op.as_ref()
            .and_then(|op| op.scan.as_ref())
            .unwrap()
            .sequence_digest
            .as_deref(),
        Some(original.as_str()),
        "foreign local manifest must not overwrite the context digest"
    );
    let taken = c.take_scan(&b)?;
    assert!(taken.is_object());
    assert!(c
        .op
        .as_ref()
        .and_then(|op| op.scan.as_ref())
        .unwrap()
        .manifest
        .is_null());
    let rescanned = c.scan(&b, false)?;
    assert!(rescanned.is_object());
    assert_eq!(
        rescanned["repositories"][0]["files"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    Ok(())
}

#[test]
fn delta_capture_and_preview_commands_emit_encoded_nested_status() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (mut c, p) = fixture(tmp.path())?;
    let mut prep = p.clone();
    prep["operation_id"] = json!(format!("prep-{}", id()));
    prep["delta_transport"] = json!(true);
    let prepared = run(&mut c, "prepare", &prep)?;
    let token = prepared["transport"]["token"].clone();
    assert!(token.is_string());
    let capture = json!({
        "task_id": "task",
        "operation_id": format!("cap-{}", id()),
        "delta_transport": true,
        "status_token": token,
        "include_objects": false,
    });
    let captured = run(&mut c, "capture", &capture)?;
    assert_eq!(captured["status"]["transport"]["base_token"], token);
    assert!(captured["status"]["transport"]["token"].is_string());
    assert!(captured["status"]["manifest"]["delta"].is_object());
    let capture_token = captured["status"]["transport"]["token"].clone();
    let baseline = c.load("task")?["baseline"].clone();
    let holder = json!({"baseline": baseline});
    let m = change(&mut c, &holder, "a.txt", b"cloud\n")?;
    let preview = json!({
        "task_id": "task",
        "operation_id": format!("preview-{}", id()),
        "target": m,
        "preview": true,
        "delta_transport": true,
        "status_token": capture_token,
    });
    let previewed = run(&mut c, "reconcile", &preview)?;
    assert_eq!(previewed["transport"]["base_token"], capture_token);
    assert!(previewed["transport"]["token"].is_string());
    assert!(previewed["preview"]["delta"].is_object(), "{previewed}");
    assert!(arr(&previewed["preview"]["repositories"][0]["files"])
        .iter()
        .any(|f| s(&f["path"]) == "a.txt"));
    assert_eq!(previewed["preview_conflicts"], json!([]));
    assert_eq!(fs::read_to_string(tmp.path().join("api/a.txt"))?, "first\n");
    Ok(())
}
