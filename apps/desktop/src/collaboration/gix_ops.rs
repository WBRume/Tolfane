//! Read-only Git repository operations executed in-process through `gix`.
//! Nothing in this module starts `git.exe`; differential tests at the bottom
//! compare every operation against the native CLI on real temporary repos.
//!
//! Boundary: network/authentication (`ls-remote`, `fetch`), index applying
//! (`apply`/`update-ref`/temporary-index round trips) and `.gitattributes`
//! filters deliberately stay on the single native Git path in the callers.
//! Unsupported repository features (unknown mandatory index extensions,
//! reftable tables, unreadable objects) surface as explicit errors here.
use crate::common::*;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const BUSY_MARKERS: [&str; 10] = [
    "MERGE_HEAD",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "rebase-merge",
    "rebase-apply",
    "sequencer",
    "BISECT_LOG",
    "index.lock",
    "HEAD.lock",
    "info/sparse-checkout",
];

pub fn validate_ref_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name != "@"
            && name.contains('/')
            && !name.starts_with('/')
            && !name.ends_with('/')
            && !name.ends_with('.')
            && !name.contains("..")
            && !name.contains("@{")
            && name.bytes().all(|b| {
                !(b < 0x20
                    || b == 0x7f
                    || matches!(b, b' ' | b'~' | b'^' | b':' | b'?' | b'*' | b'[' | b'\\'))
            }),
        "INVALID_REF_NAME"
    );
    for component in name.split('/') {
        ensure!(
            !component.is_empty() && !component.starts_with('.') && !component.ends_with(".lock"),
            "INVALID_REF_NAME"
        );
    }
    Ok(())
}

fn open(root: &Path) -> Result<gix::Repository> {
    // Mirror `--no-replace-objects`: callers use these helpers to judge the
    // exact object graph recorded by the repository, never substituted objects.
    let options = gix::open::Options::default().config_overrides(["core.useReplaceRefs=false"]);
    gix::open_opts(root, options).map_err(|e| anyhow!("COLLABORATION_REPOSITORY_OPEN_FAILED: {e}"))
}

fn canonical(path: &Path) -> Result<PathBuf> {
    dunce::canonicalize(path)
        .with_context(|| format!("COLLABORATION_INVALID_PATH: {}", path.display()))
}

fn oid(value: &str) -> Result<gix::ObjectId> {
    ensure!(
        matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit()),
        "INVALID_SHA"
    );
    gix::ObjectId::from_hex(value.as_bytes()).map_err(|e| anyhow!("INVALID_SHA: {e}"))
}

fn head_commit_id(repo: &gix::Repository) -> Result<gix::ObjectId> {
    Ok(repo
        .head_id()
        .map_err(|e| anyhow!("COLLABORATION_HEAD_UNAVAILABLE: {e}"))?
        .detach())
}

fn head_tree_id(repo: &gix::Repository) -> Result<gix::ObjectId> {
    Ok(repo
        .head_commit()
        .map_err(|e| anyhow!("COLLABORATION_HEAD_UNAVAILABLE: {e}"))?
        .tree_id()
        .map_err(|e| anyhow!("COLLABORATION_HEAD_TREE_UNAVAILABLE: {e}"))?
        .detach())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GixIdentity {
    pub worktree_root: PathBuf,
    pub git_dir: PathBuf,
    pub common_git_dir: PathBuf,
    pub head_oid: String,
    pub head_ref: Option<String>,
    pub busy: bool,
}

impl GixIdentity {
    /// Short branch name when HEAD is symbolic, e.g. `main` for `refs/heads/main`.
    pub fn head_branch(&self) -> Option<&str> {
        self.head_ref.as_deref()?.strip_prefix("refs/heads/")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GixHead {
    pub identity: GixIdentity,
    pub head_tree: String,
}

fn head_info_inner(repo: &gix::Repository) -> Result<GixHead> {
    let head_oid = head_commit_id(repo)?.to_string();
    let head_tree = head_tree_id(repo)?.to_string();
    let (head_ref, branch) = match repo
        .head_name()
        .map_err(|e| anyhow!("COLLABORATION_HEAD_UNAVAILABLE: {e}"))?
    {
        Some(name) => {
            let full = name.as_bstr().to_string();
            let shortened = name.shorten().to_string();
            (Some(full), Some(shortened))
        }
        None => (None, None),
    };
    let _ = branch;
    let worktree_root = canonical(
        repo.workdir()
            .context("COLLABORATION_WORKTREE_UNAVAILABLE")?,
    )?;
    let git_dir = canonical(repo.git_dir())?;
    let common_git_dir = canonical(repo.common_dir())?;
    let busy = BUSY_MARKERS
        .iter()
        .any(|marker| git_dir.join(marker).exists());
    Ok(GixHead {
        identity: GixIdentity {
            worktree_root,
            git_dir,
            common_git_dir,
            head_oid,
            head_ref,
            busy,
        },
        head_tree,
    })
}

pub fn head_info(root: &Path) -> Result<GixHead> {
    head_info_inner(&open(root)?)
}

fn is_hex_oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64)
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && !link(&m))
}

fn loose_git_dir(root: &Path) -> Option<PathBuf> {
    let dotgit = root.join(".git");
    let meta = fs::symlink_metadata(&dotgit).ok()?;
    if link(&meta) {
        return None;
    }
    if meta.is_dir() {
        return Some(dotgit);
    }
    if !meta.is_file() {
        return None;
    }
    let text = fs::read_to_string(&dotgit).ok()?;
    let target = text.trim().strip_prefix("gitdir:")?.trim();
    let target = Path::new(target);
    let target = if target.is_absolute() {
        target.to_path_buf()
    } else {
        root.join(target)
    };
    dunce::canonicalize(target).ok()
}

fn read_ref_file(dir: &Path, reference: &str) -> Option<String> {
    let mut path = dir.to_path_buf();
    for part in reference.split('/') {
        path.push(part);
    }
    if !regular_file(&path) {
        return None;
    }
    let text = fs::read_to_string(path).ok()?;
    let oid = text.trim();
    is_hex_oid(oid).then(|| oid.to_owned())
}

fn common_git_dir(git_dir: &Path) -> Option<PathBuf> {
    let common = fs::read_to_string(git_dir.join("commondir"))
        .ok()
        .and_then(|value| {
            let value = value.trim();
            let path = Path::new(value);
            let path = if path.is_absolute() {
                path.to_path_buf()
            } else {
                git_dir.join(path)
            };
            dunce::canonicalize(path).ok()
        })
        .or_else(|| dunce::canonicalize(git_dir).ok())?;
    Some(common)
}

/// Cheap loose-ref identity resolution used by hot scan identity checks.
/// Returns `None` for unusual layouts (reftable, malformed repositories) so
/// callers fall back to gix.
pub fn head_identity_loose(root: &Path) -> Option<(String, Option<String>, PathBuf, PathBuf)> {
    let git_dir = loose_git_dir(root)?;
    if git_dir.join("reftable").exists() {
        return None;
    }
    let head_path = git_dir.join("HEAD");
    if !regular_file(&head_path) {
        return None;
    }
    let head = fs::read_to_string(&head_path).ok()?;
    let head = head.trim();
    let (oid, branch) = if let Some(reference) = head.strip_prefix("ref:") {
        let reference = reference.trim();
        validate_ref_name(reference).ok()?;
        let common_raw = common_git_dir(&git_dir)?;
        let oid = read_ref_file(&git_dir, reference)
            .or_else(|| read_ref_file(&common_raw, reference))
            .or_else(|| {
                let packed = fs::read_to_string(common_raw.join("packed-refs")).ok()?;
                for line in packed.lines() {
                    if line.starts_with('#') || line.starts_with('^') {
                        continue;
                    }
                    if let Some((oid, name)) = line.split_once(' ') {
                        if name.trim() == reference && is_hex_oid(oid) {
                            return Some(oid.to_owned());
                        }
                    }
                }
                None
            })?;
        let branch = reference.strip_prefix("refs/heads/").map(str::to_owned)?;
        (oid, Some(branch))
    } else {
        if !is_hex_oid(head) {
            return None;
        }
        (head.to_owned(), None)
    };
    let git_dir = dunce::canonicalize(git_dir).ok()?;
    let common = common_git_dir(&git_dir)?;
    Some((oid, branch, git_dir, common))
}

fn head_oid_fast(root: &Path) -> Option<String> {
    head_identity_loose(root).map(|(oid, _, _, _)| oid)
}

pub fn head_oid(root: &Path) -> Result<String> {
    if let Some(oid) = head_oid_fast(root) {
        return Ok(oid);
    }
    let repo = open(root)?;
    Ok(head_commit_id(&repo)?.to_string())
}

pub fn head_tree_oid(root: &Path) -> Result<String> {
    let repo = open(root)?;
    Ok(head_tree_id(&repo)?.to_string())
}

pub fn repo_identity(root: &Path) -> Result<GixIdentity> {
    let repo = open(root)?;
    Ok(head_info_inner(&repo)?.identity)
}

fn resolve_commit(repo: &gix::Repository, value: &str) -> Result<gix::ObjectId> {
    let id = oid(value)?;
    // Match `git merge-base`: annotated tags peel to their commit, blobs and
    // missing objects are rejected instead of silently answering `false`.
    let object = repo
        .find_object(id)
        .map_err(|e| anyhow!("INVALID_COMMIT: {value}: {e}"))?;
    let commit = object
        .peel_to_commit()
        .map_err(|e| anyhow!("INVALID_COMMIT: {value}: {e}"))?;
    Ok(commit.id().detach())
}

pub fn is_ancestor(root: &Path, ancestor: &str, descendant: &str) -> Result<bool> {
    let repo = open(root)?;
    is_ancestor_in(&repo, ancestor, descendant)
}

fn is_ancestor_in(repo: &gix::Repository, ancestor: &str, descendant: &str) -> Result<bool> {
    let a = resolve_commit(repo, ancestor)?;
    let d = resolve_commit(repo, descendant)?;
    repo.is_ancestor(a, d)
        .map_err(|e| anyhow!("COLLABORATION_ANCESTRY_FAILED: {e}"))
}

/// Upstream tracking ref configured for a local branch, matching
/// `git for-each-ref --format=%(upstream) refs/heads/<branch>`.
pub fn branch_upstream(root: &Path, branch: &str) -> Result<Option<String>> {
    let repo = open(root)?;
    let short = branch.strip_prefix("refs/heads/").unwrap_or(branch);
    let full = format!("refs/heads/{short}");
    if repo
        .try_find_reference(full.as_str())
        .map_err(|e| anyhow!("COLLABORATION_REFERENCE_FAILED: {e}"))?
        .is_none()
    {
        return Ok(None);
    }
    let reference = gix::refs::FullName::try_from(full.as_str())
        .map_err(|e| anyhow!("INVALID_REF_NAME: {e}"))?;
    match repo.branch_remote_tracking_ref_name(reference.as_ref(), gix::remote::Direction::Fetch) {
        Some(Ok(name)) => Ok(Some(name.as_bstr().to_string())),
        Some(Err(e)) => bail!("COLLABORATION_UPSTREAM_INVALID: {e}"),
        None => {
            // Git treats `branch.<name>.remote = .` as the local repository
            // itself; gix's remote lookup only knows configured remotes.
            let snapshot = repo.config_snapshot();
            let file = snapshot.plumbing();
            let subsection = gix::bstr::BStr::new(short.as_bytes());
            let remote = file
                .string_by("branch", Some(subsection), "remote")
                .map(|v| v.to_string());
            if remote.as_deref() == Some(".") {
                if let Some(merge) = file.string_by("branch", Some(subsection), "merge") {
                    let merge = merge.to_string();
                    return Ok(Some(if merge.starts_with("refs/") {
                        merge
                    } else {
                        format!("refs/heads/{merge}")
                    }));
                }
            }
            Ok(None)
        }
    }
}

fn mode_name(mode: gix::index::entry::Mode) -> String {
    use gix::index::entry::Mode;
    if mode == Mode::FILE {
        "100644".into()
    } else if mode == Mode::FILE_EXECUTABLE {
        "100755".into()
    } else if mode == Mode::SYMLINK {
        "120000".into()
    } else if mode == Mode::COMMIT {
        "160000".into()
    } else if mode == Mode::DIR {
        "040000".into()
    } else {
        format!("{:06o}", mode.bits())
    }
}

#[derive(Clone, Debug, Default)]
pub struct GixIndex {
    /// stage-0 `path -> (mode, oid)`.
    pub entries: BTreeMap<String, (String, String)>,
    pub has_conflicts: bool,
    pub assume_valid: bool,
    pub skip_worktree: bool,
    pub intent_to_add: bool,
}

/// Read the on-disk index through `gix` without touching it. Unknown mandatory
/// extensions or reftable repositories are returned as explicit errors.
pub fn read_index(root: &Path) -> Result<GixIndex> {
    let repo = open(root)?;
    read_index_in(&repo)
}

fn read_index_in(repo: &gix::Repository) -> Result<GixIndex> {
    let index = repo
        .try_index()
        .map_err(|e| anyhow!("COLLABORATION_INDEX_UNSUPPORTED: {e}"))?;
    let Some(index) = index else {
        return Ok(GixIndex::default());
    };
    let mut out = GixIndex::default();
    for entry in index.entries() {
        if entry.stage_raw() != 0 {
            out.has_conflicts = true;
            continue;
        }
        if entry.flags.contains(gix::index::entry::Flags::CONFLICTED) {
            out.has_conflicts = true;
        }
        if entry.flags.contains(gix::index::entry::Flags::ASSUME_VALID) {
            out.assume_valid = true;
        }
        if entry
            .flags
            .contains(gix::index::entry::Flags::SKIP_WORKTREE)
            || entry.mode == gix::index::entry::Mode::DIR
        {
            out.skip_worktree = true;
        }
        if entry
            .flags
            .contains(gix::index::entry::Flags::INTENT_TO_ADD)
        {
            out.intent_to_add = true;
        }
        let path = std::str::from_utf8(entry.path(&index).as_ref())?;
        out.entries.insert(
            path.to_owned(),
            (mode_name(entry.mode), entry.id.to_string()),
        );
    }
    Ok(out)
}

/// `path -> (mode, oid)` for every unconflicted index entry. Conflicted
/// indexes fail loudly instead of dropping stages.
#[allow(dead_code)] // contract API: plain-entry view used by differential tests
pub fn read_index_entries(root: &Path) -> Result<BTreeMap<String, (String, String)>> {
    let index = read_index(root)?;
    ensure!(!index.has_conflicts, "COLLABORATION_INDEX_CONFLICT");
    ensure!(
        !index.skip_worktree,
        "COLLABORATION_SPARSE_INDEX_UNSUPPORTED"
    );
    Ok(index.entries)
}

fn tree_map(
    repo: &gix::Repository,
    tree_id: gix::ObjectId,
    prefix: &str,
    out: &mut BTreeMap<String, (String, String)>,
) -> Result<()> {
    use gix::object::tree::EntryKind;
    let tree = repo
        .find_tree(tree_id)
        .map_err(|e| anyhow!("COLLABORATION_TREE_UNAVAILABLE: {tree_id}: {e}"))?;
    for entry in tree.iter() {
        let entry = entry.map_err(|e| anyhow!("COLLABORATION_TREE_UNAVAILABLE: {e}"))?;
        let name = std::str::from_utf8(entry.filename().as_ref())?;
        let path = if prefix.is_empty() {
            name.to_owned()
        } else {
            format!("{prefix}/{name}")
        };
        match entry.kind() {
            EntryKind::Tree => tree_map(repo, entry.object_id(), &path, out)?,
            kind => {
                let mode = match kind {
                    EntryKind::Blob => "100644",
                    EntryKind::BlobExecutable => "100755",
                    EntryKind::Link => "120000",
                    EntryKind::Commit => "160000",
                    EntryKind::Tree => unreachable!(),
                };
                out.insert(path, (mode.to_owned(), entry.oid().to_string()));
            }
        }
    }
    Ok(())
}

fn index_equals_tree(repo: &gix::Repository, tree: gix::ObjectId) -> Result<bool> {
    let index = read_index_in(repo)?;
    if index.has_conflicts || index.skip_worktree || index.intent_to_add {
        return Ok(false);
    }
    let mut tree_entries = BTreeMap::new();
    tree_map(repo, tree, "", &mut tree_entries)?;
    Ok(index.entries == tree_entries)
}

/// True when the staged index content is byte-for-byte equivalent to the
/// flattened HEAD tree. Used to report `staging`/`local_head` without spawning
/// `git diff --cached`.
pub fn index_matches_head(root: &Path) -> Result<bool> {
    let repo = open(root)?;
    let tree = head_tree_id(&repo)?;
    index_equals_tree(&repo, tree)
}

pub fn index_matches_tree(root: &Path, tree: &str) -> Result<bool> {
    let repo = open(root)?;
    let tree = oid(tree)?;
    index_equals_tree(&repo, tree)
}

/// Every symlink (`120000`) path in a tree, recursively. The caller applies
/// path-safety and private-path filtering.
pub fn tree_links(root: &Path, tree: &str) -> Result<Vec<String>> {
    fn walk(
        repo: &gix::Repository,
        tree_id: gix::ObjectId,
        prefix: &str,
        out: &mut Vec<String>,
    ) -> Result<()> {
        use gix::object::tree::EntryKind;
        let tree = repo
            .find_tree(tree_id)
            .map_err(|e| anyhow!("COLLABORATION_TREE_UNAVAILABLE: {tree_id}: {e}"))?;
        for entry in tree.iter() {
            let entry = entry.map_err(|e| anyhow!("COLLABORATION_TREE_UNAVAILABLE: {e}"))?;
            let name = std::str::from_utf8(entry.filename().as_ref())?;
            let path = if prefix.is_empty() {
                name.to_owned()
            } else {
                format!("{prefix}/{name}")
            };
            match entry.kind() {
                EntryKind::Tree => walk(repo, entry.object_id(), &path, out)?,
                EntryKind::Link => out.push(path),
                _ => {}
            }
        }
        Ok(())
    }
    let repo = open(root)?;
    let mut out = Vec::new();
    walk(&repo, oid(tree)?, "", &mut out)?;
    Ok(out)
}

/// `git config --bool <key>` equivalent. `None` when the key is unset or not a
/// valid boolean (the native command also fails and callers treat it as unset).
pub fn config_bool(root: &Path, key: &str) -> Result<Option<bool>> {
    let repo = open(root)?;
    Ok(repo.config_snapshot().boolean(key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::git;
    use std::process::Command;

    fn raw_git(root: &Path, args: &[&str]) -> std::process::Output {
        let mut cmd = Command::new("git");
        cmd.current_dir(root)
            .args(["-c", "core.longpaths=true", "-c", "core.quotePath=false"])
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_COMMON_DIR");
        cmd.output().expect("run git")
    }

    fn git_ok(root: &Path, args: &[&str]) -> String {
        let out = raw_git(root, args);
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn init_repo(root: &Path) -> Result<String> {
        fs::create_dir_all(root)?;
        git(root, &["init", "-q", "-b", "main"])?;
        for (k, v) in [
            ("user.name", "diff"),
            ("user.email", "diff@example.invalid"),
            ("commit.gpgSign", "false"),
            ("core.autocrlf", "false"),
        ] {
            git(root, &["config", k, v])?;
        }
        fs::write(root.join("plain.txt"), "plain\n")?;
        fs::write(root.join("base.txt"), "one\ntwo\nthree\n")?;
        fs::write(root.join("run.sh"), "#!/bin/sh\necho hi\n")?;
        git(root, &["add", "plain.txt", "base.txt", "run.sh"])?;
        // Stage an executable blob without relying on a Windows executable bit.
        git(root, &["update-index", "--chmod=+x", "run.sh"])?;
        git(root, &["commit", "-q", "-m", "base"])?;
        git(root, &["rev-parse", "HEAD"])
    }

    #[test]
    fn gix_matches_git_cli_on_normal_linked_worktree_and_symlink_repo() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let main = tmp.path().join("main");
        let head1 = init_repo(&main)?;

        // Standard repository identity.
        let id = repo_identity(&main)?;
        assert_eq!(id.worktree_root, dunce::canonicalize(&main)?);
        assert_eq!(id.head_oid, head1);
        assert_eq!(head_oid(&main)?, head1);
        assert_eq!(id.head_ref.as_deref(), Some("refs/heads/main"));
        assert_eq!(id.head_branch(), Some("main"));
        assert_eq!(
            id.git_dir,
            dunce::canonicalize(git_ok(&main, &["rev-parse", "--absolute-git-dir"]))?
        );
        assert_eq!(
            id.common_git_dir,
            dunce::canonicalize(git_ok(
                &main,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"]
            ))?
        );
        assert!(!id.busy);

        // Executable bit, symlink placeholder and index entries.
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink("plain.txt", main.join("link"))?;
            git(&main, &["add", "link", "run.sh"])?;
            git(&main, &["commit", "-q", "-m", "link"])?;
        }
        #[cfg(windows)]
        {
            git(&main, &["config", "core.symlinks", "false"])?;
            let bytes = b"plain.txt";
            let oid = {
                let mut child = Command::new("git")
                    .current_dir(&main)
                    .args(["hash-object", "-w", "--stdin"])
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .spawn()?;
                use std::io::Write;
                child.stdin.take().unwrap().write_all(bytes)?;
                let out = child.wait_with_output()?;
                assert!(out.status.success());
                String::from_utf8(out.stdout)?.trim().to_owned()
            };
            git(
                &main,
                &[
                    "update-index",
                    "--add",
                    "--cacheinfo",
                    &format!("120000,{oid},link"),
                ],
            )?;
            git(&main, &["commit", "-q", "-m", "link"])?;
            git(&main, &["checkout-index", "-f", "link"])?;
        }
        let cli_stage = git_ok(&main, &["ls-files", "--stage", "-z"]);
        let cli_entries: BTreeMap<String, (String, String)> = cli_stage
            .split_terminator('\0')
            .map(|row| {
                let (meta, name) = row.split_once('\t').unwrap();
                let parts: Vec<_> = meta.split_whitespace().collect();
                (name.to_owned(), (parts[0].to_owned(), parts[1].to_owned()))
            })
            .collect();
        let ours = read_index_entries(&main)?;
        assert_eq!(ours, cli_entries, "index entries must match git ls-files");
        assert_eq!(
            ours.get("run.sh").map(|v| v.0.as_str()),
            Some("100755"),
            "executable mode preserved"
        );
        assert_eq!(
            ours.get("link").map(|v| v.0.as_str()),
            Some("120000"),
            "symlink mode preserved"
        );
        let links = tree_links(&main, &head_tree_oid(&main)?)?;
        assert_eq!(links, vec!["link".to_owned()]);
        assert_eq!(
            head_tree_oid(&main)?,
            git_ok(&main, &["rev-parse", "HEAD^{tree}"])
        );
        assert!(index_matches_head(&main)?);
        assert!(index_matches_tree(&main, &head_tree_oid(&main)?)?);

        // Linked worktree identity + ancestry + busy marker.
        let linked = tmp.path().join("linked");
        git(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature",
                &linked.to_string_lossy(),
            ],
        )?;
        let feature_head = git_ok(&linked, &["rev-parse", "HEAD"]);
        let lid = repo_identity(&linked)?;
        assert_eq!(lid.worktree_root, dunce::canonicalize(&linked)?);
        assert_eq!(lid.head_oid, feature_head);
        assert_eq!(lid.head_ref.as_deref(), Some("refs/heads/feature"));
        assert_eq!(
            lid.git_dir,
            dunce::canonicalize(git_ok(&linked, &["rev-parse", "--absolute-git-dir"]))?
        );
        assert_eq!(lid.common_git_dir, id.common_git_dir);
        assert_ne!(lid.git_dir, lid.common_git_dir);
        assert!(!lid.busy);
        fs::write(lid.git_dir.join("index.lock"), "")?;
        assert!(repo_identity(&linked)?.busy);
        fs::remove_file(lid.git_dir.join("index.lock"))?;
        fs::write(lid.git_dir.join("MERGE_HEAD"), format!("{feature_head}\n"))?;
        assert!(repo_identity(&linked)?.busy);
        fs::remove_file(lid.git_dir.join("MERGE_HEAD"))?;
        assert!(!repo_identity(&linked)?.busy);

        // Ancestry relation matches `git merge-base --is-ancestor` exit codes.
        let ancestor_cases = [
            (head1.as_str(), feature_head.as_str()),
            (feature_head.as_str(), head1.as_str()),
            (head1.as_str(), head1.as_str()),
        ];
        for (a, d) in ancestor_cases {
            let cli = raw_git(&main, &["merge-base", "--is-ancestor", a, d]);
            let ours = is_ancestor(&main, a, d)?;
            assert_eq!(
                Some(ours),
                match cli.status.code() {
                    Some(0) => Some(true),
                    Some(1) => Some(false),
                    _ => None,
                }
            );
        }
        // Annotated tag object ids peel to their commit in both implementations.
        git(&main, &["tag", "-a", "v1", "-m", "tag", &head1])?;
        let tag_oid = git_ok(&main, &["rev-parse", "v1"]);
        let cli = raw_git(
            &main,
            &["merge-base", "--is-ancestor", &tag_oid, &feature_head],
        );
        assert_eq!(
            is_ancestor(&main, &tag_oid, &feature_head)?,
            cli.status.success()
        );
        // Not-a-commit and unknown ids are errors in both implementations.
        assert!(is_ancestor(&main, "0".repeat(40).as_str(), &feature_head).is_err());
        assert!(is_ancestor(&main, &feature_head, &"f".repeat(40)).is_err());

        // Branch upstream configuration matches `git for-each-ref %(upstream)`.
        git(
            &main,
            &[
                "remote",
                "add",
                "origin",
                "https://example.invalid/repo.git",
            ],
        )?;
        git(&main, &["config", "branch.main.remote", "origin"])?;
        git(&main, &["config", "branch.main.merge", "refs/heads/main"])?;
        git(&main, &["update-ref", "refs/remotes/origin/main", &head1])?;
        check_upstream(&main, "main")?;
        check_upstream(&main, "feature")?;
        check_upstream(&main, "absent")?;
        git(&main, &["config", "branch.feature.remote", "."])?;
        git(
            &main,
            &["config", "branch.feature.merge", "refs/heads/main"],
        )?;
        check_upstream(&main, "feature")?;
        git(
            &main,
            &["config", "branch.feature.remote", "missing-remote"],
        )?;
        check_upstream(&main, "feature")?;
        git(&main, &["config", "--unset", "branch.feature.remote"])?;
        git(&main, &["config", "--unset", "branch.feature.merge"])?;
        check_upstream(&main, "feature")?;
        // Detached HEAD has no symbolic ref.
        git(&main, &["checkout", "-q", "--detach", &head1])?;
        let detached = repo_identity(&main)?;
        assert_eq!(detached.head_oid, head1);
        assert_eq!(detached.head_ref, None);
        assert_eq!(detached.head_branch(), None);
        Ok(())
    }

    fn check_upstream(root: &Path, branch: &str) -> Result<()> {
        let reference = format!("refs/heads/{branch}");
        let cli = git_ok(root, &["for-each-ref", "--format=%(upstream)", &reference]);
        let expected = (!cli.is_empty()).then_some(cli);
        assert_eq!(
            branch_upstream(root, branch)?,
            expected,
            "upstream mismatch for {branch}"
        );
        Ok(())
    }

    #[test]
    fn gix_matches_git_for_sha256_repository_and_conflicted_index() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let repo = tmp.path().join("sha256");
        fs::create_dir_all(&repo)?;
        let out = raw_git(
            &repo,
            &["init", "-q", "-b", "main", "--object-format=sha256"],
        );
        if !out.status.success() {
            // Older git installations may not support SHA-256 repositories.
            return Ok(());
        }
        git(&repo, &["config", "user.name", "diff"])?;
        git(&repo, &["config", "user.email", "diff@example.invalid"])?;
        fs::write(repo.join("a.txt"), "one\n")?;
        git(&repo, &["add", "a.txt"])?;
        git(&repo, &["commit", "-q", "-m", "one"])?;
        let head = git_ok(&repo, &["rev-parse", "HEAD"]);
        assert_eq!(head.len(), 64);
        assert_eq!(head_oid(&repo)?, head);
        let id = repo_identity(&repo)?;
        assert_eq!(id.head_oid, head);
        let entries = read_index_entries(&repo)?;
        assert_eq!(entries["a.txt"].1.len(), 64);
        assert_eq!(
            entries,
            git(&repo, &["ls-files", "--stage"])?
                .lines()
                .map(|row| {
                    let (meta, name) = row.split_once('\t').unwrap();
                    let f: Vec<_> = meta.split_whitespace().collect();
                    (name.to_owned(), (f[0].to_owned(), f[1].to_owned()))
                })
                .collect::<BTreeMap<_, _>>()
        );
        assert!(is_ancestor(&repo, &head, &head)?);

        // Create a conflicted index (stages 1/2/3).
        let base = head.clone();
        git(&repo, &["checkout", "-q", "-b", "side"])?;
        fs::write(repo.join("a.txt"), "side\n")?;
        git(&repo, &["commit", "-q", "-am", "side"])?;
        let side = git_ok(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["checkout", "-q", "main"])?;
        fs::write(repo.join("a.txt"), "main\n")?;
        git(&repo, &["commit", "-q", "-am", "main"])?;
        let main_head = git_ok(&repo, &["rev-parse", "HEAD"]);
        let _ = raw_git(&repo, &["merge", "side"]);
        assert!(!raw_git(&repo, &["ls-files", "--stage"]).stdout.is_empty());
        let index = read_index(&repo)?;
        assert!(index.has_conflicts);
        assert!(read_index_entries(&repo).is_err(), "conflicts must fail");
        assert!(is_ancestor(&repo, &base, &main_head)?);
        assert!(!is_ancestor(&repo, &side, &main_head)?);
        Ok(())
    }

    #[test]
    fn validate_ref_name_matches_git_check_ref_format() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        git(tmp.path(), &["init", "-q"])?;
        let names = [
            "refs/heads/main",
            "main",
            "refs/heads/a/b",
            "/refs/heads/x",
            "refs/heads/x/",
            "refs/heads//x",
            "refs/heads/.x",
            "refs/heads/x.lock",
            "refs/heads/x.lock.b",
            "refs/heads/x.locked",
            "refs/heads/x..y",
            "refs/heads/x.",
            "refs/heads/a b",
            "refs/heads/a~b",
            "refs/heads/a^b",
            "refs/heads/a:b",
            "refs/heads/a?b",
            "refs/heads/a*b",
            "refs/heads/a[b",
            "refs/heads/a\\b",
            "refs/heads/a@{b",
            "refs/heads/x@{y",
            "@",
            "refs/heads/@",
            "refs/heads/a@b",
            "refs/heads/x.lock/y",
            "refs/heads/.lock",
            "refs/heads/x.lock.lock",
            "refs/heads/-x",
            "foo/bar",
            "refs/tags/v1.0",
            "refs/heads/功能/分支",
            "refs/heads/a\tb",
            "refs/heads/a\x01b",
            "refs/heads/a\x7fb",
            "refs/heads/a/.b",
            "refs/heads/a/",
            "refs/heads/ ",
            "",
            "refs/heads/a/./b",
            "refs/remotes/origin/main",
        ];
        for name in names {
            let out = raw_git(tmp.path(), &["check-ref-format", name]);
            let cli_ok = out.status.success();
            assert_eq!(
                validate_ref_name(name).is_ok(),
                cli_ok,
                "check-ref-format mismatch for {name:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        Ok(())
    }
}
