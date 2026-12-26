use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    env, fs,
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    time::Duration,
};

fn main() -> Result<()> {
    let args: Vec<_> = env::args().collect();
    ensure!(
        args.len() == 3 && args[1] == "-c",
        "Foreground shell required"
    );
    let addr: SocketAddr = env::var("WORKSPACE_JOINT_SOCKET")?.parse()?;
    ensure!(addr.ip().is_loopback(), "Local agent required");
    let key = fs::read_to_string(env::var_os("WORKSPACE_JOINT_CREDENTIAL").context("credential")?)?;
    let key = key.trim();
    ensure!(
        key.len() >= 32 && key.bytes().all(|b| b.is_ascii_graphic()),
        "Invalid credential"
    );
    let body = serde_json::to_vec(&json!({"sid":env::var("OPENCODE_SESSION_ID")?,"cmd":args[2]}))?;
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(3))?;
    stream.set_read_timeout(Some(Duration::from_secs(70)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    write!(stream,"POST /joint/exec HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {key}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len())?;
    stream.write_all(&body)?;
    let mut response = String::new();
    stream
        .take(16 * 1024 * 1024)
        .read_to_string(&mut response)?;
    let (headers, payload) = response
        .split_once("\r\n\r\n")
        .context("invalid response")?;
    ensure!(
        headers.starts_with("HTTP/1.1 200 "),
        "Agent refused shell request"
    );
    let result: Value = serde_json::from_str(payload)?;
    let exit = result["exit"].as_i64().context("missing exit")?;
    std::io::stdout().write_all(
        result["stdout"]
            .as_str()
            .context("missing output")?
            .as_bytes(),
    )?;
    std::process::exit(exit as i32)
}
