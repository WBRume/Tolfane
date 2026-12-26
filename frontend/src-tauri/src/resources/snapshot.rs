use super::provider;
use crate::{
    common::*,
    git::{git, is_sha, raw},
};
use std::collections::{BTreeMap, BTreeSet};
fn policy() -> Value {
    json!({"excluded_dirs":["node_modules","dist","build","coverage",".next",".nuxt",".output",".vite",".cache",".turbo",".parcel-cache",".svelte-kit","target",".gradle",".venv","venv","__pycache__",".pytest_cache",".mypy_cache",".ruff_cache",".tox",".nox","htmlcov"],"excluded_suffixes":[".pyc",".pyo",".class"]})
}
pub fn ignore(name: &str, policy: &Value) -> bool {
    name.split('/')
        .any(|x| arr(&policy["excluded_dirs"]).iter().any(|v| v == x))
        || arr(&policy["excluded_suffixes"])
            .iter()
            .any(|v| name.ends_with(s(v)))
}
pub fn manifest(root: &Path, owner: &Path, dir: &Path) -> Result<Value> {
    let v = read(child(dir, "worktree.json")?)?;
    ensure!(
        v.as_object().is_some_and(|o| o.keys().all(|k| matches!(
            k.as_str(),
            "task_root"
                | "object_store"
                | "policy"
                | "directory_links"
                | "directories"
                | "modes"
                | "tracked"
                | "partitions"
                | "repositories"
                | "quarantined_controls"
        ))) && v["modes"].is_object()
            && [
                "directory_links",
                "directories",
                "tracked",
                "partitions",
                "repositories"
            ]
            .iter()
            .all(|k| v[k].is_array())
            && ["excluded_dirs", "excluded_suffixes"]
                .iter()
                .all(|k| v["policy"][k].is_array()),
        "SNAPSHOT_MANIFEST_INVALID"
    );
    ensure!(
        v["task_root"] == json!(root) && v["object_store"] == json!(owner),
        "SNAPSHOT_IDENTITY_CHANGED"
    );
    Ok(v)
}
fn shadow(dir: &Path, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>> {
    let mut a = vec!["--git-dir=.", "-c", "core.longpaths=true"];
    a.extend_from_slice(args);
    raw(dir, &a, &[], input).context("SNAPSHOT_GIT_ERROR")
}
fn text(dir: &Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8(shadow(dir, args, None)?)?
        .trim()
        .to_owned())
}
fn partition(
    store: &Path,
    key: &str,
    root: &Path,
    files: &[String],
    reference: &str,
) -> Result<Value> {
    let dir = child(store, &format!("shadow/{}", &sha(key)[..24]))?;
    fs::create_dir_all(&dir)?;
    if !dir.join("HEAD").exists() {
        git(&dir, &["init", "--bare", "--quiet"])?;
    }
    shadow(&dir, &["read-tree", "--empty"], None)?;
    let mut paths = String::new();
    let mut states = vec![];
    for name in files {
        let path = data_path(root, name)?;
        let m = path.symlink_metadata()?;
        ensure!(m.is_file() && !link(&m), "SNAPSHOT_UNSUPPORTED_FILE");
        let pathstr = path.to_string_lossy().replace('\\', "/");
        ensure!(!pathstr.contains(['\r', '\n']), "INVALID_SNAPSHOT_PATH");
        paths.push_str(&pathstr);
        paths.push('\n');
        states.push((path, m));
    }
    if !files.is_empty() {
        let output = String::from_utf8(shadow(
            &dir,
            &["hash-object", "-w", "--no-filters", "--stdin-paths"],
            Some(paths.as_bytes()),
        )?)?;
        let mut updates = String::new();
        ensure!(
            output.lines().count() == files.len(),
            "SNAPSHOT_FILE_CHANGED_DURING_CAPTURE"
        );
        for ((name, (path, m)), oid) in files.iter().zip(states).zip(output.lines()) {
            let after = path.symlink_metadata()?;
            ensure!(
                !link(&after) && after.len() == m.len() && after.modified()? == m.modified()?,
                "SNAPSHOT_FILE_CHANGED_DURING_CAPTURE"
            );
            let mode = if permissions(&m) & 0o111 != 0 {
                "100755"
            } else {
                "100644"
            };
            updates.push_str(&format!("{mode} {oid}\t{name}\0"));
        }
        shadow(
            &dir,
            &["update-index", "-z", "--index-info"],
            Some(updates.as_bytes()),
        )?;
    }
    // Git can report the virtual empty tree without storing it. Keep a
    // physical object so fsck, collection and rollback work on empty roots.
    let tree = if files.is_empty() {
        String::from_utf8(shadow(
            &dir,
            &["hash-object", "-t", "tree", "-w", "--stdin"],
            Some(b""),
        )?)?
        .trim()
        .to_owned()
    } else {
        text(&dir, &["write-tree"])?
    };
    shadow(&dir, &["update-ref", reference, &tree], None)?;
    Ok(json!({"relative":key,"git_dir":dir,"tree":tree,"ref":reference}))
}
fn permissions(m: &fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        m.permissions().mode() & 0o7777
    }
    #[cfg(windows)]
    {
        if m.permissions().readonly() {
            0o444
        } else {
            0o666
        }
    }
}
fn repo_path(root: &Path, key: &str) -> Result<PathBuf> {
    if key == "." {
        Ok(root.into())
    } else {
        data_path(root, key)
    }
}
fn repo_state(root: &Path, key: &str, dir: &Path, roots: &[PathBuf]) -> Result<Value> {
    let repo = repo_path(root, key)?;
    ensure!(
        Path::new(&git(&repo, &["rev-parse", "--show-toplevel"])?) == repo,
        "SNAPSHOT_REPOSITORY_IDENTITY"
    );
    let index = absolute(Path::new(&git(
        &repo,
        &["rev-parse", "--path-format=absolute", "--git-path", "index"],
    )?))?;
    let git_dir = git(&repo, &["rev-parse", "--absolute-git-dir"])?;
    inside(&index, roots)?;
    inside(&git_dir, roots)?;
    inside(crate::git::common(&repo)?, roots)?;
    let head = git(&repo, &["rev-parse", "--verify", "HEAD"]).ok();
    let branch = git(&repo, &["symbolic-ref", "--short", "HEAD"]).ok();
    let mut v = json!({"repo_rel_path":key,"repo_path":repo,"git_dir":git_dir,"index_path":index,"head":head,"branch":branch,"index_copy":null,"index_sha256":null});
    if index.exists() {
        let copy = child(dir, &format!("git/{}.index", sha(key)))?;
        let bytes = fs::read(index)?;
        atomic(&copy, &bytes)?;
        v["index_copy"] = json!(copy);
        v["index_sha256"] = json!(sha(bytes))
    }
    Ok(v)
}
fn capture(
    root: &Path,
    store: &Path,
    dir: &Path,
    prior: &Value,
    roots: &[PathBuf],
) -> Result<Value> {
    let policy = if prior.is_null() {
        policy()
    } else {
        prior["policy"].clone()
    };
    let mut tracked: BTreeSet<String> =
        arr(&prior["tracked"]).iter().map(|v| s(v).into()).collect();
    let mut directories = vec![];
    let mut leaves = BTreeSet::new();
    let mut repos = vec![];
    let mut stack = vec![root.to_owned()];
    let mut parts: BTreeMap<String, Vec<String>> = BTreeMap::new();
    parts.insert(".".into(), vec![]);
    while let Some(path) = stack.pop() {
        for entry in fs::read_dir(path)? {
            let e = entry?;
            let f = e.path();
            let name = f.strip_prefix(root)?.to_string_lossy().replace('\\', "/");
            if e.file_name().eq_ignore_ascii_case(".git") {
                let key = name.strip_suffix("/.git").unwrap_or(".");
                absolute(&f)?;
                let state = repo_state(root, key, dir, roots)?;
                let files = raw(
                    f.parent().unwrap(),
                    &["ls-files", "--cached", "-z"],
                    &[],
                    None,
                )?;
                for name in String::from_utf8(files)?.split_terminator('\0') {
                    tracked.insert(if key == "." {
                        name.to_owned()
                    } else {
                        format!("{key}/{name}")
                    });
                }
                repos.push(state);
                parts.insert(key.to_owned(), vec![]);
                continue;
            }
            if ignore(&name, &policy) {
                continue;
            }
            let m = f.symlink_metadata()?;
            ensure!(!link(&m), "SNAPSHOT_LINK_PARENT");
            if m.is_dir() {
                directories.push(name);
                stack.push(f)
            } else {
                ensure!(m.is_file(), "SNAPSHOT_UNSUPPORTED_FILE");
                leaves.insert(name);
            }
        }
    }
    for name in &tracked {
        if !leaves.contains(name) && data_path(root, name)?.is_file() {
            leaves.insert(name.clone());
        }
    }
    let mut modes = json!({});
    for name in leaves {
        modes[&name] = json!(permissions(&data_path(root, &name)?.metadata()?));
        let (key, files) = parts
            .iter_mut()
            .filter(|(k, _)| k.as_str() == "." || name.starts_with(&format!("{k}/")))
            .max_by_key(|(k, _)| k.len())
            .unwrap();
        files.push(if key == "." {
            name
        } else {
            name[key.len() + 1..].to_owned()
        });
    }
    let reference = format!("refs/workspace/{}", sha(dir.to_string_lossy().as_bytes()));
    let mut partitions = vec![];
    for (key, files) in parts {
        partitions.push(partition(
            store,
            &key,
            &repo_path(root, &key)?,
            &files,
            &reference,
        )?)
    }
    let saved = json!({"task_root":root,"object_store":store,"policy":policy,"directory_links":[],"directories":directories,"modes":modes,"tracked":tracked,"partitions":partitions,"repositories":repos});
    save(dir.join("worktree.json"), &saved)?;
    Ok(saved)
}
fn part_dir(v: &Value, part: &Value) -> Result<PathBuf> {
    let store = PathBuf::from(s(&v["object_store"])).join("shadow");
    ensure!(is_sha(s(&part["tree"])), "SNAPSHOT_PARTITION_INVALID");
    inside(s(&part["git_dir"]), &[store]).context("SNAPSHOT_STORE_ESCAPE")
}
pub fn entries(v: &Value) -> Result<BTreeMap<String, Value>> {
    let mut map = BTreeMap::new();
    for part in arr(&v["partitions"]) {
        let dir = part_dir(v, part)?;
        let key = s(&part["relative"]);
        let raw = shadow(&dir, &["ls-tree", "-r", "-z", s(&part["tree"])], None)?;
        for row in String::from_utf8(raw)?.split_terminator('\0') {
            let (head, name) = row.split_once('\t').context("SNAPSHOT_PARTITION_INVALID")?;
            let fields: Vec<_> = head.split_whitespace().collect();
            let rel = if key == "." {
                name.to_owned()
            } else {
                format!("{key}/{name}")
            };
            ensure!(
                fields.len() == 3
                    && fields[1] == "blob"
                    && !map.contains_key(&rel)
                    && !rel.contains('\\')
                    && !rel.split('/').any(|x| x.eq_ignore_ascii_case(".git")),
                "SNAPSHOT_PARTITION_INVALID"
            );
            crate::common::rel(&rel)?;
            map.insert(rel, json!({"mode":fields[0],"oid":fields[2],"git_dir":dir}));
        }
    }
    Ok(map)
}
fn restore(root: &Path, store: &Path, dir: &Path, backup: &Path, roots: &[PathBuf]) -> Result<()> {
    let saved = manifest(root, store, dir)?;
    let desired = entries(&saved)?;
    for part in arr(&saved["partitions"]) {
        shadow(
            &part_dir(&saved, part)?,
            &["fsck", "--full", "--no-dangling", s(&part["tree"])],
            None,
        )?;
    }
    if let Some(rows) = saved["quarantined_controls"].as_object() {
        for (key, parked) in rows {
            let path = inside(s(parked), &[dir.join("git-created")])?;
            let target = repo_path(root, key)?.join(".git");
            if !target.exists() {
                fs::create_dir_all(target.parent().unwrap())?;
                fs::rename(path, target)?
            }
        }
    }
    for r in arr(&saved["repositories"]) {
        let path = repo_path(root, s(&r["repo_rel_path"]))?;
        inside(s(&r["index_path"]), roots)?;
        inside(s(&r["git_dir"]), roots)?;
        ensure!(
            path == Path::new(s(&r["repo_path"]))
                && git(&path, &["rev-parse", "--absolute-git-dir"])? == r["git_dir"]
                && Path::new(&git(
                    &path,
                    &["rev-parse", "--path-format=absolute", "--git-path", "index"]
                )?) == Path::new(s(&r["index_path"])),
            "SNAPSHOT_REPOSITORY_CHANGED"
        );
        if let Some(copy) = r["index_copy"].as_str() {
            ensure!(
                sha(fs::read(inside(copy, &[dir.into()])?)?) == r["index_sha256"],
                "SNAPSHOT_INDEX_CORRUPT"
            )
        }
    }
    let mut current = capture(root, store, backup, &saved, roots)?;
    let before = entries(&current)?;
    let mut parked = json!({});
    for r in arr(&current["repositories"]) {
        let key = s(&r["repo_rel_path"]);
        if !arr(&saved["repositories"])
            .iter()
            .any(|x| x["repo_rel_path"] == key)
        {
            parked[key] = json!(backup.join("git-created").join(sha(key)))
        }
    }
    current["quarantined_controls"] = parked.clone();
    save(backup.join("worktree.json"), &current)?;
    for (key, path) in parked.as_object().unwrap() {
        let path = Path::new(s(path));
        fs::create_dir_all(path.parent().unwrap())?;
        fs::rename(repo_path(root, key)?.join(".git"), path)?
    }
    let changed =
        |k: &String| before.get(k) != desired.get(k) || current["modes"][k] != saved["modes"][k];
    for key in before.keys().rev().filter(|k| changed(k)) {
        fs::remove_file(data_path(root, key)?)?
    }
    let mut dirs = arr(&current["directories"]).to_vec();
    dirs.sort_by_key(|v| std::cmp::Reverse(s(v).len()));
    let wanted: BTreeSet<_> = arr(&saved["directories"]).iter().map(s).collect();
    for name in dirs {
        if !wanted.contains(s(&name)) {
            let dir = data_path(root, s(&name))?;
            if dir.is_dir() && fs::read_dir(&dir)?.next().is_none() {
                fs::remove_dir(dir)?
            }
        }
    }
    for name in wanted {
        fs::create_dir_all(data_path(root, name)?)?
    }
    for (name, e) in desired.iter().filter(|(k, _)| changed(k)) {
        let path = data_path(root, name)?;
        let data = shadow(
            Path::new(s(&e["git_dir"])),
            &["cat-file", "blob", s(&e["oid"])],
            None,
        )?;
        ensure!(e["mode"] != "120000", "SNAPSHOT_LINK_PARENT");
        atomic(&path, data)?;
        let mode = saved["modes"][name]
            .as_u64()
            .context("SNAPSHOT_MANIFEST_INVALID")? as u32;
        let mut perm = path.metadata()?.permissions();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            perm.set_mode(mode)
        }
        #[cfg(windows)]
        perm.set_readonly(mode & 0o200 == 0);
        fs::set_permissions(path, perm)?;
    }
    for r in arr(&saved["repositories"]) {
        let path = Path::new(s(&r["repo_path"]));
        if let Some(b) = r["branch"].as_str() {
            let reference = format!("refs/heads/{b}");
            git(path, &["symbolic-ref", "HEAD", &reference])?;
            if let Some(head) = r["head"].as_str() {
                git(path, &["update-ref", &reference, head])?;
            } else {
                git(path, &["update-ref", "-d", &reference])?;
            }
        } else if let Some(head) = r["head"].as_str() {
            git(path, &["update-ref", "--no-deref", "HEAD", head])?;
        }
        let index = inside(s(&r["index_path"]), roots)?;
        if let Some(copy) = r["index_copy"].as_str() {
            atomic(index, fs::read(copy)?)?
        } else if index.exists() {
            fs::remove_file(index)?
        }
    }
    let v = capture(root, store, &backup.join("verification"), &saved, roots)?;
    ensure!(
        entries(&v)? == desired && v["modes"] == saved["modes"],
        "SNAPSHOT_RESTORE_VERIFY_FAILED"
    );
    Ok(())
}
fn collect(owner: &Path) -> Result<()> {
    let mut refs = BTreeSet::new();
    for e in fs::read_dir(owner)? {
        let e = e?;
        if !e.file_name().to_string_lossy().starts_with("turn-") {
            continue;
        }
        for name in walk(&e.path())? {
            if !name.contains("git-created/") && name.ends_with("worktree.json") {
                for part in arr(&read(child(&e.path(), &name)?)?["partitions"]) {
                    refs.insert(s(&part["ref"]).to_owned());
                }
            }
        }
    }
    if owner.join("shadow").exists() {
        for e in fs::read_dir(owner.join("shadow"))? {
            let dir = absolute(&e?.path())?;
            for r in text(
                &dir,
                &["for-each-ref", "--format=%(refname)", "refs/workspace/"],
            )?
            .lines()
            {
                if !refs.contains(r) && !r.starts_with("refs/workspace/collaboration/") {
                    shadow(&dir, &["update-ref", "-d", r], None)?;
                }
            }
            shadow(&dir, &["-c", "pack.window=0", "gc", "--prune=now"], None)?;
        }
    }
    Ok(())
}
// The handle carries ownership. A leftover name after a crash cannot
// deadlock the next session, and a second process cannot steal a live lock.
struct Lock {
    _handle: fs::File,
    #[cfg(unix)]
    path: PathBuf,
}
impl Lock {
    fn acquire(owner: &Path) -> Result<Self> {
        let path = child(owner, ".snapshot.lock")?;
        let mut open = fs::OpenOptions::new();
        open.read(true).write(true).create(true).truncate(false);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE;
            open.share_mode(0).custom_flags(FILE_FLAG_DELETE_ON_CLOSE);
        }
        let handle = open.open(&path).context("SNAPSHOT_LOCKED")?;
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            // The file descriptor is live until this guard is dropped.
            ensure!(
                unsafe { libc::flock(handle.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0,
                "SNAPSHOT_LOCKED"
            );
        }
        Ok(Self {
            _handle: handle,
            #[cfg(unix)]
            path,
        })
    }
}
#[cfg(unix)]
impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}
pub fn execute(
    root: &Path,
    owner: &Path,
    p: &Value,
    sessions: &Path,
    roots: &[PathBuf],
) -> Result<Value> {
    fs::create_dir_all(owner)?;
    let _lock = Lock::acquire(owner)?;
    ensure!(
        matches!(p["provider"].as_str(), None | Some("opencode" | "dsh")),
        "UNSUPPORTED_LOCAL_PROVIDER"
    );
    if p["action"] == "create" {
        if let Some(initial) = p["initial_checkpoint"].as_str() {
            let saved = manifest(root, owner, &inside(initial, &[owner.into()])?)?;
            for part in arr(&saved["partitions"]) {
                ensure!(
                    part_dir(&saved, part)?.join("index").exists(),
                    "SNAPSHOT_INDEX_MISSING"
                )
            }
        }
        let dir = owner.join(format!("turn-{}", id()));
        let worktree = capture(root, owner, &dir, &Value::Null, roots)?;
        let provider = provider::backup(sessions, &dir, p, false)?;
        return Ok(json!({"root":dir,"worktree":worktree,"provider":provider}));
    }
    let turn = |v: &Value| -> Result<PathBuf> {
        let path = inside(s(v), &[owner.into()])?;
        ensure!(
            path.strip_prefix(owner)?
                .components()
                .next()
                .is_some_and(|c| c.as_os_str().to_string_lossy().starts_with("turn-")),
            "INVALID_CHECKPOINT_PATH"
        );
        Ok(path)
    };
    let dir = turn(&p["checkpoint_root"])?;
    match s(&p["action"]) {
        "exists" => return Ok(json!({"exists":dir.join("worktree.json").is_file()})),
        "restore_worktree" => {
            let backup = turn(&p["backup_path"])?;
            ensure!(dir != backup, "INVALID_BACKUP_PATH");
            restore(root, owner, &dir, &backup, roots)?
        }
        "backup_provider" => return provider::backup(sessions, &dir, p, true),
        "restore_provider" | "restore_provider_backup" => {
            provider::restore(sessions, &dir, p["action"] == "restore_provider_backup")?
        }
        "fork_dsh" => {
            return Ok(json!({"session_id":provider::fork(sessions,s(&p["session_id"]),root)?}))
        }
        "cleanup_dsh" => provider::cleanup(sessions, s(&p["session_id"]))?,
        "cleanup" => {
            if dir.exists() {
                fs::remove_dir_all(dir)?
            }
            collect(owner)?
        }
        _ => bail!("Unsupported snapshot action"),
    }
    Ok(json!({"ok":true}))
}
