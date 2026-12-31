use crate::common::*;
use std::collections::BTreeMap;
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Stamp {
    pub size: u64,
    write: u64,
    change: u64,
    created: u64,
    pub file_id: u64,
}
impl Stamp {
    pub fn reliable(&self) -> bool {
        self.file_id != 0 && self.change != 0 && self.write != 0
    }
}

/// Reliable identity stamp of one regular file. The binding cache uses this
/// (path + NTFS change/write/created time + file id + size) to invalidate on
/// any external write, replacement or metadata change without re-reading data.
pub fn file_stamp(path: &Path) -> Option<Stamp> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Storage::FileSystem::*;
        const FILE_READ_ATTRIBUTES: u32 = 0x80;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            return None;
        }
        let mut basic = FILE_BASIC_INFO::default();
        let mut standard = FILE_STANDARD_INFO::default();
        let mut identity = FILE_ID_INFO::default();
        let a = unsafe {
            GetFileInformationByHandleEx(
                handle,
                FileBasicInfo,
                (&mut basic as *mut FILE_BASIC_INFO).cast(),
                std::mem::size_of::<FILE_BASIC_INFO>() as u32,
            )
        };
        let b = unsafe {
            GetFileInformationByHandleEx(
                handle,
                FileStandardInfo,
                (&mut standard as *mut FILE_STANDARD_INFO).cast(),
                std::mem::size_of::<FILE_STANDARD_INFO>() as u32,
            )
        };
        let c = unsafe {
            GetFileInformationByHandleEx(
                handle,
                FileIdInfo,
                (&mut identity as *mut FILE_ID_INFO).cast(),
                std::mem::size_of::<FILE_ID_INFO>() as u32,
            )
        };
        unsafe { CloseHandle(handle) };
        if a == 0 || b == 0 || c == 0 {
            return None;
        }
        if basic.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 || standard.Directory {
            return None;
        }
        let mut raw = [0u8; 8];
        raw.copy_from_slice(&identity.FileId.Identifier[..8]);
        let file_id = u64::from_le_bytes(raw);
        // Same 64-bit NTFS file reference exposed in FILE_ID_BOTH_DIR_INFO.
        Some(Stamp {
            size: standard.EndOfFile as u64,
            write: basic.LastWriteTime as u64,
            change: basic.ChangeTime as u64,
            created: basic.CreationTime as u64,
            file_id,
        })
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = fs::symlink_metadata(path).ok()?;
        if link(&m) || !m.is_file() {
            return None;
        }
        Some(Stamp {
            size: m.len(),
            write: (m.mtime() as u64)
                .wrapping_mul(1_000_000_000)
                .wrapping_add(m.mtime_nsec() as u64),
            change: (m.ctime() as u64)
                .wrapping_mul(1_000_000_000)
                .wrapping_add(m.ctime_nsec() as u64),
            created: m.dev(),
            file_id: m.ino(),
        })
    }
}
// Hold the ancestor chain while descending. A directory handle without
// SHARE_DELETE prevents an IDE rename from substituting another parent.
// OPEN_REPARSE_POINT and the handle metadata check apply to every level.
#[cfg(windows)]
pub struct Directories {
    root: PathBuf,
    stack: Vec<(PathBuf, fs::File)>,
}
#[cfg(windows)]
impl Directories {
    pub fn new(root: &Path) -> Result<Self> {
        let root = absolute(root)?;
        Ok(Self {
            root,
            stack: Vec::new(),
        })
    }
    pub fn enter(&mut self, relative: &str) -> Result<Option<&fs::File>> {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::*;
        let target = self.root.join(relative);
        while self
            .stack
            .last()
            .is_some_and(|(p, _)| !target.starts_with(p))
        {
            self.stack.pop();
        }
        loop {
            let next = match self.stack.last() {
                Some((p, _)) if p == &target => break,
                Some((p, _)) => {
                    let Some(std::path::Component::Normal(name)) =
                        target.strip_prefix(p)?.components().next()
                    else {
                        bail!("INVALID_RELATIVE_PATH")
                    };
                    p.join(name)
                }
                None => self.root.clone(),
            };
            let handle = match fs::OpenOptions::new()
                .access_mode(FILE_LIST_DIRECTORY)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
                .open(&next)
            {
                Ok(v) => v,
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                    ) =>
                {
                    return Ok(None)
                }
                Err(e) => return Err(e.into()),
            };
            let m = handle.metadata()?;
            ensure!(!link(&m), "COLLABORATION_SYMLINK_UNSUPPORTED");
            if !m.is_dir() {
                return Ok(None);
            }
            self.stack.push((next, handle));
        }
        Ok(self.stack.last().map(|v| &v.1))
    }
}
#[cfg(windows)]
fn enumerate(handle: &fs::File) -> Result<BTreeMap<String, Option<Stamp>>> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::*;
    let mut out = BTreeMap::new();
    let mut buffer = vec![0u64; 8192];
    loop {
        // FILE_ID_BOTH_DIR_INFO records have 8-byte alignment, a variable UTF-16 name and a zero tail offset.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                handle.as_raw_handle(),
                FileIdBothDirectoryInfo,
                buffer.as_mut_ptr().cast(),
                65536,
            )
        };
        if ok == 0 {
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() == Some(18) {
                break;
            }
            return Err(e.into());
        }
        let mut offset = 0usize;
        loop {
            ensure!(
                offset % 8 == 0 && offset + std::mem::size_of::<FILE_ID_BOTH_DIR_INFO>() <= 65536,
                "INVALID_CHECKOUT_METADATA"
            );
            const NAME: usize = std::mem::offset_of!(FILE_ID_BOTH_DIR_INFO, FileName);
            let ptr = unsafe { buffer.as_ptr().cast::<u8>().add(offset) };
            let entry = unsafe { &*ptr.cast::<FILE_ID_BOTH_DIR_INFO>() };
            let len = entry.FileNameLength as usize;
            ensure!(
                len % 2 == 0 && offset + NAME + len <= 65536,
                "INVALID_CHECKOUT_METADATA"
            );
            let name = String::from_utf16_lossy(unsafe {
                std::slice::from_raw_parts(ptr.add(NAME).cast::<u16>(), len / 2)
            });
            if entry.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                out.insert(name, None);
            } else if entry.FileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
                out.insert(
                    name,
                    Some(Stamp {
                        size: entry.EndOfFile as u64,
                        change: entry.ChangeTime as u64,
                        write: entry.LastWriteTime as u64,
                        created: entry.CreationTime as u64,
                        file_id: entry.FileId as u64,
                    }),
                );
            }
            if entry.NextEntryOffset == 0 {
                break;
            }
            ensure!(entry.NextEntryOffset >= 68, "INVALID_CHECKOUT_METADATA");
            offset += entry.NextEntryOffset as usize;
        }
    }
    Ok(out)
}
#[cfg(unix)]
fn enumerate(dir: &Path) -> Result<BTreeMap<String, Option<Stamp>>> {
    use std::os::unix::fs::MetadataExt;
    let mut out = BTreeMap::new();
    for entry in fs::read_dir(dir)? {
        let e = entry?;
        let m = e.path().symlink_metadata()?;
        if m.is_dir() {
            continue;
        }
        out.insert(
            e.file_name().to_string_lossy().into_owned(),
            (!link(&m)).then_some(Stamp {
                size: m.len(),
                write: (m.mtime() as u64)
                    .wrapping_mul(1_000_000_000)
                    .wrapping_add(m.mtime_nsec() as u64),
                change: (m.ctime() as u64)
                    .wrapping_mul(1_000_000_000)
                    .wrapping_add(m.ctime_nsec() as u64),
                created: m.dev(),
                file_id: m.ino(),
            }),
        );
    }
    Ok(out)
}
pub fn inventory<'a>(
    root: &Path,
    names: impl Iterator<Item = &'a String>,
) -> Result<BTreeMap<String, Stamp>> {
    let mut groups: BTreeMap<&str, Vec<(&str, &String)>> = BTreeMap::new();
    for name in names {
        let (dir, leaf) = name.rsplit_once('/').unwrap_or(("", name));
        groups.entry(dir).or_default().push((leaf, name));
    }
    // Keep each parent/child chain on one worker. Every entry still passes
    // through the handle-based reparse, identity and ChangeTime checks.
    let groups = groups.into_iter().collect::<Vec<_>>();
    let scan = |part: &[(&str, Vec<(&str, &String)>)]| -> Result<BTreeMap<String, Stamp>> {
        let mut out = BTreeMap::new();
        #[cfg(windows)]
        let mut parents = Directories::new(root)?;
        for (dir, files) in part {
            #[cfg(windows)]
            let mut entries = match parents.enter(dir)? {
                Some(handle) => enumerate(handle)?,
                None => continue,
            };
            #[cfg(unix)]
            let mut entries = {
                let path = root.join(dir);
                let path = match absolute(&path) {
                    Ok(p) => p,
                    Err(e)
                        if e.downcast_ref::<std::io::Error>()
                            .is_some_and(|e| e.kind() == std::io::ErrorKind::NotADirectory) =>
                    {
                        continue
                    }
                    Err(_) => bail!("COLLABORATION_SYMLINK_UNSUPPORTED"),
                };
                if !path.is_dir() {
                    continue;
                }
                enumerate(&path)?
            };
            for &(leaf, name) in files {
                if let Some(m) = entries.remove(leaf) {
                    out.insert(
                        name.clone(),
                        m.context("COLLABORATION_SYMLINK_UNSUPPORTED")?,
                    );
                }
            }
        }
        Ok(out)
    };
    if groups.len() < 96 {
        return scan(&groups);
    }
    std::thread::scope(|scope| {
        let width = groups.len().div_ceil(6);
        let mut threads = vec![];
        for chunk in groups.chunks(width) {
            threads.push(std::thread::Builder::new().spawn_scoped(scope, move || scan(chunk))?);
        }
        let mut all = BTreeMap::new();
        for thread in threads {
            all.append(&mut thread.join().map_err(|_| anyhow!("目录核验中断"))??);
        }
        Ok(all)
    })
}
