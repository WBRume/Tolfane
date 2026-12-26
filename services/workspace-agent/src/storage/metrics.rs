//! A single bounded background pass measures owned data. Shared checkouts count as items only.
use super::*;

#[cfg(unix)]
fn inodes(path: &Path) -> Result<Option<(u64, u64, u64)>> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    let mut stats = std::mem::MaybeUninit::uninit();
    // SAFETY: path is NUL terminated. statvfs initialized stats only when it returned zero.
    let v = unsafe {
        if libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        stats.assume_init()
    };
    #[allow(clippy::unnecessary_cast)]
    Ok((v.f_files > 0).then_some((
        v.f_files as u64,
        v.f_files.saturating_sub(v.f_ffree) as u64,
        v.f_favail as u64,
    )))
}
fn capacity(node: &Node) -> Result<Value> {
    let total = fs2::total_space(&node.root)?;
    let free = fs2::available_space(&node.root)?;
    let used = total.saturating_sub(fs2::free_space(&node.root)?);
    let percent = 100. * used as f64 / (used + free).max(1) as f64;
    #[cfg(unix)]
    let inode = inodes(&node.root)?;
    #[cfg(not(unix))]
    let inode: Option<(u64, u64, u64)> = None;
    let pressure =
        percent.max(inode.map_or(0., |(total, used, _)| 100. * used as f64 / total as f64));
    let reserve = gc::reserve();
    let status = if pressure >= 90. || free < reserve {
        "critical"
    } else if pressure >= 80. || free <= reserve.saturating_mul(2) {
        "warning"
    } else {
        "healthy"
    };
    Ok(
        json!({"total_bytes":total,"used_bytes":used,"free_bytes":free,"used_percent":(percent*10.).round()/10.,
  "gc_min_free_bytes":reserve,"inodes_total":inode.map(|v|v.0),"inodes_used":inode.map(|v|v.1),"inodes_free":inode.map(|v|v.2),"status":status}),
    )
}
#[derive(Default, Serialize)]
struct Usage {
    bytes: u64,
    file_count: u64,
    item_count: u64,
    complete: bool,
    scanned_at: u64,
}
fn scan(node: &Node, stamp: u64) -> Result<Value> {
    let deadline = Instant::now() + Duration::from_secs(12);
    let specs = [
        ("repos", "repos", 1),
        ("assets", "assets", 1),
        ("snapshots_undo", "snapshots", 2),
        ("snapshots_updates", "snapshots/repository-updates", 1),
        ("snapshots_collaboration", "snapshots/collaboration", 1),
        ("trash", "trash", 0),
        ("previews", "previews", 0),
        ("transfers", "transfers", 0),
        ("objects", "objects", 1),
        ("cold", "cold", 1),
    ];
    let mut namespaces = json!({});
    let mut tasks: BTreeMap<String, Value> = BTreeMap::new();
    let mut repos: BTreeMap<String, u64> = BTreeMap::new();
    let mut complete = true;
    for (index, (label, name, depth)) in specs.iter().enumerate() {
        let stop = Instant::now()
            + deadline.saturating_duration_since(Instant::now()) / (specs.len() - index) as u32;
        let mut usage = Usage {
            complete: true,
            scanned_at: stamp / 1_000_000_000,
            ..Default::default()
        };
        let path = child(&node.root, name)?;
        if path.is_dir() {
            #[cfg(unix)]
            let mut seen = BTreeSet::new();
            let mut walk = walkdir::WalkDir::new(&path)
                .follow_links(false)
                .min_depth(1)
                .same_file_system(true)
                .into_iter();
            while let Some(entry) = walk.next() {
                checkpoint(node)?;
                if Instant::now() >= stop {
                    usage.complete = false;
                    break;
                }
                let Ok(file) = entry else {
                    usage.complete = false;
                    continue;
                };
                let Ok(meta) = file.path().symlink_metadata() else {
                    usage.complete = false;
                    continue;
                };
                let skip = *label == "snapshots_undo"
                    && file.depth() == 1
                    && matches!(
                        file.file_name().to_str(),
                        Some("collaboration" | "repository-updates")
                    );
                if link(&meta) || skip {
                    if file.file_type().is_dir() {
                        walk.skip_current_dir();
                    }
                    continue;
                }
                if file.depth() == 1 {
                    usage.item_count += 1;
                }
                if !meta.is_file() {
                    continue;
                }
                usage.file_count += 1;
                #[cfg(unix)]
                let bytes = {
                    use std::os::unix::fs::MetadataExt;
                    if meta.nlink() > 1 && !seen.insert((meta.dev(), meta.ino())) {
                        continue;
                    }
                    meta.blocks() * 512
                };
                #[cfg(not(unix))]
                let bytes = meta.len();
                usage.bytes += bytes;
                if *depth == 0 || file.depth() <= *depth {
                    continue;
                }
                let rel = file.path().strip_prefix(&path)?;
                let Some(id) = rel
                    .components()
                    .nth(depth - 1)
                    .and_then(|v| v.as_os_str().to_str())
                else {
                    continue;
                };
                if *label == "repos" {
                    *repos.entry(id.to_owned()).or_default() += bytes;
                    continue;
                }
                let id = id.strip_suffix("_store").unwrap_or(id);
                let row=tasks.entry(id.into()).or_insert_with(||json!({"task_id":id,"bytes":0,"assets":0,"snapshots_undo":0,"snapshots_updates":0,"snapshots_collaboration":0}));
                let field = if matches!(*label, "objects" | "cold") {
                    "snapshots_undo"
                } else {
                    label
                };
                for column in ["bytes", field] {
                    row[column] = json!(row[column].as_u64().unwrap_or_default() + bytes);
                }
            }
        }
        complete &= usage.complete;
        namespaces[*label] = json!(usage);
    }
    let mut top: Vec<Value> = tasks.into_values().collect();
    top.sort_by_key(|v| std::cmp::Reverse(v["bytes"].as_u64()));
    top.truncate(20);
    Ok(
        json!({"complete":complete,"stamp":stamp,"scanned_at":stamp/1_000_000_000,"namespaces":namespaces,"repo_bytes":repos,"top_tasks":top}),
    )
}
fn measurement(node: &Node, refresh: bool) -> Result<(Value, Value)> {
    let lock = node.lock("metrics");
    let _guard = acquire(node, &lock)?;
    let mut state = node.get("metrics", "usage")?.unwrap_or_else(|| json!({}));
    let sample = state["sample"].clone();
    let invalid = node
        .get("metrics", "invalidate")?
        .and_then(|v| v.as_u64())
        .unwrap_or_default();
    let stale = sample["scanned_at"].as_u64().unwrap_or_default() + 300 < now()
        || sample["stamp"].as_u64().unwrap_or_default() < invalid;
    let attempt = state["attempted_at"].as_u64().unwrap_or_default();
    let mut active = bool_field(&state, "scanning") && attempt + 24 > now();
    if !active && attempt + 60 <= now() && (stale || refresh) {
        let stamp = workspaces::tick();
        state["attempted_at"] = json!(now());
        state["scanning"] = json!(true);
        node.put("metrics", "usage", &state)?;
        let mut worker = node.clone();
        worker.job = None;
        std::thread::Builder::new()
            .name("volume-usage".into())
            .spawn(move || {
                let mut next = state;
                let report = scan(&worker, stamp);
                let complete = report.as_ref().is_ok_and(|v| bool_field(v, "complete"));
                if let Ok(data) = report {
                    if complete || !bool_field(&next["sample"], "complete") {
                        next["sample"] = data;
                    }
                }
                next["last_attempt_complete"] = json!(complete);
                next["scanning"] = json!(false);
                let lock = worker.lock("metrics");
                let _guard = lock.lock();
                let _ = worker.put("metrics", "usage", &next);
            })?;
        active = true;
    }
    let status = if active {
        "scanning"
    } else if sample.is_null() {
        "unavailable"
    } else if !bool_field(&sample, "complete") {
        "partial"
    } else if stale {
        "stale"
    } else {
        "ready"
    };
    let state = node.get("metrics", "usage")?.unwrap_or_default();
    let usage = json!({"status":status,"scanned_at":sample["scanned_at"],"last_attempt_complete":state["last_attempt_complete"],"retry_after_seconds":(state["attempted_at"].as_u64().unwrap_or_default()+60).saturating_sub(now()),"basis":if cfg!(unix){"allocated"}else{"apparent"}});
    Ok((usage, sample))
}
pub(super) fn stats(node: &Node, refresh: bool) -> Result<Value> {
    let (usage, mut sample) = measurement(node, refresh)?;
    let mut counts = json!({"total":0,"hot":0,"cold":0,"provisioning":0,"cooling_or_waking":0});
    let mut hot = Vec::new();
    let mut retries = Vec::new();
    let mut refs: BTreeMap<String, [usize; 2]> = BTreeMap::new();
    let mut tasks = BTreeMap::new();
    for (id, v) in node.list("tasks")? {
        let phase = field(&v, "cold_phase")?;
        let category = match phase {
            "COLD" => "cold",
            "WAKING" | "COOLING" => "cooling_or_waking",
            "PROVISIONING" => "provisioning",
            _ => "hot",
        };
        for c in ["total", category] {
            counts[c] = json!(counts[c].as_u64().unwrap_or(0) + 1);
        }
        for e in entries(&v)? {
            refs.entry(e.key).or_default()[usize::from(phase == "COLD")] += 1;
        }
        let mut row = json!({"task_id":id,"cold_phase":phase,"last_active_at":v["last_active_at"]});
        if phase == "HOT" {
            hot.push(row.clone());
        }
        tasks.insert(id, row.clone());
        if v["retry_count"].as_u64().unwrap_or(0) > 0 {
            row["retry_count"] = v["retry_count"].clone();
            row["next_retry_at"] = v["next_retry_at"].clone();
            retries.push(row);
        }
    }
    counts["retry_failed_count"] = json!(retries.len());
    hot.sort_by_key(|v| v["last_active_at"].as_u64());
    hot.truncate(30);
    retries.sort_by_key(|v| v["next_retry_at"].as_u64());
    let mut top = sample["top_tasks"].as_array().cloned().unwrap_or_default();
    for row in &mut top {
        if let Some(task) = tasks.get(field(row, "task_id")?) {
            row["cold_phase"] = task["cold_phase"].clone();
            row["last_active_at"] = task["last_active_at"].clone();
        }
    }
    let mut repos = Vec::new();
    let mut ready = 0;
    for (key, route) in node.list("repos")? {
        let pool = scoped(node, "templates", &key)?;
        let mut templates = 0;
        if pool.is_dir() {
            for dir in fs::read_dir(pool)?.flatten() {
                if dir.file_name().to_str().is_some_and(git::oid)
                    && child(&dir.path(), ".ready").is_ok_and(|p| p.is_file())
                {
                    templates += 1;
                }
            }
        }
        ready += templates;
        let name = |k: &str| {
            route[k]
                .as_str()
                .and_then(|s| Path::new(s).file_name()?.to_str())
        };
        let current = name("current");
        let retired = name("retired");
        let mut bytes = None;
        for dir in [current, retired].into_iter().flatten() {
            if let Some(b) = sample["repo_bytes"][dir].as_u64() {
                *bytes.get_or_insert(0) += b;
            }
        }
        let refs = refs.get(&key).copied().unwrap_or_default();
        let s = node.get("schedules", &key)?.unwrap_or_default();
        repos.push(json!({"repo_key":key,"current_dir":current,"retired_dir":retired,"bytes":bytes,"template_count":templates,"template_limit":node.template_limit,"active_task_refs":refs[0],"cold_task_refs":refs[1],"last_heavy_at":s["last_heavy_at"],"next_at":s["next_at"],"retry_heavy_at":s["retry_heavy_at"],"deferred_reason":s["deferred_reason"]}));
    }
    let ns = &mut sample["namespaces"];
    let dirs = fs::read_dir(child(&node.root, "tasks")?)?
        .flatten()
        .filter(|v| v.file_type().is_ok_and(|t| t.is_dir()))
        .count();
    ns["tasks"] = json!({"item_count":dirs,"shared_reflink":xfs(node)});
    ns["templates"] = json!({"item_count":ready,"shared_reflink":xfs(node)});
    let mut expired = 0;
    let mut active = 0;
    let mut protected = 0;
    for (id, state) in node.list("previews")? {
        if state["expires"].as_u64().unwrap_or_default() > now() {
            active += 1
        } else {
            expired += 1;
            if gc::live(node, &id, &state) {
                protected += 1;
            }
        }
    }
    let previews = json!({"active":active,"expired":expired,"protected":protected,"bytes":ns["previews"]["bytes"]});
    let mut count = 0;
    let mut old = 0;
    for item in fs::read_dir(child(&node.root, "trash")?)?.flatten() {
        if item.file_type().is_ok_and(|v| v.is_dir()) {
            count += 1;
            if gc::expired(node, &item.path())? {
                old += 1
            }
        }
    }
    let trash = json!({"items":count,"expired":old,"bytes":ns["trash"]["bytes"]});
    let status = node.get("gc", "status")?.unwrap_or_default();
    let gc = json!({"enabled":gc::interval()>0,"last_references_at":node.get("gc","references")?.unwrap_or_default()["received"],"last_cleanup_at":status["last_cleanup_at"],"deferred_reason":status["deferred_reason"]});
    let mut report = json!({"tasks":counts,"capacity":capacity(node)?,"gc":gc,"namespaces":ns,"usage":usage,"hot_tasks":hot,"hibernate_retries":retries,"top_tasks":top,"previews":previews,"trash":trash,"repositories":repos});
    for (key, v) in node.identity().as_object().context("Invalid identity")? {
        report[key] = v.clone();
    }
    Ok(report)
}
