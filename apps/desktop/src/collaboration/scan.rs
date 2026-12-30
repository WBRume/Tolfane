mod checkout;
#[cfg(test)]
pub(super) use checkpoint::Checkpoint;
mod checkpoint;
mod usn;
use super::{
    gix_ops,
    metadata::{inventory, Stamp},
    objects::{file, Objects},
    *,
};
use crate::git::raw;
use notify::{RecursiveMode, Watcher};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use tauri::Manager;
pub fn private(name: &str) -> bool {
    static TEMP: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"-sync-(barrier-[a-z0-9-]+|[a-f0-9-]{36}-(old|new)(\.[a-f0-9-]{36}\.tmp)?)$",
        )
        .unwrap()
    });
    let n = name.to_lowercase();
    n == ".git"
        || n == METADATA_DIR
        || n.starts_with(".workspace-write-")
        || n.starts_with('.')
            && (n.ends_with("-sync") || n.ends_with("-collaboration") || TEMP.is_match(&n))
}
pub fn env(name: &str) -> bool {
    name.split('/')
        .any(|p| p == ".env" || p.starts_with(".env."))
}
pub fn safe(name: &str) -> Result<&str> {
    static DEVICE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)^(con|prn|aux|nul|com[1-9]|lpt[1-9])(\.|$)").unwrap()
    });
    ensure!(
        name.len() <= 2048
            && !name.contains(['\\', '<', '>', ':', '"', '|', '?', '*'])
            && !name.chars().any(|c| c.is_ascii_control())
            && !name.split('/').any(|p| p.is_empty()
                || p.ends_with(['.', ' '])
                || private(p)
                || DEVICE.is_match(p)),
        "INVALID_COLLABORATION_PATH"
    );
    workspace_core::version_tree::validate_canonical_path(name)
        .map_err(|error| anyhow!("INVALID_COLLABORATION_PATH: {error}"))?;
    Ok(name)
}
pub fn identity(r: &Value) -> Result<()> {
    verified_head(r).map(drop)
}
pub fn verified_head(r: &Value) -> Result<String> {
    verified_tree(r).map(|(head, _)| head)
}
fn verified_tree(r: &Value) -> Result<(String, String)> {
    let root = path(r);
    absolute(root)?;
    // Read HEAD, its tree, the symbolic branch and both Git directories
    // in-process with gix: this runs on every scan and identity check.
    let info = gix_ops::head_info(root)?;
    let head = &info.identity.head_oid;
    let branch = info.identity.head_branch().unwrap_or("HEAD");
    let committed = head != projection::head(r)
        && r["owner_tree"].is_string()
        && info.head_tree == r["owner_tree"]
        && gix_ops::is_ancestor(root, projection::head(r), head).unwrap_or(false);
    if head != projection::head(r) && branch == r["task_branch"] && !committed {
        bail!("COLLABORATION_LOCAL_HISTORY_CHANGED")
    }
    ensure!(
        (head == projection::head(r) || committed)
            && branch == r["task_branch"]
            && info.identity.common_git_dir == Path::new(s(&r["common_git_dir"]))
            && (r["directory_mode"] != "MAPPED"
                || info.identity.git_dir == Path::new(s(&r["git_dir"]))),
        "COLLABORATION_REPOSITORY_IDENTITY_CHANGED"
    );
    Ok((head.clone(), info.head_tree))
}

fn git_links(root: &Path, tree: &str) -> Result<BTreeSet<String>> {
    let mut links = BTreeSet::new();
    for name in gix_ops::tree_links(root, tree)? {
        if name.split('/').any(private) {
            continue;
        }
        links.insert(safe(&name)?.to_owned());
    }
    Ok(links)
}
pub fn tracked(root: &Path, clean: bool) -> Result<Modes> {
    let tree = gix_ops::head_tree_oid(root)?;
    let (list, links) = metrics::parallel(
        || index_files(root, clean, false),
        || git_links(root, &tree),
    )?;
    verify_links(root, &list, &links)?;
    Ok(list)
}

fn index_files(root: &Path, clean: bool, include_others: bool) -> Result<Modes> {
    // The index is read directly through gix (no `git ls-files --stage`).
    // Only untracked discovery still runs the native CLI because complete
    // `.gitignore`/exclude semantics are the single native Git boundary.
    let snapshot = gix_ops::read_index(root)?;
    ensure!(!snapshot.has_conflicts, "COLLABORATION_INDEX_CONFLICT");
    ensure!(
        !snapshot.skip_worktree,
        "COLLABORATION_COMMIT_CHECKOUT_REQUIRED"
    );
    if clean {
        ensure!(
            !snapshot.assume_valid && !snapshot.intent_to_add,
            "COLLABORATION_COMMIT_CHECKOUT_REQUIRED"
        );
    }
    let mut index: Modes = BTreeMap::new();
    for (name, (mode, oid)) in snapshot.entries {
        if name.split('/').any(private) {
            continue;
        }
        ensure!(
            matches!(mode.as_str(), "100644" | "100755" | "120000"),
            "COLLABORATION_LINK_OR_SUBMODULE_UNSUPPORTED"
        );
        index.insert(safe(&name)?.into(), (mode, oid));
    }
    if include_others {
        let data = raw(
            root,
            &["ls-files", "--others", "--exclude-standard", "-z"],
            &[],
            None,
        )?;
        for name in std::str::from_utf8(&data)?.split_terminator('\0') {
            if name.is_empty() || name.split('/').any(private) || env(name) {
                continue;
            }
            index
                .entry(safe(name)?.into())
                .or_insert(("100644".into(), String::new()));
        }
    }
    Ok(index)
}
fn verify_links(root: &Path, index: &Modes, links: &BTreeSet<String>) -> Result<()> {
    if !links.is_empty() || index.values().any(|(m, _)| m == "120000") {
        ensure!(
            gix_ops::config_bool(root, "core.symlinks").ok().flatten() == Some(false),
            "COLLABORATION_LINK_OR_SUBMODULE_UNSUPPORTED"
        );
        for (name, (mode, _)) in index {
            ensure!(
                (mode == "120000") == links.contains(name.as_str()),
                "COLLABORATION_PLACEHOLDER_TYPE_CHANGED"
            )
        }
        for name in links {
            let f = child(root, safe(name)?)?;
            if f.exists() {
                ensure!(f.is_file(), "COLLABORATION_LINK_OR_SUBMODULE_UNSUPPORTED");
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    ensure!(
                        f.metadata()?.nlink() == 1,
                        "COLLABORATION_LINK_OR_SUBMODULE_UNSUPPORTED"
                    )
                }
                #[cfg(windows)]
                {
                    use std::os::windows::io::AsRawHandle;
                    use windows_sys::Win32::Storage::FileSystem::*;
                    let handle = fs::File::open(f)?;
                    let mut info = BY_HANDLE_FILE_INFORMATION::default();
                    ensure!(
                        unsafe { GetFileInformationByHandle(handle.as_raw_handle(), &mut info) }
                            != 0
                            && info.nNumberOfLinks == 1,
                        "COLLABORATION_LINK_OR_SUBMODULE_UNSUPPORTED"
                    )
                }
            }
        }
    }
    Ok(())
}
pub fn observe(root: &Path, name: &str, mode: &str, objects: &mut Objects) -> Result<Value> {
    let (v, data) = sample(root, name, mode)?;
    if !v.is_null() {
        objects.put(&v, data)?;
    }
    Ok(v)
}
pub fn sample(root: &Path, name: &str, mode: &str) -> Result<(Value, Vec<u8>)> {
    safe(name)?;
    let path = match child(root, name) {
        Ok(path) => path,
        Err(e)
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|x| x.kind() == std::io::ErrorKind::NotADirectory) =>
        {
            return Ok((Value::Null, vec![]))
        }
        Err(e) => return Err(e),
    };
    sample_path(&path, name, mode)
}
fn observe_path(path: &Path, name: &str, mode: &str, objects: &mut Objects) -> Result<Value> {
    let (v, data) = sample_path(path, name, mode)?;
    if !v.is_null() {
        objects.put(&v, data)?;
    }
    Ok(v)
}
fn sample_path(path: &Path, name: &str, mode: &str) -> Result<(Value, Vec<u8>)> {
    if !path.is_file() {
        return Ok((Value::Null, vec![]));
    }
    let mut open = fs::OpenOptions::new();
    open.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        open.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.custom_flags(libc::O_NOFOLLOW);
    }
    let mut f = open.open(path)?;
    let before = f.metadata()?;
    ensure!(
        before.is_file() && !link(&before),
        "COLLABORATION_SYMLINK_UNSUPPORTED"
    );
    ensure!(
        before.len() <= 64 * 1024 * 1024,
        "COLLABORATION_FILE_TOO_LARGE"
    );
    let mut data = vec![];
    f.read_to_end(&mut data)?;
    let after = path.symlink_metadata()?;
    ensure!(
        !link(&after)
            && before.len() == data.len() as u64
            && before.modified()? == after.modified()?
            && after.len() == before.len(),
        "LOCAL_FILE_CHANGING: {name}"
    );
    let mode = if mode.is_empty() { "100644" } else { mode };
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        if mode == "120000" {
            mode
        } else if after.permissions().mode() & 0o111 != 0 {
            "100755"
        } else {
            "100644"
        }
    };
    let v = file(name, mode, &data)?;
    Ok((v, data))
}
#[derive(Default)]
pub(super) struct Cache {
    stamps: BTreeMap<String, Stamp>,
    files: BTreeMap<String, Value>,
    ready: bool,
    sealed: bool,
}
#[derive(Default)]
pub struct Index {
    cache: HashMap<String, Cache>,
    links: HashMap<String, (String, BTreeSet<String>)>,
    watch: HashMap<String, notify::RecommendedWatcher>,
    dirty: Arc<Mutex<HashMap<String, BTreeSet<String>>>>,
    epochs: HashMap<String, u64>,
    epoch_seq: u64,
    usn: HashMap<String, usn::Tracker>,
    pub metrics: Vec<Value>,
    pub app: Option<tauri::AppHandle>,
}
impl Index {
    #[cfg(test)]
    pub(super) fn test_events(&self, key: &str, names: &[&str]) {
        let mut dirty = self.dirty.lock();
        let rows = dirty.entry(key.to_owned()).or_default();
        rows.extend(names.iter().map(|name| (*name).to_owned()));
    }

    pub fn close(&mut self, t: &str, retain: bool) {
        let prefix = format!("{t}:");
        self.links.retain(|k, _| !k.starts_with(&prefix));
        self.watch.retain(|k, _| !k.starts_with(&prefix));
        self.dirty.lock().retain(|k, _| !k.starts_with(&prefix));
        self.epochs.retain(|k, _| !k.starts_with(&prefix));
        self.usn.retain(|k, _| !k.starts_with(&prefix));
        if !retain {
            self.cache.retain(|k, _| !k.starts_with(&prefix))
        }
    }

    /// Monotonic epoch of the last completed scan for a repository cache key.
    pub fn scan_epoch(&self, key: &str) -> u64 {
        self.epochs.get(key).copied().unwrap_or(0)
    }

    pub fn scan_cached(&self, key: &str) -> bool {
        self.cache.get(key).is_some_and(|c| c.ready)
    }

    /// Verify that the cached scan still describes the live physical state
    /// using only metadata: repository HEAD unchanged and every cached path
    /// has an identical NTFS/stat stamp. Never re-reads file contents.
    pub fn scan_fresh(&self, key: &str, epoch: u64, head: &str, root: &Path) -> Result<bool> {
        if epoch == 0 || self.scan_epoch(key) != epoch {
            return Ok(false);
        }
        let Some(cache) = self.cache.get(key).filter(|c| c.ready) else {
            return Ok(false);
        };
        if gix_ops::head_oid(root)? != head {
            return Ok(false);
        }
        Ok(inventory(root, cache.stamps.keys())? == cache.stamps)
    }

    /// Freshness of stage-time observations for reconcile: only the stamps
    /// of paths captured by the scan are compared, so a changed, deleted or
    /// replaced file is detected without re-reading any content. New untracked
    /// files are left to the live write guards and the next scan.
    pub fn cache_stamps_match(&self, key: &str, root: &Path) -> Result<bool> {
        let Some(cache) = self.cache.get(key).filter(|c| c.ready) else {
            return Ok(false);
        };
        Ok(inventory(root, cache.stamps.keys())? == cache.stamps)
    }
    fn watch(&mut self, t: &str, key: &str, root: &Path) {
        if self.watch.contains_key(key) {
            return;
        }
        let app = self.app.clone();
        let task = t.to_owned();
        let dirty = self.dirty.clone();
        let k = key.to_owned();
        let dir = root.to_owned();
        let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            let mut changes = dirty.lock();
            let rows = changes.entry(k.clone()).or_default();
            let mut hit = false;
            if let Ok(e) = event {
                if e.need_rescan() {
                    rows.insert("*".into());
                    hit = true;
                } else if e.kind.is_access() {
                    return;
                }
                for path in e.paths {
                    let Ok(rel) = path.strip_prefix(&dir) else {
                        continue;
                    };
                    let name = rel.to_string_lossy().replace('\\', "/");
                    if name.split('/').any(private) {
                        let control = name.to_ascii_lowercase();
                        if !matches!(
                            control.as_str(),
                            ".git/index"
                                | ".git/head"
                                | ".git/config"
                                | ".git/config.worktree"
                                | ".git/info/attributes"
                        ) {
                            continue;
                        }
                        rows.insert(control);
                    } else {
                        rows.insert(name);
                    }
                    hit = true
                }
            } else {
                rows.insert("*".into());
                hit = true
            }
            drop(changes);
            if hit {
                if let Some(app) = &app {
                    for (k, w) in app.webview_windows() {
                        if k == "main" || k.starts_with("workspace-") {
                            emit(&w, "collaboration:changed", json!({"task_id":task}))
                        }
                    }
                }
            }
        });
        if let Ok(mut w) = watcher {
            if w.watch(root, RecursiveMode::Recursive).is_ok() {
                self.watch.insert(key.into(), w);
            }
        }
    }
    pub fn scan(
        &mut self,
        b: &Value,
        objects: &mut Objects,
        clean: bool,
        force: bool,
    ) -> Result<Value> {
        let _span = metrics::phase("scan");
        self.metrics.clear();
        let mut total = 0;
        let mut m = if b["target"].is_object() {
            transport::metadata(&b["target"])
        } else if b["baseline"].is_object() {
            transport::metadata(&b["baseline"])
        } else {
            b["metadata"].clone()
        };
        let mut repos = vec![];
        let t = s(&b["task_id"]);
        for r in arr(&b["repositories"]) {
            let started = Instant::now();
            let root = path(r);
            let key = format!("{t}:{}:{}", rid(r), root.display());
            self.watch(t, &key, root);
            let mut dirty = self.dirty.lock().remove(&key).unwrap_or_default();
            let mut tracker = self
                .usn
                .remove(&key)
                .unwrap_or_else(|| usn::Tracker::new(objects.directory(), t, r));
            let index = self.cache.entry(key.clone()).or_default();
            // A tree ID fixes all placeholder types. Only the paths are cached:
            // HEAD, index, ignore rules, link count and NTFS stamps stay live.
            let entry = self.links.entry(key.clone()).or_default();
            let (_, (list, stamps)) = metrics::parallel(
                || {
                    let (_, tree) = verified_tree(r)?;
                    if entry.0 != tree {
                        let links = git_links(root, &tree)?;
                        *entry = (tree, links);
                    }
                    Ok(())
                },
                || collect_paths(root, clean, index),
            )?;
            verify_links(root, &list, &entry.1)?;
            metrics::count("n_files", list.len() as u64);
            // Evidence classification. USN only contributes extra dirty
            // hints (or forces a full content verification when incomplete);
            // every scan still enumerates paths and verifies stamps below.
            let evidence = if clean {
                usn::Evidence::FullRescan("checkout".into())
            } else {
                tracker.observe(root)
            };
            let evidence_label = match &evidence {
                usn::Evidence::Usn(_) => "usn",
                usn::Evidence::Notify(_) => "notify",
                usn::Evidence::FullRescan(_) => "full_rescan",
            };
            let mut full_hint = false;
            let mut dir_hints: Vec<String> = Vec::new();
            match evidence {
                usn::Evidence::Usn(delta) => {
                    metrics::count("n_evidence_usn", 1);
                    metrics::count("n_usn_changed_paths", delta.changed_paths.len() as u64);
                    for path in &delta.changed_paths {
                        if let Some(dir) = path.strip_suffix('/') {
                            dir_hints.push(format!("{dir}/"));
                        } else {
                            dirty.insert(path.clone());
                        }
                    }
                }
                usn::Evidence::Notify(reason) => {
                    metrics::count("n_evidence_notify", 1);
                    if matches!(tracker.availability(), usn::UsnAvailability::Unavailable(_)) {
                        metrics::count("n_usn_unavailable", 1);
                    }
                    if reason == "access_denied" {
                        metrics::count("n_usn_access_denied", 1);
                    }
                }
                usn::Evidence::FullRescan(reason) => {
                    metrics::count("n_evidence_full_rescan", 1);
                    full_hint = true;
                    match reason.as_str() {
                        "journal_id_changed" | "volume_changed" | "root_changed" => {
                            metrics::count("n_usn_journal_reset", 1)
                        }
                        "journal_truncated" => metrics::count("n_usn_truncated", 1),
                        _ => {}
                    }
                }
            }
            let content_timer = metrics::phase("content");
            let mut files = BTreeMap::new();
            let mut new = 0;
            let mut bytes = 0;
            let mut count = 0;
            let old = files_of(repo(&b["baseline"], rid(r)));
            let mut hit = false;
            let mut checkpoint = checkpoint::Checkpoint::new(objects.directory(), t, r);
            let mut restored = 0usize;
            let mut needs_save = false;
            if clean {
                // Pin metadata before reading contents. An edit during hashing
                // must not become the expected stamp of the clean checkout.
                ensure!(
                    stamps.len() == list.len(),
                    "SNAPSHOT_FILE_CHANGED_DURING_CAPTURE"
                );
                // Verification reads the checkout while the importer reads
                // immutable Git objects. Both must succeed before publication.
                let (_, (entries, n, size, cached)) = metrics::parallel(
                    || {
                        let _span = metrics::phase("verify_checkout");
                        verify_clean(root, &list)
                    },
                    || {
                        let _span = metrics::phase("git_import");
                        commit(root, &list, objects)
                    },
                )?;
                files = entries;
                new = n;
                bytes = size;
                count = list.len();
                hit = cached;
            } else {
                let full = force || dirty.contains("*") || full_hint;
                if !full && !index.ready {
                    if let Some(c) = &mut checkpoint {
                        c.load()
                    }
                }
                let projection = &b["deliveries"][rid(r)]["files"];
                #[cfg(windows)]
                let mut reader = metadata::Directories::new(root)?;
                for (name, stamp) in &stamps {
                    let changed = dirty.contains(name)
                        || dir_hints
                            .iter()
                            .any(|prefix| name.starts_with(prefix.as_str()));
                    let mode = &list[name].0;
                    let prev = b["applied"]
                        .get(format!("{}:{name}", rid(r)))
                        .or_else(|| old.get(name.as_str()).copied());
                    if let Some(prev) = prev.filter(|v| v.is_object()) {
                        ensure!(
                            (mode == "120000") == (prev["mode"] == "120000"),
                            "COLLABORATION_PLACEHOLDER_TYPE_CHANGED"
                        )
                    }
                    let mode = if cfg!(windows) {
                        prev.and_then(|v| v["mode"].as_str()).unwrap_or(mode)
                    } else {
                        mode
                    };
                    let expected = projection
                        .get(name)
                        .or_else(|| old.get(name.as_str()).copied())
                        .unwrap_or(&Value::Null);
                    let value = if !full
                        && !changed
                        && stamp.reliable()
                        && index.stamps.get(name) == Some(stamp)
                        && index.files.get(name).is_some_and(|v| v["mode"] == mode)
                    {
                        index.files[name].clone()
                    } else if !index.ready
                        && !full
                        && !changed
                        && checkpoint
                            .as_ref()
                            .is_some_and(|c| c.matches(stamp, mode, expected))
                    {
                        restored += 1;
                        expected.clone()
                    } else {
                        count += 1;
                        #[cfg(windows)]
                        let v = {
                            let parent = name.rsplit_once('/').map(|x| x.0).unwrap_or("");
                            ensure!(
                                reader.enter(parent)?.is_some(),
                                "SNAPSHOT_FILE_CHANGED_DURING_CAPTURE"
                            );
                            observe_path(&root.join(name), name, mode, objects)?
                        };
                        #[cfg(not(windows))]
                        let v = observe(root, name, mode, objects)?;
                        needs_save |= mode != "120000" && stamp.reliable() && v == *expected;
                        ensure!(!v.is_null(), "SNAPSHOT_FILE_CHANGED_DURING_CAPTURE");
                        new += 1;
                        bytes += stamp.size;
                        v
                    };
                    files.insert(name.clone(), value);
                }
            }
            drop(content_timer);
            metrics::count("n_restored", restored as u64);
            metrics::count("n_read", count as u64);
            metrics::count("n_bytes", bytes);
            total += files
                .values()
                .map(|v| v["size"].as_u64().unwrap_or(0))
                .sum::<u64>();
            ensure!(
                b["large_manifest"] == true || total <= 512 * 1024 * 1024,
                "COLLABORATION_SNAPSHOT_LIMIT"
            );
            let kind = if clean {
                "git-commit"
            } else if force {
                "git-forced"
            } else if restored != 0 {
                "restored"
            } else if !index.ready {
                "git"
            } else if count == 0 && files == index.files {
                "cached"
            } else {
                "git-delta"
            };
            self.metrics.push(json!({"task_repository_id":rid(r),"kind":kind,"evidence":evidence_label,"full_inventory":if clean{!hit}else{!index.ready||force||full_hint},"paths_checked":count,"restored":restored,"files_read":new,"bytes_read":bytes,"new_blobs":new,"new_blob_bytes":bytes,"files_reused":files.len().saturating_sub(new),"cas_bytes_read":0,"elapsed_ms":started.elapsed().as_millis(),"forced_content_checks":u8::from(force)}));
            let mut snapshot = json!({});
            snapshot["files"] = Value::Array(files.values().cloned().collect());
            for key in REPO_FIELDS {
                snapshot[key] = r[key].clone()
            }
            repos.push(snapshot);
            *index = Cache {
                files,
                stamps,
                ready: true,
                sealed: clean,
            };
            if !clean && (needs_save || count == list.len() && count > 0) {
                if let Some(cp) = checkpoint {
                    let _span = metrics::phase("checkpoint");
                    cp.save(index)
                }
            }
            tracker.persist();
            self.usn.insert(key.clone(), tracker);
            self.epoch_seq += 1;
            let epoch = self.epoch_seq;
            self.epochs.insert(key.clone(), epoch);
        }
        objects.flush()?;
        m["repositories"] = Value::Array(repos);
        m["source"] = json!(if clean { "INITIAL" } else { "HUMAN_HANDOFF" });
        Ok(m)
    }
}
type Modes = BTreeMap<String, (String, String)>;
type Commit = (BTreeMap<String, Value>, usize, u64, bool);
fn collect_paths(
    root: &Path,
    clean: bool,
    cache: &Cache,
) -> Result<(Modes, BTreeMap<String, Stamp>)> {
    let names = || {
        let _timer = metrics::phase("git_list");
        let list = index_files(root, clean, !clean)?;
        let mut folded = BTreeSet::new();
        for name in list.keys() {
            ensure!(
                folded.insert(name.to_lowercase()),
                "COLLABORATION_CASE_COLLISION"
            )
        }
        Ok(list)
    };
    if clean || !cache.ready || cache.files.len() < 1024 {
        let list = names()?;
        let _timer = metrics::phase("inventory");
        let stamps = inventory(root, list.keys())?;
        return Ok((list, stamps));
    }
    // Previous keys only schedule directory reads. Git is still authoritative
    // for deletions, new paths, ignore rules, modes and unmerged entries.
    let (list, mut stamps) = metrics::parallel(names, || {
        let _timer = metrics::phase("inventory");
        inventory(root, cache.files.keys())
    })?;
    let _timer = metrics::phase("inventory");
    stamps.retain(|k, _| list.contains_key(k));
    stamps.extend(inventory(
        root,
        list.keys().filter(|k| !cache.files.contains_key(*k)),
    )?);
    Ok((list, stamps))
}

fn verify_clean(root: &Path, list: &Modes) -> Result<()> {
    for (key, invalid) in [
        ("core.ignorestat", true),
        ("core.sparsecheckout", true),
        ("core.trustctime", false),
    ] {
        ensure!(
            gix_ops::config_bool(root, key).ok().flatten() != Some(invalid),
            "COLLABORATION_COMMIT_CHECKOUT_REQUIRED"
        )
    }
    let input = list.keys().map(|x| format!("{x}\0")).collect::<String>();
    let attrs = raw(
        root,
        &[
            "check-attr",
            "-z",
            "--stdin",
            "filter",
            "ident",
            "working-tree-encoding",
        ],
        &[],
        Some(input.as_bytes()),
    )?;
    let fields = std::str::from_utf8(&attrs)?
        .split_terminator('\0')
        .collect::<Vec<_>>();
    let keys = ["filter", "ident", "working-tree-encoding"];
    ensure!(
        fields.len() == list.len() * 9,
        "COLLABORATION_COMMIT_CHECKOUT_REQUIRED"
    );
    for ((name, attr), row) in list
        .keys()
        .flat_map(|name| keys.map(|k| (name, k)))
        .zip(fields.chunks_exact(3))
    {
        ensure!(
            row[0] == name && row[1] == attr,
            "COLLABORATION_COMMIT_CHECKOUT_REQUIRED"
        );
        ensure!(
            matches!(row[2], "unset" | "unspecified"),
            "COLLABORATION_COMMIT_CHECKOUT_REQUIRED"
        )
    }
    for links in [false, true] {
        let names: Vec<_> = list
            .iter()
            .filter(|(_, v)| (v.0 == "120000") == links)
            .collect();
        if names.is_empty() {
            continue;
        }
        // One independent Git reader per shard. Never accept a shortened,
        // reordered or mismatched stream, even when a worker fails.
        let width = names.len().div_ceil(6).max(1024);
        std::thread::scope(|scope| -> Result<()> {
            let mut jobs = Vec::new();
            for chunk in names.chunks(width) {
                jobs.push(std::thread::Builder::new().spawn_scoped(
                    scope,
                    move || -> Result<()> {
                        let input = chunk
                            .iter()
                            .map(|(x, _)| format!("./{x}\n"))
                            .collect::<String>();
                        let mut args = vec!["hash-object", "--stdin-paths"];
                        if links {
                            args.push("--no-filters")
                        }
                        let out =
                            String::from_utf8(raw(root, &args, &[], Some(input.as_bytes()))?)?;
                        ensure!(
                            out.lines().eq(chunk.iter().map(|(_, v)| v.1.as_str())),
                            "COLLABORATION_COMMIT_CHECKOUT_REQUIRED"
                        );
                        Ok(())
                    },
                )?);
            }
            for job in jobs {
                job.join()
                    .map_err(|_| anyhow!("COLLABORATION_CHECKOUT_FAILED"))??;
            }
            Ok(())
        })?;
    }
    Ok(())
}
fn commit(root: &Path, list: &Modes, objects: &mut Objects) -> Result<Commit> {
    // verify_clean still independently hashes every worktree file. A new
    // commit does not invalidate the content identity of unchanged blobs.
    let known = objects.cached_blobs(list.values().map(|(_, oid)| oid.as_str()))?;
    let mut files = BTreeMap::new();
    let mut rows = Vec::new();
    for (name, entry) in list {
        if let Some(cached) = known.get(&entry.1) {
            let mut meta = cached.clone();
            meta["mode"] = json!(entry.0);
            meta["path"] = json!(name);
            files.insert(name.clone(), meta);
        } else {
            rows.push((name, entry));
        }
    }
    metrics::count("n_reused_blobs", files.len() as u64);
    metrics::count("n_import_blobs", rows.len() as u64);
    let mut bytes = 0;
    let mut count = 0;
    let mut offset = 0;
    while offset < rows.len() {
        let mut end = offset;
        let mut size = 0;
        while end < rows.len() && end - offset < 2048 && size < 32 * 1024 * 1024 {
            size += root.join(rows[end].0).metadata()?.len();
            end += 1
        }
        let query = rows[offset..end]
            .iter()
            .map(|(_, v)| format!("{}\n", v.1))
            .collect::<String>();
        let buf = raw(
            root,
            &["--no-replace-objects", "cat-file", "--batch"],
            &[],
            Some(query.as_bytes()),
        )?;
        let mut data = &buf[..];
        for (name, (mode, oid)) in &rows[offset..end] {
            let n = data
                .iter()
                .position(|v| *v == 10)
                .context("CORRUPT_LOCAL_CONTENT_OBJECT")?;
            let len = std::str::from_utf8(&data[..n])?
                .strip_prefix(&format!("{oid} blob "))
                .context("CORRUPT_LOCAL_CONTENT_OBJECT")?
                .parse::<usize>()?;
            ensure!(
                len <= 64 * 1024 * 1024 && data.get(n + len + 1) == Some(&10),
                "CORRUPT_LOCAL_CONTENT_OBJECT"
            );
            let raw = &data[n + 1..n + 1 + len];
            let meta = file(name, mode, raw)?;
            if objects.put(&meta, raw.to_vec())? {
                count += 1;
                bytes += len as u64
            }
            files.insert(name.to_string(), meta);
            data = &data[n + len + 2..];
        }
        offset = end;
    }
    objects.flush()?;
    Ok((files, count, bytes, rows.is_empty()))
}
