//! The scheduler only collects from fresh control-plane references, fenced by epoch.
pub(super) use super::load::{pressure, should_yield};
use super::*;
const MIB: u64 = 1024 * 1024;
pub(super) fn interval() -> u64 {
    seconds("WORKSPACE_REPO_GC_INTERVAL_HOURS", 168)
}
pub(super) fn reserve() -> u64 {
    setting("WORKSPACE_REPO_GC_MIN_FREE_MIB", 1024).saturating_mul(MIB)
}
pub(super) fn collect(node: &Node, p: &Value) -> Result<Value> {
    let Some(urls) = p["bound_urls"].as_array() else {
        return Ok(Value::Null);
    };
    let lock = node.lock("collect");
    let _guard = acquire(node, &lock)?;
    let keys: BTreeSet<String> = urls
        .iter()
        .map(|v| v.as_str().map(repo_key).context("Invalid bound repository"))
        .collect::<Result<_>>()?;
    let previous = node.get("gc", "references")?.unwrap_or_default();
    let version = p["references_at"].as_u64().unwrap_or_else(workspaces::tick);
    if previous["version"].as_u64().is_some_and(|v| v >= version) {
        return Ok(Value::Null);
    }
    let pins = &p["repo_pins"];
    ensure!(pins.is_null() || pins.is_object(), "Invalid pin references");
    let epoch = if previous["keys"] == json!(keys) && previous["pins"] == *pins {
        previous["epoch"].clone()
    } else {
        json!(version)
    };
    node.put("gc","references",&json!({"keys":keys,"pins":pins,"assets":p["asset_refs"],"version":version,"epoch":epoch,"received":now()}))?;
    Ok(Value::Null)
}
pub(super) fn expired(node: &Node, path: &Path) -> Result<bool> {
    let age = node
        .get("trash", pathstr(path)?)?
        .and_then(|v| v.as_u64())
        .unwrap_or_else(|| modified(path));
    Ok(age > 0 && now().saturating_sub(age) > seconds("WORKSPACE_TRASH_TTL_HOURS", 168))
}
fn remove_trash(node: &Node, path: &Path) -> Result<bool> {
    if !expired(node, path)? {
        return Ok(false);
    }
    let lease = node.lock(&format!("trash:{}", pathstr(path)?));
    let _lease = lease.try_lock().ok_or_else(busy)?;
    let lock = node.lock("trash");
    let _guard = lock.try_lock().ok_or_else(busy)?;
    if !expired(node, path)? {
        return Ok(false);
    }
    let owned = absolute(path)?;
    if let Some((key, _)) = owned
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix("repo-"))
        .and_then(|n| n.split_once('-'))
    {
        if node
            .get("repos", key)?
            .is_some_and(|r| r["archiving"] == json!(owned))
        {
            return Ok(false);
        }
    }
    if let Some(id) = owned
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix("workspace-"))
    {
        node.delete("archives", id)?;
    }
    fs::remove_dir_all(&owned)?;
    node.delete("trash", pathstr(path)?)?;
    Ok(true)
}
pub(super) fn live(node: &Node, id: &str, state: &Value) -> bool {
    workspaces::protected(state)
        || uuid::Uuid::parse_str(id)
            .ok()
            .is_some_and(|id| node.relays.lock().contains_key(&id))
}
pub(super) fn purge(node: &Node) -> Result<Value> {
    let mut removed = 0;
    let mut kept = 0;
    for (id, state) in node.list("previews")? {
        checkpoint(node)?;
        if state["expires"].as_u64().unwrap_or_default() > now() {
            continue;
        }
        let lock = node.lock(&format!("relay:{id}"));
        if let Some(_guard) = lock.try_lock() {
            if !live(node, &id, &state) && workspaces::release(node, &id, true).unwrap_or(false) {
                removed += 1;
                continue;
            }
        }
        kept += 1;
    }
    for (id, timeout) in node.list("released_previews")? {
        if timeout.as_u64().is_some_and(|t| t <= now()) {
            let lock = node.lock(&format!("preview:{id}"));
            if let Some(_guard) = lock.try_lock() {
                if node.get("released_previews", &id)?.as_ref() == Some(&timeout) {
                    node.delete("released_previews", &id)?;
                }
            };
        }
    }
    let mut deleted = 0;
    let mut retained = 0;
    for item in fs::read_dir(child(&node.root, "trash")?)? {
        checkpoint(node)?;
        if let Ok(entry) = item {
            match remove_trash(node, &entry.path()) {
                Ok(true) => deleted += 1,
                Err(_) => retained += 1,
                Ok(false) => {}
            }
        } else {
            retained += 1
        }
    }
    if deleted + removed > 0 {
        node.put("metrics", "invalidate", &json!(workspaces::tick()))?;
    }
    Ok(
        json!({"previews":{"removed":removed,"retained":kept},"trash":{"removed":deleted,"retained":retained}}),
    )
}
fn assets(node: &Node, request: &Value) -> Result<()> {
    let Some(references) = request["assets"].as_array() else {
        return Ok(());
    };
    let prefix = format!("workspace-asset://{}/", node.id);
    let keep: BTreeSet<&str> = references
        .iter()
        .filter_map(|v| v.as_str()?.strip_prefix(&prefix))
        .collect();
    let root = child(&node.root, "assets")?;
    for file in walkdir::WalkDir::new(&root)
        .follow_links(false)
        .min_depth(4)
        .max_depth(4)
    {
        checkpoint(node)?;
        let Ok(item) = file else { continue };
        if !item.file_type().is_file() {
            continue;
        }
        let path = absolute(item.path())?;
        let relative = pathstr(path.strip_prefix(&root)?)?.replace('\\', "/");
        if keep.contains(relative.as_str()) || modified(&path) + 86400 > now() {
            continue;
        }
        let id = segment(relative.split('/').next().unwrap_or_default())?;
        let lock = node.lock(&format!("task:{id}"));
        let Some(_guard) = lock.try_lock() else {
            continue;
        };
        let collect = node.lock("collect");
        let _guard = acquire(node, &collect)?;
        if node
            .get("gc", "references")?
            .is_none_or(|v| v["version"] != request["version"])
        {
            break;
        }
        if modified(&path) + 86400 <= now() {
            fs::remove_file(absolute(&path)?)?;
        }
    }
    Ok(())
}
#[derive(Default)]
struct Packs {
    loose: u64,
    used: u64,
    packed: u64,
    cruft: u64,
    packs: Vec<(u64, PathBuf)>,
}
fn inventory(node: &Node, base: &Path) -> Result<Packs> {
    let mut info = Packs::default();
    let objects = child(base, "objects")?;
    for bucket in fs::read_dir(&objects)? {
        let bucket = bucket?;
        if bucket
            .file_name()
            .to_str()
            .is_some_and(|s| s.len() == 2 && s.bytes().all(|c| c.is_ascii_hexdigit()))
        {
            if should_yield() {
                return Err(busy());
            }
            checkpoint(node)?;
            for item in fs::read_dir(absolute(&bucket.path())?)? {
                let meta = item?.metadata()?;
                if meta.is_file() {
                    info.loose += 1;
                    info.used += meta.len()
                }
            }
        }
    }
    for file in fs::read_dir(child(&objects, "pack")?)? {
        let path = file?.path();
        if path.extension().is_none_or(|v| v != "pack") {
            continue;
        }
        let Some((kind, oid)) = path
            .file_stem()
            .and_then(|v| v.to_str())
            .and_then(|s| s.split_once('-'))
        else {
            continue;
        };
        if !matches!(kind, "pack" | "cold" | "loose") || !git::oid(oid) {
            continue;
        }
        let size = absolute(&path)?.metadata()?.len();
        info.packed += size;
        if path.with_extension("mtimes").exists() {
            info.cruft += size;
        } else if !path.with_extension("keep").exists() {
            info.packs.push((size, path));
        }
    }
    info.packs.sort();
    Ok(info)
}
fn light(node: &Node, base: &Path, info: &Packs, schedule: &mut Value) -> Result<()> {
    if bool_field(schedule, "redundant") {
        git(node, base, &["multi-pack-index", "verify"])?;
        git(node, base, &["multi-pack-index", "expire"])?;
        schedule["redundant"] = json!(false);
        return Ok(());
    }
    let mut total = 0;
    let mut batch = Vec::new();
    let budget = setting("WORKSPACE_REPO_GC_LIGHT_BATCH_MIB", 64).saturating_mul(MIB);
    let loose_limit = setting("WORKSPACE_REPO_GC_LIGHT_LOOSE_OBJECTS", 1000);
    let loose = info.loose > 0 && (info.loose >= loose_limit || info.used >= budget);
    for (size, path) in &info.packs {
        total += size;
        if total > budget {
            break;
        }
        batch.push(
            path.file_name()
                .and_then(|s| s.to_str())
                .context("Invalid pack")?,
        );
    }
    if batch.len() >= 2 && (!loose || !bool_field(schedule, "packed_loose")) {
        let manifest = batch.join("\n") + "\n";
        let packed = git_bytes(
            node,
            base,
            &[
                "pack-objects",
                "--threads=1",
                "--stdin-packs",
                "objects/pack/pack",
            ],
            manifest.as_bytes(),
            &[],
        )?;
        let oid = std::str::from_utf8(&packed)?.trim();
        ensure!(git::oid(oid), "Malformed consolidation output");
        git(
            node,
            base,
            &[
                "multi-pack-index",
                "write",
                "--no-bitmap",
                &format!("--preferred-pack=pack-{oid}.idx"),
            ],
        )?;
        schedule["redundant"] = json!(true);
        schedule["packed_loose"] = json!(true);
    } else if loose {
        let batch = loose_limit
            .min(budget.saturating_mul(info.loose) / info.used.max(1))
            .max(1);
        git(
            node,
            base,
            &[
                "-c",
                &format!("maintenance.loose-objects.batchSize={batch}"),
                "maintenance",
                "run",
                "--task=loose-objects",
            ],
        )?;
        schedule["packed_loose"] = json!(false);
    }
    Ok(())
}
fn archive(node: &Node, key: &str, base: &Path, request: &Value) -> Result<()> {
    let repo = node.repository(key);
    let _g = repo.maintenance.try_write().ok_or_else(busy)?;
    let scan = node.lock(&format!("scan-base:{}", pathstr(base)?));
    let _s = scan.try_lock().ok_or_else(busy)?;
    if !workspaces::dead(node, key, base)?
        || request["pins"][key]
            .as_array()
            .is_some_and(|a| !a.is_empty())
    {
        return Ok(());
    }
    if now().saturating_sub(modified(base)) < seconds("WORKSPACE_UNUSED_REPO_TTL_HOURS", 168) {
        return Ok(());
    }
    let trash = node.lock("trash");
    let _trash = trash.try_lock().ok_or_else(busy)?;
    for (_, v) in node.list("archives")? {
        if entries(&v["binding"])?.iter().any(|e| e.base == base) {
            return Ok(());
        }
    }
    let lock = node.lock("collect");
    let _guard = lock.try_lock().ok_or_else(busy)?;
    ensure!(
        node.get("gc", "references")?
            .is_some_and(|v| v["epoch"] == request["epoch"]),
        "Stale references"
    );
    let Some(mut route) = node.get("repos", key)? else {
        return Ok(());
    };
    if recovery::pending(&route) || !route["retired"].is_null() || route["current"] != json!(base) {
        return Ok(());
    }
    let target = scoped(
        node,
        "trash",
        &format!("repo-{key}-{}", uuid::Uuid::new_v4()),
    )?;
    node.put("trash", pathstr(&target)?, &json!(now()))?;
    route["archiving"] = json!(target);
    node.put("repos", key, &route)?;
    if let Err(e) = fs::rename(base, &target)
        .map_err(anyhow::Error::from)
        .and_then(|_| node.delete("repos", key))
    {
        recovery::finish(node, key, &mut route)?;
        return Err(e);
    }
    let templates = scoped(node, "templates", key)?;
    if templates.exists() {
        fs::remove_dir_all(templates)?;
    }
    node.delete("schedules", key)
}
fn maintain(
    node: &Node,
    key: &str,
    route: &Value,
    request: &Value,
    schedule: &mut Value,
) -> Result<()> {
    if recovery::pending(route) {
        return recovery::resume(node, key);
    }
    let base = absolute(Path::new(field(route, "current")?))?;
    ensure!(
        base.parent() == Some(node.root.join("repos").as_path()),
        "Invalid repository route"
    );
    if let Some(previous) = route["retired"].as_str() {
        let old = absolute(Path::new(previous))?;
        ensure!(
            old != base && old.parent() == base.parent(),
            "Invalid retired repository"
        );
        return load::limited(true, || rotation::drain(node, key, &old, &base, request));
    }
    if request["keys"]
        .as_array()
        .is_none_or(|keys| !keys.iter().any(|k| k == key))
    {
        return archive(node, key, &base, request);
    }
    if interval() == 0 {
        return Ok(());
    }
    let info = load::limited(false, || inventory(node, &base))?;
    let last = schedule["last_heavy_at"]
        .as_u64()
        .or_else(|| route["created_at"].as_u64())
        .unwrap_or(0);
    let heavy = now().saturating_sub(last) >= interval()
        || info.used >= setting("WORKSPACE_REPO_GC_HEAVY_LOOSE_MIB", 512).saturating_mul(MIB)
        || info.cruft >= setting("WORKSPACE_REPO_GC_HEAVY_CRUFT_MIB", 512).saturating_mul(MIB)
        || info.packs.len() >= setting("WORKSPACE_REPO_GC_HEAVY_PACKS", 64) as usize;
    if heavy && schedule["retry_heavy_at"].as_u64().unwrap_or(0) <= now() {
        schedule["retry_heavy_at"] = json!(now() + 300);
        ensure!(
            fs2::available_space(&base)?
                >= reserve()
                    .saturating_add(info.used)
                    .saturating_add(info.packed),
            "Insufficient GC space"
        );
        load::limited(true, || rotation::rotate(node, key, &base, request))?;
        schedule["last_heavy_at"] = json!(now());
        schedule["retry_heavy_at"] = Value::Null;
        schedule["redundant"] = json!(false);
        return Ok(());
    }
    let lock = node.repository(key);
    let _guard = lock.maintenance.try_write().ok_or_else(busy)?;
    load::limited(false, || light(node, &base, &info, schedule))
}
pub fn gc(node: &Node) -> Result<()> {
    let lock = node.lock("gc-run");
    let Some(_guard) = lock.try_lock() else {
        return Ok(());
    };
    checkpoint(node)?;
    if let Err(error) = crate::joint::maintenance::cycle(node) {
        eprintln!("workspace-phase joint_maintenance=deferred detail={error:#}");
    }
    let request = node.get("gc", "references")?.unwrap_or_default();
    let fresh = request["received"]
        .as_u64()
        .is_some_and(|t| t + 7200 >= now());
    let mut status = node.get("gc", "status")?.unwrap_or_else(|| json!({}));
    if status["next_cleanup"].as_u64().unwrap_or(0) <= now()
        || fresh && status["version"] != request["version"]
    {
        purge(node)?;
        if fresh {
            assets(node, &request)?;
            status["version"] = request["version"].clone();
        }
        status["last_cleanup_at"] = json!(now());
        status["next_cleanup"] =
            json!(now() + setting("WORKSPACE_MAINTENANCE_INTERVAL_SECONDS", 300));
    }
    status["deferred_reason"] = Value::Null;
    if !fresh || !request["pins"].is_object() {
        status["deferred_reason"] = json!("等待控制面更新仓库引用");
        return node.put("gc", "status", &status);
    }
    let schedules: BTreeMap<_, _> = node.list("schedules")?.into_iter().collect();
    let mut repos = node.list("repos")?;
    repos.sort_by_key(|(key, _)| {
        schedules
            .get(key)
            .and_then(|s| s["next_at"].as_u64())
            .unwrap_or_default()
    });
    if let Some((key, route)) = repos.first() {
        let mut schedule = schedules.get(key).cloned().unwrap_or_else(|| json!({}));
        if schedule["next_at"].as_u64().unwrap_or_default() <= now() {
            let result = maintain(node, key, route, &request, &mut schedule);
            let reason = result
                .err()
                .map(|_| "仓库繁忙、空间不足或超出维护预算，已推迟维护");
            schedule["deferred_reason"] = json!(reason);
            schedule["next_at"] =
                json!(now() + setting("WORKSPACE_REPO_GC_LIGHT_INTERVAL_SECONDS", 60));
            status["deferred_reason"] = json!(reason);
            if node.get("repos", key)?.is_some() {
                node.put("schedules", key, &schedule)?;
            }
        }
    }
    node.put("gc", "status", &status)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lightweight_maintenance_keeps_unpublished_blobs() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let node = Node::open(crate::Settings::testing(
            tmp.path().join("node"),
            "worktree",
        ))?;
        let key = sha("repository");
        let base = node.root.join("repos").join(format!("{key}.git"));
        fs::create_dir(&base)?;
        git(&node, &base, &["init", "--bare"])?;
        let mut objects = Vec::new();
        let mut initial = Vec::new();
        for data in [b"unpublished".as_slice(), b"held by local Git".as_slice()] {
            let id = String::from_utf8(git_bytes(
                &node,
                &base,
                &["hash-object", "-w", "--stdin"],
                data,
                &[],
            )?)?;
            let pack = String::from_utf8(git_bytes(
                &node,
                &base,
                &["pack-objects", "objects/pack/pack"],
                id.as_bytes(),
                &[],
            )?)?;
            initial.push(
                base.join("objects/pack")
                    .join(format!("pack-{}.pack", pack.trim())),
            );
            objects.push((id.trim().to_owned(), data));
        }
        git(&node, &base, &["prune-packed"])?;
        let mut schedule = json!({});
        let info = inventory(&node, &base)?;
        assert_eq!(info.packs.len(), 2);
        light(&node, &base, &info, &mut schedule)?;
        assert_eq!(schedule["redundant"], true);
        assert!(initial.iter().all(|p| p.exists()));
        light(&node, &base, &inventory(&node, &base)?, &mut schedule)?;
        assert!(initial.iter().all(|p| !p.exists()));
        for (id, data) in objects {
            assert_eq!(
                git_bytes(&node, &base, &["cat-file", "blob", &id], &[], &[])?,
                data
            );
        }
        Ok(())
    }
    #[test]
    fn only_old_unbound_repositories_can_be_retired() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let node = Node::open(crate::Settings::testing(
            tmp.path().join("node"),
            "worktree",
        ))?;
        let key = sha("repository");
        let base = node.root.join("repos").join(format!("{key}.git"));
        fs::create_dir(&base)?;
        git(&node, &base, &["init", "--bare"])?;
        node.put("repos", &key, &json!({"current":base}))?;
        collect(
            &node,
            &json!({"bound_urls":[],"repo_pins":{},"references_at":1}),
        )?;
        let request = node.get("gc", "references")?.unwrap();
        archive(&node, &key, &base, &request)?;
        assert!(base.exists());
        let stamp = UNIX_EPOCH + Duration::from_secs(100);
        #[cfg(windows)]
        let dir = {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_FLAG_BACKUP_SEMANTICS, FILE_WRITE_ATTRIBUTES,
            };
            fs::OpenOptions::new()
                .write(true)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .access_mode(FILE_WRITE_ATTRIBUTES)
                .open(&base)?
        };
        #[cfg(not(windows))]
        let dir = fs::File::open(&base)?;
        dir.set_modified(stamp)?;
        drop(dir);
        let lease = node.lock(&format!("scan-base:{}", pathstr(&base)?));
        {
            let _guard = lease.lock();
            assert!(archive(&node, &key, &base, &request).is_err());
        }
        assert!(base.exists());
        archive(&node, &key, &base, &request)?;
        assert!(!base.exists() && node.get("repos", &key)?.is_none());
        Ok(())
    }
}
