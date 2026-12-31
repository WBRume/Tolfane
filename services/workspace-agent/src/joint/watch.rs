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

fn sparse(
    node: &Node,
    a: &Author,
    before: &Inventory,
    root: &Path,
    lowers: &[PathBuf],
) -> Result<Inventory> {
    let upper = overlay::author_upper_chain(node, root, lowers)?;
    let cut = changes(node, a, &upper)?;
    // The caller hot-verified this ordered chain against the author's expected
    // scope and logical root once at this stable point before reading upper.
    let anchor = sessions::anchor(node, a)?;
    let mut out = (*anchor).clone();
    let mut bytes = 0;
    let mut dirty = 0u64;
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
        let file = child(root, name)?;
        let meta = file.symlink_metadata()?;
        trees::safe(&meta)?;
        if trees::generated(a, &anchor, name) {
            continue;
        }
        let blob = Blob(trees::fingerprint(&file, &meta)?, trees::mode(&meta));
        if before.get(name) != Some(&blob) {
            dirty += 1;
            bytes += meta.len();
            ensure!(
                bytes <= 32 << 20 && meta.len() <= MAX_WRITE as u64,
                "Write limit exceeded"
            );
            ensure!(
                trees::read_blob(node, &a.id, root, name)?.as_ref() == Some(&blob),
                "Unstable output"
            );
        }
        out.insert(name.clone(), blob);
    }
    let upper_entries = cut.len() as u64;
    crate::trace::add_counter("walk_entries", upper_entries);
    crate::trace::add_counter("bytes_read", bytes);
    ensure!(
        changes(node, a, &upper)? == cut
            && overlay::author_upper_chain(node, root, lowers)? == upper,
        "Concurrent overlay changes"
    );
    eprintln!(
        "workspace-phase task={} scan=O(u) upper_entries={} dirty={} total={}",
        a.id,
        upper_entries,
        dirty,
        out.len()
    );
    Ok(out)
}

pub(super) fn inventory(node: &Node, a: &Author, before: Option<&Inventory>) -> Result<Inventory> {
    let started = std::time::Instant::now();
    if node.strategy == "xfs_reflink" && a.document.is_none() {
        let root = a.work(node)?;
        let scope = trees::chain::scope_key(a);
        if let Some(input) = before {
            let prepared = (|| -> Result<Vec<PathBuf>> {
                let names = overlay::view_lowers(node, &root)?;
                let lowers: Vec<PathBuf> = names
                    .into_iter()
                    .map(|lower| child(&node.root, &lower))
                    .collect::<Result<_>>()?;
                ensure!(
                    lowers
                        .iter()
                        .all(|lower| lower.starts_with(node.root.join("node/layers"))),
                    "Author mount is not a layer chain"
                );
                Ok(lowers)
            })();
            match prepared {
                Ok(lowers) => {
                    // A tampered or foreign layer chain must block the
                    // snapshot, never silently degrade into a physical scan.
                    overlay::verify_chain_for(node, &lowers, &scope, &a.base)?;
                    match sparse(node, a, input, &root, &lowers) {
                        Ok(result) => {
                            eprintln!(
                                "workspace-phase task={} scan=O(u) upper_ms={} paths={}",
                                a.id,
                                started.elapsed().as_millis(),
                                result.len()
                            );
                            return Ok(result);
                        }
                        Err(reason) => {
                            // A lost fresh receipt on a recovered mount may fall
                            // back to a physical scan, but only after proving the
                            // real mount and trusted chain binding still exist.
                            overlay::ensure_mounted_binding(node, &root, &lowers, &scope, &a.base)?;
                            eprintln!("workspace-phase task={} physical_scan={reason}", a.id)
                        }
                    }
                }
                Err(reason) => {
                    // Missing view record or bare mount point must never be
                    // scanned as an empty tree (which would look like deleting
                    // every tracked path). Prove a mounted trusted chain first.
                    overlay::verify_mounted_chain(node, &root, &scope, &a.base)?;
                    eprintln!("workspace-phase task={} physical_scan={reason}", a.id)
                }
            }
        } else {
            // restore/update scan without sparse input still requires a real
            // mounted view bound to this author's chain before full_scan.
            overlay::verify_mounted_chain(node, &root, &scope, &a.base)?;
        }
    }
    trees::full_scan(node, a, before)
}
