//! File-backed DSH session ownership, restore and cold continuation.
use crate::{absolute, atomic, child, inside, link, read, save};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};
fn s(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn id() -> String {
    uuid::Uuid::new_v4().to_string()
}
fn walk(root: &Path) -> Result<Vec<String>> {
    fn list(dir: &Path, root: &Path, files: &mut Vec<String>) -> Result<()> {
        for e in fs::read_dir(dir)? {
            let p = e?.path();
            let m = p.symlink_metadata()?;
            ensure!(!link(&m), "SYMLINK_NOT_ALLOWED");
            if m.is_dir() {
                list(&p, root, files)?
            } else if m.is_file() {
                files.push(p.strip_prefix(root)?.to_string_lossy().replace('\\', "/"))
            }
        }
        Ok(())
    }
    let mut files = vec![];
    let root = absolute(root)?;
    if root.try_exists()? {
        list(&root, &root, &mut files)?
    }
    files.sort();
    Ok(files)
}

pub fn root(c: &Value) -> PathBuf {
    c["dsh_session_root"]
        .as_str()
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("DSH_SESSION_ROOT").map(PathBuf::from))
        .unwrap_or_else(|| {
            std::env::var_os("DSH_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| std::env::home_dir().unwrap_or_default().join(".dsh"))
                .join("sessions")
        })
}
pub fn encode(id: &str) -> String {
    let mut name = String::new();
    for c in id.encode_utf16() {
        if c < 128 && (c as u8).is_ascii_alphanumeric()
            || matches!(c, 45 | 95)
            || c == 46 && !matches!(id, "." | "..")
        {
            name.push(c as u8 as char)
        } else {
            name.push_str(&format!("~{c:04X}"))
        }
    }
    name
}
pub fn locate(dir: &Path, id: &str) -> Result<Option<PathBuf>> {
    ensure!(!id.is_empty(), "EMPTY_SESSION_ID");
    let mut found = None;
    if !dir.exists() {
        return Ok(None);
    }
    for entry in fs::read_dir(absolute(dir)?)? {
        let e = entry?;
        if !e.file_type()?.is_dir() {
            continue;
        }
        for suffix in ["session.jsonl", "session.jsonl.zstd"] {
            let path = child(&e.path(), &format!("{}/{suffix}", encode(id)))?;
            if path.exists() {
                ensure!(found.is_none(), "DSH_SESSION_AMBIGUOUS");
                found = Some(path)
            }
        }
    }
    Ok(found)
}
pub fn copy(source: &Path, dest: &Path) -> Result<()> {
    for name in walk(source)? {
        let target = child(dest, &name)?;
        fs::create_dir_all(target.parent().context("invalid target")?)?;
        ensure!(!target.exists(), "destination already exists");
        fs::copy(child(source, &name)?, target)?;
    }
    Ok(())
}
pub fn fork(dir: &Path, key: &str, cwd: &Path) -> Result<String> {
    let src = locate(dir, key)?.context("DSH_SESSION_NOT_FOUND")?;
    let z = src.extension().is_some_and(|x| x == "zstd");
    let bytes = fs::read(&src)?;
    let text = String::from_utf8(if z {
        zstd::decode_all(&bytes[..])?
    } else {
        bytes
    })?;
    let mut lines = text.trim_end().lines();
    let mut h: Value = serde_json::from_str(lines.next().unwrap_or(""))?;
    ensure!(
        h["type"] == "session" && h["id"] == key,
        "DSH_SESSION_HEADER_INVALID"
    );
    let next = format!("session-revert-{}", id().replace('-', ""));
    h["id"] = json!(next);
    h["cwd"] = json!(cwd);
    let mut expected = 0;
    let mut events = String::new();
    for line in lines {
        let v: Value = serde_json::from_str(line)?;
        let (start, span) = if let Some(seq) = v["seq"].as_u64() {
            (seq, 1)
        } else {
            (
                v["seq0"].as_u64().context("DSH_SESSION_SEQUENCE_INVALID")?,
                v["data"]["dt"]
                    .as_array()
                    .context("DSH_SESSION_SEQUENCE_INVALID")?
                    .len() as u64
                    + 1,
            )
        };
        if start != expected {
            break;
        }
        expected += span;
        events.push_str(line);
        events.push('\n')
    }
    let slug = encode(&regex::Regex::new(r"[/\\:]+")?.replace_all(&cwd.to_string_lossy(), "-"));
    let slug = slug.trim_start_matches('-');
    let slug = if slug.is_empty() {
        "root"
    } else {
        &slug[..slug.len().min(251)]
    };
    let dest = child(dir, &format!("--{slug}--/{next}"))?;
    ensure!(!dest.exists(), "DSH_FORK_EXISTS");
    let first = format!("{h}\n");
    let data = if z {
        let mut b = zstd::encode_all(first.as_bytes(), 3)?;
        if !events.is_empty() {
            b.extend(zstd::encode_all(events.as_bytes(), 3)?)
        }
        b
    } else {
        (first + &events).into_bytes()
    };
    let parent = src.parent().unwrap();
    for name in walk(parent)? {
        if !matches!(name.as_str(), "session.jsonl" | "session.jsonl.zstd") {
            atomic(child(&dest, &name)?, fs::read(child(parent, &name)?)?)?
        }
    }
    atomic(dest.join(src.file_name().unwrap()), data)?;
    Ok(next)
}
pub fn cleanup(root: &Path, id: &str) -> Result<()> {
    ensure!(
        regex::Regex::new("^session-revert-[a-f0-9]{32}$")?.is_match(id),
        "DSH_FORK_OWNERSHIP_REQUIRED"
    );
    if let Some(file) = locate(root, id)? {
        fs::remove_dir_all(file.parent().unwrap())?
    }
    Ok(())
}
fn manifest(dir: &Path) -> Result<Value> {
    let mut out = json!({});
    for name in walk(dir)? {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        std::io::copy(&mut fs::File::open(child(dir, &name)?)?, &mut hash)?;
        out[&name] = json!(hex::encode(hash.finalize()));
    }
    Ok(out)
}
pub fn backup(root: &Path, checkpoint: &Path, p: &Value, current: bool) -> Result<Value> {
    let provider = p["provider"].as_str().unwrap_or("opencode");
    let session = s(&p["session_id"]);
    let prefix = if current {
        "current-provider"
    } else {
        "provider"
    };
    let mut v = json!({"provider":provider,"kind":if provider=="dsh"{"dsh_session_dir"}else{"none"},"session_id":p["session_id"],"source":null,"source_exists":false,"copy":null});
    if provider == "dsh" && !session.is_empty() {
        if let Some(file) = locate(root, session)? {
            let source = file.parent().unwrap();
            let dest = child(checkpoint, &format!("{prefix}/session"))?;
            if current && dest.is_dir() {
                fs::remove_dir_all(&dest)?;
            }
            copy(source, &dest)?;
            let files = manifest(&dest)?;
            ensure!(manifest(source)? == files, "DSH_SESSION_CHANGED");
            v["record_boundary"] = json!({"kind":"session-directory","files":files.as_object().context("manifest")?.keys().collect::<Vec<_>>()});
            v["files"] = files;
            v["source"] = json!(source);
            v["source_exists"] = json!(true);
            v["copy"] = json!(dest)
        }
    }
    save(checkpoint.join(format!("{prefix}.json")), &v)?;
    Ok(v)
}
pub fn restore(root: &Path, checkpoint: &Path, current: bool) -> Result<()> {
    let m = read(checkpoint.join(if current {
        "current-provider.json"
    } else {
        "provider.json"
    }))?;
    if m["kind"] != "dsh_session_dir" || m["source"].is_null() {
        return Ok(());
    }
    let root = absolute(root)?;
    let target = inside(s(&m["source"]), std::slice::from_ref(&root))?;
    ensure!(
        target.strip_prefix(&root)?.components().count() == 2
            && target.ends_with(encode(s(&m["session_id"]))),
        "INVALID_SESSION_ROOT"
    );
    let backup = inside(s(&m["copy"]), &[checkpoint.into()])?;
    ensure!(backup.is_dir(), "PROVIDER_BACKUP_MISSING");
    ensure!(manifest(&backup)? == m["files"], "PROVIDER_BACKUP_CORRUPT");
    let tmp = tempfile::tempdir_in(target.parent().unwrap())?;
    copy(&backup, tmp.path())?;
    ensure!(manifest(tmp.path())? == m["files"], "PROVIDER_COPY_CORRUPT");
    let prior = target.parent().unwrap().join(format!(".rollback-{}", id()));
    if target.exists() {
        fs::rename(&target, &prior)?;
    }
    if let Err(error) = fs::rename(tmp.path(), &target) {
        if prior.exists() {
            fs::rename(&prior, &target)?;
        }
        return Err(error.into());
    }
    if prior.exists() {
        fs::remove_dir_all(prior)?;
    }
    Ok(())
}
