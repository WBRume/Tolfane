use super::*;
use crate::overlay;
use crate::storage::seal as xfs_seal;
use crate::Settings;
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};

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

fn inventory_rows(node: &Node, task: &str, rows: &[(String, String)]) -> Result<Inventory> {
    let mut out = Inventory::new();
    for (key, text) in rows {
        let body = Some((text.as_bytes().to_vec(), false));
        let blob = crate::joint::trees::seal(node, task, &body)?.context("empty blob")?;
        out.insert(key.clone(), blob);
    }
    Ok(out)
}

fn inventory(node: &Node, task: &str, rows: &[(&str, &str)]) -> Result<Inventory> {
    let rows: Vec<(String, String)> = rows
        .iter()
        .map(|(key, text)| ((*key).to_owned(), (*text).to_owned()))
        .collect();
    inventory_rows(node, task, &rows)
}

fn publish(node: &Node, a: &Author, inv: &Inventory) -> Result<ChainRecord> {
    let root = digest(inv);
    publish_chain(node, a, inv, &root)
}

fn regular_files(root: &Path) -> Result<usize> {
    let mut count = 0;
    for item in WalkDir::new(root).follow_links(false).min_depth(1) {
        if !item?.metadata()?.is_dir() {
            count += 1;
        }
    }
    Ok(count)
}

fn scan(root: &Path) -> Result<Inventory> {
    let mut out = Inventory::new();
    for item in WalkDir::new(root).follow_links(false).min_depth(1) {
        let entry = item?;
        let meta = entry.metadata()?;
        if meta.is_dir() {
            continue;
        }
        let name = entry
            .path()
            .strip_prefix(root)?
            .to_str()
            .context("utf8")?
            .replace('\\', "/");
        out.insert(name, Blob(fingerprint(entry.path(), &meta)?, mode(&meta)));
    }
    Ok(out)
}

fn view_key(node: &Node, work: &Path) -> Result<String> {
    Ok(work
        .strip_prefix(&node.root)?
        .to_str()
        .context("utf8")?
        .replace('\\', "/"))
}

/// Real mount through the broker when the harness provides a socket;
/// otherwise an equivalent persisted view record so GC and compaction can
/// still be exercised on XFS without the mount service.
fn hold(node: &Node, work: &Path, lowers: &[PathBuf]) -> Result<bool> {
    let key = view_key(node, work)?;
    if std::env::var_os("WORKSPACE_VIEW_SOCKET").is_some() {
        if work.try_exists()? {
            ensure!(fs::read_dir(work)?.next().is_none(), "Dirty mount target");
        }
        fs::create_dir_all(work)?;
        overlay::attach_chain_with(node, work, lowers, |_| Ok(()))?;
        Ok(true)
    } else {
        let rel: Vec<String> = lowers
            .iter()
            .map(|lower| {
                Ok(lower
                    .strip_prefix(&node.root)?
                    .to_str()
                    .context("utf8")?
                    .replace('\\', "/"))
            })
            .collect::<Result<_>>()?;
        node.put("overlay", &key, &json!({"path": key, "lowers": rel}))?;
        Ok(false)
    }
}

fn release(node: &Node, work: &Path, mounted: bool) -> Result<()> {
    if mounted {
        overlay::detach(node, work)
    } else {
        node.delete("overlay", &view_key(node, work)?)?;
        Ok(())
    }
}

fn set_xattr(path: &Path, name: &str, value: &[u8]) -> Result<()> {
    let raw = CString::new(path.as_os_str().as_bytes())?;
    let key = CString::new(name)?;
    let rc = unsafe {
        libc::lsetxattr(
            raw.as_ptr(),
            key.as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
        )
    };
    ensure!(
        rc == 0,
        "lsetxattr failed: {}",
        std::io::Error::last_os_error()
    );
    Ok(())
}

#[test]
fn xfs_delta_chain_composes_matches_control_and_survives_recover() -> Result<()> {
    let Some((_dir, node, a)) = setup("chain")? else {
        return Ok(());
    };
    let b0_rows: &[(&str, &str)] = &[
        ("shop/keep.txt", "keep-v1"),
        ("shop/replace.txt", "old"),
        ("shop/remove.txt", "remove-me"),
        ("shop/dir/keep.txt", "dir-keep"),
        ("shop/dir/remove.txt", "dir-remove"),
        ("shop/rebuilt/old.txt", "old-a"),
        ("shop/rebuilt/sub/deep.txt", "old-grandchild"),
        ("shop/kind", "i am a file"),
    ];
    let b1_rows: &[(&str, &str)] = &[
        ("shop/keep.txt", "keep-v1"),
        ("shop/replace.txt", "new"),
        ("shop/added.txt", "added"),
        ("shop/dir/keep.txt", "dir-keep"),
        ("shop/rebuilt/new.txt", "new-child"),
        ("shop/kind/child.txt", "child"),
    ];
    let mut b2_rows = b1_rows.to_vec();
    b2_rows.push(("shop/remove.txt", "revived"));
    let b0 = inventory(&node, "t0", b0_rows)?;
    let b1 = inventory(&node, "t0", b1_rows)?;
    let b2 = inventory(&node, "t0", &b2_rows)?;
    let c0 = publish(&node, &a, &b0)?;
    assert_eq!(c0.layers.len(), 1);
    let r0 = layer_record(&node, &c0.layers[0])?.context("base record")?;
    assert_eq!(r0.kind, "base");
    assert_eq!(r0.id, digest(&("base-v1", &scope_key(&a), &digest(&b0))));
    assert_ne!(r0.id, digest(&b0));
    assert_eq!(r0.logical_root, digest(&b0));
    assert_eq!(r0.files_materialized, b0.len());
    assert_eq!(r0.rebuild_reason, None);
    let base_tree = child(&node.root, &format!("node/layers/{}/tree", c0.layers[0]))?;
    assert_eq!(
        fs::metadata(&base_tree)?.permissions().mode() & 0o777,
        0o755
    );
    let keep = base_tree.join("shop/keep.txt");
    assert_eq!(fs::metadata(&keep)?.permissions().mode() & 0o777, 0o644);

    let c1 = publish(&node, &a, &b1)?;
    assert_eq!(c1.layers.len(), 2);
    assert_eq!(c1.layers[1], c0.layers[0]);
    let d1 = c1.layers[0].clone();
    let r1 = layer_record(&node, &d1)?.context("delta record")?;
    assert_eq!(r1.kind, "delta");
    assert_eq!(r1.parent_root, digest(&b0));
    assert_eq!(r1.logical_root, digest(&b1));
    assert_eq!(r1.files_materialized, 4);
    assert_eq!(r1.whiteouts, 2);
    assert_eq!(r1.opaques, 2);
    let d1_parent = child(&node.root, &format!("node/layers/{d1}"))?;
    let d1_tree = d1_parent.join("tree");
    assert_eq!(regular_files(&d1_tree)?, 6);
    assert_eq!(
        regular_files(&d1_tree)?,
        r1.files_materialized + r1.whiteouts
    );
    assert!(regular_files(&d1_tree)? < b0.len());
    let whiteout = child(&d1_tree, "shop/remove.txt")?;
    let whiteout_meta = fs::symlink_metadata(&whiteout)?;
    if whiteout_meta.file_type().is_char_device() {
        assert_eq!(whiteout_meta.rdev(), 0);
        assert!(xfs_seal::overlay_attributes(&whiteout)?.is_empty());
    } else {
        assert_eq!(
            xfs_seal::overlay_attributes(&whiteout)?,
            vec![(b"user.overlay.whiteout".to_vec(), Vec::new())]
        );
    }
    assert_eq!(whiteout_meta.len(), 0);
    let opaque = vec![(b"user.overlay.opaque".to_vec(), b"y".to_vec())];
    assert_eq!(
        xfs_seal::overlay_attributes(&child(&d1_tree, "shop/kind")?)?,
        opaque
    );
    assert_eq!(
        xfs_seal::overlay_attributes(&child(&d1_tree, "shop/rebuilt")?)?,
        opaque
    );
    assert!(!child(&d1_tree, "shop/keep.txt")?.exists());
    assert_eq!(
        fs::metadata(&child(&d1_tree, "shop/kind")?)?
            .permissions()
            .mode()
            & 0o777,
        0o755
    );

    let c2 = publish(&node, &a, &b2)?;
    assert_eq!(c2.layers.len(), 3);
    assert_eq!(c2.layers[1], d1);
    assert_eq!(c2.layers[2], c0.layers[0]);
    let d2 = c2.layers[0].clone();
    let r2 = layer_record(&node, &d2)?.context("revive record")?;
    assert_eq!(r2.kind, "delta");
    assert_eq!(r2.files_materialized, 1);
    assert_eq!(r2.whiteouts, 0);
    assert_eq!(r2.opaques, 0);
    let d2_tree = child(&node.root, &format!("node/layers/{d2}/tree"))?;
    assert_eq!(regular_files(&d2_tree)?, 1);
    assert!(xfs_seal::overlay_attributes(&child(&d2_tree, "shop/remove.txt")?)?.is_empty());
    assert_eq!(
        fs::read_to_string(child(&d2_tree, "shop/remove.txt")?)?,
        "revived"
    );
    assert_eq!(c2.base_entries, b0.len());
    assert!(c2.base_bytes > 0);
    assert_eq!(c2.generation, 3);
    let lowers = chain_layers_paths(&node, &c2)?;
    overlay::verify_chain(&node, &lowers)?;
    overlay::verify_chain_hot(&node, &lowers)?;
    assert!(resolve_key(&lowers, "shop/remove.txt")?.is_some_and(|p| p.starts_with(&d2_tree)));
    assert_eq!(resolve_key(&lowers, "shop/rebuilt/sub/deep.txt")?, None);
    assert_eq!(resolve_key(&lowers, "shop/rebuilt/old.txt")?, None);
    assert_eq!(resolve_key(&lowers, "shop/dir/remove.txt")?, None);
    assert_eq!(resolve_key(&lowers, "shop/kind")?, None);
    assert!(resolve_key(&lowers, "shop/kind/child.txt")?.is_some());

    let work = a.work(&node)?;
    let mounted = hold(&node, &work, &lowers)?;
    if mounted {
        assert_eq!(scan(&work)?, b2);
        assert!(!work.join("shop/rebuilt/sub").exists());
        assert!(work.join("shop/kind").is_dir());
        assert_eq!(fs::read_to_string(work.join("shop/remove.txt"))?, "revived");
        let expected: Vec<String> = c2
            .layers
            .iter()
            .map(|id| format!("node/layers/{id}/tree"))
            .collect();
        assert_eq!(overlay::view_lowers(&node, &work)?, expected);
        for id in &c2.layers {
            let parent = child(&node.root, &format!("node/layers/{id}"))?;
            assert!(overlay::pinned(&node, &parent)?);
        }
        // Simulate a broker restart: unmount behind its back, then recover.
        let target = CString::new(work.to_str().context("utf8")?)?;
        if unsafe { libc::umount2(target.as_ptr(), libc::UMOUNT_NOFOLLOW) } == 0 {
            assert!(fs::read_dir(&work)?.next().is_none());
            overlay::recover(&node)?;
            assert_eq!(scan(&work)?, b2);
        }
        overlay::detach(&node, &work)?;
        for id in &c2.layers {
            let parent = child(&node.root, &format!("node/layers/{id}"))?;
            assert!(!overlay::pinned(&node, &parent)?);
        }
    }
    release(&node, &work, mounted)?;
    Ok(())
}

#[test]
fn xfs_tampering_same_size_same_mtime_content_and_markers_is_rejected() -> Result<()> {
    let Some((_dir, node, a)) = setup("tamper-delta")? else {
        return Ok(());
    };
    let b0 = inventory(
        &node,
        "t0",
        &[
            ("shop/keep.txt", "keep"),
            ("shop/file.txt", "old-content"),
            ("shop/delete.txt", "gone"),
            ("shop/opaque/old.txt", "old"),
        ],
    )?;
    let b1 = inventory(
        &node,
        "t0",
        &[
            ("shop/keep.txt", "keep"),
            ("shop/file.txt", "new-content"),
            ("shop/opaque/new.txt", "new"),
        ],
    )?;
    publish(&node, &a, &b0)?;
    let c1 = publish(&node, &a, &b1)?;
    let lowers = chain_layers_paths(&node, &c1)?;
    overlay::verify_chain(&node, &lowers)?;
    let d1_parent = child(&node.root, &format!("node/layers/{}", c1.layers[0]))?;
    unlock_and_count(&d1_parent)?;
    let tree = d1_parent.join("tree");
    // Same-size content rewrite with restored mtime on the delta layer.
    let target = tree.join("shop/file.txt");
    let old_modified = fs::metadata(&target)?.modified()?;
    fs::write(&target, "new-c0ntent")?;
    fs::File::options()
        .write(true)
        .open(&target)?
        .set_modified(old_modified)?;
    assert_eq!(fs::read(&target)?.len(), "new-content".len());
    assert!(overlay::verify_chain(&node, &lowers).is_err());
    assert!(overlay::verify_chain_hot(&node, &lowers).is_err());
    // Whiteout replaced by a same-size fallback marker: representation and
    // inode change, so both the marker check and the seal reject it.
    let whiteout = tree.join("shop/delete.txt");
    fs::remove_file(&whiteout)?;
    let fallback = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&whiteout)?;
    drop(fallback);
    set_xattr(&whiteout, "user.overlay.whiteout", b"x")?;
    assert!(overlay::verify_chain_hot(&node, &lowers).is_err());
    set_xattr(&whiteout, "user.overlay.whiteout", b"")?;
    assert!(overlay::verify_chain_hot(&node, &lowers).is_err());
    // Opaque marker altered to a non-canonical value.
    let opaque = tree.join("shop/opaque");
    set_xattr(&opaque, "user.overlay.opaque", b"n")?;
    let expected = layer_record(&node, &c1.layers[0])?
        .context("delta record")?
        .seal;
    assert!(xfs_seal::verify_delta_seal(&node, &d1_parent, &c1.layers[0], &expected).is_err());

    let Some((_dir2, node2, a2)) = setup("tamper-base")? else {
        return Ok(());
    };
    let b0 = inventory(
        &node2,
        "t0",
        &[
            ("shop/file.txt", "old-content"),
            ("shop/opaque/old.txt", "old"),
        ],
    )?;
    let c0 = publish(&node2, &a2, &b0)?;
    let scope2 = scope_key(&a2);
    let root2 = digest(&b0);
    let lowers = chain_layers_paths(&node2, &c0)?;
    overlay::verify_chain(&node2, &lowers)?;
    overlay::verify_chain_hot(&node2, &lowers)?;
    overlay::verify_chain_for(&node2, &lowers, &scope2, &root2)?;
    assert!(overlay::verify_chain_for(&node2, &lowers, &scope2, &"f".repeat(64)).is_err());
    assert!(overlay::verify_chain_for(&node2, &lowers, &"f".repeat(64), &root2).is_err());
    let base_parent = child(&node2.root, &format!("node/layers/{}", c0.layers[0]))?;
    unlock_and_count(&base_parent)?;
    let base_file = base_parent.join("tree/shop/file.txt");
    let old_modified = fs::metadata(&base_file)?.modified()?;
    fs::write(&base_file, "0ld-content")?;
    fs::File::options()
        .write(true)
        .open(&base_file)?
        .set_modified(old_modified)?;
    assert_eq!(fs::read(&base_file)?.len(), "old-content".len());
    let expected = node2
        .get("joint.layer", &c0.layers[0])?
        .and_then(|v| v.as_str().map(str::to_owned))
        .context("base seal")?;
    assert_ne!(
        xfs_seal::signature(&node2, &base_parent, &c0.layers[0])?,
        expected
    );
    assert!(overlay::verify_chain(&node2, &lowers).is_err());
    assert!(overlay::verify_chain_hot(&node2, &lowers).is_err());
    assert!(overlay::verify_chain_for(&node2, &lowers, &scope2, &root2).is_err());
    // Recovery validates the full chain before remounting; it must refuse.
    node2.put(
            "overlay",
            "joint-work/t0",
            &json!({"path": "joint-work/t0", "lowers": c0.layers.iter().map(|id| format!("node/layers/{id}/tree")).collect::<Vec<_>>()}),
        )?;
    assert!(overlay::recover(&node2).is_err());
    Ok(())
}

#[test]
fn xfs_compaction_cycles_reclaim_old_layers_only_after_views_pins_and_authors_release() -> Result<()>
{
    let Some((_dir, node, mut a)) = setup("compact")? else {
        return Ok(());
    };
    let rows0: &[(&str, &str)] = &[
        ("shop/keep.txt", "keep"),
        ("shop/a.txt", "a0"),
        ("shop/b.txt", "b0"),
    ];
    let rows1: &[(&str, &str)] = &[
        ("shop/keep.txt", "keep"),
        ("shop/a.txt", "a1"),
        ("shop/b.txt", "b0"),
    ];
    let rows2: &[(&str, &str)] = &[
        ("shop/keep.txt", "keep"),
        ("shop/a.txt", "a1"),
        ("shop/b.txt", "b2"),
        ("shop/c.txt", "c2"),
    ];
    let b0 = inventory(&node, "t0", rows0)?;
    let b1 = inventory(&node, "t0", rows1)?;
    let b2 = inventory(&node, "t0", rows2)?;
    publish(&node, &a, &b0)?;
    publish(&node, &a, &b1)?;
    let c2 = publish(&node, &a, &b2)?;
    assert_eq!(c2.layers.len(), 3);
    a.base = c2.logical_root.clone();
    a.save(&node)?;
    let old = c2.layers.clone();
    let old_paths = chain_layers_paths(&node, &c2)?;
    let work = a.work(&node)?;
    let mounted = hold(&node, &work, &old_paths)?;
    let pinned_layer = old[2].clone();
    pin_layer(&node, &pinned_layer, "pending_adopt", "plan-gc")?;
    let layer_dir = |id: &str| child(&node.root, &format!("node/layers/{id}"));
    let compacted = compact_scope(&node, &a, &b2, &c2.logical_root)?;
    assert_eq!(
        compacted.layers,
        vec![digest(&("base-v1", &scope_key(&a), &c2.logical_root))]
    );
    assert_eq!(compacted.generation, c2.generation + 1);
    assert_eq!(
        latest_chain(&node, &scope_key(&a))?.map(|c| c.id),
        Some(compacted.id.clone())
    );
    let new_record = layer_record(&node, &compacted.layers[0])?.context("compacted base")?;
    assert_eq!(new_record.kind, "base");
    assert_eq!(new_record.rebuild_reason.as_deref(), Some("compaction"));
    overlay::verify_chain(&node, &chain_layers_paths(&node, &compacted)?)?;
    // Old readers keep a fully verifiable, untouched old chain.
    overlay::verify_chain(&node, &old_paths)?;
    for id in &old {
        assert!(layer_dir(id)?.join("tree").is_dir());
    }
    // Active view + pin: nothing is collected.
    assert_eq!(gc_unpinned_layers(&node)?.layers, 0);
    // Release the mount, keep the pin: view-only layers are reclaimed.
    release(&node, &work, mounted)?;
    let stats = gc_unpinned_layers(&node)?;
    assert_eq!(stats.layers, 2);
    assert!(layer_dir(&pinned_layer)?.is_dir());
    assert!(!layer_dir(&old[0])?.exists());
    assert!(!layer_dir(&old[1])?.exists());
    // Releasing the pin reclaims the last old layer; the compacted chain is
    // still protected by the scope head and the active author.
    unpin_layer(&node, &pinned_layer, "pending_adopt", "plan-gc")?;
    assert_eq!(gc_unpinned_layers(&node)?.layers, 1);
    assert!(!layer_dir(&pinned_layer)?.exists());
    assert!(layer_dir(&compacted.layers[0])?.is_dir());

    // Second compaction cycle: new delta over the compacted base, new base.
    let rows3: &[(&str, &str)] = &[
        ("shop/keep.txt", "keep"),
        ("shop/a.txt", "a3"),
        ("shop/b.txt", "b2"),
        ("shop/c.txt", "c2"),
    ];
    let b3 = inventory(&node, "t0", rows3)?;
    let c3 = publish(&node, &a, &b3)?;
    assert_eq!(c3.layers.len(), 2);
    assert_eq!(c3.layers[1], compacted.layers[0]);
    let d3 = layer_record(&node, &c3.layers[0])?.context("d3 record")?;
    assert_eq!(d3.kind, "delta");
    assert_eq!(d3.parent_root, c2.logical_root);
    let d3_paths = chain_layers_paths(&node, &c3)?;
    overlay::verify_chain(&node, &d3_paths)?;
    let work2 = a.work(&node)?;
    let mounted2 = hold(&node, &work2, &d3_paths)?;
    let compacted2 = compact_scope(&node, &a, &b3, &c3.logical_root)?;
    assert_eq!(
        compacted2.layers,
        vec![digest(&("base-v1", &scope_key(&a), &c3.logical_root))]
    );
    assert_eq!(compacted2.generation, c3.generation + 1);
    overlay::verify_chain(&node, &chain_layers_paths(&node, &compacted2)?)?;
    // View holds d3 + first compacted base; active author still at root2.
    assert_eq!(gc_unpinned_layers(&node)?.layers, 0);
    release(&node, &work2, mounted2)?;
    let stats = gc_unpinned_layers(&node)?;
    assert_eq!(stats.layers, 1);
    assert!(!layer_dir(&c3.layers[0])?.exists());
    assert!(layer_dir(&compacted.layers[0])?.is_dir());
    // Moving the author to the new root releases the older chain.
    a.base = compacted2.logical_root.clone();
    a.save(&node)?;
    assert_eq!(gc_unpinned_layers(&node)?.layers, 1);
    assert!(!layer_dir(&compacted.layers[0])?.exists());
    assert!(layer_dir(&compacted2.layers[0])?.is_dir());
    assert_eq!(gc_unpinned_layers(&node)?.layers, 0);
    assert_eq!(
        latest_chain(&node, &scope_key(&a))?.map(|c| c.layers),
        Some(compacted2.layers.clone())
    );
    Ok(())
}

#[test]
fn xfs_three_tasks_requesting_same_target_publish_layer_once() -> Result<()> {
    let Some((_dir, node, a)) = setup("single-flight")? else {
        return Ok(());
    };
    let rows0: &[(&str, &str)] = &[("shop/keep.txt", "keep"), ("shop/a.txt", "a0")];
    let rows1: &[(&str, &str)] = &[
        ("shop/keep.txt", "keep"),
        ("shop/a.txt", "a1"),
        ("shop/new.txt", "new"),
    ];
    let b0 = inventory(&node, "t0", rows0)?;
    let c0 = publish(&node, &a, &b0)?;
    let tasks = ["t0", "t1", "t2"];
    let mut authors = Vec::new();
    let mut inventories = Vec::new();
    for task in tasks {
        let mut author = a.clone();
        author.id = task.to_owned();
        authors.push(author);
        inventories.push(inventory(&node, task, rows1)?);
    }
    let root1 = digest(&inventories[0]);
    assert!(inventories.iter().all(|inv| digest(inv) == root1));
    let before: Set<String> = node.list(LAYER_META)?.into_iter().map(|(k, _)| k).collect();
    let results: Vec<Result<ChainRecord>> = std::thread::scope(|scope| {
        let handles: Vec<_> = authors
            .iter()
            .zip(&inventories)
            .map(|(author, inv)| {
                let node = node.clone();
                let root = root1.clone();
                scope.spawn(move || publish_chain(&node, author, inv, &root))
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("publish thread"))
            .collect()
    });
    let mut chains = Vec::new();
    for result in results {
        chains.push(result?);
    }
    assert!(chains.iter().all(|chain| *chain == chains[0]));
    assert_eq!(chains[0].layers.len(), 2);
    assert_eq!(chains[0].layers[1], c0.layers[0]);
    let after: Set<String> = node.list(LAYER_META)?.into_iter().map(|(k, _)| k).collect();
    let added: Vec<String> = after.difference(&before).cloned().collect();
    assert_eq!(added, vec![chains[0].layers[0].clone()]);
    let matching: Vec<_> = node
        .list(LAYER_META)?
        .into_iter()
        .filter(|(_, record)| record["logical_root"] == root1.as_str())
        .collect();
    assert_eq!(matching.len(), 1);
    let delta = layer_record(&node, &chains[0].layers[0])?.context("delta record")?;
    assert_eq!(delta.kind, "delta");
    assert_eq!(delta.files_materialized, 2);
    overlay::verify_chain(&node, &chain_layers_paths(&node, &chains[0])?)?;
    Ok(())
}

#[test]
fn xfs_dir_to_file_and_path_budget_rebuild_base_with_exact_reason() -> Result<()> {
    let Some((_dir, node, a)) = setup("safe-exit")? else {
        return Ok(());
    };
    let b0 = inventory(
        &node,
        "t0",
        &[("shop/tree/child.txt", "child"), ("shop/keep.txt", "keep")],
    )?;
    publish(&node, &a, &b0)?;
    let b1 = inventory(
        &node,
        "t0",
        &[("shop/tree", "now a file"), ("shop/keep.txt", "keep")],
    )?;
    let c1 = publish(&node, &a, &b1)?;
    assert_eq!(c1.layers.len(), 1);
    let r1 = layer_record(&node, &c1.layers[0])?.context("rebuild record")?;
    assert_eq!(r1.kind, "base");
    assert_eq!(r1.logical_root, digest(&b1));
    assert_eq!(
        r1.rebuild_reason.as_deref(),
        Some("unsupported:dir_to_file:shop/tree")
    );
    assert_eq!(r1.files_materialized, 2);
    let tree = child(&node.root, &format!("node/layers/{}/tree", c1.layers[0]))?;
    assert_eq!(fs::read_to_string(tree.join("shop/tree"))?, "now a file");
    overlay::verify_chain(&node, &chain_layers_paths(&node, &c1)?)?;

    // Path budget: 50 base entries -> max(32, 5) = 32; 33 added paths rebuild.
    let mut rows: Vec<(String, String)> = (0..50)
        .map(|i| (format!("bulk/f{i}.txt"), format!("v{i}")))
        .collect();
    let b2 = inventory_rows(&node, "t0", &rows)?;
    let c2 = publish(&node, &a, &b2)?;
    assert_eq!(c2.layers.len(), 1);
    assert_eq!(c2.base_entries, 50);
    for i in 50..83 {
        rows.push((format!("bulk/f{i}.txt"), format!("v{i}")));
    }
    let b3 = inventory_rows(&node, "t0", &rows)?;
    let c3 = publish(&node, &a, &b3)?;
    assert_eq!(c3.layers.len(), 1);
    let r3 = layer_record(&node, &c3.layers[0])?.context("rebuild record")?;
    assert_eq!(r3.kind, "base");
    assert_eq!(r3.rebuild_reason.as_deref(), Some("path_threshold"));
    assert_eq!(r3.files_materialized, 83);
    overlay::verify_chain(&node, &chain_layers_paths(&node, &c3)?)?;
    Ok(())
}

#[test]
fn xfs_same_tree_scopes_isolate_layers_and_reject_wrong_bindings() -> Result<()> {
    let Some((_dir, node, a)) = setup("scope-a")? else {
        return Ok(());
    };
    let rows = [("shop/keep.txt", "keep"), ("shop/a.txt", "a0")];
    let inv = inventory(&node, "t0", &rows)?;
    let root = digest(&inv);
    let scope_a = scope_key(&a);
    let ca = publish_chain(&node, &a, &inv, &root)?;
    let base_a = ca.layers.last().context("base a")?.clone();
    assert_eq!(base_a, digest(&("base-v1", &scope_a, &root)));
    assert_ne!(base_a, root);
    let tree_a = child(&node.root, &format!("node/layers/{base_a}/tree"))?;
    assert_eq!(fs::read_to_string(tree_a.join("shop/keep.txt"))?, "keep");

    // A foreign physical directory at the bare logical-root path is never
    // probed, modified or deleted when another scope publishes same tree.
    let foreign_root = child(&node.root, &format!("node/layers/{root}"))?;
    fs::create_dir_all(foreign_root.join("tree/shop"))?;
    fs::write(foreign_root.join("tree/shop/keep.txt"), "foreign-sentinel")?;

    let mut b = a.clone();
    b.id = "t1".into();
    b.workspace = "scope-b".into();
    let scope_b = scope_key(&b);
    assert_ne!(scope_a, scope_b);
    let inv_b = inventory(&node, "t1", &rows)?;
    assert_eq!(digest(&inv_b), root);
    let cb = publish_chain(&node, &b, &inv_b, &root)?;
    let base_b = cb.layers.last().context("base b")?.clone();
    assert_eq!(base_b, digest(&("base-v1", &scope_b, &root)));
    assert_ne!(base_a, base_b);
    assert!(tree_a.is_dir());
    assert_eq!(
        fs::read_to_string(foreign_root.join("tree/shop/keep.txt"))?,
        "foreign-sentinel"
    );
    assert!(node.get(LAYER_META, &root)?.is_none());

    let paths_a = chain_layers_paths(&node, &ca)?;
    let paths_b = chain_layers_paths(&node, &cb)?;
    overlay::verify_chain_for(&node, &paths_a, &scope_a, &root)?;
    overlay::verify_chain_for(&node, &paths_b, &scope_b, &root)?;
    assert!(overlay::verify_chain_for(&node, &paths_b, &scope_a, &root).is_err());
    assert!(overlay::verify_chain_for(&node, &paths_a, &scope_b, &root).is_err());
    let other = digest(&inventory(&node, "t0", &[("x", "y")])?);
    assert!(overlay::verify_chain_for(&node, &paths_a, &scope_a, &other).is_err());
    assert_eq!(lower(&node, &scope_a, &root)?, tree_a);
    assert_eq!(
        lower(&node, &scope_b, &root)?,
        child(&node.root, &format!("node/layers/{base_b}/tree"))?
    );
    assert!(lower(&node, &scope_a, &other).is_err());

    // A chain record stored under this scope/root key but carrying another
    // scope's identity is rejected.
    let bad_chain = ChainRecord {
        id: chain_id(&scope_b, &root),
        scope_key: scope_b.clone(),
        logical_root: root.clone(),
        layers: cb.layers.clone(),
        base_entries: cb.base_entries,
        base_bytes: cb.base_bytes,
        generation: 99,
    };
    node.put(CHAINS, &chain_id(&scope_a, &root), &json!(&bad_chain))?;
    assert!(chain_record(&node, &scope_a, &root).is_err());
    assert!(ensure_chain(&node, &a, &inv, &root).is_err());
    Ok(())
}

#[test]
fn xfs_base_build_retry_handles_empty_parent_but_keeps_unknown_layers() -> Result<()> {
    let Some((_dir, node, a)) = setup("retry")? else {
        return Ok(());
    };
    let inv = inventory(&node, "t0", &[("shop/a.txt", "a")])?;
    let root = digest(&inv);
    let scope = scope_key(&a);
    let id = digest(&("base-v1", &scope, &root));
    let parent = child(&node.root, &format!("node/layers/{id}"))?;
    fs::create_dir_all(&parent)?;
    let chain = publish_chain(&node, &a, &inv, &root)?;
    assert_eq!(chain.layers, vec![id]);
    assert!(parent.join("tree").is_dir());

    let mut b = a.clone();
    b.id = "t1".into();
    b.workspace = "unknown-scope".into();
    let inv2 = inventory(&node, "t1", &[("shop/b.txt", "b")])?;
    let root2 = digest(&inv2);
    let scope2 = scope_key(&b);
    let id2 = digest(&("base-v1", &scope2, &root2));
    let parent2 = child(&node.root, &format!("node/layers/{id2}"))?;
    fs::create_dir_all(parent2.join("unknown"))?;
    fs::write(parent2.join("unknown/sentinel"), "keep")?;
    assert!(publish_chain(&node, &b, &inv2, &root2).is_err());
    assert_eq!(
        fs::read_to_string(parent2.join("unknown/sentinel"))?,
        "keep"
    );
    Ok(())
}

#[test]
fn xfs_wrong_chain_and_unmounted_view_rejected_before_physical_scan() -> Result<()> {
    let Some((_dir, node, mut a)) = setup("wrong-chain")? else {
        return Ok(());
    };
    let inv = inventory(&node, "t0", &[("shop/a.txt", "a0")])?;
    let root = digest(&inv);
    let c0 = publish(&node, &a, &inv)?;
    a.base = root.clone();
    let paths0 = chain_layers_paths(&node, &c0)?;
    let inv2 = inventory(&node, "t0", &[("shop/a.txt", "a1")])?;
    let root2 = digest(&inv2);
    let c1 = publish(&node, &a, &inv2)?;
    let paths1 = chain_layers_paths(&node, &c1)?;
    let scope = scope_key(&a);
    assert!(overlay::verify_chain_for(&node, &paths1, &scope, &root).is_err());

    let work = a.work(&node)?;
    let key = view_key(&node, &work)?;
    node.put(
            "overlay",
            &key,
            &json!({"path": key, "lowers": c1.layers.iter().map(|id| format!("node/layers/{id}/tree")).collect::<Vec<_>>()}),
        )?;
    assert!(crate::joint::watch::inventory(&node, &a, Some(&inv)).is_err());
    node.put(
            "overlay",
            &key,
            &json!({"path": key, "lowers": c0.layers.iter().map(|id| format!("node/layers/{id}/tree")).collect::<Vec<_>>()}),
        )?;
    fs::create_dir_all(&work)?;
    assert!(crate::joint::watch::inventory(&node, &a, Some(&inv)).is_err());
    assert!(
        overlay::attach_chain_verified(&node, &work, &paths0, &"f".repeat(64), &root, |_| Ok(()))
            .is_err()
    );
    assert!(
        overlay::attach_chain_verified(&node, &work, &paths0, &scope, &root2, |_| Ok(())).is_err()
    );

    // Correct outer chain identity but layers for another logical root.
    let wrong_layers = ChainRecord {
        id: chain_id(&scope, &root),
        scope_key: scope.clone(),
        logical_root: root.clone(),
        layers: c1.layers.clone(),
        base_entries: c1.base_entries,
        base_bytes: c1.base_bytes,
        generation: c1.generation + 10,
    };
    node.put(CHAINS, &chain_id(&scope, &root), &json!(&wrong_layers))?;
    assert!(ensure_chain(&node, &a, &inv, &root).is_err());
    Ok(())
}
