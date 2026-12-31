use super::*;
use crate::joint::trees::seal as trees_seal;
use crate::joint::trees::Inventory;
use crate::Settings;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::symlink;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::thread::JoinHandle;
use std::time::Duration;

fn setup(workspace: &str) -> Result<Option<(tempfile::TempDir, Node, Author)>> {
    let Some(root) = std::env::var_os("TEST_XFS_ROOT") else {
        return Ok(None);
    };
    let dir = tempfile::tempdir_in(root)?;
    let node = Node::open(Settings::testing(dir.path().to_owned(), "xfs_reflink"))?;
    let author = Author {
        id: "t0".into(),
        workspace: workspace.into(),
        ..Default::default()
    };
    Ok(Some((dir, node, author)))
}

fn inventory(node: &Node, task: &str, rows: &[(&str, &str)]) -> Result<Inventory> {
    let mut out = Inventory::new();
    for (key, text) in rows {
        let blob =
            trees_seal(node, task, &Some((text.as_bytes().to_vec(), false)))?.context("blob")?;
        out.insert((*key).to_owned(), blob);
    }
    Ok(out)
}

fn publish(node: &Node, author: &Author, inv: &Inventory) -> Result<ChainRecord> {
    let root = digest(inv);
    crate::joint::trees::chain::publish_chain(node, author, inv, &root)
}

fn mark_replaced(node: &Node, old: &ChainRecord, new: &ChainRecord) -> Result<Vec<String>> {
    let keep: BTreeSet<&str> = new.layers.iter().map(String::as_str).collect();
    let mut out = Vec::new();
    for layer in &old.layers {
        if keep.contains(layer.as_str()) {
            continue;
        }
        let marker = Marker {
            layer: layer.clone(),
            scope: old.scope_key.clone(),
            chain: old.id.clone(),
            generation: old.generation,
            logical_root: old.logical_root.clone(),
            replaced_layers: old.layers.clone(),
            marked_at: 1,
        };
        node.put(RECLAIM, layer, &serde_json::to_value(&marker)?)?;
        out.push(layer.clone());
    }
    Ok(out)
}

struct FakeProc {
    _dir: tempfile::TempDir,
    proc_root: PathBuf,
    socket: PathBuf,
    namespace: Arc<Mutex<String>>,
    stop: Arc<AtomicBool>,
    broker: Option<JoinHandle<()>>,
}

impl FakeProc {
    fn set_namespace(&self, ns: &str) {
        *self.namespace.lock().expect("namespace lock") = ns.to_owned();
    }
}

impl Drop for FakeProc {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(broker) = self.broker.take() {
            let _ = broker.join();
        }
    }
}

fn fake_proc(node: &Node, mount_extra: &str) -> Result<FakeProc> {
    let dir = tempfile::tempdir()?;
    let proc_root = dir.path().join("proc");
    fs::create_dir_all(proc_root.join("self/ns"))?;
    let socket = dir.path().join("control");
    let listener = UnixListener::bind(&socket)?;
    listener.set_nonblocking(true)?;
    let ns = "mnt:[4026539999]".to_owned();
    symlink(ns.as_str(), proc_root.join("self/ns/mnt"))?;
    let root = escape_mount_path(&node.root);
    fs::write(
        proc_root.join("self/mountinfo"),
        format!(
            "1 0 0:1 / / rw - xfs /dev/root rw\n2 0 0:2 / {root} rw - xfs /dev/data rw\n{mount_extra}"
        ),
    )?;
    // No /proc/<pid>/fd or /proc/<pid>/ns files exist: the mount-domain proof
    // must rely on SO_PEERCRED and the broker's own namespace reply.
    let namespace = Arc::new(Mutex::new(ns));
    let stop = Arc::new(AtomicBool::new(false));
    let broker_ns = Arc::clone(&namespace);
    let broker_stop = Arc::clone(&stop);
    let broker = std::thread::spawn(move || {
        while !broker_stop.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                    let Ok(reader) = stream.try_clone() else {
                        continue;
                    };
                    let mut msg = String::new();
                    let _ = BufReader::new(reader.take(8192)).read_line(&mut msg);
                    let ns = broker_ns.lock().expect("namespace lock").clone();
                    let reply = if msg.trim_end() == "\"namespace\"" {
                        format!("namespace {} {ns}", std::process::id())
                    } else {
                        "unsupported probe".to_owned()
                    };
                    let _ = stream.write_all(reply.as_bytes());
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(_) => break,
            }
        }
    });
    Ok(FakeProc {
        _dir: dir,
        proc_root,
        socket,
        namespace,
        stop,
        broker: Some(broker),
    })
}

fn compact_and_mark(
    node: &Node,
    author: &Author,
    target: &Inventory,
) -> Result<(ChainRecord, ChainRecord, Vec<String>)> {
    let scope = scope_key(author);
    let old = latest_chain(node, &scope)?.context("old chain")?;
    let root = digest(target);
    let new = crate::joint::trees::chain::compact_scope(node, author, target, &root)?;
    let marked = mark_replaced(node, &old, &new)?;
    Ok((old, new, marked))
}

#[test]
fn mount_domain_and_mountinfo_proof_fail_closed() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let node = Node::open(Settings::testing(dir.path().join("node"), "worktree"))?;
    let fake = fake_proc(&node, "")?;
    verify_boundary(&node, &fake.proc_root, Some(&fake.socket))?;

    let ns = "mnt:[4026539999]";
    fake.set_namespace("mnt:[4026530000]");
    assert!(verify_mount_domain(&fake.proc_root, &fake.socket).is_err());
    assert!(!fake.proc_root.join("net/unix").exists());
    assert!(!fake.proc_root.join("4242").exists());
    fake.set_namespace(ns);
    verify_mount_domain(&fake.proc_root, &fake.socket)?;

    let view = escape_mount_path(&node.root.join("joint-work/t0"));
    let raw = format!("3 0 0:9 / {view} rw - overlay overlay rw,lowerdir=/x\n");
    assert!(check_mounts(&node, &raw).is_err());
    let bind = format!("3 0 0:9 / {view} rw - xfs /dev/x rw\n");
    assert!(check_mounts(&node, &bind).is_err());
    assert!(verify_boundary(&node, &fake.proc_root, None).is_err());
    Ok(())
}

#[test]
fn reclaim_removes_only_marked_replaced_layers_and_preserves_unknown() -> Result<()> {
    let Some((_dir, node, author)) = setup("reclaim-main")? else {
        return Ok(());
    };
    let scope = scope_key(&author);
    let b0 = inventory(
        &node,
        "t0",
        &[("shop/keep.txt", "keep"), ("shop/a.txt", "a0")],
    )?;
    let b1 = inventory(
        &node,
        "t0",
        &[("shop/keep.txt", "keep"), ("shop/a.txt", "a1")],
    )?;
    let b2 = inventory(
        &node,
        "t0",
        &[("shop/keep.txt", "keep"), ("shop/a.txt", "a2")],
    )?;
    let c0 = publish(&node, &author, &b0)?;
    let c1 = publish(&node, &author, &b1)?;
    assert_eq!(c1.layers.len(), 2);
    let (old, current, marked) = compact_and_mark(&node, &author, &b1)?;
    assert_eq!(old.layers, c1.layers);
    assert_eq!(current.layers.len(), 1);
    assert_eq!(marked.len(), 2);
    let unknown = "f".repeat(64);
    let unknown_dir = node.root.join("node/layers").join(&unknown);
    fs::create_dir_all(&unknown_dir)?;
    fs::write(unknown_dir.join("keep"), b"unknown")?;
    let fake = fake_proc(&node, "")?;
    let report = run_at(&node, &fake.proc_root, Some(&fake.socket))?;
    assert_eq!(report["status"], json!("reclaimed"));
    assert_eq!(report["removed_layers"], json!(2));
    for id in &old.layers {
        assert!(!node.root.join("node/layers").join(id).exists());
        assert!(node.get(LAYER_META, id)?.is_none());
        assert!(node.get(LAYER_SEAL, id)?.is_none());
        assert!(node.get(RECLAIM, id)?.is_none());
        assert!(node.get(JOURNAL, id)?.is_none());
    }
    assert!(unknown_dir.join("keep").is_file());
    assert!(node
        .root
        .join("node/layers")
        .join(&current.layers[0])
        .join("tree")
        .is_dir());
    let latest = latest_chain(&node, &scope)?.context("latest")?;
    assert_eq!(latest, current);
    // Historical chain records that pointed at deleted layers are gone and
    // future publication still verifies against the compacted chain.
    assert!(node
        .get(CHAINS, &chain_id(&scope, &c0.logical_root))?
        .is_none());
    let b2_chain = publish(&node, &author, &b2)?;
    assert_eq!(b2_chain.layers.len(), 2);
    let paths = crate::joint::trees::chain::chain_layers_paths(&node, &b2_chain)?;
    crate::overlay::verify_chain_for(&node, &paths, &scope, &b2_chain.logical_root)?;
    let again = run_at(&node, &fake.proc_root, Some(&fake.socket))?;
    assert_eq!(again["status"], json!("idle"));
    assert_eq!(again["removed_layers"], json!(0));
    Ok(())
}

#[test]
fn reclaim_defers_for_views_mounts_pins_bad_records_and_resumes_cleanup() -> Result<()> {
    let Some((_dir, node, author)) = setup("reclaim-guards")? else {
        return Ok(());
    };
    let scope = scope_key(&author);
    let b0 = inventory(&node, "t0", &[("shop/a.txt", "a0")])?;
    let b1 = inventory(&node, "t0", &[("shop/a.txt", "a1")])?;
    publish(&node, &author, &b0)?;
    let _c1 = publish(&node, &author, &b1)?;
    let (old, _current, _marked) = compact_and_mark(&node, &author, &b1)?;
    let old_paths: Vec<PathBuf> = old
        .layers
        .iter()
        .map(|id| node.root.join("node/layers").join(id))
        .collect();
    let fake = fake_proc(&node, "")?;
    let expected_candidates = old.layers.len();
    fake.set_namespace("mnt:[4026530000]");
    let report = run_at(&node, &fake.proc_root, Some(&fake.socket))?;
    assert_eq!(report["status"], json!("deferred"));
    assert_eq!(report["reason"], json!("boundary:mount domain mismatch"));
    assert_eq!(report["candidates"], json!(expected_candidates));
    assert_eq!(report["remaining"], json!(expected_candidates));
    assert!(old_paths.iter().all(|path| path.is_dir()));
    fake.set_namespace("mnt:[4026539999]");
    node.put(
        VIEWS_NS,
        "joint-work/t0",
        &json!({"path":"joint-work/t0","lowers": old.layers.iter().map(|id| format!("node/layers/{id}/tree")).collect::<Vec<_>>()}),
    )?;
    let report = run_at(&node, &fake.proc_root, Some(&fake.socket))?;
    assert_eq!(report["status"], json!("deferred"));
    assert!(report["reason"]
        .as_str()
        .unwrap_or_default()
        .contains("active_views"));
    assert_eq!(report["candidates"], json!(expected_candidates));
    assert_eq!(report["remaining"], json!(expected_candidates));
    assert!(old_paths.iter().all(|path| path.is_dir()));
    node.delete(VIEWS_NS, "joint-work/t0")?;
    let view_mount = escape_mount_path(&node.root.join("joint-work/t0"));
    let fake_mount = fake_proc(
        &node,
        &format!("3 0 0:9 / {view_mount} rw - overlay overlay rw\n"),
    )?;
    let report = run_at(&node, &fake_mount.proc_root, Some(&fake_mount.socket))?;
    assert_eq!(report["status"], json!("deferred"));
    assert_eq!(report["candidates"], json!(expected_candidates));
    assert_eq!(report["remaining"], json!(expected_candidates));
    assert!(old_paths.iter().all(|path| path.is_dir()));
    let pinned = old.layers[0].clone();
    pin_layer(&node, &pinned, "pending_adopt", "plan-r5b")?;
    let report = run_at(&node, &fake.proc_root, Some(&fake.socket))?;
    assert_eq!(report["status"], json!("reclaimed"));
    assert_eq!(report["removed_layers"], json!(1));
    assert_eq!(report["remaining"], json!(expected_candidates - 1));
    assert!(old_paths[0].is_dir());
    assert!(!old_paths[1].exists());
    unpin_layer(&node, &pinned, "pending_adopt", "plan-r5b")?;
    // Bad marker record: deferred and preserved.
    let bad_key = "e".repeat(64);
    node.put(RECLAIM, &bad_key, &json!({"layer": bad_key}))?;
    let report = run_at(&node, &fake.proc_root, Some(&fake.socket))?;
    assert_eq!(report["status"], json!("deferred"));
    assert!(report["reason"]
        .as_str()
        .unwrap_or_default()
        .starts_with("abnormal_marker"));
    assert_eq!(report["candidates"], json!(expected_candidates));
    assert_eq!(report["remaining"], json!(expected_candidates));
    assert!(node.get(RECLAIM, &bad_key)?.is_some());
    node.delete(RECLAIM, &bad_key)?;

    // Simulate a crash after physical deletion, before metadata cleanup:
    // a prepared cleanup journal for the pinned layer finishes idempotently.
    let layer = old.layers[0].clone();
    let record = layer_record(&node, &layer)?.context("old record")?;
    let identity = layer_layout(&node, &layer, &record.kind)?;
    let marker = parse_marker(&layer, &node.get(RECLAIM, &layer)?.context("old marker")?)?;
    let journal = Journal {
        marker,
        descriptor: record.clone(),
        seal: record.seal.clone(),
        phase: "cleanup".into(),
        parent_dev: identity.parent_dev,
        parent_ino: identity.parent_ino,
        tree_dev: identity.tree_dev,
        tree_ino: identity.tree_ino,
    };
    let parent = layer_parent(&node, &layer)?;
    fs::remove_dir_all(&parent)?;
    put_journal(&node, &journal)?;
    let report = run_at(&node, &fake.proc_root, Some(&fake.socket))?;
    assert_eq!(report["status"], json!("reclaimed"));
    assert_eq!(report["removed_layers"], json!(1));
    assert_eq!(report["remaining"], json!(0));
    assert!(!parent.exists());
    assert!(node.get(LAYER_META, &layer)?.is_none());
    assert!(node.get(LAYER_SEAL, &layer)?.is_none());
    assert!(node.get(RECLAIM, &layer)?.is_none());
    assert!(node.get(JOURNAL, &layer)?.is_none());
    // Author-scoped chain still remains intact.
    assert!(latest_chain(&node, &scope)?.is_some());
    Ok(())
}

#[test]
fn reclaim_batch_and_authors_leave_unrelated_chains_intact() -> Result<()> {
    let Some((_dir, node, mut author)) = setup("reclaim-batch")? else {
        return Ok(());
    };
    let scope = scope_key(&author);
    let b0 = inventory(&node, "t0", &[("shop/a.txt", "a0")])?;
    let b1 = inventory(&node, "t0", &[("shop/a.txt", "a1")])?;
    let c0 = publish(&node, &author, &b0)?;
    let _ = publish(&node, &author, &b1)?;
    author.base = c0.logical_root.clone();
    author.save(&node)?;
    let (old, _current, _marked) = compact_and_mark(&node, &author, &b1)?;
    assert_eq!(old.layers.len(), 2);
    let fake = fake_proc(&node, "")?;
    let first = run_at_with_batch(&node, &fake.proc_root, Some(&fake.socket), 1)?;
    assert_eq!(first["removed_layers"], json!(1));
    let kept_base = c0.layers[0].clone();
    // Author on the old root protects the old base layer; the other old
    // delta is collected by the bounded batch.
    assert!(node.root.join("node/layers").join(&kept_base).is_dir());
    let old_delta = old.layers[0].clone();
    assert_ne!(old_delta, kept_base);
    assert!(!node.root.join("node/layers").join(&old_delta).exists());
    assert!(latest_chain(&node, &scope)?.is_some());
    Ok(())
}

#[test]
fn real_broker_mount_domain_reclaims_multi_delta_compaction_under_nsenter() -> Result<()> {
    let Some(root) = std::env::var_os("TEST_XFS_ROOT") else {
        return Ok(());
    };
    let Some(socket) = std::env::var_os("WORKSPACE_VIEW_SOCKET") else {
        return Ok(());
    };
    assert!(
        Path::new(&socket).exists(),
        "real WORKSPACE_VIEW_SOCKET must exist for nsenter test"
    );
    let dir = tempfile::tempdir_in(root)?;
    let node = Node::open(Settings::testing(dir.path().to_owned(), "xfs_reflink"))?;
    let author = Author {
        id: "t0".into(),
        workspace: "reclaim-real".into(),
        ..Default::default()
    };
    let scope = scope_key(&author);
    let mut inv = inventory(&node, "t0", &[("shop/a.txt", "a0")])?;
    let mut chain = publish(&node, &author, &inv)?;
    for value in ["a1", "a2", "a3"] {
        inv = inventory(&node, "t0", &[("shop/a.txt", value)])?;
        chain = publish(&node, &author, &inv)?;
    }
    let old = chain;
    assert_eq!(old.layers.len(), 4);
    let new = crate::joint::trees::chain::compact_scope(&node, &author, &inv, &old.logical_root)?;
    let marked = mark_replaced(&node, &old, &new)?;
    assert_eq!(marked.len(), 4);
    // Real broker socket + real /proc proof via SO_PEERCRED and the broker's
    // namespace reply; no fake /proc. The test process must have joined the
    // views service mount namespace via nsenter.
    let report = node.reclaim_startup();
    assert_eq!(report["status"], json!("reclaimed"), "report={report}");
    assert_eq!(report["candidates"], json!(4));
    assert_eq!(report["removed_layers"], json!(4));
    assert_eq!(report["remaining"], json!(0));
    for id in &old.layers {
        assert!(node.get(LAYER_META, id)?.is_none());
        assert!(!node.root.join("node/layers").join(id).exists());
    }
    assert!(node.get(LAYER_META, &new.layers[0])?.is_some());
    assert!(latest_chain(&node, &scope)?.is_some());
    Ok(())
}
