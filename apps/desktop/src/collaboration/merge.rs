use super::*;
use transport::{metadata, same};
use write::Change;
fn paths(
    a: &BTreeMap<&str, &Value>,
    b: &BTreeMap<&str, &Value>,
) -> BTreeMap<String, BTreeSet<String>> {
    let mut groups = BTreeMap::<String, BTreeSet<String>>::new();
    let mut pair = |x: &str, y: &str| {
        let mut related = BTreeSet::from([x.to_owned(), y.to_owned()]);
        for k in [x, y] {
            if let Some(members) = groups.get(k) {
                related.extend(members.iter().cloned())
            }
        }
        for key in &related {
            groups.insert(key.clone(), related.clone());
        }
    };
    for (left, right) in [(a, b), (b, a)] {
        for name in left.keys() {
            for (index, _) in name.match_indices('/') {
                if right.contains_key(&name[..index]) {
                    pair(name, &name[..index])
                }
            }
        }
    }
    if cfg!(windows) {
        let lower = b
            .keys()
            .map(|x| (x.to_lowercase(), *x))
            .collect::<HashMap<_, _>>();
        for k in a.keys() {
            if let Some(x) = lower.get(&k.to_lowercase()) {
                if k != x {
                    pair(k, x)
                }
            }
        }
    }
    groups
}
fn context(m: &Value, r: &Value, kind: &str) -> Value {
    let mut c = metadata(m);
    c["kind"] = json!(kind);
    c["branch_name"] = r["branch_name"].clone();
    c["repo_slug"] = r["repo_slug"].clone();
    c
}
fn conflicts(b: &mut Value, items: Vec<Value>) {
    b["conflict_set_id"] = if items.is_empty() {
        Value::Null
    } else {
        json!(sha(json!([b["target"]["snapshot_id"], items]).to_string()))
    };
    b["conflicts"] = json!(items);
}
fn errors(b: &mut Value, e: anyhow::Error) {
    b["errors"]
        .as_array_mut()
        .unwrap()
        .push(json!(e.to_string()))
}
fn update(m: &mut Value, key: &str, mut changed: BTreeMap<&str, Value>) {
    if changed.is_empty() {
        return;
    }
    let Some(r) = m["repositories"]
        .as_array_mut()
        .and_then(|list| list.iter_mut().find(|x| rid(x) == key))
    else {
        return;
    };
    let files = r["files"].as_array_mut().unwrap();
    files.retain_mut(|file| {
        if let Some(v) = changed.remove(s(&file["path"])) {
            if v.is_null() {
                return false;
            }
            *file = v;
        }
        true
    });
    files.extend(changed.into_values().filter(|v| !v.is_null()));
}
impl Collaboration {
    pub(super) fn validate(
        &self,
        b: &Value,
        m: &Value,
        base: &Value,
        grant: Option<&Value>,
    ) -> Result<()> {
        let _span = metrics::phase("validate");
        ensure!(
            m["protocol_version"] == 2
                && m["task_id"] == b["task_id"]
                && arr(&m["repositories"]).len() == arr(&b["repositories"]).len(),
            "COLLABORATION_TARGET_IDENTITY_MISMATCH"
        );
        let baseline = &b["baseline"];
        if !s(&baseline["snapshot_id"]).is_empty() {
            for k in ["session_generation", "workspace_revision"] {
                ensure!(
                    m[k].as_i64() >= baseline[k].as_i64(),
                    "COLLABORATION_STALE_TARGET"
                )
            }
        }
        let mut ids = BTreeSet::new();
        let mut total = 0u64;
        let mut changed = vec![];
        {
            let mut safe_paths = self.validated_paths.lock();
            for r in arr(&m["repositories"]) {
                let bound = repo(b, rid(r));
                ensure!(
                    bound.is_object()
                        && ids.insert(rid(r))
                        && ["repository_id", "rel_path", "branch_name"]
                            .iter()
                            .all(|k| bound[k] == r[k])
                        && (bound["base_commit_sha"] == r["base_commit_sha"]
                            || grant.is_some_and(|g| {
                                m["workspace_revision"].as_u64()
                                    > baseline["workspace_revision"].as_u64()
                                    && arr(&g["projections"]).iter().any(|row| {
                                        row[0] == rid(r) && row[1] == r["base_commit_sha"]
                                    })
                            })),
                    "COLLABORATION_REPOSITORY_SET_MISMATCH"
                );
                let mut names: HashSet<std::borrow::Cow<'_, str>> = HashSet::new();
                let previous_repo = repo(base, rid(r));
                let unchanged = transport::files_eq(previous_repo, r);
                let previous = if unchanged {
                    BTreeMap::new()
                } else {
                    files_of(previous_repo)
                };
                let mut index = None;
                ensure!(r["files"].is_array(), "COLLABORATION_SNAPSHOT_LIMIT");
                for f in arr(&r["files"]) {
                    let raw = s(&f["path"]);
                    let name = if safe_paths.contains(raw) {
                        raw
                    } else {
                        let checked = scan::safe(raw)?;
                        if safe_paths.len() < 200_000 {
                            safe_paths.insert(checked.to_owned());
                        }
                        checked
                    };
                    let key = if cfg!(windows) && name.chars().any(char::is_uppercase) {
                        std::borrow::Cow::Owned(name.to_lowercase())
                    } else {
                        std::borrow::Cow::Borrowed(name)
                    };
                    ensure!(
                        names.insert(key)
                            && matches!(s(&f["mode"]), "100644" | "100755" | "120000"),
                        "INVALID_COLLABORATION_FILE"
                    );
                    objects::digest(s(&f["sha256"]))?;
                    objects::digest(s(&f["content_sha256"]))?;
                    total += f["size"]
                        .as_u64()
                        .filter(|x| *x <= 67108864)
                        .context("COLLABORATION_FILE_TOO_LARGE")?;
                    ensure!(
                        b["large_manifest"] == true || total <= 512 * 1024 * 1024,
                        "COLLABORATION_SNAPSHOT_LIMIT"
                    );
                    if !unchanged && !previous.get(name).is_some_and(|v| same(v, f)) {
                        if index.is_none() {
                            index = Some(scan::tracked(path(bound), false)?)
                        }
                        let entry = index.as_ref().unwrap().get(name);
                        ensure!(
                            !scan::env(name) || entry.is_some(),
                            "COLLABORATION_PRIVATE_FILE"
                        );
                        ensure!(
                            (f["mode"] == "120000") == entry.is_some_and(|x| x.0 == "120000"),
                            "COLLABORATION_PLACEHOLDER_TYPE_CHANGED"
                        );
                        changed.push(f.clone());
                    }
                }
                for name in &names {
                    for (i, _) in name.match_indices('/') {
                        ensure!(
                            !names.contains(&name[..i]),
                            "COLLABORATION_MANIFEST_PATH_COLLISION"
                        )
                    }
                }
            }
        }
        ensure!(
            self.objects.missing(&changed)?.is_empty(),
            "LOCAL_CONTENT_OBJECT_MISSING"
        );
        Ok(())
    }
    fn plan(
        &mut self,
        b: &Value,
        m: &Value,
        local: &mut Value,
        physical: &Value,
    ) -> Result<(Vec<Value>, Vec<Change>)> {
        let mut issues = vec![];
        let mut changes = vec![];
        for r in arr(&m["repositories"]) {
            let key = rid(r);
            let bound = repo(b, key);
            scan::identity(bound)?;
            let cloud = files_of(r);
            // Identical physical inputs imply an empty transformation even
            // with drafts. A file/directory or case collision still needs the
            // ordinary planner. The owner read under the Git lock is separate.
            let physical_repo = repo(physical, key);
            if b["applied"].as_object().is_none_or(|a| a.is_empty())
                && b["resolutions"].is_null()
                && transport::files_eq(physical_repo, r)
                && transport::files_eq(repo(local, key), r)
            {
                metrics::count("n_unchanged_repos", 1);
                continue;
            }
            let base = files_of(repo(physical, key));
            let before = |name: &str| {
                b["applied"]
                    .get(format!("{key}:{name}"))
                    .or_else(|| base.get(name).copied())
                    .unwrap_or(&Value::Null)
            };
            let mut updates = BTreeMap::new();
            for name in base
                .keys()
                .chain(cloud.keys())
                .copied()
                .collect::<BTreeSet<_>>()
            {
                let old = before(name);
                let right = cloud.get(name).copied().unwrap_or(&Value::Null);
                if !same(old, right) {
                    let mode = old["mode"].as_str().unwrap_or_else(|| s(&right["mode"]));
                    let actual = scan::observe(path(bound), name, mode, &mut self.objects)?;
                    updates.insert(name, actual);
                }
            }
            if !updates.is_empty() {
                self.pending_sequence_digest = None;
                self.pending_sequence_context = false;
                update(local, key, updates);
            }
            let current = files_of(repo(local, key));
            let groups = paths(&current, &cloud);
            for name in base
                .keys()
                .chain(current.keys())
                .chain(cloud.keys())
                .copied()
                .collect::<BTreeSet<_>>()
            {
                let old = before(name);
                let left = current.get(name).copied().unwrap_or(&Value::Null);
                let right = cloud.get(name).copied().unwrap_or(&Value::Null);
                let related = groups.get(name);
                if let Some(choice) = b["resolutions"].get(format!("{key}:{name}")) {
                    if same(&choice["local"], left) && same(&choice["cloud"], right) {
                        if choice["decision"] != "keep" && !same(left, right) {
                            changes.push(Change {
                                key: key.into(),
                                name: name.into(),
                                local: left.clone(),
                                cloud: right.clone(),
                            });
                        }
                        continue;
                    }
                }
                if related.is_none() {
                    if same(left, right) || same(old, right) {
                        continue;
                    }
                    if let Some(merged) =
                        projection::replay(path(bound), &mut self.objects, old, left, right)?
                    {
                        changes.push(Change {
                            key: key.into(),
                            name: name.into(),
                            local: left.clone(),
                            cloud: merged,
                        });
                        continue;
                    }
                }
                let mut issue = json!({"task_repository_id":key,"path":name,"expected_sha256":left["sha256"],"base":old,"local":left,"cloud":right,"reason":"BOTH_CHANGED"});
                if let Some(group) = related {
                    issue["reason"] = json!("PATH_STRUCTURE");
                    issue["related_paths"] = json!(group)
                }
                issues.push(issue);
            }
        }
        self.objects.flush()?;
        changes.sort_by_key(|x| (x.cloud.is_object(), std::cmp::Reverse(x.name.len())));
        Ok((issues, changes))
    }
    fn apply(
        &mut self,
        b: &mut Value,
        m: &Value,
        local: &mut Value,
        p: &Value,
        rows: &[Change],
    ) -> Result<()> {
        if !rows.is_empty() {
            self.pending_sequence_digest = None;
            self.pending_sequence_context = false;
        }
        let restore = b["resolutions"].is_object();
        let op = identifier(s(&p["operation_id"]))?;
        delivery::authorize(b, m, &p["permit"], "apply")?;
        // A branch advance can issue a new projection for the same snapshot.
        // Scope write replays to the signed delivery, not just the snapshot id.
        let key;
        let op = if arr(&p["permit"]["projections"]).is_empty() {
            op
        } else {
            key = sha(json!([op, p["permit"]["binding_id"], p["permit"]["version"]]).to_string());
            &key
        };
        b["writing"] = json!({"op":op,"rows":rows.iter().map(|r|json!([r.key,r.name,r.local,r.cloud])).collect::<Vec<_>>()});
        self.persist(b)?;
        let mut pending = rows;
        'groups: while !pending.is_empty() {
            let (group, tail) = pending.split_at(write::Batch::limit(pending));
            pending = tail;
            let batch = write::Batch::prepare(&self.objects, path(repo(b, &group[0].key)), group)?;
            let ctx = context(
                m,
                repo(b, &group[0].key),
                if restore { "restore" } else { "receive" },
            );
            // Drain all in-flight successes before publishing any error.
            let results = batch.install(group, &mut self.objects, b, op, &ctx)?;
            let mut failed = false;
            for (index, result) in results {
                let row = &group[index];
                if let Err(e) = result {
                    errors(b, e);
                    failed = true;
                } else {
                    b["applied"][format!("{}:{}", row.key, row.name)] = row.cloud.clone();
                }
            }
            if failed {
                break 'groups;
            }
        }
        b.as_object_mut().unwrap().remove("writing");
        self.persist(b)?;
        if arr(&b["errors"]).is_empty() {
            let _span = metrics::phase("verify_installed");
            let mut updates = BTreeMap::new();
            for row in rows {
                let actual = scan::observe(
                    path(repo(b, &row.key)),
                    &row.name,
                    s(&row.cloud["mode"]),
                    &mut self.objects,
                )?;
                if !same(&actual, &row.cloud) {
                    errors(
                        b,
                        anyhow!(
                            "LOCAL_FILE_CHANGED_DURING_DELIVERY: {}:{}",
                            row.key,
                            row.name
                        ),
                    )
                }
                updates
                    .entry(row.key.as_str())
                    .or_insert_with(BTreeMap::new)
                    .insert(row.name.as_str(), actual);
            }
            for (key, values) in updates {
                update(local, key, values);
            }
        }
        self.objects.flush()?;
        Ok(())
    }
    pub(super) fn reconcile(
        &mut self,
        b: &mut Value,
        p: &mut Value,
        initial: Option<Value>,
    ) -> Result<Value> {
        let target = std::mem::replace(&mut p["target"], Value::Null);
        let m = &target;
        let preview = p["preview"] == true;
        let writing = !preview || p["progressive"] == true;
        // Prepare read-only views while Git checks the live branch and
        // directory. Nothing is published unless both verifications succeed.
        let has_delivery_files = b["deliveries"].as_object().is_some_and(|rows| {
            rows.values().any(|entry| {
                entry["files"]
                    .as_object()
                    .is_some_and(|files| !files.is_empty())
            })
        });
        let materialize_baseline = || {
            if !has_delivery_files {
                return None;
            }
            let _t = metrics::phase("reconcile_baseline");
            projection::materialize_if_changed(&b["baseline"], &b["deliveries"])
        };
        let (staged, physical_owned) = if writing && b["stagedDelivery"].is_object() {
            metrics::parallel(
                || delivery::verify(b, m, &p["permit"]),
                || {
                    self.validate(b, m, &b["baseline"], writing.then_some(&p["permit"]))?;
                    Ok(materialize_baseline())
                },
            )?
        } else {
            let stage = if writing {
                delivery::verify(b, m, &p["permit"])?
            } else {
                None
            };
            self.validate(b, m, &b["baseline"], writing.then_some(&p["permit"]))?;
            (stage, materialize_baseline())
        };
        // Resolve the local observation before publishing the pending target:
        // the cached scan fingerprint still matches the pre-target binding.
        let _t_local = metrics::phase("reconcile_local");
        let mut local = match initial {
            Some(x) => x,
            None => match staged.as_ref().and_then(|v| v.get("local")).cloned() {
                Some(x) => x,
                None => self.take_scan(b)?,
            },
        };
        drop(_t_local);
        let _t_target = metrics::phase("reconcile_target");
        if !preview {
            identifier(s(&p["operation_id"]))?;
            if b["target"].is_object() && b["target"]["snapshot_id"] != m["snapshot_id"] {
                ensure!(
                    transport::equivalent(&b["target"], m),
                    "COLLABORATION_PENDING_TARGET_REQUIRED"
                );
                b["conflict_set_id"] = Value::Null
            }
            b["errors"] = json!([]);
        }
        drop(_t_target);
        let entries = staged
            .as_ref()
            .map(|v| &v["entries"])
            .unwrap_or(&Value::Null);
        for r in arr(&b["repositories"]) {
            ensure!(
                projection::head(r) == s(&r["base_commit_sha"]) || entries[rid(r)].is_object(),
                "当前任务已更新基线，正在等待新的独立交付版本"
            );
        }
        let entries_have_files = entries.as_object().is_some_and(|rows| {
            rows.values().any(|entry| {
                entry["files"]
                    .as_object()
                    .is_some_and(|files| !files.is_empty())
            })
        });
        let effective_owned = if entries_have_files {
            let _t = metrics::phase("reconcile_effective");
            projection::materialize_if_changed(m, entries)
        } else {
            None
        };
        let effective = effective_owned.as_ref().unwrap_or(m);
        let (issues, changes) = {
            let _span = metrics::phase("plan");
            let physical = physical_owned.as_ref().unwrap_or(&b["baseline"]);
            self.plan(b, effective, &mut local, physical)?
        };
        metrics::count("n_writes", changes.len() as u64);
        let install_timer = metrics::phase("install");
        let entries_present = entries.as_object().is_some_and(|v| !v.is_empty());
        let mut locks = BTreeMap::new();
        if issues.is_empty() && writing && !preview && entries_present {
            delivery::authorize(b, m, &p["permit"], "apply")?;
            let no_writes = changes.is_empty()
                && arr(&b["repositories"]).iter().all(|r| {
                    let entry = &entries[rid(r)];
                    entry["target"] == projection::head(r)
                        && entry["tree"] == r["owner_tree"]
                        && b["deliveries"][rid(r)]["files"] == entry["files"]
                });
            let advances = arr(&b["repositories"]).iter().any(|r| {
                let plan = &entries[rid(r)]["plan"];
                plan.is_object() && plan["from"] != plan["target"]
            });
            // A zero-write delivery on the current head with no branch advance
            // performs no index/ref mutation: the owner bytes are still read
            // and verified below, so no index.lock journal is needed.
            if !no_writes || advances {
                if b["target"].is_null() {
                    b["target"] = m.clone();
                }
                for r in arr(&b["repositories"]) {
                    let plan = &entries[rid(r)]["plan"];
                    if plan.is_object() {
                        locks.insert(rid(r).to_owned(), advance::lock(r, plan, &self.dir)?);
                    }
                }
                b["installing"] = entries.clone();
                self.persist(b)?;
            }
            if no_writes {
                for r in arr(&b["repositories"]) {
                    let key = rid(r);
                    // Local drafts remain local. Read task-owned files directly
                    // even if directory metadata and notifications agree.
                    if let Some(owner) = entries[key]["owner"].as_object() {
                        let checked = files_of(repo(&local, key));
                        for (name, file) in owner {
                            let mode = file["mode"].as_str().unwrap_or("100644");
                            let v = scan::observe(path(r), name, mode, &mut self.objects)?;
                            ensure!(
                                checked.get(name.as_str()).copied().unwrap_or(&Value::Null) == &v,
                                "本地文件在核对后发生变化，请重新接收 {name}"
                            );
                        }
                        metrics::count("n_verified", owner.len() as u64);
                    }
                }
                self.objects.flush()?;
                delivery::authorize(b, m, &p["permit"], "apply")?;
            }
        }
        if issues.is_empty() && !changes.is_empty() && writing {
            if !preview && b["target"].is_null() {
                b["target"] = m.clone();
            }
            self.apply(b, m, &mut local, p, &changes)?
        }
        if !locks.is_empty() {
            if arr(&b["errors"]).is_empty() {
                for r in b["repositories"].as_array_mut().unwrap() {
                    if let Some(lock) = locks.get(rid(r)) {
                        let plan = &entries[rid(r)]["plan"];
                        advance::install(r, plan, lock)?;
                        r["owner_tree"] = entries[rid(r)]["tree"].clone();
                        r["base_commit_sha"] = repo(m, rid(r))["base_commit_sha"].clone();
                    }
                }
            } else {
                b["installing"] = Value::Null;
            }
        }
        drop(install_timer);
        if preview {
            if writing {
                b.as_object_mut().unwrap().remove("stagedDelivery");
                self.persist(b)?
            }
            let mut status =
                self.status_with_preview(b, Some(local), false, transport_request(p), Some(m))?;
            status["preview_conflicts"] = json!(issues);
            return Ok(status);
        }
        let _t_final = metrics::phase("reconcile_final");
        if !issues.is_empty() && b["target"].is_null() {
            b["target"] = m.clone();
        }
        conflicts(b, issues);
        if arr(&b["conflicts"]).is_empty() && arr(&b["errors"]).is_empty() {
            if let Some(stage) = staged {
                b["installing"] = Value::Null;
                b["deliveries"] = stage["entries"].clone();
                b.as_object_mut().unwrap().remove("stagedDelivery");
            }
            b["resolutions"] = Value::Null;
            b["metadata"] = metadata(m);
            let reuse_ref = b[storage::REF_KEY]
                .as_str()
                .is_some_and(|value| !value.is_empty())
                && storage::baseline_files_eq(&b["baseline"], &target);
            b["baseline"] = target;
            if !reuse_ref {
                storage::set_baseline_ref(b)?;
            }
            b["target"] = Value::Null;
            b["applied"] = json!({});
        }
        self.persist(b)?;
        drop(_t_final);
        if !locks.is_empty() && arr(&b["conflicts"]).is_empty() && arr(&b["errors"]).is_empty() {
            self.index.after_advance(&self.dir, b);
        }
        self.status_for(b, Some(local), false, p)
    }
    pub(super) fn restore(&mut self, b: &mut Value, p: &Value) -> Result<Value> {
        identifier(s(&p["operation_id"]))?;
        ensure!(
            p["decision"].is_null() || matches!(s(&p["decision"]), "keep" | "accept"),
            "COLLABORATION_INVALID_DECISION"
        );
        ensure!(
            b["target"].is_object()
                && b["conflict_set_id"].is_string()
                && b["conflict_set_id"] == p["conflict_set_id"],
            "COLLABORATION_CONFLICT_CONFIRMATION_EXPIRED"
        );
        let target = b["target"].clone();
        let staged = delivery::verify(b, &target, &p["permit"])?;
        let selected = arr(&p["selected"]);
        ensure!(
            !selected.is_empty(),
            "COLLABORATION_SELECTED_FILES_REQUIRED"
        );
        let effective = projection::materialize(
            &target,
            staged
                .as_ref()
                .map(|stage| &stage["entries"])
                .unwrap_or(&Value::Null),
        );
        let mut resolutions = b["resolutions"].clone();
        let mut keys = BTreeSet::new();
        for row in selected {
            let r = repo(b, rid(row));
            scan::identity(r)?;
            let issue = arr(&b["conflicts"])
                .iter()
                .find(|v| {
                    rid(v) == rid(row)
                        && v["path"] == row["path"]
                        && v["expected_sha256"] == row["expected_sha256"]
                })
                .context("COLLABORATION_CONFLICT_CONFIRMATION_EXPIRED")?;
            ensure!(
                !(p["decision"] == "keep" && issue["reason"] == "PATH_STRUCTURE")
                    && arr(&issue["related_paths"]).iter().all(|name| selected
                        .iter()
                        .any(|v| rid(v) == rid(row) && v["path"] == *name)),
                "COLLABORATION_RELATED_PATHS_REQUIRED"
            );
            let name = s(&row["path"]);
            ensure!(
                keys.insert((rid(row), name)),
                "COLLABORATION_CONFLICT_CONFIRMATION_EXPIRED"
            );
            let next = files_of(repo(&effective, rid(row)))
                .get(name)
                .copied()
                .unwrap_or(&Value::Null);
            ensure!(
                same(next, &issue["cloud"]),
                "交付版本已更新，请重新核对差异"
            );
            let actual =
                scan::observe(path(r), name, s(&issue["local"]["mode"]), &mut self.objects)?;
            if !same(&actual, &issue["local"]) {
                errors(b, anyhow!("本地文件已再次保存，请刷新差异后重新确认"));
                self.persist(b)?;
                return self.status_for(b, None, false, p);
            }
            resolutions[format!("{}:{name}", rid(row))] =
                json!({"local":actual,"cloud":next,"decision":p["decision"]});
        }
        b["resolutions"] = resolutions;
        let mut request = p.clone();
        request["target"] = target;
        self.reconcile(b, &mut request, None)
    }
}
