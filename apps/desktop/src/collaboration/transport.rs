use super::*;
pub fn same(a: &Value, b: &Value) -> bool {
    if a.is_null() || b.is_null() {
        a == b
    } else {
        a["content_sha256"] == b["content_sha256"] && a["mode"] == b["mode"]
    }
}
/// Exact ordered equivalence of two manifest file arrays, walked in sorted
/// field order without repeated map lookups on every object.
pub(super) fn files_eq(a: &Value, b: &Value) -> bool {
    fn scalar_eq(x: &Value, y: &Value) -> bool {
        match (x, y) {
            (Value::String(left), Value::String(right)) => left == right,
            (Value::Number(left), Value::Number(right)) => {
                if let (Some(l), Some(r)) = (left.as_u64(), right.as_u64()) {
                    l == r
                } else {
                    left == right
                }
            }
            (Value::Bool(left), Value::Bool(right)) => left == right,
            (Value::Null, Value::Null) => true,
            _ => x == y,
        }
    }
    fn object_eq(x: &Value, y: &Value) -> bool {
        match (x.as_object(), y.as_object()) {
            (Some(left), Some(right)) => {
                if left.len() != right.len() {
                    return false;
                }
                let mut li = left.iter();
                let mut ri = right.iter();
                loop {
                    match (li.next(), ri.next()) {
                        (None, None) => return true,
                        (Some((lk, lv)), Some((rk, rv))) => {
                            if lk.as_str() != rk.as_str() || !scalar_eq(lv, rv) {
                                return false;
                            }
                        }
                        _ => return false,
                    }
                }
            }
            _ => x == y,
        }
    }
    let (left, right) = (arr(&a["files"]), arr(&b["files"]));
    left.len() == right.len() && left.iter().zip(right).all(|(x, y)| object_eq(x, y))
}
pub(super) fn without(v: &Value, keys: &[&str]) -> Value {
    let Some(fields) = v.as_object() else {
        return v.clone();
    };
    Value::Object(
        fields
            .iter()
            .filter(|(key, _)| !keys.contains(&key.as_str()))
            .map(|(key, x)| (key.clone(), x.clone()))
            .collect(),
    )
}
// Projection bodies, pending write journals and index recovery plans are
// native-only. The UI needs the identity of each installed delivery.
pub fn status_fields(b: &Value) -> Value {
    let mut v = without(
        b,
        &["stagedDelivery", "installing", "writing", "deliveries"],
    );
    if let Some(entries) = b["deliveries"].as_object() {
        v["deliveries"] = Value::Object(
            entries
                .iter()
                .map(|(k, e)| (k.clone(), without(e, &["owner", "files", "parent", "plan"])))
                .collect(),
        );
    }
    v
}
pub fn metadata(v: &Value) -> Value {
    without(v, &["repositories"])
}
pub fn expand(base: &Value, v: Value) -> Result<Value> {
    if v["delta"].is_null() {
        return Ok(v);
    }
    expand_patch(base, v, false)
}

pub(super) fn expand_patch(base: &Value, mut v: Value, signed_delivery: bool) -> Result<Value> {
    let prior = &v["delta"]["base_repository_set_digest"];
    let advance = signed_delivery
        && prior.is_string()
        && prior == &base["repository_set_digest"]
        && v["repository_set_digest"].is_string()
        && prior != &v["repository_set_digest"];
    ensure!(
        base.is_object()
            && base["snapshot_id"] == v["delta"]["base_snapshot_id"]
            && base["task_id"] == v["task_id"]
            && (advance
                || (prior.is_null()
                    && base["repository_set_digest"] == v["repository_set_digest"]))
            && arr(&base["repositories"]).len() == arr(&v["repositories"]).len(),
        "COLLABORATION_DELTA_BASE_MISMATCH"
    );
    let mut ids = BTreeSet::new();
    for r in v["repositories"]
        .as_array_mut()
        .context("COLLABORATION_DELTA_BASE_MISMATCH")?
    {
        let old = repo(base, rid(r));
        ensure!(
            !old.is_null()
                && ids.insert(rid(r).to_owned())
                && REPO_FIELDS
                    .iter()
                    .all(|k| (advance && *k == "base_commit_sha") || old[k] == r[k]),
            "COLLABORATION_DELTA_REPOSITORY_MISMATCH"
        );
        if r["deleted"].as_array().is_some_and(Vec::is_empty)
            && r["files"].as_array().is_some_and(Vec::is_empty)
        {
            r["files"] = old["files"].clone();
            r.as_object_mut().unwrap().remove("deleted");
            continue;
        }
        let mut data = files_of(old);
        let mut touched = BTreeSet::new();
        for f in arr(&r["deleted"]) {
            ensure!(
                touched.insert(s(f)) && data.remove(s(f)).is_some(),
                "COLLABORATION_DELTA_PATH_MISMATCH"
            )
        }
        for f in arr(&r["files"]) {
            let name = s(&f["path"]);
            ensure!(touched.insert(name), "COLLABORATION_DELTA_PATH_MISMATCH");
            data.insert(name, f);
        }
        let files = json!(data.values().collect::<Vec<_>>());
        r["files"] = files;
        r.as_object_mut().unwrap().remove("deleted");
    }
    v.as_object_mut().unwrap().remove("delta");
    Ok(v)
}
pub fn delta(base: &Value, v: &Value) -> Value {
    if base["task_id"] != v["task_id"]
        || base["repository_set_digest"] != v["repository_set_digest"]
    {
        return v.clone();
    }
    let mut out = metadata(v);
    out["delta"] = json!({"base_snapshot_id":base["snapshot_id"]});
    let mut repos = vec![];
    for r in arr(&v["repositories"]) {
        let prior = repo(base, rid(r));
        let mut item = without(r, &["files"]);
        if files_eq(prior, r) {
            item["files"] = json!([]);
            item["deleted"] = json!([]);
            repos.push(item);
            continue;
        }
        let prev = files_of(prior);
        let current = files_of(r);
        item["files"] = json!(current
            .iter()
            .filter(|(k, f)| !same(prev.get(*k).copied().unwrap_or(&Value::Null), f))
            .map(|(_, v)| v)
            .collect::<Vec<_>>());
        item["deleted"] = json!(prev
            .keys()
            .filter(|k| !current.contains_key(**k))
            .collect::<Vec<_>>());
        repos.push(item)
    }
    out["repositories"] = json!(repos);
    out
}
pub fn status(cache: &mut HashMap<String, Value>, p: &Value, status: &mut Value) {
    if !status["state"].is_string() {
        return;
    }
    let task = s(&status["task_id"]).to_owned();
    let previous = cache
        .get(&task)
        .filter(|v| v["transport"]["token"] == p["status_token"]);
    let token = id();
    let mut wire = json!({"token":token,"bases":{}});
    let mut current = vec![];
    let keys = ["baseline", "manifest", "target", "received", "preview"];
    let mut out = without(status, &keys);
    {
        let _t = metrics::phase("transport_delta_loop");
        let active: Vec<&'static str> = keys
            .iter()
            .copied()
            .filter(|k| !status[*k].is_null())
            .collect();
        let computed: Vec<(&'static str, Value, Option<&'static str>, bool)> = if active.len() > 1 {
            let status_ref: &Value = status;
            let previous_ref = previous;
            std::thread::scope(|scope| {
                let jobs: Vec<_> = active
                    .iter()
                    .map(|&k| {
                        scope.spawn(move || {
                            if let Some(prev) = previous_ref {
                                let key = if prev[k].is_object() { k } else { "baseline" };
                                if prev[key].is_object() {
                                    (k, delta(&prev[key], &status_ref[k]), Some(key), false)
                                } else {
                                    (k, status_ref[k].clone(), None, false)
                                }
                            } else if k != "baseline" && status_ref["baseline"].is_object() {
                                (
                                    k,
                                    delta(&status_ref["baseline"], &status_ref[k]),
                                    None,
                                    true,
                                )
                            } else {
                                (k, status_ref[k].clone(), None, false)
                            }
                        })
                    })
                    .collect();
                jobs.into_iter()
                    .map(|job| job.join().expect("delta comparison worker"))
                    .collect()
            })
        } else {
            active
                .iter()
                .map(|&k| {
                    if let Some(prev) = previous {
                        let key = if prev[k].is_object() { k } else { "baseline" };
                        if prev[key].is_object() {
                            (k, delta(&prev[key], &status[k]), Some(key), false)
                        } else {
                            (k, status[k].clone(), None, false)
                        }
                    } else if k != "baseline" && status["baseline"].is_object() {
                        (k, delta(&status["baseline"], &status[k]), None, true)
                    } else {
                        (k, status[k].clone(), None, false)
                    }
                })
                .collect()
        };
        for (k, value, base, is_current) in computed {
            out[k] = value;
            if let Some(base) = base {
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
        wire["base_token"] = p["status_token"].clone()
    } else {
        wire["current_baseline"] = json!(current)
    }
    out["transport"] = wire;
    status["transport"] = json!({"token":token});
    let _t = metrics::phase("transport_cache");
    let previous = cache.insert(task, std::mem::replace(status, out));
    drop(previous);
}
pub fn changes(base: &Value, local: &Value) -> Vec<Value> {
    let mut out = vec![];
    for r in arr(&local["repositories"]) {
        let base_repo = repo(base, rid(r));
        if files_eq(base_repo, r) {
            continue;
        }
        let a = files_of(base_repo);
        let b = files_of(r);
        for name in a.keys().chain(b.keys()).copied().collect::<BTreeSet<_>>() {
            let left = a.get(name).copied().unwrap_or(&Value::Null);
            let right = b.get(name).copied().unwrap_or(&Value::Null);
            if !same(left, right) {
                out.push(json!({"task_repository_id":rid(r),"path":name,"base":left,"local":right}))
            }
        }
    }
    out
}
pub fn received(b: &Value) -> Value {
    let mut base = b["baseline"].clone();
    if let Some(applied) = b["applied"].as_object().filter(|x| !x.is_empty()) {
        if let Some(repos) = base["repositories"].as_array_mut() {
            for r in repos {
                let prefix = format!("{}:", rid(r));
                let mut files = files_of(r);
                for (key, v) in applied {
                    if let Some(k) = key.strip_prefix(&prefix) {
                        if v.is_null() {
                            files.remove(k);
                        } else {
                            files.insert(k, v);
                        }
                    }
                }
                let data = json!(files.values().collect::<Vec<_>>());
                r["files"] = data;
            }
        }
    }
    base
}
pub fn equivalent(a: &Value, b: &Value) -> bool {
    fn sorted(mut m: Value) -> Value {
        m["snapshot_id"] = Value::Null;
        if let Some(repos) = m["repositories"].as_array_mut() {
            repos.sort_by(|a, b| rid(a).cmp(rid(b)));
            for r in repos {
                if let Some(files) = r["files"].as_array_mut() {
                    files.sort_by(|a, b| s(&a["path"]).cmp(s(&b["path"])))
                }
            }
        }
        m
    }
    sorted(a.clone()) == sorted(b.clone())
}
