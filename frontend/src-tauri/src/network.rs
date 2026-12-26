use crate::{
    common::*,
    process::STOP,
    system::{config, http},
};
use reqwest::{blocking::Client, redirect::Policy, Url};
use std::{
    io::{BufRead, BufReader},
    net::TcpListener,
};
pub fn client(seconds: u64) -> Result<Client> {
    Ok(Client::builder()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(seconds))
        .build()?)
}
pub fn webhook(p: &Value) -> Value {
    let error = |v: &str| json!({"ok":false,"error":v});
    let url = s(&p["url"]);
    let Ok(u) = http(url) else {
        return error("NetworkError");
    };
    if url.len() > 2048 || u.fragment().is_some() {
        return error("NetworkError");
    }
    let body = p["body"].to_string();
    if body.encode_utf16().count() > 64000 {
        return error("ResponseTooLarge");
    }
    let Ok(c) = client(3) else {
        return error("NetworkError");
    };
    match c
        .post(u)
        .header("Content-Type", "application/json")
        .header("X-Webhook-Event-Id", s(&p["event_id"]))
        .body(body)
        .send()
    {
        Ok(r) if r.status().is_success() => json!({"ok":true}),
        Ok(r) if !r.status().is_redirection() => error("HttpError"),
        Err(e) if e.is_timeout() => error("TimeoutError"),
        _ => error("NetworkError"),
    }
}
fn outcome(url: &Url) -> Value {
    let mut v = json!({});
    for (k, x) in url.query_pairs() {
        if matches!(k.as_ref(), "ticket" | "status" | "error") {
            v[k.as_ref()] = json!(x)
        }
    }
    v
}
fn callback(url: &Url, base: &str, c: &Client) -> Result<Option<Value>> {
    let mut v = outcome(url);
    if v["ticket"].is_string() || v["error"].is_string() {
        return Ok(Some(v));
    }
    let query: std::collections::HashMap<_, _> = url.query_pairs().collect();
    if let (Some(code), Some(state)) = (query.get("code"), query.get("state")) {
        let response = c
            .get(format!("{base}/callback"))
            .query(&[("code", code), ("state", state)])
            .send()?;
        v = if let Some(loc) = response.headers().get("location") {
            outcome(&url.join(loc.to_str()?)?)
        } else {
            json!({"error":"oauth_no_ticket_location"})
        };
        return Ok(Some(v));
    }
    Ok(None)
}
pub fn oauth(w: &tauri::WebviewWindow, home: &Path, p: &Value) -> Result<Value> {
    let provider = s(&p["provider"]);
    ensure!(valid(provider, 128), "oauth start: provider is required");
    let cfg = config(home, "get", p)?;
    let base = format!("{}/api/auth/oauth/{provider}", s(&cfg["serverUrl"]));
    http(&base)?;
    let port = std::env::var("SDD_OAUTH_LOOPBACK_PORT")
        .ok()
        .and_then(|x| x.parse::<u16>().ok())
        .filter(|p| *p != 0)
        .unwrap_or(18790);
    let listener = TcpListener::bind(("127.0.0.1", port))
        .with_context(|| format!("oauth start: cannot bind loopback port {port}"))?;
    listener.set_nonblocking(true)?;
    let c = client(15)?;
    let mut req = c.get(format!("{base}/authorize")).query(&[
        ("client_type", "desktop"),
        (
            "intent",
            if p["intent"] == "bind" {
                "bind"
            } else {
                "login"
            },
        ),
        ("loopback_port", &port.to_string()),
    ]);
    if let Some(token) = cfg["token"].as_str() {
        req = req.bearer_auth(token)
    }
    let url = req.send()?.json::<Value>()?;
    crate::system::execute(
        w,
        home,
        "open-external",
        &json!({"url":url["authorize_url"]}),
    )?;
    let start = Instant::now();
    let reply = loop {
        ensure!(!STOP.load(Ordering::Acquire), "Application closed");
        if start.elapsed().as_secs() > 300 {
            break json!({"error":"oauth_timeout"});
        }
        let mut stream = match listener.accept() {
            Ok((io, _)) => io,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(30));
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        let mut line = String::new();
        if BufReader::new((&stream).take(16384))
            .read_line(&mut line)
            .is_err()
        {
            continue;
        }
        let Some(path) = line
            .strip_prefix("GET ")
            .and_then(|x| x.split(' ').next())
            .filter(|x| x.starts_with("/callback?"))
        else {
            let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nConnection: close\r\n\r\n");
            continue;
        };
        let url = Url::parse(&format!("http://127.0.0.1:{port}{path}"))?;
        let _=stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n<h2>Authentication complete</h2>You can close this tab and return to the app.");
        match callback(&url, &base, &c) {
            Ok(Some(v)) => break v,
            Ok(None) => continue,
            Err(_) => break json!({"error":"oauth_exchange_failed"}),
        }
    };
    emit(w, "oauth:ticket", reply.clone());
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn responder(status: &'static str) -> Result<String> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}", listener.local_addr()?);
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut data = [0u8; 4096];
            let _ = stream.read(&mut data);
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
        });
        Ok(url)
    }
    #[test]
    fn webhook_posts_the_request_id_and_json_to_a_real_listener() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}/notify", listener.local_addr()?);
        let listener_thread = std::thread::spawn(move || -> Result<()> {
            use std::io::{BufRead, BufReader};
            let (mut stream, _) = listener.accept()?;
            stream.set_read_timeout(Some(Duration::from_secs(5)))?;
            let mut reader = BufReader::new(&stream);
            let mut lines = String::new();
            while reader.read_line(&mut lines)? != 0 && !lines.ends_with("\r\n\r\n") {}
            let mut data = [0u8; 11];
            reader.read_exact(&mut data)?;
            assert!(lines.starts_with("POST /notify "));
            let lower = lines.to_lowercase();
            assert!(lower.contains("\r\nx-webhook-event-id: event-7\r\n"));
            assert!(lower.contains("\r\ncontent-type: application/json\r\n"));
            assert_eq!(&data, br#"{"event":1}"#);
            write!(
                stream,
                "HTTP/1.1 202 Accepted\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
            )?;
            Ok(())
        });
        let res = webhook(&json!({"url":url,"event_id":"event-7","body":{"event":1}}));
        listener_thread.join().unwrap()?;
        assert_eq!(res["ok"], true);
        Ok(())
    }
    #[test]
    fn webhook_refuses_redirects_and_large_bodies() -> Result<()> {
        for (status, expected) in [
            ("204 No Content", true),
            ("404 Not Found", false),
            ("302 Found\r\nLocation: https://example.invalid", false),
        ] {
            assert_eq!(
                webhook(&json!({"url":responder(status)?,"body":{"event":1},"event_id":"abc"}))
                    ["ok"],
                expected
            )
        }
        assert_eq!(
            webhook(&json!({"url":"https://example.invalid","body":"x".repeat(65000)}))["error"],
            "ResponseTooLarge"
        );
        assert_eq!(webhook(&json!({"url":"file:///local"}))["ok"], false);
        Ok(())
    }
    #[test]
    fn oauth_redemption_only_returns_ticket_status_or_error() -> Result<()> {
        let url = Url::parse("http://127.0.0.1/callback?code=code&state=a")?;
        let base = responder("302 Found\r\nLocation: /finish?ticket=ok&status=done&token=ignored")?;
        assert_eq!(
            callback(&url, &base, &client(3)?)?,
            Some(json!({"ticket":"ok","status":"done"}))
        );
        assert!(callback(
            &Url::parse("http://127.0.0.1/favicon.ico")?,
            &base,
            &client(3)?
        )?
        .is_none());
        Ok(())
    }
}
