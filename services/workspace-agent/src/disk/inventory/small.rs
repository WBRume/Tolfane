//! Overlap cold XFS reads. Only the owner of the task lock publishes
//! immutable objects, their manifest and the stamp cache, in that order.
use super::*;
use rayon::prelude::*;
use std::{
    ffi::CString,
    os::{fd::FromRawFd, unix::ffi::OsStrExt},
};

// Every component is resolved by the kernel, including on the second
// name lookup. Reject symlinks and magic links even if a parent changes
// while the file descriptor is being read. Never retry an unsafe open.
pub(crate) fn checked_open(path: &Path) -> Result<(fs::File, fs::Metadata)> {
    open_regular(path, libc::O_RDONLY | libc::O_NONBLOCK)
}

// A cache hit reads no bytes from the checkout. Resolve the same path
// through openat2 and pin its inode without opening OverlayFS data.
pub(in crate::disk) fn checked_stat(path: &Path) -> Result<fs::Metadata> {
    Ok(open_regular(path, libc::O_PATH)?.1)
}

fn open_regular(path: &Path, flags: i32) -> Result<(fs::File, fs::Metadata)> {
    ensure!(
        path.is_absolute()
            && !path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir)),
        "unsafe capture path"
    );
    let name = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: all fields are u64, zero is valid for reserved flags.
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (flags | libc::O_CLOEXEC | libc::O_NOFOLLOW) as u64;
    how.resolve = libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_NO_MAGICLINKS;
    // SAFETY: name and how stay live for the syscall. A successful
    // descriptor is immediately owned by exactly one File.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            libc::AT_FDCWD,
            name.as_ptr(),
            &how,
            std::mem::size_of_val(&how),
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let file = unsafe { fs::File::from_raw_fd(fd as i32) };
    let meta = file.metadata()?;
    ensure!(meta.is_file(), "unsafe file type");
    Ok((file, meta))
}

// Bounded per node. File reads can block on individual XFS extents.
// Keep them off the joint verification pool and avoid per-task pools.
fn cold_workers() -> Result<&'static rayon::ThreadPool> {
    static IO: std::sync::OnceLock<std::io::Result<rayon::ThreadPool>> = std::sync::OnceLock::new();
    IO.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(8)
            .thread_name(|i| format!("snapshot-io-{i}"))
            .build()
            .map_err(std::io::Error::other)
    })
    .as_ref()
    .map_err(|e| anyhow::anyhow!("snapshot workers: {e}"))
}

pub(super) const LIMIT: usize = 256;
type Entry = (String, PathBuf, Value);

pub(super) fn drain(
    t: &Task,
    batch: &mut batch::Batch,
    pending: &mut Vec<Entry>,
    files: &mut Value,
    next: &mut Value,
) -> Result<()> {
    if pending.is_empty() {
        return Ok(());
    }
    if pending.len() >= LIMIT {
        batch.index_delta(t)?;
    }
    let source = &*batch;
    let prepare = |chunk: &[Entry]| -> Result<Vec<_>> {
        let mut out = Vec::with_capacity(chunk.len());
        for (_, path, meta) in chunk {
            t.check()?;
            let (file, before) = checked_open(path)?;
            ensure!(stamp(&before) == *meta, "file changed before capture");
            let (tmp, hash) = source.small(&file, before.len())?;
            ensure!(
                hash.size == before.len() && stamp(&file.metadata()?) == *meta,
                "file changed during capture"
            );
            out.push((tmp, hash, blobs::mode(&before)));
        }
        Ok(out)
    };
    let prepared = if pending.len() < 16 {
        prepare(pending)?
    } else {
        let parallel = || {
            pending
                .par_chunks(8)
                .map(prepare)
                .collect::<Result<Vec<_>>>()
        };
        let chunks = if source.builder().is_some() {
            cold_workers()?.install(parallel)
        } else {
            parallel()
        }?;
        chunks.into_iter().flatten().collect()
    };
    ensure!(prepared.len() == pending.len(), "incomplete snapshot batch");
    for ((key, path, meta), (tmp, hash, mode)) in pending.drain(..).zip(prepared) {
        t.check()?;
        let hash = if let Some(tmp) = tmp {
            batch.stage(t, tmp, hash)?
        } else {
            hash
        };
        ensure!(
            stamp(&checked_open(&path)?.1) == meta,
            "file changed during capture"
        );
        let item = blobs::entry(&hash, mode);
        next[&key] = json!([meta, item]);
        files[&key] = item;
    }
    Ok(())
}

#[test]
fn kernel_open_rejects_parent_links_leaves_and_non_files() -> Result<()> {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::create_dir(root.join("real"))?;
    fs::write(root.join("real/data"), b"ok")?;
    symlink("real", root.join("link"))?;
    symlink("real/data", root.join("leaf"))?;
    assert!(checked_open(&root.join("link/data")).is_err());
    assert!(checked_open(&root.join("leaf")).is_err());
    assert!(checked_open(&root.join("real")).is_err());
    assert!(checked_open(&root.join("real/../real/data")).is_err());
    assert_eq!(checked_open(&root.join("real/data"))?.1.len(), 2);
    for bad in ["link/data", "leaf", "real", "real/../real/data"] {
        assert!(checked_stat(&root.join(bad)).is_err());
    }
    assert_eq!(checked_stat(&root.join("real/data"))?.len(), 2);
    Ok(())
}
