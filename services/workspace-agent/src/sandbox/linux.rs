//! The namespace bootstrap runs in a new single-threaded process. No user text
//! is interpreted until the root has changed and all capabilities are dropped.
use crate::Node;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    env,
    ffi::CString,
    fs,
    io::{Read, Seek, SeekFrom, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use workspace_core::{absolute, atomic, child, data_path};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    box_dir: PathBuf,
    lower: PathBuf,
    directory: PathBuf,
    cwd: String,
    command: String,
    group: PathBuf,
    tools: Option<PathBuf>,
    inspection: Option<PathBuf>,
}
fn check(code: i32) -> Result<()> {
    if code < 0 {
        Err(std::io::Error::last_os_error().into())
    } else {
        Ok(())
    }
}
fn cpath(p: &Path) -> Result<CString> {
    Ok(CString::new(p.as_os_str().as_bytes())?)
}
fn mount(src: &str, dest: &Path, kind: &str, flags: libc::c_ulong, options: &str) -> Result<()> {
    let s = CString::new(src)?;
    let t = cpath(dest)?;
    let ty = CString::new(kind)?;
    let opts = CString::new(options)?;
    // SAFETY: the C strings and data buffer are live for the syscall.
    check(unsafe {
        libc::mount(
            s.as_ptr(),
            t.as_ptr(),
            ty.as_ptr(),
            flags,
            opts.as_ptr().cast(),
        )
    })
}
fn tools(raw: &Path) -> Result<()> {
    absolute(raw)?;
    ensure!(raw.join("bin").is_dir(), "missing tools");
    for p in raw
        .ancestors()
        .chain(std::iter::once(raw.join("bin").as_path()))
    {
        let m = p.symlink_metadata()?;
        ensure!(
            m.is_dir() && m.uid() == 0 && m.mode() & 0o022 == 0,
            "untrusted toolchain"
        );
    }
    // /tools is mounted as a whole. A writable helper or library buried below
    // a safe-looking bin directory must not become trusted executable code.
    for entry in walkdir::WalkDir::new(raw).follow_links(false).min_depth(1) {
        let meta = entry?.path().symlink_metadata()?;
        ensure!(
            (meta.is_dir() || (meta.is_file() && meta.nlink() == 1 && meta.mode() & 0o6000 == 0))
                && meta.uid() == 0
                && meta.mode() & 0o022 == 0,
            "untrusted toolchain entry"
        );
    }
    Ok(())
}
fn bind(from: &Path, to: &Path, device: bool) -> Result<()> {
    mount(from.to_str().context("path")?, to, "", libc::MS_BIND, "")?;
    if !device {
        mount(
            "",
            to,
            "",
            libc::MS_BIND | libc::MS_REMOUNT | libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_NODEV,
            "",
        )?;
    }
    Ok(())
}
fn rlimit(resource: u32, amount: u64) -> Result<()> {
    let limits = libc::rlimit {
        rlim_cur: amount,
        rlim_max: amount,
    };
    check(unsafe { libc::setrlimit(resource as _, &limits) })
}
fn enter(plan: Plan) -> Result<()> {
    let uid = unsafe { libc::getuid() };
    let gid = unsafe { libc::getgid() };
    ensure!(uid != 0 && gid != 0, "run as dedicated service user");
    fs::write(plan.group.join("cgroup.procs"), "0")?;
    // All IDs in this mapping correspond to the unprivileged service account.
    check(unsafe { libc::unshare(libc::CLONE_NEWUSER) })?;
    fs::write("/proc/self/setgroups", "deny")?;
    fs::write("/proc/self/uid_map", format!("65534 {uid} 1\n"))?;
    fs::write("/proc/self/gid_map", format!("65534 {gid} 1\n"))?;
    check(unsafe {
        libc::unshare(
            libc::CLONE_NEWNS
                | libc::CLONE_NEWNET
                | libc::CLONE_NEWIPC
                | libc::CLONE_NEWPID
                | libc::CLONE_NEWUTS,
        )
    })?;
    mount("", Path::new("/"), "", libc::MS_REC | libc::MS_PRIVATE, "")?;
    // This bootstrap never starts Tokio and runs no other threads.
    // CLOEXEC control channel. The namespace parent writes the result
    // outside the jail only after setup, exec and normal exit all succeeded.
    let (mut reader, mut child) = std::os::unix::net::UnixStream::pair()?;
    let pid = unsafe { libc::fork() };
    check(pid)?;
    if pid != 0 {
        drop(child);
        let mut status = 0;
        check(unsafe { libc::waitpid(pid, &mut status, 0) })?;
        ensure!(libc::WIFEXITED(status), "sandbox child killed");
        let mut ready = Vec::new();
        reader.read_to_end(&mut ready)?;
        ensure!(ready == [1], "sandbox setup or exec failed");
        let code = libc::WEXITSTATUS(status);
        fs::write(plan.box_dir.join("completed"), code.to_string())?;
        std::process::exit(code)
    }
    drop(reader);
    let result = execute(plan, &mut child);
    let _ = child.write_all(&[0]);
    result
}
fn execute(plan: Plan, ready: &mut std::os::unix::net::UnixStream) -> Result<()> {
    let root = plan.box_dir.join("root");
    ensure!(
        unsafe { libc::getpid() } == 1 && unsafe { libc::geteuid() } == 65534,
        "invalid namespace"
    );
    bind(Path::new("/usr"), &root.join("usr"), false)?;
    for dev in ["dev/null", "dev/urandom"] {
        bind(&Path::new("/").join(dev), &root.join(dev), true)?;
    }
    if let Some(dir) = plan.tools {
        bind(&dir, &root.join("tools"), false)?;
    }
    let dir = root.join(plan.directory.strip_prefix("/")?);
    env::set_current_dir(&plan.box_dir)?;
    let first = if plan.inspection.is_some() {
        "points:"
    } else {
        ""
    };
    let opts = format!(
        "userxattr,redirect_dir=nofollow,metacopy=off,lowerdir={first}{},upperdir=upper,workdir=work",
        plan.lower.display()
    );
    mount(
        "overlay",
        &dir,
        "overlay",
        libc::MS_NOSUID | libc::MS_NODEV,
        &opts,
    )?;
    if let Some(view) = plan.inspection {
        bind(&absolute(&view)?, &absolute(&dir.join(".git"))?, false)?;
    }
    mount(
        "tmpfs",
        &root.join("tmp"),
        "tmpfs",
        libc::MS_NOSUID | libc::MS_NODEV,
        "size=32m,mode=1777",
    )?;
    rlimit(libc::RLIMIT_CORE as _, 0)?;
    rlimit(libc::RLIMIT_FSIZE as _, 8 << 20)?;
    rlimit(libc::RLIMIT_NOFILE as _, 128)?;
    check(unsafe { libc::chroot(cpath(&root)?.as_ptr()) })?;
    env::set_current_dir(plan.directory.join(&plan.cwd))?;
    unsafe {
        libc::umask(0o022);
    }
    check(unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) })?;
    // Drop the capability bounding set as well as the effective/permitted sets.
    for cap in 0..=63 {
        if unsafe { libc::prctl(libc::PR_CAPBSET_DROP, cap, 0, 0, 0) } < 0 {
            ensure!(
                std::io::Error::last_os_error().raw_os_error() == Some(libc::EINVAL),
                "capability drop failed"
            );
        }
    }
    #[repr(C)]
    struct Header {
        version: u32,
        pid: i32,
    }
    let head = Header {
        version: 0x20080522,
        pid: 0,
    };
    let bits = [0u32; 6];
    check(
        unsafe { libc::syscall(libc::SYS_capset, &head as *const Header, bits.as_ptr()) } as i32,
    )?;
    let mut cmd = Command::new("/bin/bash");
    cmd.env_clear()
        .env("PATH", "/tools/bin:/usr/bin:/bin")
        .env("HOME", "/tmp")
        .env("TMPDIR", "/tmp")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LANG", "C.UTF-8")
        .env("TZ", "UTC")
        .env("PYTHONDONTWRITEBYTECODE", "1");
    cmd.args([
        "--noprofile",
        "--norc",
        "-c",
        &format!("function python() {{ python3 \"$@\"; }}\n{}", plan.command),
    ]);
    ready.write_all(&[1])?;
    Err(cmd.exec().into())
}
pub fn isolate() -> Result<()> {
    let p: Plan = serde_json::from_reader(std::io::stdin().take(2 << 20))?;
    enter(p)
}
struct Group(PathBuf);
impl Group {
    fn create() -> Result<Self> {
        let text = fs::read_to_string("/proc/self/cgroup")?;
        let name = text
            .trim()
            .strip_prefix("0::/")
            .context("cgroup v2 required")?;
        let group = child(Path::new("/sys/fs/cgroup"), name)?;
        ensure!(
            group.file_name().is_some_and(|n| n == "host"),
            "dedicated DelegateSubgroup=host required"
        );
        let parent = group.parent().context("group")?;
        fs::write(parent.join("cgroup.subtree_control"), "+cpu +memory +pids")?;
        let path = parent.join(format!("joint-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path)?;
        let group = Self(path);
        for (k, v) in [
            ("pids.max", "24"),
            ("cpu.max", "100000 100000"),
            ("memory.max", "268435456"),
        ] {
            fs::write(group.0.join(k), v)?;
        }
        Ok(group)
    }
    fn drain(&self) -> Result<()> {
        fs::write(self.0.join("cgroup.kill"), "1")?;
        for _ in 0..150 {
            if fs::read_to_string(self.0.join("cgroup.events"))?.contains("populated 0") {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(10))
        }
        anyhow::bail!("sandbox descendants remaining")
    }
}
impl Drop for Group {
    fn drop(&mut self) {
        let _ = self.drain();
        let _ = fs::remove_dir(&self.0);
    }
}
fn check_attrs(p: &Path, shadows: bool) -> Result<()> {
    let name = cpath(p)?;
    let mut attrs = [0u8; 65536];
    let count = unsafe { libc::llistxattr(name.as_ptr(), attrs.as_mut_ptr().cast(), attrs.len()) };
    ensure!(count >= 0, "unreadable overlay attributes");
    for item in attrs[..count as usize].split(|b| *b == 0) {
        if let Some(a) = item
            .strip_prefix(b"user.overlay.")
            .or_else(|| item.strip_prefix(b"trusted.overlay."))
        {
            ensure!(
                !matches!(a, b"redirect" | b"metacopy" | b"whiteout")
                    && !(shadows && a == b"opaque"),
                "unsafe overlay"
            );
        }
    }
    Ok(())
}
fn apply(upper: &Path, lower: &Path) -> Result<Vec<String>> {
    let mut edits = Vec::new();
    let mut total = 0;
    for (index, entry) in walkdir::WalkDir::new(upper)
        .follow_links(false)
        .min_depth(1)
        .into_iter()
        .enumerate()
    {
        ensure!(index < 8192, "too many overlay entries");
        let item = entry?;
        let p = item.path();
        let name = p
            .strip_prefix(upper)?
            .to_str()
            .context("non-UTF-8 filename")?
            .to_owned();
        let target = data_path(lower, &name)?;
        let m = p.symlink_metadata()?;
        check_attrs(p, target.try_exists()?)?;
        if m.is_dir() {
            ensure!(!target.try_exists()? || target.is_dir(), "file shadow");
            continue;
        }
        let deleted = m.mode() & libc::S_IFMT == libc::S_IFCHR && m.rdev() == 0;
        ensure!(
            deleted
                || (m.is_file() && m.nlink() == 1 && m.len() <= 8 << 20 && m.mode() & 0o6000 == 0),
            "unsupported overlay entry"
        );
        ensure!(!target.exists() || target.is_file(), "directory shadow");
        total += m.len();
        ensure!(
            total <= 32 << 20 && edits.len() < 4096,
            "command write budget exceeded"
        );
        edits.push((
            target,
            name,
            if deleted {
                None
            } else {
                Some((fs::read(p)?, m.mode() & 0o111 != 0))
            },
        ));
    }
    let mut names = Vec::new();
    for (path, name, change) in edits {
        if let Some((data, exec)) = change {
            atomic(&path, data)?;
            fs::set_permissions(
                path,
                fs::Permissions::from_mode(if exec { 0o755 } else { 0o644 }),
            )?;
        } else if path.exists() {
            fs::remove_file(path)?;
        }
        names.push(name);
    }
    Ok(names)
}
// OverlayFS creates an inaccessible work/work directory (mode 000).
// Only unlock that kernel-owned path after the namespace/group has gone.
// Never traverse the untrusted upper layer when changing permissions.
struct OverlayWork(PathBuf);
impl Drop for OverlayWork {
    fn drop(&mut self) {
        if let Ok(path) = absolute(&self.0) {
            if path.is_dir() {
                let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
            }
        }
    }
}

pub fn run(
    n: &Node,
    work: &Path,
    command: &str,
    cwd: &str,
    inspection: Option<PathBuf>,
) -> Result<Value> {
    let lower = absolute(work)?;
    ensure!(
        lower.starts_with(&n.root)
            && lower.is_dir()
            && !lower
                .to_string_lossy()
                .contains([',', ':', '\n', ' ', '\\']),
        "invalid sandbox root"
    );
    ensure!(
        !["dev", "usr", "proc", "tmp", "bin", "lib", "lib64", "tools", "sbin"]
            .iter()
            .any(|x| lower.starts_with(Path::new("/").join(x))),
        "unsafe jail mount"
    );
    ensure!(command.len() <= 120000, "command too long");
    let cwd = if cwd == "." || cwd.is_empty() {
        ".".into()
    } else {
        workspace_core::rel(cwd)?
    };
    let tools_path = env::var_os("WORKSPACE_JOINT_TOOLCHAIN").map(PathBuf::from);
    if let Some(t) = tools_path.as_ref() {
        tools(t)?;
    }
    let tmp = tempfile::Builder::new()
        .prefix("joint-box-")
        .tempdir_in(child(&n.root, "transfers")?)?;
    let dir = tmp.path();
    for sub in [
        "upper",
        "work",
        "root/usr",
        "root/dev",
        "root/tmp",
        "root/tools",
    ] {
        fs::create_dir_all(dir.join(sub))?;
    }
    let root = dir.join("root");
    fs::create_dir_all(root.join(lower.strip_prefix("/")?))?;
    for entry in walkdir::WalkDir::new(&root) {
        fs::set_permissions(entry?.path(), fs::Permissions::from_mode(0o755))?;
    }
    for sub in ["bin", "sbin", "lib", "lib64"] {
        std::os::unix::fs::symlink(format!("usr/{sub}"), root.join(sub))?;
    }
    for name in ["null", "urandom"] {
        fs::File::create(root.join("dev").join(name))?;
    }
    if inspection.is_some() {
        fs::create_dir_all(dir.join("points/.git"))?;
    }
    let _work = OverlayWork(dir.join("work/work"));
    let c = Group::create()?;
    let plan = Plan {
        box_dir: dir.into(),
        lower: lower.clone(),
        directory: lower.clone(),
        cwd,
        command: command.to_owned(),
        group: c.0.clone(),
        tools: tools_path,
        inspection,
    };
    let mut log = tempfile::tempfile_in(dir)?;
    let mut process = Command::new(env::current_exe()?)
        .arg("isolate")
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(log.try_clone()?)
        .stderr(log.try_clone()?)
        .spawn()?;
    let write = process
        .stdin
        .take()
        .context("missing stdin")?
        .write_all(&serde_json::to_vec(&plan)?);
    let deadline = Instant::now() + Duration::from_secs(35);
    let exit = loop {
        if let Some(s) = process.try_wait()? {
            break s.code().context("abnormal sandbox exit")?;
        }
        if Instant::now() >= deadline || n.cancelled() || write.is_err() {
            let _ = process.kill();
            let _ = process.wait();
            anyhow::bail!("sandbox interrupted")
        }
        thread::sleep(Duration::from_millis(12));
    };
    c.drain()?;
    ensure!(
        fs::read_to_string(dir.join("completed")).is_ok_and(|code| code == exit.to_string()),
        "sandbox setup failed"
    );
    let len = log.metadata()?.len();
    log.seek(SeekFrom::Start(len.saturating_sub(48000)))?;
    let mut data = Vec::new();
    log.read_to_end(&mut data)?;
    // The command owns the full 0..255 range. A nonzero write is still
    // rejected by the checked publication transaction.
    let paths = apply(&dir.join("upper"), &lower)?;
    Ok(json!({"exit":exit,"stdout":String::from_utf8_lossy(&data),"paths":paths}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn refuses_link_file_shadow_and_transaction_overflow_before_commit() {
        let tmp = tempfile::tempdir().unwrap();
        let lower = tmp.path().join("lower");
        let upper = tmp.path().join("upper");
        for dir in [&upper, &lower] {
            fs::create_dir(dir).unwrap();
        }
        let protected = lower.join("file");
        fs::write(&protected, b"base").unwrap();
        fs::write(upper.join("other"), b"unpublished").unwrap();
        let path = upper.join("file");
        symlink(&protected, &path).unwrap();
        assert!(apply(&upper, &lower).is_err());
        fs::remove_file(&path).unwrap();
        fs::hard_link(&protected, &path).unwrap();
        assert!(apply(&upper, &lower).is_err());
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(apply(&upper, &lower).is_err());
        fs::remove_dir(&path).unwrap();
        let file = fs::File::create(&path).unwrap();
        file.set_len((8 << 20) + 1).unwrap();
        assert!(apply(&upper, &lower).is_err());
        assert!(!lower.join("other").exists());
        assert_eq!(fs::read(protected).unwrap(), b"base");
    }
    #[test]
    fn untrusted_toolchain_cannot_supply_a_shell() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("bin")).unwrap();
        symlink("/bin/bash", dir.path().join("bin/bash")).unwrap();
        assert!(tools(dir.path()).is_err());
    }
}
