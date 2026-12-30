//! Path and integrity rules shared by the desktop and the workspace agent.
pub mod dsh;
pub mod skills;
pub mod version_tree;
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

pub fn valid(v: &str, n: usize) -> bool {
    (1..=n).contains(&v.len())
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}
/// Task-private files excluded from delivery.
pub const METADATA_DIR: &str = ".workspace-meta";

pub fn sha(bytes: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(bytes))
}
pub fn read(path: impl AsRef<Path>) -> Result<Value> {
    let b = fs::read(path)?;
    Ok(serde_json::from_slice(
        b.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&b),
    )?)
}
pub fn load(path: impl AsRef<Path>, default: Value) -> Result<Value> {
    if path.as_ref().try_exists()? {
        read(path)
    } else {
        Ok(default)
    }
}
pub fn atomic(file: impl AsRef<Path>, bytes: impl AsRef<[u8]>) -> Result<()> {
    let checked = absolute(file.as_ref())?;
    let file = checked.as_path();
    let dir = file.parent().context("INVALID_PATH")?;
    fs::create_dir_all(dir)?;
    let mut f = tempfile::Builder::new()
        .prefix(".workspace-write-")
        .tempfile_in(dir)?;
    f.write_all(bytes.as_ref())?;
    if let Ok(m) = file.symlink_metadata() {
        ensure!(!link(&m), "DANGLING_LINK");
        f.as_file().set_permissions(m.permissions())?
    }
    f.as_file().sync_all()?;
    fs::rename(f.path(), file).with_context(|| format!("Atomic rename to {}", file.display()))?;
    Ok(())
}
pub fn save(path: impl AsRef<Path>, v: &Value) -> Result<()> {
    atomic(path, serde_json::to_vec(v)?)
}
pub fn link(m: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        m.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        m.file_type().is_symlink()
    }
}
#[cfg(target_os = "macos")]
fn macos_system_root_alias(path: &Path) -> Option<PathBuf> {
    // macOS APFS SSV exposes /var, /tmp, and /etc as root symlinks to private/*.
    let (expected_target, canonical) = match path.to_str()? {
        "/var" => ("private/var", "/private/var"),
        "/tmp" => ("private/tmp", "/private/tmp"),
        "/etc" => ("private/etc", "/private/etc"),
        _ => return None,
    };
    (fs::read_link(path).ok().as_deref() == Some(Path::new(expected_target)))
        .then(|| PathBuf::from(canonical))
}
#[cfg(windows)]
fn win32_name(
    path: &Path,
    convert: unsafe extern "system" fn(*const u16, *mut u16, u32) -> u32,
) -> Result<PathBuf> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    let source: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut buf = vec![0u16; source.len() + 64];
    loop {
        // SAFETY: source is nul-terminated and buf owns the declared capacity.
        let len = unsafe { convert(source.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
        if len == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        if len < buf.len() {
            return Ok(PathBuf::from(std::ffi::OsString::from_wide(&buf[..len])));
        }
        ensure!(len <= 32768, "INVALID_RELATIVE_PATH");
        buf.resize(len + 1, 0);
    }
}
pub fn absolute(p: &Path) -> Result<PathBuf> {
    ensure!(p.is_absolute(), "ABSOLUTE_PATH_REQUIRED");
    let mut out = PathBuf::new();
    for part in p.components() {
        use std::path::Component::*;
        ensure!(!matches!(part, ParentDir | CurDir), "INVALID_RELATIVE_PATH");
        out.push(part);
        if let Normal(_name) = part {
            #[cfg(windows)]
            ensure!(
                !_name.to_string_lossy().contains(':')
                    && !_name.to_string_lossy().ends_with([' ', '.']),
                "INVALID_RELATIVE_PATH"
            );
            match out.symlink_metadata() {
                Ok(m) => {
                    if link(&m) {
                        #[cfg(target_os = "macos")]
                        if let Some(real) = macos_system_root_alias(&out) {
                            out = real;
                            continue;
                        }
                        anyhow::bail!("PATH_OUTSIDE_RESOURCE_ROOT: DANGLING_LINK / REPARSE_POINT");
                    }
                    #[cfg(windows)]
                    if _name.to_string_lossy().contains('~') {
                        // Preserve the checked parent, including UNC prefixes. A failed
                        // lookup must not silently treat an 8.3 alias as a different root.
                        let long = win32_name(
                            &out,
                            windows_sys::Win32::Storage::FileSystem::GetLongPathNameW,
                        )?;
                        out.set_file_name(long.file_name().context("INVALID_RELATIVE_PATH")?);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
    }
    Ok(out)
}
pub fn overlaps(a: &Path, b: &Path) -> bool {
    within(a, b) || within(b, a)
}
pub fn within(a: &Path, b: &Path) -> bool {
    if cfg!(windows) {
        Path::new(&a.to_string_lossy().to_lowercase())
            .starts_with(b.to_string_lossy().to_lowercase())
    } else {
        a.starts_with(b)
    }
}
pub fn same_path(a: &Path, b: &Path) -> bool {
    within(a, b) && within(b, a)
}
pub fn inside(p: impl AsRef<Path>, roots: &[PathBuf]) -> Result<PathBuf> {
    let p = absolute(p.as_ref())?;
    ensure!(
        roots
            .iter()
            .any(|r| absolute(r).is_ok_and(|root| within(&p, &root))),
        "PATH_OUTSIDE_RESOURCE_ROOT: {} (allowed_roots) {:?}",
        p.display(),
        roots
    );
    Ok(p)
}
pub fn rel(input: &str) -> Result<String> {
    let v = input.replace('\\', "/");
    ensure!(
        !v.contains(['\0', ':']) && v.split('/').all(|x| !matches!(x, "" | "." | "..")),
        "INVALID_RELATIVE_PATH"
    );
    Ok(v)
}
pub fn child(root: &Path, r: &str) -> Result<PathBuf> {
    absolute(&root.join(rel(r)?))
}
pub fn data_path(root: &Path, r: &str) -> Result<PathBuf> {
    ensure!(
        !r.split(['\\', '/'])
            .any(|x| x.eq_ignore_ascii_case(".git") || x.eq_ignore_ascii_case("git~1")),
        "GIT_CONTROL_PATH_FORBIDDEN"
    );
    child(root, r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inside_accepts_descendant_and_rejects_escape() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("allowed");
        fs::create_dir(&root)?;
        let file = root.join("nested.txt");
        let checked = inside(&file, std::slice::from_ref(&root))?;
        assert!(same_path(&checked, &absolute(&file)?));
        assert!(inside(dir.path().join("outside.txt"), &[root]).is_err());
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_system_var_alias_normalizes_without_allowing_user_symlinks() -> Result<()> {
        assert_eq!(absolute(Path::new("/var"))?, Path::new("/private/var"));
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("real");
        let alias = dir.path().join("link");
        fs::create_dir(&target)?;
        std::os::unix::fs::symlink(&target, &alias)?;
        assert!(absolute(&alias.join("file")).is_err());
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn windows_short_paths_expand_while_junctions_are_rejected() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let long_dir = dir.path().join("runneradmin_long_name");
        fs::create_dir(&long_dir)?;
        let short_path = win32_name(
            &long_dir,
            windows_sys::Win32::Storage::FileSystem::GetShortPathNameW,
        )?;
        assert!(same_path(&absolute(&short_path)?, &absolute(&long_dir)?));
        let leaf = long_dir.join("missing").join("中文.txt");
        assert_eq!(
            inside(
                short_path.join("missing").join("中文.txt"),
                std::slice::from_ref(&long_dir)
            )?,
            absolute(&leaf)?
        );
        assert!(inside(dir.path().join("other"), std::slice::from_ref(&short_path)).is_err());
        let junction = dir.path().join("alias_junction");
        let mklink = std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(&junction)
            .arg(&long_dir)
            .output()?;
        assert!(mklink.status.success());
        assert!(absolute(&junction.join("a.txt")).is_err());
        Ok(())
    }
}
