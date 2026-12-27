//! Operate only on disposable, owned clones. No network or application state.
use anyhow::{Context, Result, ensure};
use rayon::prelude::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
    time::Instant,
};

fn git(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = Command::new("git")
        .current_dir(dir)
        .args([
            "--no-optional-locks",
            "-c",
            "core.hooksPath=NUL",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.longpaths=true",
        ])
        .args(args)
        .output()?;
    ensure!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output.stdout)
}

fn ordinary(path: &Path) -> Result<fs::Metadata> {
    checked(path, fs::symlink_metadata(path)?)
}
fn checked(path: &Path, m: fs::Metadata) -> Result<fs::Metadata> {
    ensure!(m.is_dir() || m.is_file(), "link or special file: {path:?}");
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(m.file_attributes() & 0x400 == 0, "reparse point: {path:?}");
    }
    Ok(m)
}

fn manifest(root: &Path) -> Result<Value> {
    let mut paths = Vec::new();
    let start = Instant::now();
    ordinary(root)?;
    let mut stack = vec![root.to_owned()];
    while let Some(dir) = stack.pop() {
        for item in fs::read_dir(&dir)? {
            let item = item?;
            let path = item.path();
            if checked(&path, item.metadata()?)?.is_dir() {
                stack.push(path);
            } else {
                let rel = path.strip_prefix(root)?;
                if rel != Path::new(".git") {
                    paths.push(rel.to_str().context("non UTF-8 path")?.replace('\\', "/"));
                }
            }
        }
    }
    paths.sort_unstable();
    let walk = start.elapsed().as_secs_f64();
    let hashes = paths
        .par_iter()
        .map(|name| -> Result<_> {
            let file = fs::read(root.join(name))?;
            Ok((file.len() as u64, Sha256::digest(file)))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut h = Sha256::new();
    let mut total = 0;
    for (name, (size, digest)) in paths.iter().zip(hashes) {
        h.update(name.as_bytes());
        h.update([0]);
        h.update(size.to_be_bytes());
        h.update(digest);
        total += size;
    }
    Ok(
        json!({"walk":walk,"hash":start.elapsed().as_secs_f64()-walk,"files":paths.len(),
        "bytes":total,"tree_sha256":format!("{:x}",h.finalize())}),
    )
}

fn clean(source: &Path, root: &Path, branch: &str, head: &str) -> Result<String> {
    let reference = format!("refs/heads/{branch}");
    ensure!(
        ordinary(root)?.is_dir() && ordinary(&root.join(".git"))?.is_file(),
        "not a linked tree"
    );
    let common = git(
        root,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    ensure!(
        Path::new(std::str::from_utf8(&common)?.trim()).canonicalize()?
            == source.join(".git").canonicalize()?,
        "foreign tree"
    );
    ensure!(
        git(root, &["symbolic-ref", "HEAD"])? == format!("{reference}\n").as_bytes()
            && git(root, &["rev-parse", "HEAD"])? == format!("{head}\n").as_bytes(),
        "branch moved"
    );
    let index = git(root, &["ls-files", "-v", "--stage", "-z"])?;
    let mut expected = Vec::new();
    for line in git(source, &["ls-tree", "-rz", head])?
        .split(|&c| c == 0)
        .filter(|s| !s.is_empty())
    {
        let (meta, name) = line.split_at(line.iter().position(|c| *c == b'\t').context("tree")?);
        let mut parts = std::str::from_utf8(meta)?.split(' ');
        let mode = parts.next().context("mode")?;
        ensure!(parts.next() == Some("blob"), "unsupported submodule");
        expected.extend(format!("H {mode} {} 0", parts.next().context("oid")?).bytes());
        expected.extend(name);
        expected.push(0);
    }
    ensure!(
        index == expected,
        "modes, paths, flags, stages or object ids differ"
    );
    let status = git(
        root,
        &[
            "status",
            "--porcelain",
            "--ignored",
            "--untracked-files=all",
        ],
    )?;
    ensure!(
        status.is_empty(),
        "dirty: {}",
        String::from_utf8_lossy(&status[..status.len().min(250)])
    );
    Ok(format!("{:x}", Sha256::digest(&index)))
}

fn create(kind: &str, source: &Path, root: &Path, branch: &str, head: &str) -> Result<f64> {
    ensure!(!root.try_exists()?, "occupied");
    let start = Instant::now();
    if kind == "git" {
        git(
            source,
            &[
                "-c",
                "checkout.workers=10",
                "-c",
                "checkout.thresholdForParallelism=1000",
                "worktree",
                "add",
                "--no-track",
                "-b",
                branch,
                "--",
                root.to_str().context("root")?,
                head,
            ],
        )?;
        return Ok(0.);
    }
    ensure!(kind == "gix", "unknown checkout engine");
    git(source, &["branch", "--no-track", branch, head])?;
    let repo = gix::open(source)?;
    let name = gix::refs::FullName::try_from(format!("refs/heads/{branch}"))?;
    let flag = AtomicBool::new(false);
    let prep = repo.prepare_add_worktree(root, gix::worktree::add::Head::Attached(name), &flag)?;
    let setup = start.elapsed().as_secs_f64();
    let (_, out) = prep.checkout(gix::progress::Discard, &flag)?;
    ensure!(
        out.errors.is_empty() && out.collisions.is_empty(),
        "unsafe checkout: {out:?}"
    );
    Ok(setup)
}

fn main() -> Result<()> {
    let args = env::args().skip(1).collect::<Vec<_>>();
    let [kind, dir, id, head, golden] = args.as_slice() else {
        anyhow::bail!("engine bench-dir slot head sha256")
    };
    ensure!(
        !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric()),
        "slot"
    );
    ensure!(
        head.len() == 40 && head.bytes().all(|b| b.is_ascii_hexdigit()),
        "commit"
    );
    let base = PathBuf::from(dir);
    ensure!(base.is_absolute() && ordinary(&base)?.is_dir(), "base");
    let source = base.join("source");
    let root = base.join(format!("slot-{id}"));
    let branch = format!("workspace/checkout/{id}");
    ensure!(
        ordinary(&source.join(".git"))?.is_dir(),
        "use an isolated clone"
    );
    rayon::ThreadPoolBuilder::new()
        .num_threads(8)
        .build_global()?;
    let start = Instant::now();
    if kind == "claim" {
        // Fail closed after an interrupted claim. Retire this slot, never reissue it.
        fs::File::create_new(base.join(format!("claimed-{id}")))?.sync_all()?;
    }
    let setup = if kind == "claim" || kind == "remove" {
        0.
    } else {
        create(kind, &source, &root, &branch, head)?
    };
    let created = start.elapsed().as_secs_f64();
    let mut result = manifest(&root)?;
    let hashed = start.elapsed().as_secs_f64();
    let index = clean(&source, &root, &branch, head)?;
    result["index"] = json!(index);
    result["prepared"] = json!(setup);
    result["checkout"] = json!(created);
    result["git_checks"] = json!(start.elapsed().as_secs_f64() - hashed);
    result["total"] = json!(start.elapsed().as_secs_f64());
    println!("{result}");
    ensure!(
        (golden == "seed" && kind == "git") || result["tree_sha256"] == *golden,
        "byte mismatch"
    );
    if kind == "remove" {
        git(
            &source,
            &["worktree", "remove", "--", root.to_str().context("path")?],
        )?;
        git(
            &source,
            &["update-ref", "-d", &format!("refs/heads/{branch}"), head],
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_size_same_path_changes_digest_but_git_pointer_is_separate() -> Result<()> {
        let parent = env::temp_dir().join(format!("manifest-check-{}", std::process::id()));
        fs::create_dir(&parent)?;
        let file = parent.join("a.ts");
        let pointer = parent.join(".git");
        fs::write(&file, b"one")?;
        let first = manifest(&parent)?;
        assert_eq!(first["files"], 1);
        fs::write(&pointer, b"pointer")?;
        assert_eq!(manifest(&parent)?["tree_sha256"], first["tree_sha256"]);
        fs::write(&file, b"two")?;
        assert_ne!(manifest(&parent)?["tree_sha256"], first["tree_sha256"]);
        fs::remove_file(file)?;
        fs::remove_file(pointer)?;
        fs::remove_dir(parent)?;
        Ok(())
    }
}
