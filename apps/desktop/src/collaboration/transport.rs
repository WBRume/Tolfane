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
fn status_fields_with(b: &Value, excluded: &[&str]) -> Value {
    let mut keys = vec!["stagedDelivery", "installing", "writing", "deliveries"];
    keys.extend_from_slice(excluded);
    let mut v = without(b, &keys);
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
// Projection bodies, pending write journals and index recovery plans are
// native-only. The UI needs the identity of each installed delivery.
pub fn status_fields(b: &Value) -> Value {
    status_fields_with(b, &[])
}
/// Lightweight status fields for delta transport: large manifest views are
/// encoded from references instead of being cloned into a throwaway Value.
pub fn status_fields_delta(b: &Value) -> Value {
    status_fields_with(
        b,
        &["baseline", "manifest", "target", "received", "preview"],
    )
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
const STATUS_FIELDS: [&str; 5] = ["baseline", "manifest", "target", "received", "preview"];

#[derive(Clone, Debug)]
struct FileRecord {
    path: String,
    content_sha256: String,
    mode: String,
}
/// Path-sorted content/mode view plus the original manifest order. The delta
/// wire only needs path sets and (content_sha256, mode) per path; sha256 and
/// size never affect whether a file is emitted as changed.
#[derive(Clone, Debug, Default)]
struct RepoBase {
    id: String,
    sorted: Vec<FileRecord>,
    order: Vec<u32>,
}
impl RepoBase {
    fn build(r: &Value) -> Option<Self> {
        let id = r.get("task_repository_id")?.as_str()?.to_owned();
        let mut records = Vec::new();
        for f in arr(&r["files"]) {
            records.push(FileRecord {
                path: f.get("path")?.as_str()?.to_owned(),
                content_sha256: f.get("content_sha256")?.as_str()?.to_owned(),
                mode: f.get("mode")?.as_str()?.to_owned(),
            });
        }
        let mut indices: Vec<u32> = (0..records.len() as u32).collect();
        indices.sort_unstable_by(|&a, &b| records[a as usize].path.cmp(&records[b as usize].path));
        for pair in indices.windows(2) {
            if records[pair[0] as usize].path == records[pair[1] as usize].path {
                return None;
            }
        }
        let mut slots: Vec<Option<FileRecord>> = records.into_iter().map(Some).collect();
        let mut sorted = Vec::with_capacity(slots.len());
        let mut order = vec![0u32; slots.len()];
        for (sorted_index, original) in indices.into_iter().enumerate() {
            order[original as usize] = sorted_index as u32;
            sorted.push(slots[original as usize].take()?);
        }
        Some(Self { id, sorted, order })
    }
    fn equivalent(&self, files: &[Value]) -> bool {
        if files.len() != self.sorted.len() {
            return false;
        }
        if files
            .iter()
            .enumerate()
            .all(|(index, f)| file_matches(&self.sorted[self.order[index] as usize], f, true))
        {
            return true;
        }
        if self
            .sorted
            .iter()
            .zip(files)
            .all(|(record, f)| file_matches(record, f, true))
        {
            return true;
        }
        let mut seen = vec![false; self.sorted.len()];
        for f in files {
            let path = s(&f["path"]);
            let Ok(index) = self
                .sorted
                .binary_search_by(|record| record.path.as_str().cmp(path))
            else {
                return false;
            };
            if seen[index] || !file_matches(&self.sorted[index], f, true) {
                return false;
            }
            seen[index] = true;
        }
        true
    }
}
fn file_matches(record: &FileRecord, f: &Value, check_path: bool) -> bool {
    let Some(fields) = f.as_object() else {
        return false;
    };
    let (mut path, mut content, mut mode) = (None, None, None);
    for (key, value) in fields {
        match key.as_str() {
            "path" => path = value.as_str(),
            "content_sha256" => content = value.as_str(),
            "mode" => mode = value.as_str(),
            _ => {}
        }
    }
    content == Some(record.content_sha256.as_str())
        && mode == Some(record.mode.as_str())
        && (!check_path || path == Some(record.path.as_str()))
}
/// Compact immutable delta base. It stores only what `delta()` reads from the
/// previous manifest: identity fields for mismatch detection and each path's
/// content/mode for change filtering. Full file objects are never retained.
#[derive(Clone, Debug, Default)]
struct ManifestBase {
    fallback: bool,
    task_id: Value,
    repository_set_digest: Value,
    snapshot_id: Value,
    repos: Vec<RepoBase>,
}
impl ManifestBase {
    fn build(v: &Value) -> Self {
        let mut base = Self {
            fallback: false,
            task_id: v.get("task_id").cloned().unwrap_or(Value::Null),
            repository_set_digest: v
                .get("repository_set_digest")
                .cloned()
                .unwrap_or(Value::Null),
            snapshot_id: v.get("snapshot_id").cloned().unwrap_or(Value::Null),
            repos: Vec::new(),
        };
        if !v.is_object() {
            base.fallback = true;
            return base;
        }
        let mut ids = BTreeSet::new();
        for r in arr(&v["repositories"]) {
            let Some(repo) = RepoBase::build(r) else {
                base.fallback = true;
                return base;
            };
            if !ids.insert(repo.id.clone()) {
                base.fallback = true;
                return base;
            }
            base.repos.push(repo);
        }
        base
    }
    fn with_metadata(mut self, v: &Value) -> Self {
        self.fallback = false;
        self.task_id = v.get("task_id").cloned().unwrap_or(Value::Null);
        self.repository_set_digest = v
            .get("repository_set_digest")
            .cloned()
            .unwrap_or(Value::Null);
        self.snapshot_id = v.get("snapshot_id").cloned().unwrap_or(Value::Null);
        self
    }
    fn reuse_from(old: Self, v: &Value) -> Option<Self> {
        if old.fallback || !v.is_object() {
            return None;
        }
        let repos = arr(&v["repositories"]);
        if repos.len() != old.repos.len() {
            return None;
        }
        for (r, base) in repos.iter().zip(old.repos.iter()) {
            if r.get("task_repository_id").and_then(Value::as_str) != Some(base.id.as_str())
                || !base.equivalent(arr(&r["files"]))
            {
                return None;
            }
        }
        Some(old.with_metadata(v))
    }
}
type FieldsArray = [Option<ManifestBase>; 5];
pub struct CacheEntry {
    token: String,
    fields: FieldsArray,
}
pub struct StatusCurrent<'a> {
    values: [Option<&'a Value>; 5],
    present: [bool; 5],
}
impl<'a> StatusCurrent<'a> {
    pub fn new(
        b: &'a Value,
        manifest: Option<&'a Value>,
        received: Option<&'a Value>,
        preview: Option<&'a Value>,
    ) -> Self {
        let mut values: [Option<&'a Value>; 5] = [None; 5];
        let mut present = [false; 5];
        for (index, value) in [
            b.get("baseline"),
            manifest,
            b.get("target"),
            received,
            preview,
        ]
        .into_iter()
        .enumerate()
        {
            if let Some(value) = value {
                present[index] = true;
                if !value.is_null() {
                    values[index] = Some(value);
                }
            }
        }
        Self { values, present }
    }
}
fn same_record(previous: Option<&FileRecord>, f: &Value) -> bool {
    match previous {
        Some(previous) => file_matches(previous, f, false),
        None => f.is_null(),
    }
}
fn delta_from(base: &ManifestBase, v: &Value) -> (Value, bool) {
    let current_repos = arr(&v["repositories"]);
    let task_id = v.get("task_id").cloned().unwrap_or(Value::Null);
    let digest = v
        .get("repository_set_digest")
        .cloned()
        .unwrap_or(Value::Null);
    if base.fallback || base.task_id != task_id || base.repository_set_digest != digest {
        return (v.clone(), false);
    }
    let mut exact = current_repos.len() == base.repos.len();
    let mut out = metadata(v);
    out["delta"] = json!({"base_snapshot_id": base.snapshot_id.clone()});
    let mut repos = vec![];
    for (index, r) in current_repos.iter().enumerate() {
        let id = rid(r);
        let prior = base.repos.iter().find(|repo| repo.id == id);
        let current_files = arr(&r["files"]);
        let equivalent = prior.is_some_and(|repo| repo.equivalent(current_files));
        if !equivalent || base.repos.get(index).is_none_or(|repo| repo.id != id) {
            exact = false;
        }
        let mut item = without(r, &["files"]);
        if equivalent {
            item["files"] = json!([]);
            item["deleted"] = json!([]);
        } else {
            let lookup = |name: &str| -> Option<&FileRecord> {
                prior.and_then(|repo| {
                    repo.sorted
                        .binary_search_by(|record| record.path.as_str().cmp(name))
                        .ok()
                        .map(|index| &repo.sorted[index])
                })
            };
            let current: BTreeMap<&str, &Value> =
                current_files.iter().map(|f| (s(&f["path"]), f)).collect();
            item["files"] = json!(current
                .iter()
                .filter(|(name, f)| !same_record(lookup(name), f))
                .map(|(_, f)| *f)
                .collect::<Vec<_>>());
            item["deleted"] = json!(prior
                .map(|repo| {
                    repo.sorted
                        .iter()
                        .filter(|record| !current.contains_key(record.path.as_str()))
                        .map(|record| record.path.as_str())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default());
        }
        repos.push(item);
    }
    out["repositories"] = json!(repos);
    (out, exact)
}
struct EncodedItem {
    k: usize,
    value: Value,
    base: Option<usize>,
    exact: bool,
    current: bool,
}
fn encode_field(k: usize, current: &StatusCurrent, previous: Option<&CacheEntry>) -> EncodedItem {
    let value = current.values[k].expect("active status field");
    if let Some(entry) = previous {
        let base_index = if entry.fields[k].is_some() {
            Some(k)
        } else if entry.fields[0].is_some() {
            Some(0)
        } else {
            None
        };
        if let Some(index) = base_index {
            let base = entry.fields[index].as_ref().expect("checked field");
            let (encoded, is_exact) = delta_from(base, value);
            return EncodedItem {
                k,
                value: encoded,
                base: Some(index),
                exact: is_exact && index == k,
                current: false,
            };
        }
        return EncodedItem {
            k,
            value: value.clone(),
            base: None,
            exact: false,
            current: false,
        };
    }
    if k != 0 && current.values[0].is_some_and(Value::is_object) {
        return EncodedItem {
            k,
            value: delta(current.values[0].expect("checked baseline"), value),
            base: None,
            exact: false,
            current: true,
        };
    }
    EncodedItem {
        k,
        value: value.clone(),
        base: None,
        exact: false,
        current: false,
    }
}
/// Encode the light status view and update the bounded per-task token base.
/// Only compact content/mode views survive between commands; the previous
/// full status Value is never cloned into or dropped from the cache.
pub fn encode_status(
    cache: &mut HashMap<String, CacheEntry>,
    request: &Value,
    mut out: Value,
    current: &StatusCurrent,
) -> Value {
    if let Some(fields) = out.as_object_mut() {
        for name in STATUS_FIELDS {
            fields.remove(name);
        }
    }
    let task = s(&out["task_id"]).to_owned();
    let mut old = cache.remove(&task);
    let token_match = old.as_ref().is_some_and(|entry| {
        request["status_token"].as_str() == Some(entry.token.as_str())
            && request["status_token"].is_string()
    });
    let token = id();
    let mut wire = json!({"token": token.clone(), "bases": {}});
    let mut current_baseline = vec![];
    let mut exact = [false; 5];
    {
        let _t = metrics::phase("transport_delta_loop");
        let previous = if token_match { old.as_ref() } else { None };
        let active: Vec<usize> = (0..5).filter(|&k| current.values[k].is_some()).collect();
        let items: Vec<EncodedItem> = if active.len() > 1 {
            std::thread::scope(|scope| {
                let jobs: Vec<_> = active
                    .iter()
                    .map(|&k| scope.spawn(move || encode_field(k, current, previous)))
                    .collect();
                jobs.into_iter()
                    .map(|job| job.join().expect("delta comparison worker"))
                    .collect()
            })
        } else {
            active
                .iter()
                .map(|&k| encode_field(k, current, previous))
                .collect()
        };
        for item in items {
            let name = STATUS_FIELDS[item.k];
            out[name] = item.value;
            if let Some(base) = item.base {
                wire["bases"][name] = json!(STATUS_FIELDS[base]);
                exact[item.k] = item.exact;
            }
            if item.current {
                current_baseline.push(name);
            }
        }
        for k in 0..5 {
            if current.values[k].is_none() && current.present[k] {
                out[STATUS_FIELDS[k]] = Value::Null;
            }
        }
    }
    if token_match {
        wire["base_token"] = request["status_token"].clone();
    } else {
        wire["current_baseline"] = json!(current_baseline);
    }
    out["transport"] = wire;
    let _t = metrics::phase("transport_cache");
    let mut old_fields = old.take().map(|entry| entry.fields);
    let mut fields: FieldsArray = std::array::from_fn(|_| None);
    for k in 0..5 {
        let Some(value) = current.values[k] else {
            continue;
        };
        if !value.is_object() {
            continue;
        }
        let old_slot = old_fields.as_mut().and_then(|slots| slots[k].take());
        let reused = if token_match && exact[k] {
            old_slot
        } else {
            old_slot.and_then(|base| ManifestBase::reuse_from(base, value))
        };
        fields[k] = Some(match reused {
            Some(base) => base.with_metadata(value),
            None => ManifestBase::build(value),
        });
    }
    cache.insert(task, CacheEntry { token, fields });
    drop(old_fields);
    out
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
