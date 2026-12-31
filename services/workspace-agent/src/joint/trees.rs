//! Private immutable blobs. Published checkpoints are flat deltas against
//! one Git tree, so pinning a tool never walks historical revisions.
use super::*;
use crate::disk::pack;
use crate::storage::{git, git_bytes};
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use std::{fs::File, io::Read, sync::LazyLock};
use walkdir::WalkDir;
use workspace_core::{absolute, link};
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Blob(pub String, pub bool);
pub(super) type Inventory = Map<String, Blob>;
pub(super) type Delta = Map<String, Option<Blob>>;
pub(super) type Body = Option<(Vec<u8>, bool)>;

pub(super) fn check(key: &str) -> Result<()> {
    ensure!(
        !key.contains(['\\', '\n', '\r']) && workspace_core::rel(key)? == key,
        "Invalid file name"
    );
    ensure!(
        key.split('/').all(|s| !matches!(
            s.to_ascii_lowercase().as_str(),
            ".opencode" | ".git" | "git~1" | ".workspace-meta" | "opencode.json" | "opencode.jsonc"
        )),
        "Reserved workspace name"
    );
    Ok(())
}
fn scoped(k: &str) -> bool {
    !k.split('/').any(|s| {
        matches!(
            s,
            ".opencode" | ".workspace-meta" | "opencode.json" | "opencode.jsonc"
        )
    })
}
pub(super) fn mode(meta: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        false
    }
}
pub(super) fn safe(meta: &fs::Metadata) -> Result<()> {
    ensure!(meta.is_file() && !link(meta), "Unsupported file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(meta.nlink() == 1, "Hardlink in workspace");
    }
    Ok(())
}
fn open(p: &Path) -> Result<File> {
    #[cfg(target_os = "linux")]
    let f = crate::disk::checked_open(p)?.0;
    #[cfg(not(target_os = "linux"))]
    let f = {
        let mut opt = fs::OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opt.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        opt.read(true).open(absolute(p)?)?
    };
    safe(&f.metadata()?)?;
    Ok(f)
}
fn dir(node: &Node, task: &str) -> Result<PathBuf> {
    let root = child(&node.root, &format!("node/joint/{}", id(task)?))?;
    fs::create_dir_all(&root)?;
    Ok(root)
}
fn store(node: &Node, task: &str, hash: &str) -> Result<PathBuf> {
    ensure!(
        hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid hash"
    );
    Ok(dir(node, task)?.join(hash))
}
pub(super) fn seal(node: &Node, task: &str, body: &Body) -> Result<Option<Blob>> {
    let Some((data, x)) = body else {
        return Ok(None);
    };
    ensure!(data.len() <= MAX_WRITE, "File too large");
    let hash = sha(data);
    let p = store(node, task, &hash)?;
    if !p.try_exists()? {
        workspace_core::atomic(&p, data)?;
    }
    Ok(Some(Blob(hash, *x)))
}
pub(super) fn read(node: &Node, task: &str, blob: Option<&Blob>) -> Result<Body> {
    let Some(Blob(hash, x)) = blob else {
        return Ok(None);
    };
    let path = store(node, task, hash)?;
    if !path.try_exists()? {
        if let Some(mut reader) = pack::Reader::open(node, task)? {
            if let Some(bytes) = reader.read(hash, true)? {
                ensure!(bytes.len() <= MAX_WRITE, "File too large");
                return Ok(Some((bytes, *x)));
            }
        }
    }
    let mut f = open(&path)?;
    ensure!(f.metadata()?.len() <= MAX_WRITE as u64, "File too large");
    let mut data = vec![];
    f.read_to_end(&mut data)?;
    ensure!(sha(&data) == *hash, "Corrupt immutable blob");
    Ok(Some((data, *x)))
}
type Catalog = Map<String, (u64, bool)>;
fn snap(
    node: &Node,
    task: &str,
    p: &Path,
    oid: Option<&str>,
    packed: Option<&Catalog>,
) -> Result<(Blob, bool)> {
    let mut f = open(p)?;
    let m = f.metadata()?;
    let mut hash = Sha256::new();
    let mut git1 = sha1::Sha1::new();
    let mut git2 = Sha256::new();
    if let Some(oid) = oid {
        let h = format!("blob {}\0", m.len());
        if oid.len() == 40 {
            git1.update(h);
        } else {
            git2.update(h);
        }
    }
    let mut buf = [0u8; 65536];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
        if let Some(oid) = oid {
            if oid.len() == 40 {
                git1.update(&buf[..n]);
            } else {
                git2.update(&buf[..n]);
            }
        }
    }
    let hash = hex::encode(hash.finalize());
    // Always hash the live checkout (and Git object header for the
    // anchor). A public exact-length match needs no second immutable copy.
    if !packed.is_some_and(|entries| entries.get(&hash) == Some(&(m.len(), true))) {
        let dest = store(node, task, &hash)?;
        if !dest.try_exists()? {
            let mut tmp = tempfile::NamedTempFile::new_in(dest.parent().unwrap())?;
            clone_file(node, &mut f, tmp.as_file_mut())?;
            ensure!(stamp(&m) == stamp(&f.metadata()?), "Changing owner input");
            tmp.persist_noclobber(&dest)?;
        }
    }
    ensure!(stamp(&m) == stamp(&f.metadata()?), "Changing owner input");
    Ok((
        Blob(hash, mode(&m)),
        oid.is_none_or(|s| {
            if s.len() == 40 {
                hex::encode(git1.finalize()) == s
            } else {
                hex::encode(git2.finalize()) == s
            }
        }),
    ))
}
fn clone_file(node: &Node, from: &mut File, to: &mut File) -> Result<()> {
    #[cfg(target_os = "linux")]
    if node.strategy == "xfs_reflink" {
        use std::os::unix::fs::MetadataExt;
        if from.metadata()?.dev() == to.metadata()?.dev() {
            return crate::storage::reflink(from, to);
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = node;
    use std::io::Seek;
    from.rewind()?;
    std::io::copy(from, to)?;
    Ok(())
}
pub(super) fn read_blob(node: &Node, task: &str, root: &Path, key: &str) -> Result<Option<Blob>> {
    check(key)?;
    let p = child(root, key)?;
    if !p.try_exists()? {
        return Ok(None);
    }
    Ok(Some(snap(node, task, &p, None, None)?.0))
}
pub(super) fn validate_scope(node: &Node, a: &Author) -> Result<()> {
    let task = node.get("tasks", &a.id)?.context("Unregistered task")?;
    let path = field(&task, "workspace")?;
    let key = crate::storage::workspace_key(Path::new(path))?;
    let binding = node.get("workspaces", &key)?.context("Unbound workspace")?;
    ensure!(
        binding["workspace_id"] == a.workspace && task["ready"] == true,
        "Task belongs to another workspace"
    );
    let entries = task["entries"]
        .as_array()
        .context("Invalid task repositories")?;
    ensure!(
        entries.len() == a.repositories.len(),
        "Repository bindings changed"
    );
    let mut paths = Set::new();
    for repo in &a.repositories {
        ensure!(
            paths.insert(&repo.rel_path)
                && entries.iter().any(|e| e["relative"] == repo.rel_path
                    && e["ref"] == repo.branch_name
                    && e["key"] == crate::storage::repo_key(&repo.repo_url)),
            "Unknown repository binding"
        );
    }
    Ok(())
}
pub(super) fn checkout(node: &Node, a: &Author, repo: &Repo) -> Result<PathBuf> {
    let root = if repo.rel_path == "." {
        a.task(node)?
    } else {
        check(&repo.rel_path)?;
        child(&a.task(node)?, &repo.rel_path)?
    };
    let registered = node.get("tasks", &a.id)?.context("Unregistered task")?;
    let entry = registered["entries"]
        .as_array()
        .context("Invalid workspace")?
        .iter()
        .find(|r| r["relative"] == repo.rel_path)
        .context("Unregistered repository")?;
    crate::storage::verify(node, Path::new(field(entry, "base")?), &root)?;
    ensure!(
        git(node, &root, &["rev-parse", "HEAD"])? == repo.base_commit_sha,
        "Git anchor changed"
    );
    Ok(root)
}
#[cfg(unix)]
fn link_bytes(p: &Path) -> Result<Vec<u8>> {
    use std::os::unix::ffi::OsStrExt;
    ensure!(p.is_symlink(), "Changed tracked link");
    Ok(fs::read_link(p)?.as_os_str().as_bytes().to_vec())
}
#[cfg(not(unix))]
fn link_bytes(_: &Path) -> Result<Vec<u8>> {
    bail!("Untrusted link")
}
fn compute_anchor(node: &Node, a: &Author) -> Result<(Inventory, Set<String>)> {
    let packed = pack::catalog(node, &a.id)?;
    let stamps = crate::disk::stamps(node, &a.id)?;
    let mut base = Inventory::new();
    let mut links = Set::new();
    for repo in &a.repositories {
        let root = checkout(node, a, repo)?;
        let objects = node
            .get(
                "committed",
                &format!("{}:true", crate::storage::repo_key(&repo.repo_url)),
            )?
            .unwrap_or_default();
        let entries = git_bytes(
            node,
            &root,
            &["ls-tree", "-rz", &repo.base_commit_sha],
            &[],
            &[],
        )?;
        for raw in entries.split(|b| *b == 0).filter(|e| !e.is_empty()) {
            ensure!(!node.cancelled(), "Cancelled");
            let (header, name) = std::str::from_utf8(raw)?
                .split_once('\t')
                .context("Invalid tree")?;
            let key = repo.key(name);
            if !scoped(&key) {
                continue;
            }
            check(&key)?;
            let fields: Vec<_> = header.split_whitespace().collect();
            ensure!(
                fields.len() == 3
                    && fields[1] == "blob"
                    && matches!(fields[0], "100644" | "100755" | "120000"),
                "Unsupported Git object"
            );
            let oid = fields[2];
            let executable = fields[0] == "100755";
            let path = root.join(name);
            let mut known = None;
            if fields[0] == "120000" {
                absolute(path.parent().unwrap())?;
                let data = link_bytes(&path)?;
                ensure!(
                    git_bytes(node, &root, &["cat-file", "blob", oid], &[], &[])? == data,
                    "Link changed"
                );
                links.insert(key.clone());
                known = seal(node, &a.id, &Some((data, false)))?;
            } else if let Some(hash) = objects[oid]["sha256"].as_str().filter(|hash| {
                // The canonical digest comes from cat-file for this exact Git
                // object. Pack visibility is task-local. Preserve checkout
                // conversion handling whenever the captured bytes differ.
                stamps[&key][1]["sha256"].as_str() == Some(*hash)
                    && packed
                        .get(*hash)
                        .is_some_and(|(size, visible)| *visible && objects[oid]["size"] == *size)
            }) {
                known = Some(Blob(hash.to_owned(), executable));
            } else if absolute(&path)?.try_exists()? {
                let (mut blob, matches) = snap(node, &a.id, &path, Some(oid), Some(&packed))?;
                if matches {
                    blob.1 = executable;
                    known = Some(blob);
                } else {
                    let source = Some((
                        git_bytes(node, &root, &["cat-file", "blob", oid], &[], &[])?,
                        executable,
                    ));
                    // A .gitattributes CRLF checkout is an input byte format,
                    // not an author contribution. Prove both content and mode.
                    let checked = read(node, &a.id, Some(&blob))?;
                    known = if delivery::checkout_only(node, &root, name, &source, &checked)? {
                        Some(blob)
                    } else {
                        seal(node, &a.id, &source)?
                    };
                }
            }
            if known.is_none() {
                let data = git_bytes(node, &root, &["cat-file", "blob", oid], &[], &[])?;
                known = seal(node, &a.id, &Some((data, executable)))?;
            }
            ensure!(
                base.insert(key, known.unwrap()).is_none(),
                "Overlapping input"
            );
        }
    }
    Ok((base, links))
}
pub(super) fn generated(a: &Author, base: &Inventory, name: &str) -> bool {
    crate::disk::generated_output(name, false)
        && !base.contains_key(name)
        && a.repositories
            .iter()
            .any(|repo| repo.relative(name).is_some())
}

pub(super) fn installed(node: &Node, a: &Author, base: &Inventory) -> Result<Inventory> {
    let packed = pack::catalog(node, &a.id)?;
    #[cfg(target_os = "linux")]
    let stamps = crate::disk::stamps(node, &a.id)?;
    let mut rows = Inventory::new();
    for repo in &a.repositories {
        let root = checkout(node, a, repo)?;
        let raw = git_bytes(
            node,
            &root,
            &[
                "ls-files",
                "--cached",
                "--others",
                "--exclude-standard",
                "-z",
            ],
            &[],
            &[],
        )?;
        for path in raw.split(|b| *b == 0).filter(|row| !row.is_empty()) {
            let name = std::str::from_utf8(path)?;
            let key = repo.key(name);
            if !scoped(&key) || generated(a, base, &key) {
                continue;
            }
            check(&key)?;
            if a.links.contains(&key) {
                let p = root.join(name);
                absolute(p.parent().unwrap())?;
                rows.insert(key, Blob(sha(link_bytes(&p)?), false));
            } else {
                #[cfg(target_os = "linux")]
                let p = root.join(name);
                #[cfg(not(target_os = "linux"))]
                let p = child(&root, name)?;
                #[cfg(target_os = "linux")]
                let meta = match crate::disk::checked_open(&p) {
                    Ok((_, m)) => Some(m),
                    Err(e)
                        if e.downcast_ref::<std::io::Error>()
                            .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
                    {
                        None
                    }
                    Err(e) => return Err(e),
                };
                #[cfg(not(target_os = "linux"))]
                let meta = p.try_exists()?.then(|| p.symlink_metadata()).transpose()?;
                if let Some(m) = meta {
                    safe(&m)?;
                    // A fresh kernel lookup must still resolve every component
                    // without links. Reuse the authorized private hash only
                    // for this path, exact inode, size, mode, mtime and ctime.
                    #[cfg(target_os = "linux")]
                    let trusted = stamps
                        .get(&key)
                        .filter(|v| v[0] == crate::disk::stamp(&m))
                        .and_then(|v| v[1]["sha256"].as_str());
                    #[cfg(not(target_os = "linux"))]
                    let trusted: Option<&str> = None;
                    let hash = match trusted {
                        Some(s) => s.to_owned(),
                        None => fingerprint(&p, &m)?,
                    };
                    let entry = if packed.get(&hash) == Some(&(m.len(), true)) {
                        Blob(hash, mode(&m))
                    } else {
                        snap(node, &a.id, &p, None, Some(&packed))?.0
                    };
                    ensure!(rows.insert(key, entry).is_none(), "Duplicate path");
                }
            }
        }
    }
    Ok(rows)
}
pub(super) fn diff(old: &Inventory, now: &Inventory) -> Delta {
    old.keys()
        .chain(now.keys())
        .filter(|k| old.get(*k) != now.get(*k))
        .map(|k| (k.clone(), now.get(k).cloned()))
        .collect()
}
pub(super) fn entry<'a>(base: &'a Inventory, d: &'a Delta, k: &str) -> Option<&'a Blob> {
    d.get(k).map_or_else(|| base.get(k), Option::as_ref)
}
pub(super) fn inventory(base: &Inventory, d: &Delta) -> Inventory {
    let mut result = base.clone();
    for (k, v) in d {
        if let Some(b) = v {
            result.insert(k.clone(), b.clone());
        } else {
            result.remove(k);
        }
    }
    result
}
pub(super) fn apply(d: &mut Delta, base: &Inventory, key: &str, entry: Option<Blob>) {
    if entry.as_ref() == base.get(key) {
        d.remove(key);
    } else {
        d.insert(key.to_string(), entry);
    }
}
fn permission(p: &Path, exec: bool) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let target = if exec { 0o755 } else { 0o644 };
        // Re-chmodding an unchanged parent would invalidate the entire
        // directory journal for every peer update.
        let metadata = p.symlink_metadata()?;
        ensure!(!link(&metadata), "Unexpected link in workspace");
        if metadata.permissions().mode() & 0o7777 != target {
            fs::set_permissions(p, fs::Permissions::from_mode(target))?;
        }
    }
    #[cfg(not(unix))]
    let _ = (p, exec);
    Ok(())
}
fn put_file(
    node: &Node,
    a: &Author,
    root: &Path,
    key: &str,
    entry: Option<&Blob>,
    edit: bool,
) -> Result<()> {
    check(key)?;
    let target = child(root, key)?;
    let Some(blob) = entry else {
        if target.try_exists()? {
            safe(&target.symlink_metadata()?)?;
            fs::remove_file(&target)?;
        }
        return Ok(());
    };
    let parent = target.parent().unwrap();
    fs::create_dir_all(parent)?;
    if edit {
        let mut dir = parent;
        while dir != root {
            permission(dir, true)?;
            dir = dir.parent().context("Invalid path")?;
        }
    }
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    let source = store(node, &a.id, &blob.0)?;
    pack::materialize(node, &a.id, &blob.0, &source, true)?;
    let mut sealed = open(&source)?;
    let metadata = sealed.metadata()?;
    ensure!(
        fingerprint(&source, &metadata)? == blob.0,
        "Corrupt immutable blob"
    );
    clone_file(node, &mut sealed, tmp.as_file_mut())?;
    ensure!(
        stamp(&metadata) == stamp(&sealed.metadata()?),
        "Changing immutable input"
    );
    permission(tmp.path(), blob.1)?;
    if !edit {
        tmp.as_file().sync_all()?;
    }
    tmp.persist(target)?;
    Ok(())
}
pub(super) fn reset(node: &Node, a: &Author, base: &Inventory) -> Result<()> {
    let work = a.work(node)?;
    let parent = work.parent().context("Invalid joint root")?;
    fs::create_dir_all(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(parent, fs::Permissions::from_mode(0o711))?;
    }
    #[cfg(target_os = "linux")]
    if node.strategy == "xfs_reflink" {
        return layers::reset(node, a, base, &work);
    }
    let next = build(node, a, parent, inventory(base, &a.delta))?;
    if work.try_exists()? {
        fs::remove_dir_all(&work)?;
    }
    fs::rename(next.path(), &work)?;
    Ok(())
}
// Discard untrusted tool output by restoring only changed entries. If the tree
// cannot be inspected safely (links, invalid modes, directory replacement),
// rebuild it from the pinned blobs instead of following a suspect path.
pub(super) fn restore(node: &Node, a: &Author, base: &Inventory) -> Result<()> {
    let expected = inventory(base, &a.delta);
    if let Ok(found) = scan(node, a, None) {
        if found == expected || update(node, a, &found, &expected).is_ok() {
            return Ok(());
        }
    }
    reset(node, a, base)
}
pub(super) fn update(
    node: &Node,
    a: &Author,
    current: &Inventory,
    target: &Inventory,
) -> Result<()> {
    let work = a.work(node)?;
    for (k, v) in diff(current, target) {
        put_file(node, a, &work, &k, v.as_ref(), true)?;
    }
    ensure!(scan(node, a, None)? == *target, "Joint view drift");
    Ok(())
}
pub(super) fn install(node: &Node, a: &Author, base: &Inventory) -> Result<()> {
    let task = a.task(node)?;
    let changes = diff(
        &inventory(base, &a.installed_delta),
        &inventory(base, &a.delta),
    );
    // installed_delta is the write-ahead record: it is only advanced once every
    // replacement verifies, so a restarted checkpoint can finish a partial write.
    for pass in 0..2 {
        for (k, v) in &changes {
            let now = read_blob(node, &a.id, &task, k)?;
            if &now == v {
                continue;
            }
            ensure!(
                !a.links.contains(k) && now.as_ref() == entry(base, &a.installed_delta, k),
                "Outside writer changed checkout"
            );
            if pass == 1 {
                put_file(node, a, &task, k, v.as_ref(), false)?;
                ensure!(
                    &read_blob(node, &a.id, &task, k)? == v,
                    "Install verification failed"
                );
            }
        }
    }
    Ok(())
}
type Stamp = (u64, u64, u64, i64, i64, i64, i64);
fn stamp(meta: &fs::Metadata) -> Stamp {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (
            meta.dev(),
            meta.ino(),
            meta.len(),
            meta.mtime(),
            meta.mtime_nsec(),
            meta.ctime(),
            meta.ctime_nsec(),
        )
    }
    #[cfg(not(unix))]
    {
        (0, 0, meta.len(), 0, 0, 0, 0)
    }
}
pub(super) fn fingerprint(path: &Path, meta: &fs::Metadata) -> Result<String> {
    static CACHE: LazyLock<Mutex<std::collections::HashMap<Stamp, String>>> =
        LazyLock::new(Default::default);
    let key = stamp(meta);
    if cfg!(unix) {
        if let Some(hash) = CACHE.lock().get(&key).cloned() {
            return Ok(hash);
        }
    }
    let mut file = open(path)?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher)?;
    ensure!(key == stamp(&file.metadata()?), "Concurrent edit");
    let hash = hex::encode(hasher.finalize());
    if cfg!(unix) {
        let mut cache = CACHE.lock();
        if cache.len() > 200_000 {
            cache.clear();
        }
        cache.insert(key, hash.clone());
    }
    Ok(hash)
}
pub(super) fn scan(node: &Node, a: &Author, before: Option<&Inventory>) -> Result<Inventory> {
    #[cfg(target_os = "linux")]
    {
        super::watch::inventory(node, a, before)
    }
    #[cfg(not(target_os = "linux"))]
    {
        full_scan(node, a, before)
    }
}

pub(super) fn full_scan(node: &Node, a: &Author, before: Option<&Inventory>) -> Result<Inventory> {
    let root = a.work(node)?;
    let mut current = Inventory::new();
    let anchor = sessions::anchor(node, a)?;
    let mut budget = 0;
    for entry in WalkDir::new(&root)
        .follow_links(false)
        .min_depth(1)
        .into_iter()
        .filter_entry(|e| {
            !(e.file_type().is_dir()
                && e.file_name() == ".git"
                && a.repositories
                    .iter()
                    .any(|r| e.path() == root.join(r.key(".git"))))
        })
    {
        let entry = entry?;
        let path = entry.path();
        let name = path
            .strip_prefix(&root)?
            .to_str()
            .context("Non UTF-8 path")?
            .replace('\\', "/");
        check(&name)?;
        let meta = entry.metadata()?;
        ensure!(!link(&meta), "Symlink in checkout");
        if meta.is_dir() {
            continue;
        }
        safe(&meta)?;
        if generated(a, &anchor, &name) {
            continue;
        }
        let hash = fingerprint(path, &meta)?;
        let blob = Blob(hash, mode(&meta));
        if before.is_some_and(|rows| rows.get(&name) != Some(&blob)) {
            budget += meta.len();
            ensure!(
                budget <= 32 * 1024 * 1024 && meta.len() <= MAX_WRITE as u64,
                "Tool write limit exceeded"
            );
            ensure!(
                snap(node, &a.id, path, None, None)?.0 == blob,
                "Unstable tool output"
            );
        }
        current.insert(name, blob);
    }
    Ok(current)
}

#[allow(dead_code)]
pub(super) mod chain;
#[cfg(target_os = "linux")]
pub(super) mod layers;
#[cfg(target_os = "linux")]
impl Node {
    /// Startup-only, bounded reclamation of compaction-replaced layers. Called
    /// by storage::init after exclusive owner lock and recovery, before serving.
    pub(crate) fn reclaim_startup(&self) -> serde_json::Value {
        chain::reclaim::startup(self)
    }
}
fn build(node: &Node, a: &Author, parent: &Path, rows: Inventory) -> Result<tempfile::TempDir> {
    let next = tempfile::tempdir_in(parent)?;
    let rows = rows.into_iter().collect::<Vec<_>>();
    let build_group = |slice: &[(String, Blob)]| -> Result<()> {
        let mut reader = pack::Reader::open(node, &a.id)?;
        if let Some(pack) = reader.as_ref() {
            pack.begin_read()?;
        }
        let mut dirs = Set::new();
        for (key, blob) in slice {
            ensure!(!node.cancelled(), "Cancelled");
            // The temp root is private until the final rename. Exclusive
            // creation plus checked paths prevents aliases and case collisions.
            if let Some(pack) = reader.as_mut() {
                if let Some(bytes) = pack.read(&blob.0, true)? {
                    use std::io::Write;
                    check(key)?;
                    let file = child(next.path(), key)?;
                    let mut dir = file.parent().context("Missing parent")?;
                    while dir != next.path() && dirs.insert(dir.to_owned()) {
                        fs::create_dir_all(dir)?;
                        permission(dir, true)?;
                        dir = dir.parent().context("Invalid path")?;
                    }
                    let mut target = fs::OpenOptions::new()
                        .create_new(true)
                        .write(true)
                        .open(&file)?;
                    target.write_all(&bytes)?;
                    permission(&file, blob.1)?;
                    continue;
                }
            }
            put_file(node, a, next.path(), key, Some(blob), true)?;
        }
        Ok(())
    };
    // One private staging root, disjoint file names and a separate read-only
    // pack cursor per worker. Verify the entire layer before any mount.
    if node.strategy == "xfs_reflink" && rows.len() >= 1024 {
        std::thread::scope(|scope| -> Result<()> {
            let workers = rows
                .chunks(rows.len().div_ceil(4))
                .map(|chunk| scope.spawn(move || build_group(chunk)))
                .collect::<Vec<_>>();
            for worker in workers {
                worker
                    .join()
                    .map_err(|_| anyhow::anyhow!("Layer builder stopped"))??;
            }
            Ok(())
        })?;
    } else {
        build_group(&rows)?;
    }
    permission(next.path(), true)?;
    Ok(next)
}

pub(super) fn anchor(node: &Node, a: &Author) -> Result<(Inventory, Set<String>)> {
    #[cfg(target_os = "linux")]
    if node.strategy == "xfs_reflink" {
        return layers::anchor(node, a);
    }
    compute_anchor(node, a)
}
