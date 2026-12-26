use crate::common::*;
use regex::Regex;
use std::{
    collections::HashMap,
    process::{Child, Command, Output, Stdio},
    thread,
};
pub static STOP: AtomicBool = AtomicBool::new(false);
static RUNS: LazyLock<Mutex<HashMap<String, Arc<AtomicBool>>>> = LazyLock::new(Default::default);
pub static ACTIVE: Mutex<usize> = Mutex::new(0);
pub struct Work;
impl Work {
    pub fn start() -> Result<Self> {
        let mut n = ACTIVE.lock();
        ensure!(!STOP.load(Ordering::Acquire), "客户端正在退出");
        *n += 1;
        Ok(Self)
    }
}
impl Drop for Work {
    fn drop(&mut self) {
        *ACTIVE.lock() -= 1;
    }
}
pub fn shutdown() {
    STOP.store(true, Ordering::Release);
    while *ACTIVE.lock() != 0 {
        thread::sleep(Duration::from_millis(10))
    }
}
pub fn program(file: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = Command::new(file);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.stdin(Stdio::null());
    cmd
}
#[cfg(windows)]
fn job(child: &Child) -> Result<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::JobObjects::*;
    // A non-inheritable job handle owns the process tree, including command wrappers.
    unsafe {
        let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if handle.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        let owned = OwnedHandle::from_raw_handle(handle);
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(
            handle,
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            std::mem::size_of_val(&limits) as u32,
        ) == 0
            || AssignProcessToJobObject(handle, child.as_raw_handle()) == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(owned)
    }
}
pub struct Managed {
    pub child: Child,
    #[cfg(windows)]
    group: Option<std::os::windows::io::OwnedHandle>,
}
impl Managed {
    pub fn spawn(cmd: &mut Command) -> Result<Self> {
        ensure!(!STOP.load(Ordering::Acquire), "客户端正在退出");
        let mut child = cmd.spawn()?;
        #[cfg(windows)]
        let group = match job(&child) {
            Ok(h) => Some(h),
            Err(e) => {
                if child.try_wait()?.is_some() {
                    None
                } else {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(e);
                }
            }
        };
        Ok(Self {
            child,
            #[cfg(windows)]
            group,
        })
    }
    fn finish(&mut self) {
        #[cfg(windows)]
        drop(self.group.take());
        #[cfg(unix)]
        unsafe {
            libc::kill(-(self.child.id() as i32), libc::SIGKILL);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
    fn wait(&mut self, cancel: &AtomicBool, timeout: Duration) -> Result<std::process::ExitStatus> {
        let start = Instant::now();
        loop {
            if STOP.load(Ordering::Acquire) || cancel.load(Ordering::Acquire) {
                self.finish();
                bail!("Command canceled")
            }
            if let Some(status) = self.child.try_wait()? {
                self.finish();
                return Ok(status);
            }
            if start.elapsed() > timeout {
                self.finish();
                bail!("Command timed out")
            }
            thread::sleep(Duration::from_millis(5));
        }
    }
}
impl Drop for Managed {
    fn drop(&mut self) {
        self.finish()
    }
}
pub fn capture(
    cmd: &mut Command,
    input: Option<&[u8]>,
    cancel: &AtomicBool,
    seconds: u64,
) -> Result<Output> {
    if input.is_some() {
        cmd.stdin(Stdio::piped());
    }
    let mut p = Managed::spawn(cmd.stdout(Stdio::piped()).stderr(Stdio::piped()))?;
    let stdin = p.child.stdin.take();
    let stdout = p.child.stdout.take().unwrap();
    let stderr = p.child.stderr.take().unwrap();
    fn drain(r: impl Read) -> Result<Vec<u8>> {
        let mut b = vec![];
        r.take(128 * 1024 * 1024 + 1).read_to_end(&mut b)?;
        ensure!(b.len() <= 128 * 1024 * 1024, "OUTPUT_TOO_LARGE");
        Ok(b)
    }
    thread::scope(|scope| {
        let a = scope.spawn(|| drain(stdout));
        let b = scope.spawn(|| drain(stderr));
        let writer = scope.spawn(move || {
            if let (Some(mut f), Some(input)) = (stdin, input) {
                f.write_all(input)
            } else {
                Ok(())
            }
        });
        let status = p.wait(cancel, Duration::from_secs(seconds))?;
        if status.success() {
            writer.join().unwrap()?
        }
        Ok(Output {
            status,
            stdout: a.join().unwrap()?,
            stderr: b.join().unwrap()?,
        })
    })
}
fn redact(text: &str) -> String {
    static FILTERS: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
        vec![
 (Regex::new(r"(?i)Bearer\s+[A-Za-z0-9._~+/=-]+").unwrap(),"Bearer [REDACTED]"),
 (Regex::new(r#"(?i)(access_token|refresh_token|token|password|secret|api[_-]?key)\s*[:=]\s*["']?[^"'\s]+"#).unwrap(),"$1=[REDACTED]"),
 (Regex::new(r"eyJ[\w-]{10,}\.[\w-]{10,}\.[\w-]{10,}").unwrap(),"[REDACTED_JWT]")]
    });
    FILTERS.iter().fold(text.to_string(), |t, (r, x)| {
        r.replace_all(&t, *x).into_owned()
    })
}
fn parse(p: &Value) -> Result<Vec<String>> {
    let text = s(&p["command"]).trim();
    let parts: Vec<_> = if arr(&p["args"]).is_empty() {
        Regex::new(r#""([^"\\]*(?:\\.[^"\\]*)*)"|'([^'\\]*(?:\\.[^'\\]*)*)'|([^\s]+)"#)?
            .captures_iter(text)
            .map(|m| {
                m.iter()
                    .skip(1)
                    .flatten()
                    .next()
                    .unwrap()
                    .as_str()
                    .replace("\\\"", "\"")
                    .replace("\\'", "'")
            })
            .collect()
    } else {
        std::iter::once(text.to_owned())
            .chain(arr(&p["args"]).iter().map(|a| s(a).to_owned()))
            .collect()
    };
    ensure!(!text.is_empty() && !parts.is_empty(), "Command is required");
    let exe = Path::new(&parts[0])
        .file_stem()
        .context("Command is required")?
        .to_string_lossy()
        .to_ascii_lowercase();
    ensure!(
        !matches!(
            exe.as_str(),
            "rm" | "del" | "erase" | "rmdir" | "rd" | "remove-item"
        ),
        "This command is not allowed"
    );
    ensure!(
        exe != "git"
            || !parts.iter().skip(1).any(|v| matches!(
                v.to_ascii_lowercase().as_str(),
                "push" | "commit" | "clean" | "reset"
            )),
        "This git command is not allowed"
    );
    Ok(parts)
}
fn pipe(mut src: impl Read, w: &tauri::WebviewWindow, run: &str, stream: &str) {
    let mut b = [0; 8192];
    while let Ok(n) = src.read(&mut b) {
        if n == 0 {
            break;
        }
        emit(
            w,
            "process:output",
            json!({"runId":run,"stream":stream,"text":redact(&String::from_utf8_lossy(&b[..n])),"at":now()}),
        );
    }
}
pub fn execute(w: tauri::WebviewWindow, name: &str, p: &Value) -> Result<Value> {
    if name == "cancel-command" {
        return Ok(if let Some(c) = RUNS.lock().remove(s(&p["runId"])) {
            c.store(true, Ordering::Release);
            json!({"ok":true})
        } else {
            json!({"ok":false,"message":"Command is not running"})
        });
    }
    ensure!(name == "run-command", "Unknown command");
    let parts = parse(p)?;
    let run = id();
    let start = Instant::now();
    let cancel = Arc::new(AtomicBool::new(false));
    let cwd = absolute(Path::new(s(&p["cwd"])))?;
    let mut cmd = program(resolve(&parts[0]));
    cmd.args(&parts[1..])
        .current_dir(cwd)
        .env("SSH_ASKPASS", "false")
        .env("SSH_ASKPASS_REQUIRE", "force")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = Managed::spawn(&mut cmd);
    let reply =
        json!({"runId":run,"pid":child.as_ref().ok().map(|p|p.child.id()),"startedAt":now()});
    let command = redact(s(&p["command"]));
    let work = Work::start()?;
    RUNS.lock().insert(run.clone(), cancel.clone());
    thread::spawn(move || {
        let _work = work;
        let result = child.and_then(|mut p| {
            let a = p.child.stdout.take().unwrap();
            let b = p.child.stderr.take().unwrap();
            thread::scope(|scope| {
                scope.spawn(|| pipe(a, &w, &run, "stdout"));
                scope.spawn(|| pipe(b, &w, &run, "stderr"));
                p.wait(&cancel, Duration::MAX)
            })
        });
        RUNS.lock().remove(&run);
        let mut exit = json!({"runId":run,"command":command,"code":result.as_ref().ok().and_then(|v|v.code()),"signal":null,"durationMs":start.elapsed().as_millis(),"finishedAt":now()});
        if let Err(e) = result {
            exit["error"] = json!(redact(&e.to_string()))
        }
        emit(&w, "process:exit", exit);
    });
    Ok(reply)
}

pub fn resolve(name: &str) -> PathBuf {
    #[cfg(windows)]
    if Path::new(name).components().count() == 1 && Path::new(name).extension().is_none() {
        if let Some(paths) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&paths).filter(|p| p.is_absolute()) {
                for extension in ["exe", "cmd", "bat"] {
                    let path = dir.join(name).with_extension(extension);
                    if path.is_file() {
                        return path;
                    }
                }
            }
        }
    }
    PathBuf::from(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn controlled_command_rules_and_quotes() {
        for command in [
            "",
            "git commit",
            "git push origin",
            "git.exe reset --hard",
            "rm file",
            "del f",
        ] {
            assert!(parse(&json!({"command":command})).is_err(), "{command}")
        }
        assert_eq!(
            parse(&json!({"command":"git diff \"a b\""})).unwrap(),
            ["git", "diff", "a b"]
        );
        assert_eq!(
            parse(&json!({"command":"git","args":["diff","a b"]})).unwrap(),
            ["git", "diff", "a b"]
        );
    }
    #[test]
    fn credential_redaction() {
        for message in [
            "Bearer abc123",
            "token=abc123",
            "api-key: abc123",
            "password=abc123",
        ] {
            assert!(!redact(message).contains("abc123"))
        }
    }
    #[test]
    fn pipes_and_timeout() -> Result<()> {
        let o = capture(
            program("git").args(["hash-object", "--stdin"]),
            Some(b"hello\n"),
            &AtomicBool::new(false),
            5,
        )?;
        assert_eq!(
            String::from_utf8(o.stdout)?.trim(),
            "ce013625030ba8dba906f756967f9e9ca394464a"
        );
        for cancel in [true, false] {
            #[cfg(windows)]
            let mut cmd = {
                let mut p = program("ping");
                p.args(["-n", "20", "127.0.0.1"]);
                p
            };
            #[cfg(unix)]
            let mut cmd = {
                let mut p = program("sleep");
                p.arg("20");
                p
            };
            let at = Instant::now();
            let e = capture(&mut cmd, None, &AtomicBool::new(cancel), 0).unwrap_err();
            assert!(e
                .to_string()
                .contains(if cancel { "canceled" } else { "timed out" }));
            assert!(at.elapsed().as_secs() < 4);
        }
        Ok(())
    }
}
