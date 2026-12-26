use crate::common::*;
use std::collections::BTreeMap;
#[derive(Clone, PartialEq, Eq)]
pub struct Stamp {
    pub size: u64,
    write: u64,
    change: u64,
    created: u64,
}
#[cfg(windows)]
fn enumerate(dir: &Path) -> Result<BTreeMap<String, Option<Stamp>>> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::*;
    let handle = fs::OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY)
        .share_mode(7)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir)?;
    let m = handle.metadata()?;
    ensure!(m.is_dir() && !link(&m), "COLLABORATION_SYMLINK_UNSUPPORTED");
    let mut out = BTreeMap::new();
    let mut buffer = vec![0u64; 8192];
    loop {
        // FILE_FULL_DIR_INFO records have 8-byte alignment, a variable UTF-16 name and a zero tail offset.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                handle.as_raw_handle(),
                FileFullDirectoryInfo,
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
                offset % 8 == 0 && offset + std::mem::size_of::<FILE_FULL_DIR_INFO>() <= 65536,
                "INVALID_CHECKOUT_METADATA"
            );
            const NAME: usize = std::mem::offset_of!(FILE_FULL_DIR_INFO, FileName);
            let ptr = unsafe { buffer.as_ptr().cast::<u8>().add(offset) };
            let entry = unsafe { &*ptr.cast::<FILE_FULL_DIR_INFO>() };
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
                write: m.mtime() as u64 ^ m.mtime_nsec() as u64,
                change: m.ctime() as u64 ^ m.ctime_nsec() as u64,
                created: m.ino(),
            }),
        );
    }
    Ok(out)
}
pub fn inventory<'a>(
    root: &Path,
    names: impl Iterator<Item = &'a String>,
) -> Result<BTreeMap<String, Stamp>> {
    let mut out = BTreeMap::new();
    let mut groups: BTreeMap<&str, Vec<(&str, &String)>> = BTreeMap::new();
    for name in names {
        let (dir, leaf) = name.rsplit_once('/').unwrap_or(("", name));
        groups.entry(dir).or_default().push((leaf, name));
    }
    for (dir, files) in groups {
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
        let mut entries = enumerate(&path)?;
        for (leaf, name) in files {
            if let Some(m) = entries.remove(leaf) {
                out.insert(
                    name.clone(),
                    m.context("COLLABORATION_SYMLINK_UNSUPPORTED")?,
                );
            }
        }
    }
    Ok(out)
}
