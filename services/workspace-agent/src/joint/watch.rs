//! A private OverlayFS upper is the kernel's cumulative write set. Only use
//! it with a live mount receipt and a sealed lower. Never infer deletions from
//! a missing upper entry or trust the task's own Git index.
use super::*;
use crate::overlay;
use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};

fn ordinary(path: &Path) -> Result<()> {
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: path lives through the call and names is a writable buffer.
    // XFS records provenance on ordinary copy-ups. Accept only those kernel
    // bookkeeping names. Opacity, redirection and whiteouts require a walk.
    let mut names = [0u8; 512];
    let size = unsafe { libc::llistxattr(path.as_ptr(), names.as_mut_ptr().cast(), names.len()) };
    ensure!(size >= 0, "Unreadable overlay attributes");
    for key in names[..size as usize]
        .split(|c| *c == 0)
        .filter(|n| !n.is_empty())
    {
        ensure!(
            matches!(
                key,
                b"user.overlay.uuid" | b"user.overlay.origin" | b"user.overlay.impure"
            ),
            "Special overlay entry"
        );
    }
    Ok(())
}

type Cut = Map<String, (u64, u64, i64, i64, u32)>;

fn changes(node: &Node, author: &Author, upper: &Path) -> Result<Cut> {
    let mut cut = Cut::new();
    for item in walkdir::WalkDir::new(upper)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            !(e.file_type().is_dir()
                && e.file_name() == ".git"
                && author
                    .repositories
                    .iter()
                    .any(|repo| e.path() == upper.join(repo.key(".git"))))
        })
    {
        ensure!(!node.cancelled(), "Cancelled");
        let item = item?;
        ordinary(item.path())?;
        let name = item
            .path()
            .strip_prefix(upper)?
            .to_str()
            .context("Non UTF-8 path")?;
        if !name.is_empty() {
            trees::check(name)?;
        }
        let meta = item.metadata()?;
        if !meta.is_dir() {
            trees::safe(&meta)?;
        }
        cut.insert(
            name.to_owned(),
            (
                meta.ino(),
                meta.len(),
                meta.ctime(),
                meta.ctime_nsec(),
                meta.mode(),
            ),
        );
    }
    Ok(cut)
}

fn sparse(node: &Node, a: &Author, before: &Inventory) -> Result<Inventory> {
    let root = a.work(node)?;
    let layer = trees::layers::lower(node, &a.base)?;
    let upper = overlay::author_upper(node, &root, &layer)?;
    let cut = changes(node, a, &upper)?;
    overlay::verify_layer(node, &layer)?;
    let anchor = sessions::anchor(node, a)?;
    let mut out = (*anchor).clone();
    let mut bytes = 0;
    for (name, (_, _, _, _, mode)) in &cut {
        if mode & libc::S_IFMT == libc::S_IFDIR {
            ensure!(!out.contains_key(name), "Directory replaced a file");
            continue;
        }
        let prefix = format!("{name}/");
        ensure!(
            !out.range(prefix.clone()..)
                .next()
                .is_some_and(|(k, _)| k.starts_with(&prefix)),
            "File replaced directory"
        );
        let file = child(&root, name)?;
        let meta = file.symlink_metadata()?;
        trees::safe(&meta)?;
        if trees::generated(a, &anchor, name) {
            continue;
        }
        let blob = Blob(trees::fingerprint(&file, &meta)?, trees::mode(&meta));
        if before.get(name) != Some(&blob) {
            bytes += meta.len();
            ensure!(
                bytes <= 32 << 20 && meta.len() <= MAX_WRITE as u64,
                "Write limit exceeded"
            );
            ensure!(
                trees::read_blob(node, &a.id, &root, name)?.as_ref() == Some(&blob),
                "Unstable output"
            );
        }
        out.insert(name.clone(), blob);
    }
    ensure!(
        changes(node, a, &upper)? == cut && overlay::author_upper(node, &root, &layer)? == upper,
        "Concurrent overlay changes"
    );
    Ok(out)
}

pub(super) fn inventory(node: &Node, a: &Author, before: Option<&Inventory>) -> Result<Inventory> {
    let started = std::time::Instant::now();
    if node.strategy == "xfs_reflink" && a.document.is_none() {
        if let Some(input) = before {
            match sparse(node, a, input) {
                Ok(result) => {
                    eprintln!(
                        "workspace-phase task={} upper_ms={} paths={}",
                        a.id,
                        started.elapsed().as_millis(),
                        result.len()
                    );
                    return Ok(result);
                }
                Err(reason) => eprintln!("workspace-phase task={} physical_scan={reason}", a.id),
            }
        }
    }
    trees::full_scan(node, a, before)
}
