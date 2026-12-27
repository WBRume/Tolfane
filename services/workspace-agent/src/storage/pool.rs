//! XFS reflink checkout templates. An index belongs exclusively to one checkout.
use super::*;

#[cfg(target_os = "linux")]
pub(crate) mod seal;
#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use sha2::Digest;
    use std::{
        fs::File,
        io::{Read, Write},
        os::{fd::AsRawFd, unix::fs::MetadataExt},
    };

    fn mount(path: &Path) -> Result<(u64, u64)> {
        const XFS_SUPER_MAGIC: u64 = 0x58465342;
        let handle = File::open(path)?;
        let fd = handle.as_raw_fd();
        let info = fs::read_to_string(format!("/proc/self/fdinfo/{fd}"))?;
        let id = info
            .lines()
            .find_map(|line| line.strip_prefix("mnt_id:")?.trim().parse::<u64>().ok())
            .context("Missing mount identifier")?;
        let mut volume = std::mem::MaybeUninit::<libc::statfs>::zeroed();
        // SAFETY: the descriptor remains open and fstatfs fills the supplied statfs buffer on success.
        let volume = unsafe {
            if libc::fstatfs(fd, volume.as_mut_ptr()) != 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            volume.assume_init()
        };
        ensure!(
            volume.f_type as u64 == XFS_SUPER_MAGIC,
            "xfs_reflink requires XFS"
        );
        Ok((id, handle.metadata()?.dev()))
    }
    pub(crate) fn ficlone(from: &File, to: &File) -> Result<()> {
        // SAFETY: FICLONE takes the source descriptor by value. Both descriptors outlive the syscall.
        if unsafe { libc::ioctl(to.as_raw_fd(), libc::FICLONE, from.as_raw_fd()) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(())
    }
    pub(super) fn copy(source: &Path, target: &Path) -> Result<()> {
        let input = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(source)?;
        let meta = input.metadata()?;
        ensure!(meta.is_file(), "Invalid template");
        let output = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(meta.mode() & 0o777)
            .open(target)?;
        // FICLONE needs a new extent mapping even for one short text file.
        // Copy up to two pages into a fresh private inode. Those bytes are
        // then hot for the independent initial snapshot reader.
        if meta.len() <= 8192 {
            let mut buf = [0u8; 8192];
            let bytes = &mut buf[..meta.len() as usize];
            (&input).read_exact(bytes)?;
            (&output).write_all(bytes)?;
        } else {
            crate::storage::reflink(&input, &output)?;
            // A reflink has a private page cache. Submit bounded asynchronous
            // readahead during checkout for files the cut will immediately
            // hash. This is only a hint: never treat residency as evidence.
            if meta.len() <= crate::disk::pack::LIMIT {
                // SAFETY: output owns the open fd for the entire call.
                let _ = unsafe {
                    libc::posix_fadvise(
                        output.as_raw_fd(),
                        0,
                        meta.len() as _,
                        libc::POSIX_FADV_WILLNEED,
                    )
                };
            }
        }
        let after = input.metadata()?;
        let installed = output.metadata()?;
        ensure!(
            installed.len() == meta.len()
                && after.len() == meta.len()
                && after.ctime() == meta.ctime()
                && after.ctime_nsec() == meta.ctime_nsec(),
            "Template changed during checkout"
        );
        if installed.mode() != meta.mode() {
            output.set_permissions(meta.permissions())?;
        }
        Ok(())
    }
    use std::os::unix::fs::OpenOptionsExt;
    pub(super) fn tree(node: &Node, from: &Path, to: &Path) -> Result<()> {
        ensure!(mount(from)? == mount(to)?, "Cross-volume template");
        let root_dev = from.metadata()?.dev();
        // The producer creates parents in order. All readers must finish
        // before the new index is stamped or the template can be published.
        let (send, recv) = std::sync::mpsc::sync_channel::<(PathBuf, PathBuf)>(64);
        let queue = std::sync::Arc::new(parking_lot::Mutex::new(recv));
        std::thread::scope(move |scope| -> Result<()> {
            let readers = std::array::from_fn::<_, 4, _>(|_| {
                let queue = queue.clone();
                scope.spawn(move || -> Result<()> {
                    loop {
                        let job = queue.lock().recv();
                        let Ok((src, dst)) = job else { return Ok(()) };
                        checkpoint(node)?;
                        copy(&src, &dst)?;
                    }
                })
            });
            drop(queue);
            for entry in walkdir::WalkDir::new(from).min_depth(1).follow_links(false) {
                checkpoint(node)?;
                let entry = entry?;
                let source = entry.path();
                let name = source.strip_prefix(from)?;
                let destination = to.join(name);
                ensure!(
                    source.symlink_metadata()?.dev() == root_dev && !name.starts_with(".git"),
                    "Unexpected template entry"
                );
                if entry.file_type().is_dir() {
                    fs::create_dir(&destination)?;
                } else if entry.file_type().is_symlink() {
                    std::os::unix::fs::symlink(fs::read_link(source)?, destination)?
                } else {
                    ensure!(entry.file_type().is_file(), "Invalid template");
                    send.send((source.to_owned(), destination))
                        .context("Copy interrupted")?;
                }
            }
            drop(send);
            for reader in readers {
                reader
                    .join()
                    .map_err(|_| anyhow!("Checkout copy failed"))??;
            }
            Ok(())
        })
    }
    pub(crate) fn check_volume(node: &Node) -> Result<()> {
        let volume = mount(&node.root)?;
        let mut src = tempfile::tempfile_in(node.root.join("templates"))?;
        let payload = [0x83u8; 8192];
        src.write_all(&payload)?;
        src.flush()?;
        for &name in NAMESPACES {
            let dest = child(&node.root, name)?;
            ensure!(
                mount(&dest)? == volume,
                "All node directories must reside on the same XFS mount"
            );
            let mut file = tempfile::tempfile_in(dest)?;
            ficlone(&src, &file).context("FICLONE is not supported by this XFS volume")?;
            let mut bytes = [0u8; 8192];
            file.read_exact(&mut bytes)?;
            ensure!(bytes == payload, "FICLONE produced unexpected bytes");
        }
        let probe = tempfile::tempdir_in(node.root.join("templates"))?;
        let dir = probe.path();
        git(node, dir, &["init", "--quiet", "--object-format=sha1"])?;
        let file = dir.join("probe.bin");
        let touch = |data: &[u8]| -> Result<()> {
            let mut out = File::create(&file)?;
            out.write_all(data)?;
            out.set_modified(UNIX_EPOCH + Duration::from_secs(1))?;
            Ok(())
        };
        touch(b"\0old")?;
        git_bytes(
            node,
            dir,
            &["-c", "core.splitIndex=false", "add", "--", "probe.bin"],
            &[],
            &[("GIT_INDEX_VERSION", "2")],
        )?;
        touch(b"\0new")?;
        let stat = file.metadata()?;
        let index = dir.join(".git/index");
        let mut data = fs::read(&index)?;
        ensure!(data.len() >= 92, "Invalid probe index");
        data.truncate(data.len() - 20);
        put(&mut data, 12, stat.ctime() as u32);
        put(&mut data, 16, stat.ctime_nsec() as u32 ^ 1);
        data.extend(sha1::Sha1::digest(&data));
        fs::write(&index, data)?;
        ensure!(
            git(
                node,
                dir,
                &[
                    "-c",
                    "core.checkStat=default",
                    "-c",
                    "core.trustctime=true",
                    "diff-files",
                    "--name-only",
                    "--",
                    "probe.bin"
                ]
            )? == "probe.bin",
            "XFS requires a Git binary built with USE_NSEC"
        );
        Ok(())
    }
    fn put(data: &mut [u8], offset: usize, value: u32) {
        data[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
    }
    pub(super) fn stamp(source: &Path, target: &Path, worktree: &Path, algo: &str) -> Result<()> {
        let mut bytes = fs::read(source)?;
        let hash_len = match algo {
            "sha1" => 20,
            "sha256" => 32,
            _ => return Err(anyhow!("Unsupported index algorithm")),
        };
        ensure!(
            bytes.len() >= 12 + hash_len && bytes.starts_with(b"DIRC\0\0\0\x02"),
            "Invalid index format"
        );
        let digest = |b: &[u8]| {
            if hash_len == 20 {
                sha1::Sha1::digest(b).to_vec()
            } else {
                sha2::Sha256::digest(b).to_vec()
            }
        };
        let size = bytes.len() - hash_len;
        ensure!(
            digest(&bytes[..size]) == bytes[size..],
            "Template index checksum mismatch"
        );
        let count = u32::from_be_bytes(bytes[8..12].try_into()?);
        let mut offset = 12;
        for _ in 0..count {
            let start = offset + 42 + hash_len;
            ensure!(start < size, "Truncated cache entry");
            let length = bytes[start..size]
                .iter()
                .position(|&c| c == 0)
                .context("Invalid index name")?;
            let name = std::str::from_utf8(&bytes[start..start + length])?;
            let rel = workspace_core::rel(name)?;
            ensure!(
                !rel.split('/').any(|s| s.eq_ignore_ascii_case(".git")),
                "Invalid index path"
            );
            let m = worktree.join(rel).symlink_metadata()?;
            for (n, value) in [
                m.ctime() as u32,
                m.ctime_nsec() as u32,
                m.mtime() as u32,
                m.mtime_nsec() as u32,
                m.dev() as u32,
                m.ino() as u32,
            ]
            .into_iter()
            .enumerate()
            {
                put(&mut bytes, offset + n * 4, value);
            }
            put(&mut bytes, offset + 28, m.uid());
            put(&mut bytes, offset + 32, m.gid());
            put(&mut bytes, offset + 36, m.size() as u32);
            offset += (start + length + 1 - offset).next_multiple_of(8);
        }
        ensure!(offset <= size, "Invalid index length");
        bytes.truncate(offset);
        bytes.extend(digest(&bytes));
        absolute(target)?;
        let path = target.with_extension("lock");
        let mut handle = File::create_new(&path)?;
        let result = (|| -> Result<()> {
            handle.write_all(&bytes)?;
            handle.sync_all()?;
            drop(handle);
            fs::rename(&path, target)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(path);
        }
        result
    }
}
#[cfg(target_os = "linux")]
pub(crate) use linux::{check_volume, ficlone as reflink};
#[cfg(not(target_os = "linux"))]
pub(super) fn check_volume(_: &Node) -> Result<()> {
    Err(anyhow!("XFS requires Linux"))
}

#[cfg(target_os = "linux")]
fn template(
    node: &Node,
    base: &Path,
    oid: &str,
    work: Option<&Path>,
    historical: bool,
) -> Result<()> {
    ensure!(git::oid(oid), "Invalid commit");
    let key = pathstr(base)?
        .rsplit('/')
        .next()
        .context("Missing base")?
        .get(..64)
        .context("Invalid key")?;
    let lock = node.lock(&format!("pool:{key}"));
    let _guard = acquire(node, &lock)?;
    let pool = scoped(node, "templates", key)?;
    fs::create_dir_all(&pool)?;
    let target = child(&pool, oid)?;
    let algorithm = git(node, base, &["rev-parse", "--show-object-format"])?;
    let mut templates = Vec::new();
    for p in fs::read_dir(&pool)? {
        let path = p?.path();
        if !link(&path.symlink_metadata()?)
            && path.is_dir()
            && path
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(git::oid)
            && child(&path, ".ready")?.is_file()
        {
            templates.push(path)
        }
    }
    if !templates.contains(&target) {
        let tmp = tempfile::Builder::new()
            .prefix(".building-")
            .tempdir_in(&pool)?;
        let path = tmp.path().join("entry");
        let tree = path.join("tree");
        let index = path.join("index");
        fs::create_dir_all(&tree)?;
        let mut best = None;
        let mut cost = usize::MAX;
        for donor in &templates {
            let from = donor
                .file_name()
                .and_then(|s| s.to_str())
                .context("Invalid template name")?;
            if let Ok(names) = git_bytes(
                node,
                base,
                &[
                    "diff",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-renames",
                    "--name-only",
                    "-z",
                    from,
                    oid,
                ],
                &[],
                &[],
            ) {
                let changes = names.iter().filter(|&&b| b == 0).count();
                if changes < cost {
                    best = Some(donor);
                    cost = changes;
                }
            }
        }
        if let Some(donor) = best {
            seal::verify(node, donor)?;
            linux::tree(node, &child(donor, "tree")?, &tree)?;
            linux::stamp(&child(donor, "index")?, &index, &tree, &algorithm)?;
        }
        let env = [
            ("GIT_INDEX_FILE", pathstr(&index)?),
            ("GIT_INDEX_VERSION", "2"),
        ];
        let gitdir = pathstr(base)?;
        let worktree = pathstr(&tree)?;
        git_bytes(
            node,
            base,
            &[
                "--git-dir",
                gitdir,
                "--work-tree",
                worktree,
                "-c",
                "core.splitIndex=false",
                "read-tree",
                "--reset",
                "-u",
                oid,
            ],
            &[],
            &env,
        )?;
        git_bytes(
            node,
            base,
            &[
                "--git-dir",
                gitdir,
                "--work-tree",
                worktree,
                "update-index",
                "--index-version",
                "2",
            ],
            &[],
            &env,
        )?;
        fs::write(path.join(".ready"), seal::signature(node, &path, oid)?)?;
        fs::rename(&path, &target)?;
        if !historical {
            templates.sort_by_key(|p| {
                p.join(".ready")
                    .symlink_metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(UNIX_EPOCH)
            });
            let mut excess = templates
                .len()
                .saturating_sub(node.template_limit.max(1) - 1);
            for old in templates {
                if excess == 0 {
                    break;
                }
                if !crate::overlay::pinned(node, &old)? {
                    fs::remove_dir_all(old)?;
                    excess -= 1;
                }
            }
        }
    } else {
        seal::verify(node, &target)?;
    }
    let source = &target;
    fs::OpenOptions::new()
        .write(true)
        .open(child(source, ".ready")?)?
        .set_modified(SystemTime::now())?;
    if let Some(work) = work {
        if work.starts_with(node.root.join("tasks")) {
            crate::overlay::attach(node, work, &child(source, "tree")?)?;
        } else {
            linux::tree(node, &child(source, "tree")?, work)?;
        }
        let index = PathBuf::from(git(
            node,
            work,
            &["rev-parse", "--path-format=absolute", "--git-path", "index"],
        )?);
        ensure!(
            index.starts_with(base.join("worktrees")),
            "Index outside repository"
        );
        linux::stamp(&child(source, "index")?, &index, work, &algorithm)?;
    }
    Ok(())
}
pub(super) fn prepare(
    node: &Node,
    base: &Path,
    oid: &str,
    work: Option<&Path>,
    historical: bool,
) -> Result<()> {
    if xfs(node) {
        #[cfg(target_os = "linux")]
        return template(node, base, oid, work, historical);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (base, historical);
            return Err(anyhow!("Unsupported volume"));
        }
    }
    if let Some(root) = work {
        git(node, root, &["reset", "--hard", oid])?;
    }
    Ok(())
}
pub fn populate(node: &Node, base: &Path, checkout: &Path, oid: &str) -> Result<()> {
    verify(node, base, checkout)?;
    validate_commit(node, base, oid)?;
    prepare(node, base, oid, Some(checkout), false)
}
