//! Supervised Git commands. Command arguments, remotes and stderr never cross the RPC boundary.
use super::*;
use std::{
    io::{Read, Seek, Write},
    process::{Child, Command, Stdio},
};

#[cfg(windows)]
struct Job(windows_sys::Win32::Foundation::HANDLE);
#[cfg(windows)]
impl Job {
    fn attach(child: &Child) -> Result<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::*;
        unsafe {
            let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            ensure!(!h.is_null(), "CreateJobObject failed");
            let job = Job(h);
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            ensure!(
                SetInformationJobObject(
                    h,
                    JobObjectExtendedLimitInformation,
                    (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    std::mem::size_of_val(&limits) as u32
                ) != 0
                    && AssignProcessToJobObject(h, child.as_raw_handle()) != 0,
                "Git job assignment failed"
            );
            Ok(job)
        }
    }
}
#[cfg(windows)]
impl Drop for Job {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.0);
        }
    }
}
fn stop(child: &mut Child) {
    #[cfg(unix)]
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}
fn classify(detail: &str) -> anyhow::Error {
    let lower = detail.to_lowercase();
    let has = |s| lower.contains(s);
    let (code, text) = if has("no space left") || has("disk quota") {
        ("WORKSPACE_DISK_FULL", "执行节点磁盘空间不足。")
    } else if has("remote host identification has changed")
        || has("host key for") && has("has changed")
    {
        (
            "GIT_SSH_HOST_KEY_CHANGED",
            "Git 服务器 SSH 指纹已改变，请核实。",
        )
    } else if has("host key verification failed")
        || has("host key is known for")
        || has("revoked host key")
    {
        (
            "GIT_SSH_HOST_KEY_UNVERIFIED",
            "请核对 Git 服务器 SSH 主机密钥。",
        )
    } else if has("remote ref")
        || has("not a valid")
        || has("needed a single")
        || has("invalid refspec")
        || has("ambiguous argument")
        || has("remote branch") && has("not found")
    {
        ("GIT_REF_NOT_FOUND", "Git 引用不存在。")
    } else if has("authentication")
        || has("access denied")
        || has("authorization failed")
        || has("username")
        || has("publickey")
        || has("403")
        || has("401")
    {
        ("GIT_AUTH_FAILED", "Git 凭证校验失败。")
    } else if has("repository") && has("not found") || has("404") {
        ("GIT_REPOSITORY_NOT_FOUND", "Git 仓库不存在。")
    } else if has("not resolve")
        || has("connection")
        || has("connect to")
        || has("unreachable")
        || has("timed out")
        || has("early eof")
        || has("remote end hung up")
        || has("unable to access")
        || has("certificate problem")
        || has("rpc failed")
    {
        ("GIT_REMOTE_UNREACHABLE", "无法连接 Git 服务。")
    } else if has("permission denied") || has("read-only") {
        ("WORKSPACE_STORAGE_ACCESS", "工作区目录权限不足。")
    } else {
        ("GIT_OPERATION_FAILED", "Git 操作失败。")
    };
    fault(409, code, text)
}
fn command(
    root: &Path,
    args: &[&str],
    env: &[(&str, &str)],
    transport: Option<&transport::Transport>,
) -> Result<Command> {
    absolute(root)?;
    let mut cmd = Command::new("git");
    for (key, _) in std::env::vars_os() {
        let k = key.to_string_lossy().to_ascii_uppercase();
        if k.starts_with("GIT_")
            || k.starts_with("WORKSPACE_")
            || k.ends_with("_TOKEN")
            || k.ends_with("_PASSWORD")
            || k.ends_with("_SECRET")
            || k.ends_with("_API_KEY")
        {
            cmd.env_remove(key);
        }
    }
    cmd.current_dir(root)
        .env("LC_ALL", "C")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CEILING_DIRECTORIES", root.parent().unwrap_or(root))
        .env(
            "GIT_SSH_COMMAND",
            "ssh -o BatchMode=yes -o StrictHostKeyChecking=yes",
        )
        .env("GIT_ALLOW_PROTOCOL", "https:http:ssh:git:file")
        .args([
            "-c",
            "core.longpaths=true",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "submodule.recurse=false",
            "-c",
            "gc.auto=0",
            "-c",
            "maintenance.auto=false",
            "-c",
            "http.followRedirects=false",
        ]);
    if let Some(t) = transport {
        cmd.env("GIT_ALLOW_PROTOCOL", t.protocol);
        if matches!(t.protocol, "http" | "https") {
            cmd.args(["-c", &format!("http.{}.followRedirects=false", t.url)]);
        }
        if t.protocol == "ssh" {
            cmd.env("GIT_SSH_COMMAND","ssh -o BatchMode=yes -o StrictHostKeyChecking=yes -o HostName=%h -o CanonicalizeHostname=no");
        }
    }
    cmd.args(args);
    for &(k, v) in env {
        cmd.env(k, v);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    Ok(cmd)
}
const LIMIT: u64 = 128 * 1024 * 1024;
#[derive(Default)]
struct Policy {
    optional: bool,
    file: bool,
    deadline: Option<Instant>,
}
fn timeout_code(operation: &str, idle: bool) -> String {
    let op = match operation {
        "clone" => "CLONE",
        "fetch" => "FETCH",
        "checkout" | "reset" => "CHECKOUT",
        _ => "OPERATION",
    };
    format!("GIT_{op}_{}TIMEOUT", if idle { "IDLE_" } else { "" })
}
fn subcommand<'a>(args: &[&'a str]) -> &'a str {
    let mut skip_value = false;
    for &arg in args {
        if skip_value {
            skip_value = false;
            continue;
        }
        if matches!(
            arg,
            "-c" | "-C" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env"
        ) {
            skip_value = true;
            continue;
        }
        if arg.starts_with('-') {
            continue;
        }
        let safe = (1..=32).contains(&arg.len())
            && arg
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        return if safe { arg } else { "other" };
    }
    "other"
}
fn run(
    node: &Node,
    root: &Path,
    args: &[&str],
    data: &[u8],
    env: &[(&str, &str)],
    policy: Policy,
) -> Result<(bool, fs::File)> {
    let subcmd = subcommand(args);
    let started = Instant::now();
    let result = run_inner(node, root, args, data, env, policy);
    let stdout_bytes = match &result {
        Ok((_, file)) => file.metadata().map_or(0, |m| m.len()),
        Err(_) => 0,
    };
    crate::trace::record_git(
        subcmd,
        started.elapsed().as_micros() as u64,
        data.len() as u64,
        stdout_bytes,
    );
    result
}
fn run_inner(
    node: &Node,
    root: &Path,
    args: &[&str],
    data: &[u8],
    env: &[(&str, &str)],
    policy: Policy,
) -> Result<(bool, fs::File)> {
    checkpoint(node)?;
    let operation = args.first().copied().unwrap_or_default();
    let tracked = matches!(operation, "clone" | "fetch" | "checkout" | "reset");
    let mut command_args = args.to_vec();
    if tracked && operation != "reset" && !args.contains(&"--progress") {
        command_args.insert(1, "--progress");
    }
    let transport = transport::resolve(node, root, &command_args, policy.deadline)?;
    if let Some(t) = &transport {
        command_args[t.position] = &t.url;
    }
    let mut cmd = command(root, &command_args, env, transport.as_ref())?;
    let tmp = child(&node.root, "transfers")?;
    let mut out = tempfile::tempfile_in(&tmp)?;
    let mut err = tempfile::tempfile_in(&tmp)?;
    if data.is_empty() {
        cmd.stdin(Stdio::null());
    } else {
        let mut input = tempfile::tempfile_in(&tmp)?;
        input.write_all(data)?;
        input.rewind()?;
        cmd.stdin(input);
    }
    let mut child = cmd
        .stdout(out.try_clone()?)
        .stderr(err.try_clone()?)
        .spawn()
        .map_err(|_| fault(500, "GIT_UNAVAILABLE", "无法启动 Git。"))?;
    #[cfg(windows)]
    let _job = Job::attach(&child).inspect_err(|_| stop(&mut child))?;
    let start = Instant::now();
    let mut last_activity = start;
    let mut size = (0, 0);
    let timeout = if tracked {
        setting("WORKSPACE_GIT_MAX_TIMEOUT_SECONDS", 7200)
    } else if operation == "ls-remote" {
        60
    } else {
        setting("GIT_COMMAND_TIMEOUT_SECONDS", 180)
    };
    let idle = setting("WORKSPACE_GIT_IDLE_TIMEOUT_SECONDS", 180);
    let mut delay = 1;
    let max = if policy.file {
        setting("WORKSPACE_GIT_FILE_LIMIT_MIB", 16384).saturating_mul(1024 * 1024)
    } else {
        LIMIT
    };
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Err(e) => {
                stop(&mut child);
                return Err(e.into());
            }
            _ => {}
        }
        if node.cancelled() || gc::should_yield() {
            stop(&mut child);
            checkpoint(node)?;
            return Err(busy());
        }
        let current = (
            out.metadata().map_or(0, |v| v.len()),
            err.metadata().map_or(0, |v| v.len()),
        );
        if size != current {
            last_activity = Instant::now();
            size = current;
        }
        let stalled = tracked && last_activity.elapsed().as_secs() >= idle.max(1);
        if policy.deadline.is_some_and(|limit| Instant::now() >= limit)
            || start.elapsed().as_secs() >= timeout.max(1)
            || stalled
        {
            stop(&mut child);
            let seconds = if stalled { idle } else { timeout };
            return Err(fault(
                504,
                &timeout_code(operation, stalled),
                &format!("Git 操作超过 {seconds} 秒时限。"),
            ));
        }
        if current.0 > max || current.1 > 16 * 1024 * 1024 {
            stop(&mut child);
            return Err(fault(413, "GIT_OUTPUT_LIMIT", "Git 返回数据超限。"));
        }
        std::thread::sleep(Duration::from_millis(delay));
        delay = (delay * 2).min(40);
    };
    if !(status.success() || policy.optional && status.code() == Some(1)) {
        err.rewind()?;
        let mut text = Vec::new();
        err.take(16 * 1024).read_to_end(&mut text)?;
        return Err(classify(&String::from_utf8_lossy(&text)));
    }
    checkpoint(node)?;
    ensure!(out.metadata()?.len() <= max, "Git output limit");
    out.rewind()?;
    Ok((status.success(), out))
}
fn bytes(file: fs::File) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut data)?;
    ensure!(data.len() as u64 <= LIMIT, "Git response too large");
    Ok(data)
}
pub fn git_output(
    node: &Node,
    root: &Path,
    args: &[&str],
    data: &[u8],
    env: &[(&str, &str)],
) -> Result<fs::File> {
    Ok(run(
        node,
        root,
        args,
        data,
        env,
        Policy {
            file: true,
            ..Default::default()
        },
    )?
    .1)
}
pub fn git_bytes(
    node: &Node,
    root: &Path,
    args: &[&str],
    data: &[u8],
    env: &[(&str, &str)],
) -> Result<Vec<u8>> {
    bytes(run(node, root, args, data, env, Policy::default())?.1)
}
pub fn git_trial(
    node: &Node,
    root: &Path,
    args: &[&str],
    data: &[u8],
    env: &[(&str, &str)],
    deadline: Instant,
) -> Result<(bool, Vec<u8>)> {
    ensure!(Instant::now() < deadline, "Deadline elapsed");
    let (ok, file) = run(
        node,
        root,
        args,
        data,
        env,
        Policy {
            optional: true,
            file: false,
            deadline: Some(deadline),
        },
    )?;
    Ok((ok, bytes(file)?))
}
pub fn git(node: &Node, root: &Path, args: &[&str]) -> Result<String> {
    Ok(
        String::from_utf8_lossy(&git_bytes(node, root, args, &[], &[])?)
            .trim_end_matches(['\n', '\r'])
            .to_owned(),
    )
}
pub(super) fn optional(node: &Node, root: &Path, args: &[&str]) -> Result<Option<String>> {
    let (success, file) = run(
        node,
        root,
        args,
        &[],
        &[],
        Policy {
            optional: true,
            ..Default::default()
        },
    )?;
    let bytes = bytes(file)?;
    Ok(success.then(|| String::from_utf8_lossy(&bytes).trim().to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scrub_diagnostics_and_distinguish_stalls() {
        for (raw, code) in [
            ("no space left on device", "WORKSPACE_DISK_FULL"),
            (
                "failed: Host key verification failed",
                "GIT_SSH_HOST_KEY_UNVERIFIED",
            ),
            (
                "remote host identification has changed",
                "GIT_SSH_HOST_KEY_CHANGED",
            ),
            ("couldn't find remote ref main", "GIT_REF_NOT_FOUND"),
            ("authentication failed", "GIT_AUTH_FAILED"),
            ("repository remote not found", "GIT_REPOSITORY_NOT_FOUND"),
            ("fatal: early EOF", "GIT_REMOTE_UNREACHABLE"),
            ("Read-only file system", "WORKSPACE_STORAGE_ACCESS"),
            ("unknown failure", "GIT_OPERATION_FAILED"),
        ] {
            let issue = crate::failure(&classify(&format!("https://git:secret@host {raw}")));
            assert_eq!(issue["code"], code);
            assert!(!issue.to_string().contains("secret"));
        }
        assert_eq!(timeout_code("reset", true), "GIT_CHECKOUT_IDLE_TIMEOUT");
        assert_eq!(timeout_code("fetch", false), "GIT_FETCH_TIMEOUT");
        assert_eq!(timeout_code("clone", true), "GIT_CLONE_IDLE_TIMEOUT");
        assert_eq!(timeout_code("ls-remote", false), "GIT_OPERATION_TIMEOUT");
    }
}
