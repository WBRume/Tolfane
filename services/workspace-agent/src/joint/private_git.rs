//! A private native Git repository. Only the authorized root commit is
//! reachable. No remote, hooks, alternates, host history or shared index.
use super::*;
use crate::storage::{git, git_bytes, reflink};
use std::fs::File;

fn template(node: &Node, scope: &str, hash: &str, repo: &Repo) -> Result<PathBuf> {
    child(
        &node.root,
        &format!(
            "node/git-index/{}",
            digest(&("git-template-v1", scope, hash, &repo.rel_path))
        ),
    )
}

pub(super) fn prime(node: &Node, a: &Author, hash: &str, links: &Set<String>) -> Result<()> {
    let scope = trees::chain::scope_key(a);
    for repo in &a.repositories {
        let path = template(node, &scope, hash, repo)?;
        if path.is_dir() {
            continue;
        }
        let lock = node.lock(&format!("git-input:{scope}:{hash}"));
        let _held = lock.lock();
        if path.is_dir() {
            continue;
        }
        let folder = path.parent().context("Invalid Git seed")?;
        fs::create_dir_all(folder)?;
        let tmp = tempfile::tempdir_in(folder)?;
        let dir = tmp.path();
        let source = trees::checkout(node, a, repo)?;
        let objects = git(
            node,
            &source,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "objects",
            ],
        )?;
        let format = git(node, &source, &["rev-parse", "--show-object-format"])?;
        git(
            node,
            dir,
            &[
                "init",
                "-q",
                "--template=",
                "-b",
                "task",
                &format!("--object-format={format}"),
            ],
        )?;
        let env = [
            ("GIT_ALTERNATE_OBJECT_DIRECTORIES", objects.as_str()),
            ("GIT_AUTHOR_NAME", "Workspace"),
            ("GIT_COMMITTER_NAME", "Workspace"),
            ("GIT_AUTHOR_EMAIL", "workspace@localhost"),
            ("GIT_COMMITTER_EMAIL", "workspace@localhost"),
            ("GIT_AUTHOR_DATE", "2001-01-01T00:00:00Z"),
            ("GIT_COMMITTER_DATE", "2001-01-01T00:00:00Z"),
        ];
        let run = |args: &[&str], input: &[u8]| git_bytes(node, dir, args, input, &env);
        let raw = run(&["ls-tree", "-rz", &repo.base_commit_sha], &[])?;
        let base = sessions::by_hash(node, hash)?;
        let mut index = Vec::new();
        for line in std::str::from_utf8(&raw)?.split_terminator('\0') {
            let (header, name) = line.split_once('\t').context("Invalid Git entry")?;
            let key = repo.key(name);
            if !base.contains_key(&key) {
                continue;
            }
            trees::check(&key)?;
            let header = if links.contains(&key) {
                header.replacen("120000", "100644", 1)
            } else {
                header.to_owned()
            };
            index.extend_from_slice(format!("{header}\t{name}\0").as_bytes());
        }
        run(&["update-index", "-z", "--index-info"], &index)?;
        let tree = String::from_utf8(run(&["write-tree"], &[])?)?;
        let commit = String::from_utf8(run(&["commit-tree", tree.trim()], b"Workspace input\n")?)?;
        run(&["update-ref", "HEAD", commit.trim()], &[])?;
        // Pack just the reachable graph once for every authorized input. The
        // private copy below is an XFS clone, never a hardlink.
        run(
            &[
                "-c",
                "pack.threads=1",
                "-c",
                "pack.compression=1",
                "repack",
                "-ad",
                "--window=0",
            ],
            &[],
        )?;
        git(node, dir, &["fsck", "--connectivity-only", "--no-dangling"])?;
        // Populate stat data against the immutable XFS layer once. Overlay
        // lower files retain their inode, timestamps and size. Git still
        // checks the live stat and falls back to content for changed files.
        let tree = trees::layers::lower(node, &scope, hash)?.join(&repo.rel_path);
        git_bytes(
            node,
            &tree,
            &["update-index", "-q", "--refresh"],
            &[],
            &[
                (
                    "GIT_DIR",
                    dir.join(".git").to_str().context("Invalid Git seed")?,
                ),
                ("GIT_WORK_TREE", tree.to_str().context("Invalid Git input")?),
            ],
        )?;
        fs::rename(dir.join(".git"), path)?;
    }
    Ok(())
}

pub(super) fn commit_parent(node: &Node, a: &Author, work: &Path, head: &str) -> Result<()> {
    for repo in &a.repositories {
        let dir = work.join(&repo.rel_path);
        git(node, &dir, &["add", "-f", "-A", "--", "."])?;
        git_bytes(
            node,
            &dir,
            &[
                "-c",
                "user.name=Workspace",
                "-c",
                "user.email=workspace@localhost",
                "commit",
                "--allow-empty",
                "-qm",
                head,
            ],
            &[],
            &[
                ("GIT_AUTHOR_DATE", "2001-01-01T00:00:00Z"),
                ("GIT_COMMITTER_DATE", "2001-01-01T00:00:00Z"),
            ],
        )?;
    }
    Ok(())
}

pub(super) fn install(node: &Node, a: &Author, work: &Path) -> Result<()> {
    prime(node, a, &a.base, &a.links)?;
    let scope = trees::chain::scope_key(a);
    for repo in &a.repositories {
        let src = template(node, &scope, &a.base, repo)?;
        let dest = child(work, &repo.key(".git"))?;
        ensure!(!dest.try_exists()?, "Git directory already present");
        fs::create_dir_all(&dest)?;
        for ent in walkdir::WalkDir::new(&src).min_depth(1).follow_links(false) {
            let ent = ent?;
            let path = dest.join(ent.path().strip_prefix(&src)?);
            if ent.file_type().is_dir() {
                fs::create_dir(path)?;
                continue;
            }
            trees::safe(&ent.metadata()?)?;
            let input = File::open(ent.path())?;
            let out = File::create_new(&path)?;
            if input.metadata()?.len() > 0 {
                reflink(&input, &out)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Settings;

    #[test]
    fn template_paths_are_scoped_and_never_probe_legacy_hash_paths() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let node = Node::open(Settings::testing(dir.path().to_owned(), "worktree"))?;
        let repo = Repo {
            task_repository_id: String::new(),
            repository_id: None,
            rel_path: "shop".into(),
            repo_url: "https://example.invalid/repo.git".into(),
            branch_name: "main".into(),
            base_commit_sha: "a".repeat(40),
        };
        let hash = "b".repeat(64);
        let a = template(&node, "scope-a", &hash, &repo)?;
        let b = template(&node, "scope-b", &hash, &repo)?;
        let legacy = child(
            &node.root,
            &format!(
                "node/git-index/{}",
                digest(&(hash.as_str(), &repo.rel_path))
            ),
        )?;
        assert_ne!(a, b);
        assert_ne!(a, legacy);
        assert_ne!(b, legacy);
        fs::create_dir_all(&a)?;
        assert!(a.is_dir());
        assert!(!b.is_dir(), "one scope's template must not satisfy another");
        assert!(!legacy.exists());
        Ok(())
    }
}
