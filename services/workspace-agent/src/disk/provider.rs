use super::*;
use workspace_core::{dsh, read, save};
fn claude_home() -> PathBuf {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::home_dir().unwrap_or_default().join(".claude"))
}
fn project(t: &Task) -> Result<PathBuf> {
    let home = std::env::var_os("CLAUDE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(claude_home);
    let key = portable(&t.root)?
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>();
    child(&home, &format!("projects/{key}"))
}
fn locate(root: &Path, session: &str) -> Result<Option<PathBuf>> {
    if session.is_empty() || !root.try_exists()? {
        return Ok(None);
    }
    segment(session)?;
    let name = format!("{session}.jsonl");
    for e in walkdir::WalkDir::new(root).follow_links(false) {
        let e = e?;
        if e.file_type().is_file() && e.file_name() == std::ffi::OsStr::new(&name) {
            return Ok(Some(absolute(e.path())?));
        }
    }
    Ok(None)
}
/// Keep only a bounded buffer even for a multi-gigabyte assistant log.
/// Validate before replacing a previously usable compensation copy.
fn copy_log(source: &Path, dest: &Path, expected: Option<&str>) -> Result<Value> {
    use sha2::{Digest, Sha256};
    let checked = absolute(dest)?;
    let directory = checked.parent().context("session directory")?;
    fs::create_dir_all(directory)?;
    let mut output = tempfile::NamedTempFile::new_in(directory)?;
    let mut input = blobs::open(source)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let (mut length, mut lines, mut terminated) = (0_u64, 0_u64, false);
    loop {
        let n = input.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        length += n as u64;
        ensure!(length <= blobs::PRIVATE_MAX, "session too large");
        lines += buffer[..n].iter().filter(|&&c| c == b'\n').count() as u64;
        terminated = buffer[n - 1] == b'\n';
        hash.update(&buffer[..n]);
        output.write_all(&buffer[..n])?;
    }
    let digest = hex::encode(hash.finalize());
    if let Some(expected) = expected {
        ensure!(expected == digest, "corrupt provider backup");
    } else {
        ensure!(
            blobs::hash(source)?.raw == digest,
            "provider changed during capture"
        );
    }
    output.as_file().sync_all()?;
    output.persist(&checked)?;
    Ok(
        json!({"source_sha256":digest,"source_size":length,"record_boundary":{
            "kind":"newline-delimited","byte_end":length,"line_end":lines,"ends_with_newline":terminated
        }}),
    )
}
fn fork_dsh(sessions: &Path, session: &str, cwd: &Path) -> Result<Value> {
    segment(session)?;
    // Session IDs can be issued before the first persisted provider event.
    if dsh::locate(sessions, session)?.is_none() {
        return Ok(json!({"session_id":null}));
    }
    let next = dsh::fork(sessions, session, cwd).map_err(|_| {
        fault(
            409,
            "DSH_SESSION_FORK_FAILED",
            "无法隔离恢复后的 DSH 会话。",
        )
    })?;
    Ok(json!({"session_id":next}))
}
fn file(current: bool) -> &'static str {
    if current {
        "current-provider.json"
    } else {
        "provider.json"
    }
}
pub fn backup(t: &Task, root: &Path, p: &Value, current: bool) -> Result<Value> {
    let session = string(&p["session_id"]);
    if !session.is_empty() {
        segment(session)?
    }
    match p["provider"].as_str().unwrap_or("none") {
        "none" | "opencode" | "dsh" => {
            return dsh::backup(&dsh::root(&Value::Null), root, p, current)
        }
        "claude" => (),
        _ => bail!("invalid session provider"),
    }
    let mut meta = json!({"provider":"claude","kind":"claude_jsonl","session_id":p["session_id"],"source":null,"source_exists":false,"copy":null});
    if let Some(source) = locate(&project(t)?, session)? {
        let dir = if current {
            "current-provider"
        } else {
            "provider"
        };
        let dest = child(root, &format!("{dir}/{session}.jsonl"))?;
        let info = copy_log(&source, &dest, None)?;
        meta.as_object_mut()
            .context("session metadata")?
            .extend(info.as_object().context("log info")?.clone());
        meta["source"] = json!(source);
        meta["source_exists"] = json!(true);
        meta["copy"] = json!(dest);
    }
    save(root.join(file(current)), &meta)?;
    Ok(meta)
}
fn restore(t: &Task, root: &Path, p: &Value, current: bool) -> Result<()> {
    let path = child(root, file(current))?;
    if current && !path.try_exists()? {
        return Ok(());
    }
    let meta = read(path)?;
    if !current {
        ensure!(
            meta["provider"] == p["provider"]
                || matches!(
                    (string(&meta["provider"]), string(&p["provider"])),
                    ("none" | "opencode", "none" | "opencode")
                ),
            "provider mismatch"
        );
    }
    match required(&meta, "kind")? {
        "claude_jsonl" => {
            let project = project(t)?;
            if let Some(src) = meta["source"].as_str() {
                let target = inside(src, &[project])?;
                let copy = inside(required(&meta, "copy")?, &[root.into()])?;
                copy_log(&copy, &target, Some(required(&meta, "source_sha256")?))?;
            } else if let Some(target) = locate(
                &project,
                p["session_id"]
                    .as_str()
                    .unwrap_or(string(&meta["session_id"])),
            )? {
                fs::remove_file(target)?;
            }
        }
        "dsh_session_dir" => dsh::restore(&dsh::root(&Value::Null), root, current)?,
        "none" => (),
        _ => bail!("invalid provider kind"),
    }
    Ok(())
}
pub fn execute(t: &Task, root: &Path, p: &Value) -> Result<Value> {
    ensure!(root.is_dir(), "checkpoint missing");
    match required(p, "action")? {
        "backup_provider" => return backup(t, root, p, true),
        "restore_backup" => restore(t, root, p, true)?,
        "restore_provider" => restore(t, root, p, false)?,
        "fork_dsh" => {
            let id = required(p, "session_id")?;
            return fork_dsh(&dsh::root(&Value::Null), id, &t.root);
        }
        "cleanup_dsh" => dsh::cleanup(&dsh::root(&Value::Null), required(p, "session_id")?)?,
        _ => bail!("invalid snapshot action"),
    }
    Ok(Value::Null)
}
pub fn catalog(t: &Task) -> Result<Value> {
    let managed = if cfg!(windows) {
        PathBuf::from(std::env::var_os("PROGRAMFILES").unwrap_or_else(|| "C:/Program Files".into()))
            .join("ClaudeCode/managed-settings.json")
    } else if cfg!(target_os = "macos") {
        PathBuf::from("/Library/Application Support/ClaudeCode/managed-settings.json")
    } else {
        PathBuf::from("/etc/claude-code/managed-settings.json")
    };
    let mut aliases = json!(["default", "sonnet", "opus", "haiku", "opusplan"]);
    let mut model = String::new();
    let mut env = BTreeMap::new();
    for path in [
        claude_home().join("settings.json"),
        t.root.join(".claude/settings.json"),
        t.root.join(".claude/settings.local.json"),
        managed,
    ] {
        let Ok(bytes) = blobs::read(&path, 2 * 1024 * 1024) else {
            continue;
        };
        let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        if let Some(map) = value["env"].as_object() {
            for (k, v) in map {
                if let Some(s) = v.as_str() {
                    env.insert(k.clone(), s.to_owned());
                }
            }
        }
        if let Some(s) = value["model"].as_str() {
            model = s.to_owned();
        }
        if value["availableModels"].is_array() {
            aliases = value["availableModels"].clone();
        }
    }
    let lookup = |name: &str| {
        env.get(name)
            .cloned()
            .or_else(|| std::env::var(name).ok())
            .filter(|s| !s.is_empty())
    };
    let default = lookup("ANTHROPIC_MODEL")
        .or_else(|| (!model.is_empty()).then_some(model))
        .or_else(|| lookup("ANTHROPIC_DEFAULT_MODEL"))
        .unwrap_or_else(|| "default".to_owned());
    let mut options = vec![];
    for alias in aliases
        .as_array()
        .context("aliases")?
        .iter()
        .filter_map(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        let label = if alias == "default" {
            "Claude Code 默认".into()
        } else if let Some(m) = lookup(&format!("ANTHROPIC_DEFAULT_{}_MODEL", alias.to_uppercase()))
        {
            format!("{alias} · {m}")
        } else {
            alias.to_owned()
        };
        options.push(json!({"value":alias,"label":label}));
    }
    if !options.iter().any(|v| v["value"] == default) {
        options.insert(0, json!({"value":default,"label":default}));
    }
    Ok(json!({"options":options,"default_model":default}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn log_copy_rejects_corrupt_backup_before_writing_live_provider() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let source = temp.path().join("session.jsonl");
        let backup = temp.path().join("backup/session.jsonl");
        let original = format!("{}\n{{}}\n", "x".repeat(65535));
        atomic(&source, &original)?;
        let info = copy_log(&source, &backup, None)?;
        let digest = required(&info, "source_sha256")?;
        assert_eq!(info["record_boundary"]["line_end"], 2);
        assert_eq!(info["record_boundary"]["ends_with_newline"], true);
        atomic(&source, b"active")?;
        copy_log(&backup, &source, Some(digest))?;
        assert_eq!(fs::read(&source)?, original.as_bytes());
        atomic(&backup, b"corrupt")?;
        assert!(copy_log(&backup, &source, Some(digest)).is_err());
        assert_eq!(fs::read(&source)?, original.as_bytes());
        Ok(())
    }
    #[test]
    fn early_session_and_isolated_dsh_prefix() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("sessions");
        let task = tmp.path().join("task");
        assert_eq!(fork_dsh(&root, "live", &task)?, json!({"session_id":null}));
        let file = root.join("--task--/live/session.jsonl.zstd");
        let data=b"{\"type\":\"session\",\"id\":\"live\"}\n{\"seq\":0}\n{\"seq0\":1,\"data\":{\"dt\":[0]}}\n{\"seq\":9}\n";
        atomic(&file, zstd::encode_all(&data[..], 3)?)?;
        atomic(file.parent().unwrap().join("sidecar"), "preserved")?;
        let cp = tmp.path().join("checkpoint");
        dsh::backup(
            &root,
            &cp,
            &json!({"session_id":"live","provider":"dsh"}),
            false,
        )?;
        atomic(&file, "changed")?;
        dsh::restore(&root, &cp, false)?;
        let response = fork_dsh(&root, "live", &task)?;
        let id = required(&response, "session_id")?;
        let next = dsh::locate(&root, id)?.context("missing cold session")?;
        let text = String::from_utf8(zstd::decode_all(blobs::open(&next)?)?)?;
        assert!(text.contains(id) && text.contains("seq0") && !text.contains(":9"));
        assert_eq!(
            fs::read(next.parent().unwrap().join("sidecar"))?,
            b"preserved"
        );
        dsh::cleanup(&root, id)?;
        assert!(file.is_file() && !next.exists());
        assert!(dsh::cleanup(&root, "live").is_err());
        Ok(())
    }
}
