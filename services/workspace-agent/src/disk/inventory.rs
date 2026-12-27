//! Cut the private tree once. Delivery, document review and undo project
//! different scopes of the same immutable bytes.
use super::*;
use walkdir::WalkDir;
pub type Modes = BTreeMap<String, String>;

pub fn tracked(repo: &Repo) -> Result<Modes> {
    let mut modes = Modes::new();
    for line in
        std::str::from_utf8(&repo.bytes(&["ls-files", "--stage", "-z"])?)?.split_terminator('\0')
    {
        let (info, path) = line.split_once('\t').context("ls-files")?;
        let mut cols = info.split_whitespace();
        let mode = cols.next().context("mode")?;
        ensure!(
            matches!(mode, "100644" | "100755" | "120000")
                && (mode != "120000" || cols.nth(1) == Some("0")),
            "unsupported mode for {path}"
        );
        modes.insert(path.to_owned(), mode.to_owned());
    }
    Ok(modes)
}
pub fn placeholders(repo: &Repo, modes: &Modes) -> Result<BTreeSet<String>> {
    let mut result = BTreeSet::new();
    if cfg!(windows)
        && modes.values().any(|s| s == "120000")
        && repo
            .git(&["config", "--bool", "--get", "core.symlinks"])
            .as_deref()
            .ok()
            == Some("false")
    {
        for line in std::str::from_utf8(&repo.bytes(&["ls-tree", "-r", "-z", "HEAD"])?)?
            .split_terminator('\0')
        {
            let (header, path) = line.split_once('\t').context("ls-tree")?;
            if header.starts_with("120000 ") && modes.get(path).is_some_and(|s| s == "120000") {
                result.insert(path.to_owned());
            }
        }
    }
    Ok(result)
}
pub fn private(name: &str) -> bool {
    name.split('/').any(|p| {
        let n = p.to_ascii_lowercase();
        matches!(n.as_str(), ".git" | ".workspace-meta" | "git~1")
            || (n.starts_with('.')
                && (n.ends_with("-sync")
                    || n.ends_with("-collaboration")
                    || n.contains("-sync-barrier-")
                    || n.contains("-sync-")
                        && (n.ends_with("-new") || n.ends_with("-old") || n.ends_with(".tmp"))))
    })
}
pub fn safe(name: &str) -> Result<()> {
    ensure!(
        rel(name)? == name && !private(name),
        "invalid delivery path"
    );
    for part in name.split('/') {
        let key = part
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end()
            .to_ascii_uppercase();
        ensure!(
            !part.ends_with([' ', '.'])
                && !matches!(
                    key.as_str(),
                    "CON" | "NUL" | "AUX" | "PRN" | "CONIN$" | "CONOUT$"
                )
                && !matches!(
                    key.as_bytes(),
                    [b'C', b'O', b'M', b'0'..=b'9'] | [b'L', b'P', b'T', b'0'..=b'9']
                ),
            "unsupported cross-platform path"
        );
    }
    Ok(())
}
pub fn secret(path: &str) -> bool {
    let n = path.rsplit('/').next().unwrap_or(path);
    n == ".env" || n.starts_with(".env.")
}
pub fn scope<'a>(paths: impl Iterator<Item = &'a str>, path: &str) -> Option<&'a str> {
    paths
        .filter(|&s| {
            s == "."
                || path
                    .strip_prefix(s)
                    .is_some_and(|tail| tail.starts_with('/'))
        })
        .max_by_key(|s| if *s == "." { 0 } else { s.len() })
}
pub fn prefix(name: &str) -> String {
    if name == "." {
        String::new()
    } else {
        format!("{name}/")
    }
}
pub fn excluded(dir: &str) -> bool {
    matches!(
        dir,
        "node_modules"
            | "dist"
            | "build"
            | "coverage"
            | ".next"
            | ".nuxt"
            | ".output"
            | ".vite"
            | ".cache"
            | ".turbo"
            | ".parcel-cache"
            | ".svelte-kit"
            | "target"
            | ".gradle"
            | ".venv"
            | "venv"
            | "__pycache__"
            | ".pytest_cache"
            | ".mypy_cache"
            | ".ruff_cache"
            | ".tox"
            | ".nox"
            | "htmlcov"
    )
}

pub fn index(repo: &Repo) -> Result<PathBuf> {
    let path = repo.git(&["rev-parse", "--path-format=absolute", "--git-path", "index"])?;
    let dir = repo.base.join("worktrees");
    let name = inside(&path, std::slice::from_ref(&dir))?;
    ensure!(
        name.strip_prefix(dir)?.components().count() == 2 && name.ends_with("index"),
        "unexpected index path"
    );
    Ok(name)
}
fn repo_cut(
    t: &Task,
    batch: &mut batch::Batch,
    name: &str,
    tracked_names: &mut Modes,
    public: &mut BTreeSet<String>,
) -> Result<Value> {
    let repo = t.repo(name)?;
    let lock = repo.lock()?;
    let _guard = lock.lock();
    let index = index(&repo)?;
    let head = repo.git(&["rev-parse", "HEAD"])?;
    let branch = repo.git(&["rev-parse", "--abbrev-ref", "HEAD"])?;
    let hash = batch.capture(t, &index)?;
    let modes = tracked(&repo)?;
    let placeholders = placeholders(&repo, &modes)?;
    let others = repo.bytes(&["ls-files", "--others", "--exclude-standard", "-z"])?;
    let prefix = prefix(name);
    for path in std::str::from_utf8(&others)?
        .split_terminator('\0')
        .filter(|path| !secret(path) && !private(path))
    {
        public.insert(format!("{prefix}{path}"));
    }
    for (path, mode) in &modes {
        let full = format!("{prefix}{path}");
        if !private(path) {
            public.insert(full.clone());
        }
        tracked_names.insert(
            full,
            if mode == "120000" && cfg!(windows) && !placeholders.contains(path) {
                "unsafe".to_string()
            } else {
                mode.clone()
            },
        );
    }
    // An index may reference objects unreachable from HEAD (e.g. staged
    // deletions or conflicts). Retain all stages for a subsequent repack.
    let suffix = format!("refs/workspace/undo/task-{}", t.id);
    let mut refs = format!("update {suffix}/head-{head} {head}\n");
    let staging = tempfile::tempdir()?;
    let temp = staging.path().join("index");
    fs::copy(batch.staged(t, &hash.raw)?, &temp)?;
    if let Ok(bytes) = storage::git_bytes(
        t.node,
        &repo.path,
        &["write-tree"],
        &[],
        &[("GIT_INDEX_FILE", &portable(&temp)?)],
    ) {
        let tree = repository::oid(std::str::from_utf8(&bytes)?.trim())?;
        refs.push_str(&format!("update {suffix}/tree-{tree} {tree}\n"));
    } else {
        let mut ids = BTreeSet::new();
        for line in std::str::from_utf8(&repo.bytes(&["ls-files", "--stage", "-z"])?)?
            .split_terminator('\0')
        {
            let id = repository::oid(line.split_whitespace().nth(1).context("index oid")?)?;
            if ids.insert(id) {
                refs.push_str(&format!("update {suffix}/stage-{id} {id}\n"));
            }
        }
    }
    storage::git_bytes(
        t.node,
        &repo.path,
        &["update-ref", "--stdin"],
        refs.as_bytes(),
        &[],
    )?;
    ensure!(
        blobs::hash(&index)?.raw == hash.raw,
        "index changed during inventory"
    );
    ensure!(
        repo.git(&["rev-parse", "HEAD"])? == head,
        "HEAD moved during capture"
    );
    Ok(json!({"repo_rel_path":name,"head":head,"branch":branch,"index":hash.raw}))
}
pub(crate) fn stamp(m: &fs::Metadata) -> Value {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        json!([
            m.dev(),
            m.ino(),
            m.mode(),
            m.len(),
            m.mtime(),
            m.mtime_nsec(),
            m.ctime(),
            m.ctime_nsec()
        ])
    }
    #[cfg(not(unix))]
    {
        let _ = m;
        Value::Null
    }
}
pub fn relative(root: &Path, path: &Path) -> Result<String> {
    let name = path
        .strip_prefix(root)?
        .to_str()
        .context("non UTF-8 path")?;
    #[cfg(unix)]
    ensure!(!name.contains('\\'), "nonportable file name");
    let name = rel(name)?;
    ensure!(
        !name
            .split('/')
            .any(|s| s.eq_ignore_ascii_case(".git") || s.eq_ignore_ascii_case("git~1")),
        "control file"
    );
    Ok(name)
}
#[cfg(target_os = "linux")]
pub(crate) mod small;

pub fn scan(t: &Task, review: bool) -> Result<Value> {
    ensure!(absolute(&t.root)?.is_dir(), "task root missing");
    let mut batch = batch::Batch::new(t, batch::Store::Private)?;
    let mut cache = t
        .node
        .get(&t.namespace("inventory"), "stamp")?
        .unwrap_or_default();
    #[cfg(target_os = "linux")]
    if !review && cache.is_null() {
        batch.start_initial(t)?;
    }
    let (mut tracked, mut public, mut repositories) = (Modes::new(), BTreeSet::new(), vec![]);
    if !review {
        for e in t.entries()? {
            repositories.push(repo_cut(
                t,
                &mut batch,
                required(e, "relative")?,
                &mut tracked,
                &mut public,
            )?);
        }
    }
    #[cfg(target_os = "linux")]
    let mut source = if !review && cache.is_null() {
        seed::Source::candidate(t, &tracked)?
    } else {
        None
    };
    #[cfg(target_os = "linux")]
    let gate = source
        .as_ref()
        .map(|s| t.node.lock(&format!("snapshot-seed:{}", s.key)));
    #[cfg(target_os = "linux")]
    let guard = if let Some(gate) = &gate {
        loop {
            t.check()?;
            if let Some(lock) = gate.try_lock_for(std::time::Duration::from_millis(80)) {
                break Some(lock);
            }
        }
    } else {
        None
    };
    #[cfg(target_os = "linux")]
    // Pin the immutable file descriptor under the builder lock. Reflink
    // and verify each independent clone without serializing cache hits.
    let builder = guard.filter(|_| !source.as_mut().is_some_and(|src| src.select(t)));
    #[cfg(target_os = "linux")]
    if let Some(src) = &mut source {
        src.prime(t, &batch)?;
    }
    let mut next = json!({});
    let mut files = json!({});
    let mut changed = false;
    #[cfg(target_os = "linux")]
    let mut pending = Vec::new();
    let mut visible = BTreeSet::new();
    let mut iter = WalkDir::new(&t.root)
        .follow_links(false)
        .min_depth(1)
        .into_iter();
    while let Some(e) = iter.next() {
        t.check()?;
        let e = e?;
        let name = e.file_name().to_str().context("non UTF-8 file")?;
        if name.eq_ignore_ascii_case(".git") || name.eq_ignore_ascii_case("git~1") {
            if e.file_type().is_dir() {
                iter.skip_current_dir()
            }
            continue;
        }
        let path = e.path();
        let full = relative(&t.root, path)?;
        let m = path.symlink_metadata()?;
        if review
            && (private(&full)
                || scope(t.entries()?.iter().map(|e| string(&e["relative"])), &full).is_some()
                || t.entries()?.iter().any(|e| e["relative"] == full))
        {
            if e.file_type().is_dir() {
                iter.skip_current_dir()
            }
            continue;
        }
        if m.is_dir() && !link(&m) {
            if excluded(name) && !(review && matches!(name, "dist" | "build" | ".output")) {
                let prefix = format!("{full}/");
                if !tracked
                    .range(prefix.clone()..)
                    .next()
                    .is_some_and(|(k, _)| k.starts_with(&prefix))
                {
                    iter.skip_current_dir();
                }
            }
            continue;
        }
        let mode = tracked.get(&full).map(String::as_str);
        if mode.is_none()
            && ([".pyc", ".pyo", ".class"].iter().any(|s| name.ends_with(s))
                || (!review && full.split('/').any(excluded)))
        {
            continue;
        }
        if review && (secret(&full) || link(&m) || full.contains("/skills/")) {
            continue;
        }
        let meta = stamp(&m);
        let old = cache
            .as_object_mut()
            .and_then(|c| c.remove(&full))
            .unwrap_or_default();
        let mut item = if !meta.is_null() && old[0] == meta {
            old[1].clone()
        } else {
            changed = true;
            let info = if link(&m) {
                ensure!(m.file_type().is_symlink(), "unsupported reparse point");
                absolute(path.parent().context("parent")?)?;
                let bytes = portable(&fs::read_link(path)?)?;
                let scope = scope(t.entries()?.iter().map(|e| string(&e["relative"])), &full)
                    .unwrap_or(".");
                let local = full
                    .strip_prefix(&prefix(scope))
                    .context("invalid link owner")?;
                blobs::safe_target(local, bytes.as_bytes())?;
                batch.ingest(t, bytes.as_bytes())?
            } else {
                #[cfg(target_os = "linux")]
                if t.node.strategy == "xfs_reflink" && m.is_file() && m.len() <= pack::LIMIT {
                    if public.contains(&full) && !private(&full) {
                        ensure!(
                            !matches!(mode, Some("120000" | "unsafe")),
                            "unsupported link change"
                        );
                        visible.insert(full.clone());
                    }
                    if let Some(src) = &source {
                        if let Some(item) = src.lookup(&full, path, &meta)? {
                            next[&full] = json!([meta, item]);
                            files[&full] = item;
                            continue;
                        }
                    }
                    pending.push((full, path.to_owned(), meta));
                    if pending.len() >= small::LIMIT {
                        small::drain(t, &mut batch, &mut pending, &mut files, &mut next)?;
                    }
                    continue;
                }
                let h = batch.capture(t, path)?;
                ensure!(
                    stamp(&path.symlink_metadata()?) == meta,
                    "file changed during capture"
                );
                h
            };
            blobs::entry(&info, blobs::mode(&m))
        };
        if !meta.is_null() {
            next[&full] = json!([meta, item]);
        }
        if cfg!(windows) && matches!(mode, Some("100755" | "120000")) {
            item["mode"] = json!(mode);
        }
        if public.contains(&full) && !private(&full) {
            ensure!(
                (mode == Some("120000")) == (item["mode"] == "120000") && mode != Some("unsafe"),
                "unsupported link change"
            );
            visible.insert(full.clone());
        }
        files[&full] = item;
    }
    #[cfg(target_os = "linux")]
    small::drain(t, &mut batch, &mut pending, &mut files, &mut next)?;
    #[cfg(target_os = "linux")]
    let prepared = source
        .map(|s| s.finish(t, &files, &tracked))
        .transpose()?
        .flatten();
    batch.finish(t)?;
    #[cfg(target_os = "linux")]
    {
        if let Some(p) = prepared {
            p.publish(t);
        }
        drop(builder);
    }
    if !review && cfg!(unix) && (changed || cache.as_object().is_some_and(|v| !v.is_empty())) {
        t.node.put(&t.namespace("inventory"), "stamp", &next)?;
    }
    Ok(json!({"repositories":repositories,"files":files,"public":visible}))
}
