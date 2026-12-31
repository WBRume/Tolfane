//! Project a signed owner tree into the fixed checkout. The wire snapshot
//! remains in the author's coordinate system, even after another PR lands.
use super::*;
use crate::git::{git, raw};
use objects::Objects;
use transport::same;

pub fn head(r: &Value) -> &str {
    r["installed_head"]
        .as_str()
        .unwrap_or_else(|| s(&r["base_commit_sha"]))
}

pub fn initialize(b: &mut Value) -> Result<()> {
    let task = identifier(s(&b["task_id"]))?.to_owned();
    for r in b["repositories"].as_array_mut().unwrap() {
        scan::identity(r)?;
        let root = path(r);
        let branch = format!("task/{}/{}", &sha(&task)[..10], &sha(rid(r))[..8]);
        let git_dir = Path::new(s(&r["git_dir"]));
        available(git_dir)?;
        ensure!(s(&r["task_branch"]) != "HEAD", "请先切回本地分支");
        let initial = head(r).to_owned();
        let prior = r["task_branch"].clone();
        git(
            root,
            &[
                "-c",
                hooks(),
                "switch",
                "--no-track",
                "-c",
                &branch,
                &initial,
            ],
        )
        .context("无法创建专属任务分支，请核对本机分支和工作树")?;
        r["original_branch"] = prior;
        r["task_branch"] = json!(branch);
        r["installed_head"] = json!(initial);
        r["generation"] = json!(id());
        scan::identity(r)?;
    }
    Ok(())
}
pub fn hooks() -> &'static str {
    if cfg!(windows) {
        "core.hooksPath=NUL"
    } else {
        "core.hooksPath=/dev/null"
    }
}
pub fn available(dir: &Path) -> Result<()> {
    for flag in [
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "rebase-merge",
        "rebase-apply",
        "sequencer",
        "BISECT_LOG",
        "index.lock",
        "info/sparse-checkout",
    ] {
        ensure!(
            !dir.join(flag).try_exists()?,
            "Git 正在操作或使用稀疏检出，请在 IDE 完成后再更新"
        );
    }
    Ok(())
}
fn store(objects: &mut Objects, name: &str, mode: &str, data: Vec<u8>) -> Result<Value> {
    let file = objects::file(name, mode, &data)?;
    objects.put(&file, data)?;
    Ok(file)
}

// Use Git's three-way text merge, then remove each contribution in turn.
// Non-invertible edits (including an accidental undo) require confirmation.
pub fn replay(
    root: &Path,
    objects: &mut Objects,
    base: &Value,
    left: &Value,
    right: &Value,
) -> Result<Option<Value>> {
    if same(left, base) || same(left, right) {
        return Ok(Some(right.clone()));
    }
    if same(right, base) {
        return Ok(Some(left.clone()));
    }
    if [base, left, right].iter().any(|v| {
        v["mode"] != base["mode"] || v["size"].as_u64().is_none_or(|n| n > 4 * 1024 * 1024)
    }) || base["mode"] == "120000"
    {
        return Ok(None);
    }
    let temp = tempfile::tempdir()?;
    let mut data = vec![];
    for (idx, v) in [base, left, right].iter().enumerate() {
        let bytes = objects.get(s(&v["sha256"]))?;
        if bytes.contains(&0) || std::str::from_utf8(&bytes).is_err() {
            return Ok(None);
        }
        let bytes = objects::normalized(&bytes).into_owned();
        fs::write(temp.path().join(idx.to_string()), &bytes)?;
        data.push(bytes)
    }
    let merge = |x: &str, y: &str, z: &str| {
        let f = |k: &str| temp.path().join(k).to_string_lossy().into_owned();
        raw(
            root,
            &["merge-file", "-p", "--", &f(x), &f(y), &f(z)],
            &[],
            None,
        )
    };
    let Ok(out) = merge("1", "0", "2") else {
        return Ok(None);
    };
    fs::write(temp.path().join("3"), &out)?;
    if merge("3", "2", "0").ok().as_ref() != Some(&data[1])
        || merge("3", "1", "0").ok().as_ref() != Some(&data[2])
    {
        return Ok(None);
    }
    Ok(Some(store(
        objects,
        s(&base["path"]),
        s(&base["mode"]),
        out,
    )?))
}

pub fn overlay(root: &Path, base: &str, tree: &str, objects: &mut Objects) -> Result<Value> {
    let out = raw(
        root,
        &[
            "diff-tree",
            "-r",
            "--no-commit-id",
            "--raw",
            "--no-renames",
            "--no-abbrev",
            "-z",
            base,
            tree,
            "--",
        ],
        &[],
        None,
    )?;
    let mut fields = std::str::from_utf8(&out)?.split_terminator('\0');
    let mut requests = Vec::new();
    let mut files = json!({});
    while let Some(row) = fields.next() {
        let name = scan::safe(fields.next().context("Invalid Git diff")?)?;
        let parts: Vec<_> = row.split_whitespace().collect();
        ensure!(
            parts.len() == 5
                && matches!(parts[1], "100755" | "100644" | "000000")
                && !matches!(parts[0], ":120000" | ":160000"),
            "请人工核对链接或子模块"
        );
        ensure!(
            !scan::env(name) || parts[0] != ":000000",
            "禁止写入私有配置"
        );
        if parts[1] == "000000" {
            files[name] = Value::Null;
        } else {
            requests.push((name, parts[1], parts[3]));
        }
    }
    let ids = requests.iter().map(|e| e.2).collect::<Vec<_>>();
    let mut rows = requests.into_iter();
    objects::read_blobs(root, &ids, false, |id, bytes| {
        let (name, mode, expected) = rows.next().context("Invalid Git diff")?;
        ensure!(id == expected, "Invalid Git diff");
        files[name] = store(objects, name, mode, bytes.to_vec())?;
        Ok(())
    })?;
    objects.flush()?;
    Ok(files)
}

pub fn materialize(m: &Value, entries: &Value) -> Value {
    materialize_owned(m.clone(), entries)
}
/// True when applying a repository `files` overlay would change any file's
/// value in the manifest. Order-only differences from re-sorting are not
/// content changes and do not justify cloning the whole inventory.
pub(super) fn overlay_changes(manifest: &Value, entries: &Value) -> bool {
    let Some(entry_rows) = entries.as_object() else {
        return false;
    };
    for r in arr(&manifest["repositories"]) {
        let Some(entry) = entry_rows.get(rid(r)) else {
            continue;
        };
        let Some(overlay) = entry["files"].as_object() else {
            continue;
        };
        if overlay.is_empty() {
            continue;
        }
        let files = arr(&r["files"]);
        let find = |name: &str| -> Option<&Value> { files.iter().find(|f| s(&f["path"]) == name) };
        if overlay.len() <= 8 {
            for (name, value) in overlay {
                let existing = find(name);
                let changed = match value {
                    Value::Object(_) => existing != Some(value),
                    _ => existing.is_some(),
                };
                if changed {
                    return true;
                }
            }
            continue;
        }
        let current: std::collections::HashMap<&str, &Value> =
            files.iter().map(|f| (s(&f["path"]), f)).collect();
        for (name, value) in overlay {
            let existing = current.get(name.as_str()).copied();
            let changed = match value {
                Value::Object(_) => existing != Some(value),
                _ => existing.is_some(),
            };
            if changed {
                return true;
            }
        }
    }
    false
}
/// Materialize only when the overlay changes content; a no-op overlay keeps
/// the original immutable manifest instead of cloning and re-sorting it.
pub(super) fn materialize_if_changed(m: &Value, entries: &Value) -> Option<Value> {
    overlay_changes(m, entries).then(|| materialize(m, entries))
}
pub(super) fn materialize_owned(mut result: Value, entries: &Value) -> Value {
    for r in result["repositories"].as_array_mut().into_iter().flatten() {
        let Some(files) = entries[rid(r)]["files"].as_object() else {
            continue;
        };
        let target = r["files"].as_array_mut().unwrap();
        target.retain(|f| !files.contains_key(s(&f["path"])));
        target.extend(files.values().filter(|v| v.is_object()).cloned());
        target.sort_unstable_by(|a, b| s(&a["path"]).cmp(s(&b["path"])));
    }
    result
}

// Only explicit handoffs may transfer personal drafts. Translate them back
// from the physical target to the signed author snapshot before upload.
pub fn capture(b: &Value, m: &mut Value, objects: &mut Objects, include: bool) -> Result<()> {
    for r in m["repositories"].as_array_mut().unwrap() {
        let key = rid(r).to_owned();
        let entry = &b["deliveries"][&key];
        if !entry.is_object() {
            continue;
        }
        let base = repo(&b["baseline"], &key);
        if !include {
            r["files"] = base["files"].clone();
            continue;
        }
        let logical = files_of(base);
        let mut result = files_of(r)
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.clone()))
            .collect::<BTreeMap<_, _>>();
        for (name, old) in entry["files"].as_object().context("缺少交付快照")? {
            let actual = result.get(name).unwrap_or(&Value::Null);
            let cloud = logical.get(name.as_str()).copied().unwrap_or(&Value::Null);
            let v = replay(path(repo(b, &key)), objects, old, actual, cloud)?
                .with_context(|| format!("本地修改与已合入内容重叠，请先核对 {name}"))?;
            if v.is_object() {
                result.insert(name.clone(), v);
            } else {
                result.remove(name);
            }
        }
        r["files"] = json!(result.into_values().collect::<Vec<_>>());
    }
    objects.flush()
}
