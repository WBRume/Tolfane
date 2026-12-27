//! A shell may inspect the joint checkout, never its host Git directory.
//! Build a parentless tree of exactly the pinned, visible paths. No alternate
//! object directories, remotes, working Git config or unreachable history.
use super::*;
use crate::storage::git_bytes;
use std::io::Write;

pub(super) fn prepare(node: &Node, a: &Author, base: &Inventory) -> Result<Option<PathBuf>> {
    if a.document.is_some() || a.repositories.is_empty() {
        return Ok(None);
    }
    let key = digest(&(&a.base, &a.repositories));
    let root = child(&node.root, &format!("node/joint/{}", id(&a.id)?))?;
    fs::create_dir_all(&root)?;
    let target = child(&root, &format!("inspect-{key}"))?;
    if target.is_dir() {
        return Ok(Some(child(&target, ".git")?));
    }
    let tmp = tempfile::tempdir_in(&root)?;
    let dir = tmp.path();
    let env = [
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_AUTHOR_NAME", "Workspace"),
        ("GIT_COMMITTER_NAME", "Workspace"),
        ("GIT_AUTHOR_EMAIL", "workspace@example.invalid"),
        ("GIT_COMMITTER_EMAIL", "workspace@example.invalid"),
    ];
    let run = |args: &[&str], data: &[u8]| git_bytes(node, dir, args, data, &env);
    let format = if a.repositories[0].base_commit_sha.len() == 64 {
        "sha256"
    } else {
        "sha1"
    };
    run(
        &[
            "init",
            "--quiet",
            "--template=",
            "-b",
            "snapshot",
            &format!("--object-format={format}"),
        ],
        &[],
    )?;
    let pack = dir.join(".git/objects/pack/pack");
    let mut index = Vec::new();
    let mut seen = Set::new();
    for repo in &a.repositories {
        let source = trees::checkout(node, a, repo)?;
        let bytes = git_bytes(
            node,
            &source,
            &["ls-tree", "-rz", &repo.base_commit_sha],
            &[],
            &[],
        )?;
        let mut blobs = Vec::new();
        for line in std::str::from_utf8(&bytes)?.split_terminator('\0') {
            let (info, name) = line.split_once('\t').context("Invalid Git tree entry")?;
            let path = repo.key(name);
            let Some(blob) = base.get(&path) else {
                continue;
            };
            trees::check(&path)?;
            let fields: Vec<_> = info.split_whitespace().collect();
            ensure!(
                fields.len() == 3
                    && fields[1] == "blob"
                    && fields[2].len() == a.repositories[0].base_commit_sha.len()
                    && fields[2].bytes().all(|b| b.is_ascii_hexdigit())
                    && seen.insert(path.clone()),
                "Invalid inspection source"
            );
            // Tracked links are regular read-only placeholders in joint-work.
            let mode = if blob.1 { "100755" } else { "100644" };
            writeln!(blobs, "{}", fields[2])?;
            write!(index, "{mode} {}\t{path}\0", fields[2])?;
        }
        if !blobs.is_empty() {
            git_bytes(
                node,
                &source,
                &[
                    "pack-objects",
                    "--no-reuse-delta",
                    "--window=0",
                    "--threads=1",
                    "--quiet",
                    pack.to_str().context("Invalid pack path")?,
                ],
                &blobs,
                &env,
            )?;
        }
    }
    ensure!(seen.len() == base.len(), "Incomplete Git inspection tree");
    run(&["update-index", "-z", "--index-info"], &index)?;
    let tree = run(&["write-tree"], &[])?;
    let commit = run(
        &[
            "commit-tree",
            std::str::from_utf8(&tree)?.trim(),
            "-m",
            "Workspace snapshot",
        ],
        &[],
    )?;
    run(
        &["update-ref", "HEAD", std::str::from_utf8(&commit)?.trim()],
        &[],
    )?;
    fs::rename(dir, &target)?;
    Ok(Some(child(&target, ".git")?))
}
