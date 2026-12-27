//! A control-plane grant for exactly one native Read during initial capture.
//! Only the requested, tracked Git blob can enter the empty reservation.
//! No private store, template, checkout or peer directory is linked here.
use super::*;
use crate::{disk, storage::git_bytes};
use launch::RESERVED;
use parking_lot::{Mutex, MutexGuard};
use std::{
    io::{Read, Write},
    time::{Duration, Instant},
};

pub(super) fn grant(node: &Node, task: &str, data: &Value) -> Result<Value> {
    let sid = id(field(data, "session")?)?;
    let mut gate = node.get(RESERVED, task)?.context("Missing reservation")?;
    let repos: Vec<Repo> = serde_json::from_value(data["repositories"].clone())?;
    let mut binding = node.get(SESSION, sid)?.context("Missing session")?;
    ensure!(
        node.strategy == "xfs_reflink"
            && node.get(AUTHOR, task)?.is_none()
            && repos.len() == 1
            && repos[0]
                .repository_id
                .as_deref()
                .is_some_and(|s| !s.is_empty())
            && gate["scope"] == launch::identity(&repos)
            && gate["workspace"] == data["workspace"]
            && gate["session"] == sid
            && binding["pending"] == true
            && binding["task"] == task
            && ["job", "epoch"]
                .iter()
                .all(|&k| gate[k] == data[k] && binding[k] == data[k]),
        "Read grant fenced"
    );
    if gate["read_repos"].is_null() {
        gate["read_repos"] = json!(repos);
        gate["until"] = json!(chrono::Utc::now().timestamp_millis() + 30_000);
        node.put(RESERVED, task, &gate)?;
    }
    ensure!(gate["read_repos"] == json!(repos), "Read baseline changed");
    binding["read"] = json!(true);
    node.put(SESSION, sid, &binding)?;
    eprintln!(
        "workspace-phase task={task} first_read=offered at={}",
        chrono::Utc::now().timestamp_millis()
    );
    Ok(Value::Null)
}

fn reader(task: &str, gate: &Value) -> Result<Author> {
    Ok(Author {
        id: task.into(),
        session: Some(field(gate, "session")?.into()),
        job: field(gate, "job")?.into(),
        epoch: gate["epoch"].as_u64().context("No epoch")?,
        workspace: field(gate, "workspace")?.into(),
        repositories: serde_json::from_value(gate["read_repos"].clone())?,
        ..Default::default()
    })
}

fn read_regular(path: &Path) -> Result<(Vec<u8>, Blob)> {
    let (input, meta) = disk::checked_open(path)?;
    trees::safe(&meta)?;
    ensure!(
        meta.len() <= MAX_TEXT as u64,
        "File too large for first read"
    );
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    input.take(MAX_TEXT as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == meta.len()
            && disk::stamp(&meta) == disk::stamp(&disk::checked_open(path)?.1),
        "Changing read input"
    );
    let blob = Blob(sha(&bytes), trees::mode(&meta));
    Ok((bytes, blob))
}

fn source(node: &Node, a: &Author, data: &Value) -> Result<(String, Vec<u8>, Blob)> {
    let args = &data["input"];
    ensure!(
        args.as_object().is_some_and(|obj| obj
            .keys()
            .all(|k| matches!(k.as_str(), "path" | "filePath" | "offset" | "limit"))),
        "Unsupported Read"
    );
    let requested = match (args.get("path"), args.get("filePath")) {
        (Some(Value::String(p)), None) | (None, Some(Value::String(p))) => p,
        _ => bail!("Ambiguous Read"),
    };
    let path = tools::relative(&a.work(node)?, requested)?;
    trees::check(&path)?;
    disk::safe_delivery(&path)?;
    ensure!(!disk::secret(&path), "Restricted path");
    trees::validate_scope(node, a)?;
    let [repo] = a.repositories.as_slice() else {
        bail!("Ambiguous repository")
    };
    let name = repo.relative(&path).context("Outside checkout")?;
    disk::safe_delivery(name)?;
    let root = trees::checkout(node, a, repo)?;
    let state = node.get("tasks", &a.id)?.context("Unknown task")?;
    let entry = &state["entries"][0];
    let commit = &repo.base_commit_sha;
    ensure!(entry["sha"] == *commit, "Unexpected commit");
    let lower = child(
        &node.root,
        &format!("templates/{}/{commit}/tree", field(entry, "key")?),
    )?;
    ensure!(
        crate::overlay::untouched(node, &root, &lower),
        "Dirty overlay"
    );
    let (bytes, blob) = read_regular(&child(&root, name)?)?;
    ensure!(
        !bytes.contains(&0) && std::str::from_utf8(&bytes).is_ok(),
        "Not plain text"
    );
    let spec = format!(":(literal){name}");
    let git = |args: &[&str]| git_bytes(node, &root, args, &[], &[]);
    let listed = git(&["ls-tree", "-z", commit, "--", &spec])?;
    let (head, key) = std::str::from_utf8(&listed)?
        .split_once('\t')
        .context("Untracked path")?;
    let mode = if blob.1 { "100755" } else { "100644" };
    let oid = head
        .strip_prefix(&format!("{mode} blob "))
        .context("Unexpected mode")?;
    ensure!(
        key == format!("{name}\0")
            && oid.bytes().all(|b| b.is_ascii_hexdigit())
            && git(&["ls-files", "--stage", "-z", "--", &spec])?
                == format!("{mode} {oid} 0\t{name}\0").as_bytes()
            && git(&["cat-file", "blob", oid])? == bytes
            && crate::overlay::untouched(node, &root, &lower),
        "Initial read differs from Git"
    );
    Ok((path, bytes, blob))
}

pub(super) fn begin(node: &Node, binding: &Value, data: &Value) -> Result<Option<Value>> {
    let task = id(field(binding, "task")?)?;
    let sid = id(field(data, "sid")?)?;
    let lock = node.lock(&format!("joint.author.{task}"));
    let _author = lock.lock();
    if data["tool"] != "read"
        || binding["pending"] != true
        || binding["read"] != true
        || node.get(SESSION, sid)?.as_ref() != Some(binding)
        || node.get(AUTHOR, task)?.is_some()
    {
        return Ok(None);
    }
    let mut gate = node.get(RESERVED, task)?.context("Read revoked")?;
    let a = reader(task, &gate)?;
    let call = field(data, "call")?;
    ensure!(
        gate["session"] == sid
            && gate["job"] == binding["job"]
            && gate["epoch"] == binding["epoch"]
            && !call.is_empty()
            && call.len() <= 512,
        "Wrong read owner"
    );
    let response = json!({"replacement":null});
    if !gate["active"].is_null() {
        ensure!(
            gate["active"]["request"] == digest(data),
            "Read already active"
        );
        let target = child(&a.work(node)?, field(&gate["active"], "name")?)?;
        ensure!(
            json!(read_regular(&target)?.1) == gate["active"]["blob"],
            "Unsealed Read"
        );
        return Ok(Some(response));
    }
    if !gate["finished"].is_null()
        || gate["until"].as_i64().unwrap_or(0) < chrono::Utc::now().timestamp_millis()
    {
        return Ok(None);
    }
    let start = Instant::now();
    let (name, bytes, blob) = match source(node, &a, data) {
        Ok(r) => r,
        Err(_) => {
            eprintln!("workspace-phase task={task} first_read=full");
            return Ok(None);
        }
    };
    let work = a.work(node)?;
    ensure!(
        fs::read_dir(&work)?.next().is_none(),
        "Reservation not empty"
    );
    let target = child(&work, &name)?;
    let shared = node.lock(&format!("joint.work.{}", a.workspace));
    let _gate = shared.lock();
    if a.plan(node)?.members.iter().skip(1).any(|m| {
        !m.delta.is_empty()
            || !m.rules.is_empty()
            || !m.proposals.is_empty()
            || !m.clashes.is_empty()
    }) {
        return Ok(None);
    }
    // The recovery record must precede visibility, including process death.
    gate["active"] = json!({"call":call,"name":name,"blob":blob,"request":digest(data)});
    node.put(RESERVED, task, &gate)?;
    let parent = target.parent().context("Invalid destination")?;
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(&bytes)?;
    use std::os::unix::fs::PermissionsExt;
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(if blob.1 {
            0o500
        } else {
            0o400
        }))?;
    temp.persist_noclobber(&target)?;
    eprintln!(
        "workspace-phase task={task} first_read=granted at={} ms={}",
        chrono::Utc::now().timestamp_millis(),
        start.elapsed().as_millis()
    );
    Ok(Some(response))
}

// Called with this author's mutex, including revocation. Remove only the
// staged leaf and its empty parents. Unrecognized output fences publication.
pub(super) fn revoke(node: &Node, task: &str, gate: &Value) -> Result<()> {
    if gate["active"].is_null() {
        return Ok(());
    }
    let root = reader(task, gate)?.work(node)?;
    let target = child(&root, field(&gate["active"], "name")?)?;
    if target.try_exists()? {
        trees::safe(&target.symlink_metadata()?)?;
        fs::remove_file(&target)?;
    }
    for dir in target.ancestors().skip(1).take_while(|p| *p != root) {
        if dir.try_exists()? {
            fs::remove_dir(dir)?;
        }
    }
    ensure!(
        fs::read_dir(&root)?.next().is_none(),
        "Unexpected output from Read"
    );
    Ok(())
}

pub(super) fn settle(
    node: &Node,
    task: &str,
    binding: &Value,
    action: &str,
    data: &Value,
) -> Result<Value> {
    ensure!(
        matches!(action, "end" | "abort") && data["tool"] == "read",
        "Session not approved"
    );
    let mut gate = node.get(RESERVED, task)?.context("Read revoked")?;
    let a = reader(task, &gate)?;
    ensure!(
        gate["session"] == data["sid"]
            && gate["job"] == binding["job"]
            && gate["epoch"] == binding["epoch"],
        "Fenced read"
    );
    if let Some(result) = sessions::previous(node, &a, action, data)? {
        return Ok(result);
    }
    let active = gate["active"].take();
    ensure!(
        active.is_object() && active["call"] == data["call"],
        "Mismatched Read"
    );
    let target = child(&a.work(node)?, field(&active, "name")?)?;
    let expected: Blob = serde_json::from_value(active["blob"].clone())?;
    ensure!(read_regular(&target)?.1 == expected, "Unsealed Read");
    gate["active"] = active;
    revoke(node, task, &gate)?;
    let active = gate["active"].take();
    if action == "end" {
        gate["seen"] = active;
    }
    gate["finished"] = json!(true);
    let response = json!({"feedback":""});
    let record = json!({"action":action,"request":digest(data),"job":a.job,"epoch":a.epoch,"response":response});
    let mut db = node.db.lock();
    let tx = db.transaction()?;
    tx.execute(
        "INSERT INTO state(ns,k,v) VALUES (?1,?2,?3)",
        rusqlite::params![
            format!("joint.receipts.{task}"),
            sessions::key(&a, data)?,
            record.to_string()
        ],
    )?;
    ensure!(
        tx.execute(
            "UPDATE state SET v=?3 WHERE ns=?1 AND k=?2",
            rusqlite::params![RESERVED, task, gate.to_string()]
        )? == 1,
        "Read revoked"
    );
    tx.commit()?;
    eprintln!(
        "workspace-phase task={task} first_read={action} at={}",
        chrono::Utc::now().timestamp_millis()
    );
    Ok(response)
}

// The tool's end/abort does not need the task lifecycle lock. Never wait
// for it while holding the author mutex, an SQL transaction or a tool slot.
pub(super) fn acquire<'a>(
    node: &Node,
    task: &str,
    action: &str,
    lock: &'a Mutex<()>,
) -> Result<MutexGuard<'a, ()>> {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let guard = lock.lock();
        if action != "prepare"
            || node
                .get(RESERVED, task)?
                .is_none_or(|v| v["active"].is_null())
        {
            return Ok(guard);
        }
        drop(guard);
        ensure!(
            !node.cancelled() && Instant::now() < deadline,
            "Initial Read still active"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub(super) fn adopt(
    node: &Node,
    a: &mut Author,
    base: &Inventory,
    input: &Inventory,
) -> Result<()> {
    let Some(gate) = node.get(RESERVED, &a.id)? else {
        return Ok(());
    };
    let read = &gate["seen"];
    if read.is_null() {
        return Ok(());
    }
    let key = field(read, "name")?;
    let entry: Blob = serde_json::from_value(read["blob"].clone())?;
    ensure!(
        gate["read_repos"] == json!(a.repositories)
            && base.get(key) == Some(&entry)
            && input.get(key) == Some(&entry),
        "Read no longer matches initial input"
    );
    a.observed.insert(key.into());
    a.seen.insert(
        key.into(),
        Seen {
            entry: Some(entry),
            independent: None,
        },
    );
    Ok(())
}
