mod files;
mod journal;
mod provider;
mod server;
mod snapshot;
mod tasks;
use crate::{
    collaboration::Collaboration,
    common::*,
    process::{self, Managed},
};
use server::Server;
use std::{collections::HashMap, net::TcpListener, thread};
pub static REGISTRATION: Mutex<()> = Mutex::new(());
static GRANTS: Mutex<()> = Mutex::new(());
#[derive(Default)]
struct Profile {
    server: Option<Server>,
    agent: Option<Managed>,
}
#[derive(Default)]
pub struct Services {
    profiles: Mutex<HashMap<String, Arc<Mutex<Profile>>>>,
    collaboration: Mutex<Option<Collaboration>>,
    checkout: Mutex<Option<crate::collaboration::precheckout::Candidate>>,
}
pub fn state(home: &Path, backend: &str) -> PathBuf {
    home.join("local-resources")
        .join(&sha(json!(["service", backend]).to_string())[..24])
}
fn active() -> Result<()> {
    ensure!(
        !process::STOP.load(Ordering::Acquire),
        "客户端正在退出，无法启动本地服务"
    );
    Ok(())
}
fn secret() -> String {
    use rand::RngCore;
    let mut b = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut b);
    hex::encode(b)
}
fn listen(port: u16) -> Result<TcpListener> {
    TcpListener::bind(("0.0.0.0", port)).map_err(|e| match e.kind() {
        std::io::ErrorKind::AddrInUse => anyhow!(
            "端口 {port} 已被占用，但协议或凭据检测未通过。请检查服务版本、地址与访问凭据。"
        ),
        std::io::ErrorKind::PermissionDenied => anyhow!(
            "无法监听端口 {port}（EACCES）：系统拒绝访问，该端口可能被系统保留或受权限限制。"
        ),
        _ => e.into(),
    })
}
pub fn roots(cfg: &Value) -> Result<Vec<PathBuf>> {
    cfg["allowed_roots"]
        .as_array()
        .context("INVALID_ALLOWED_ROOTS")?
        .iter()
        .map(|r| {
            let path = absolute(Path::new(s(r))).context("INVALID_ALLOWED_ROOTS")?;
            ensure!(path.parent().is_some(), "INVALID_ALLOWED_ROOTS");
            Ok(path)
        })
        .collect()
}
pub fn grant(dir: &Path, items: &[String], create: bool) -> Result<Vec<PathBuf>> {
    let _guard = GRANTS.lock();
    let path = child(dir, "host.json")?;
    let mut c = read(&path)?;
    let mut existing = roots(&c)?;
    for item in items {
        let p = absolute(Path::new(item.trim()))?;
        ensure!(p.parent().is_some(), "不允许直接授权文件系统根目录");
        if create {
            fs::create_dir_all(&p)?
        }
        let real = dunce::canonicalize(p)?;
        ensure!(
            real.is_dir() && real.parent().is_some(),
            "INVALID_ALLOWED_ROOTS"
        );
        if !existing.contains(&real) {
            existing.push(real)
        }
    }
    c["allowed_roots"] = json!(existing);
    save(path, &c)?;
    Ok(existing)
}
pub(crate) fn configure(home: &Path, key: &str) -> Result<Value> {
    let _guard = GRANTS.lock();
    let dir = absolute(&state(home, key))?;
    fs::create_dir_all(&dir)?;
    let identity = child(&dir, "identity.json")?;
    if !identity.exists() {
        save(identity, &json!({"host_id":id()}))?
    }
    let path = child(dir.as_ref(), "host.json")?;
    let mut c = load(&path, json!({"allowed_roots":[]}))?;
    roots(&c)?;
    for k in ["token", "agent_token"] {
        if s(&c[k]).is_empty() {
            c[k] = json!(secret())
        }
    }
    ensure!(
        s(&c["token"]).len() >= 32,
        "Invalid desktop local resource configuration"
    );
    c["state_root"] = json!(dir);
    c["listen_host"] = json!("0.0.0.0");
    c["collaboration_registry_path"] = json!(registry(home));
    if key != "collaboration" {
        if s(&c["advertised_host"]).is_empty() {
            let host = if_addrs::get_if_addrs()?
                .into_iter()
                .find(|a| !a.is_loopback() && a.ip().is_ipv4())
                .map(|a| a.ip().to_string())
                .unwrap_or_else(|| "127.0.0.1".into());
            c["advertised_host"] = json!(host)
        }
        if c["port"].as_u64().unwrap_or_default() == 0 {
            c["port"] = json!(listen(0)?.local_addr()?.port())
        }
        while c["agent_port"].as_u64().unwrap_or_default() == 0 || c["agent_port"] == c["port"] {
            c["agent_port"] = json!(listen(0)?.local_addr()?.port())
        }
    }
    save(path, &c)?;
    Ok(c)
}
fn url(c: &Value, key: &str) -> String {
    format!("http://{}:{}", s(&c["advertised_host"]), c[key])
}
fn ready(client: &reqwest::blocking::Client, key: &str, c: &Value) -> bool {
    let base = url(c, "agent_port");
    let token = s(&c["agent_token"]);
    if key == "opencode" {
        client
            .get(format!("{base}/api/info"))
            .basic_auth("opencode", Some(token))
            .send()
            .and_then(|r| r.error_for_status()?.json::<Value>())
            .is_ok_and(|v| {
                s(&v["version"]).starts_with("2.") && v["pid"].is_u64() && v["urls"].is_array()
            })
    } else {
        client
            .get(base)
            .query(&[("token", token)])
            .send()
            .is_ok_and(|v| matches!(v.status().as_u16(), 200 | 302 | 303 | 307))
    }
}
// A LAN binding prints a warning with the same prefix before the pairing URL.
// Wait for a complete line so a partial read cannot persist a truncated token.
fn pairing_token(output: &str, expected: &str) -> Option<String> {
    let expected = reqwest::Url::parse(expected).ok()?.origin();
    output.rsplit_once('\n')?.0.lines().find_map(|line| {
        let location = line
            .trim()
            .strip_prefix("dsh web: ")?
            .split_whitespace()
            .next()?;
        let parsed = reqwest::Url::parse(location).ok()?;
        if parsed.origin() != expected
            || !parsed.username().is_empty()
            || parsed.password().is_some()
        {
            return None;
        }
        parsed
            .query_pairs()
            .find(|(k, v)| k == "token" && !v.is_empty())
            .map(|(_, v)| v.into_owned())
    })
}
fn agent(
    dir: &Path,
    key: &str,
    c: &mut Value,
    client: &reqwest::blocking::Client,
) -> Result<Managed> {
    let log = child(dir, "agent.log")?;
    let output = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .read(true)
        .open(&log)?;
    use std::io::Seek;
    let mut reader = fs::File::open(&log)?;
    reader.seek(std::io::SeekFrom::End(0))?;
    let mut cmd = process::program(process::resolve(key));
    let port = c["agent_port"].to_string();
    if key == "opencode" {
        cmd.args([
            "serve",
            "--hostname",
            s(&c["advertised_host"]),
            "--port",
            &port,
        ])
        .env("OPENCODE_SERVER_USERNAME", "opencode")
        .env("OPENCODE_SERVER_PASSWORD", s(&c["agent_token"]));
    } else {
        cmd.args([
            "web",
            "--host",
            s(&c["advertised_host"]),
            "--port",
            &port,
            "--no-open",
        ]);
    }
    let mut a = Managed::spawn(
        cmd.current_dir(dir)
            .stdout(output.try_clone()?)
            .stderr(output.try_clone()?),
    )?;
    let mut start = Instant::now();
    let mut logtext = String::new();
    let mut paired = key != "dsh";
    loop {
        active()?;
        ensure!(
            a.child.try_wait()?.is_none(),
            "{key} 启动失败，请检查端口 {port} 和日志 {}",
            log.display()
        );
        if !paired {
            ensure!(start.elapsed().as_secs() < 90, "DSH 未返回配对凭据");
            reader.read_to_string(&mut logtext)?;
            if let Some(token) = pairing_token(&logtext, &url(c, "agent_port")) {
                c["agent_token"] = json!(token);
                let _guard = GRANTS.lock();
                let mut current = read(dir.join("host.json"))?;
                current["agent_token"] = c["agent_token"].clone();
                save(dir.join("host.json"), &current)?;
                paired = true;
                start = Instant::now()
            }
        } else {
            if ready(client, key, c) {
                return Ok(a);
            }
            ensure!(start.elapsed().as_secs() < 30, "同机资源服务启动超时")
        }
        thread::sleep(Duration::from_millis(250))
    }
}
impl Services {
    pub fn close(&self) {
        self.collaboration.lock().take();
        self.checkout.lock().take();
        self.profiles.lock().clear()
    }
    pub fn collaborate(&self, app: &tauri::AppHandle, home: &Path, p: &Value) -> Result<Value> {
        let mut state = self.collaboration.lock();
        active()?;
        if state.is_none() {
            configure(home, "collaboration")?;
            *state = Some(Collaboration::new(home, Some(app.clone()))?)
        }
        if p["kind"] == "discard_reservation" {
            drop(state);
            let mut slot = self.checkout.lock();
            if slot
                .as_ref()
                .is_some_and(|s| s.matches(&p["payload"]["ticket"]))
            {
                let expired = slot.take();
                drop(slot);
                drop(expired);
            }
            return Ok(Value::Null);
        }
        if p["kind"] == "reserve_checkout" {
            let mut plan = state.as_mut().unwrap().plan_precheckout(&p["payload"])?;
            drop(state);
            let Some(mut slot) = self.checkout.try_lock() else {
                return Ok(Value::Null);
            };
            if slot.is_some() {
                return Ok(Value::Null);
            }
            let Some(result) = plan.reserve()? else {
                return Ok(Value::Null);
            };
            active()?;
            *slot = Some(plan);
            return Ok(result);
        }
        if p["kind"] == "precheckout" {
            let mut plan = state.as_mut().unwrap().plan_precheckout(&p["payload"])?;
            // A large checkout must not block other windows or lease heartbeats.
            drop(state);
            if let Some(ticket) = p["payload"]["reservation"].as_str() {
                let mut slot = self.checkout.lock();
                if let Some(warm) = slot.as_mut() {
                    if warm.matches(&Value::String(ticket.to_owned())) && plan.consume(warm)? {
                        slot.take();
                    }
                }
            }
            plan.materialize()?;
            let mut state = self.collaboration.lock();
            active()?;
            return state
                .as_mut()
                .context("COLLABORATION_CLOSED")?
                .stage_precheckout(plan);
        }
        state.as_mut().unwrap().execute(p)
    }
    pub fn execute(&self, home: &Path, name: &str, p: &Value) -> Result<Value> {
        let key = s(&p["backend"]);
        ensure!(
            matches!(key, "opencode" | "dsh"),
            "Unsupported local resource capability"
        );
        let profile = self.profiles.lock().entry(key.into()).or_default().clone();
        let mut profile = profile.lock();
        active()?;
        let dir = state(home, key);
        if name == "configure-roots" {
            if !dir.join("host.json").exists()
                || s(&p["resourceServiceUrl"]).trim_end_matches('/')
                    != url(&read(dir.join("host.json"))?, "port")
            {
                return Ok(json!({"managed":false}));
            }
            let root = s(&p["workspaceRoot"]);
            ensure!(
                !root.is_empty() && p["repoRoots"].is_array(),
                "保存执行资源前，请填写本地工作区根目录"
            );
            fs::create_dir_all(absolute(Path::new(root))?)?;
            let mut list = vec![root.to_owned()];
            list.extend(arr(&p["repoRoots"]).iter().map(|v| s(v).to_owned()));
            grant(&dir, &list, false)?;
            return Ok(json!({"managed":true}));
        }
        ensure!(
            matches!(name, "ensure" | "start"),
            "Unknown resources command"
        );
        let mut c = configure(home, key)?;
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(1))
            .build()?;
        if name == "start" {
            let ip = s(&c["advertised_host"])
                .parse::<std::net::Ipv4Addr>()
                .context("Invalid local Agent address")?;
            ensure!(
                ip.is_loopback() || if_addrs::get_if_addrs()?.iter().any(|v| v.ip() == ip),
                "本机地址已变化，请检查执行资源配置"
            );
        }
        let start = name == "start" && !ready(&client, key, &c);
        if start {
            drop(listen(serde_json::from_value(c["agent_port"].clone())?)?)
        }
        let fresh = profile.server.as_ref().is_none_or(|a| !a.running());
        if fresh {
            profile.server.take();
            profile.server = Some(Server::start(
                &dir,
                listen(serde_json::from_value(c["port"].clone())?)?,
            )?)
        }
        active()?;
        if start {
            match agent(&dir, key, &mut c, &client) {
                Ok(a) => profile.agent = Some(a),
                Err(e) => {
                    if fresh {
                        profile.server.take();
                    }
                    return Err(e);
                }
            }
        }
        active()?;
        let mut reply = json!({"resource_service_url":url(&c,"port"),"host_token":c["token"]});
        if name == "start" {
            reply["service_url"] = json!(url(&c, "agent_port"));
            reply["agent_token"] = c["agent_token"].clone()
        }
        Ok(reply)
    }
}

#[cfg(test)]
mod tests;
