use super::{provider, snapshot};
use crate::common::*;
const MANIFEST: &str = ".workspace-runtime-skills.json";
fn items(dir: &Path) -> Result<Vec<Value>> {
    let current = child(dir, MANIFEST)?;
    let m = if current.try_exists()? {
        read(current)?
    } else {
        load(child(dir, ".sdd-runtime-skills.json")?, json!([]))?
    };
    Ok(if m.is_array() {
        arr(&m)
    } else {
        arr(&m["items"])
    }
    .to_vec())
}
fn children(dir: &Path) -> Result<Vec<(String, bool)>> {
    let mut list = vec![];
    if dir.exists() {
        for e in fs::read_dir(dir)? {
            let e = e?;
            let m = e.path().symlink_metadata()?;
            if !link(&m) {
                list.push((e.file_name().to_string_lossy().into_owned(), m.is_dir()))
            }
        }
    }
    list.sort();
    Ok(list)
}
fn tree(root: &Path, prefix: &str) -> Result<Vec<Value>> {
    let mut nodes = vec![];
    for (name, is_dir) in children(root)? {
        let path = format!("{prefix}{name}");
        nodes.push(json!({"name":name,"path":path,"node_type":if is_dir{"directory"}else{"file"},"children":if is_dir{tree(&child(root,&name)?,&format!("{path}/"))?}else{vec![]}}))
    }
    Ok(nodes)
}
fn text(data: &[u8]) -> Option<&str> {
    if data.contains(&0) {
        None
    } else {
        std::str::from_utf8(data).ok()
    }
}
pub fn skills(root: &Path, p: &Value) -> Result<Value> {
    let dir = child(root, ".agents/skills")?;
    let folders = || -> Result<Vec<String>> {
        Ok(children(&dir)?
            .into_iter()
            .filter(|(name, d)| *d && !name.starts_with('.'))
            .map(|x| x.0)
            .collect())
    };
    match s(&p["action"]) {
        "replace" => {
            let parent = dir.parent().unwrap();
            fs::create_dir_all(parent)?;
            let tmp = tempfile::tempdir_in(parent)?;
            let prev = parent.join(format!("skills.old-{}", id()));
            let mut files = p["files"].clone();
            for f in files.as_array_mut().context("INVALID_FILES")? {
                f["path"] = json!(s(&f["path"]).trim_start_matches(".agents/skills/"))
            }
            write_files(tmp.path(), &files)?;
            if p["preserve"] == true && dir.exists() {
                let mut current = items(tmp.path())?;
                let old = items(&dir)?;
                for name in folders()? {
                    if current.iter().any(|x| x["materialized_dir"] == name) {
                        continue;
                    }
                    let mut item=old.iter().find(|x|x["materialized_dir"]==name).cloned().unwrap_or_else(||json!({"skill_id":format!("runtime:{name}"),"name":name,"description":null,"dimension":"TASK_RUNTIME","materialized_dir":name}));
                    if current.iter().any(|x| x["skill_id"] == item["skill_id"]) {
                        continue;
                    }
                    provider::copy(&child(&dir, &name)?, &child(tmp.path(), &name)?)?;
                    item["config_deleted"] = json!(true);
                    current.push(item);
                }
                save(
                    tmp.path().join(MANIFEST),
                    &json!({"version":1,"items":current}),
                )?
            }
            if dir.exists() {
                fs::rename(&dir, &prev)?
            }
            if let Err(e) = fs::rename(tmp.path(), &dir) {
                if prev.exists() {
                    fs::rename(prev, dir)?
                }
                return Err(e.into());
            }
            if prev.exists() {
                fs::remove_dir_all(prev)?
            }
            return Ok(json!({"ok":true}));
        }
        "manifest" => return Ok(json!({"items":items(&dir)?,"folders":folders()?})),
        _ => {}
    }
    let folder = s(&p["folder"]);
    ensure!(!folder.contains(['/', '\\']), "INVALID_SKILL_FOLDER");
    let root = child(&dir, folder)?;
    if p["action"] == "tree" {
        return Ok(json!({"tree":tree(&root,"")?}));
    }
    let file = data_path(&root, s(&p["path"]))?;
    if p["action"] == "write" {
        let data = s(&p["content"]);
        ensure!(
            data.len() <= 10 * 1024 * 1024,
            "Skill text exceeds size limit"
        );
        ensure!(
            !file.exists() || text(&fs::read(&file)?).is_some(),
            "Binary file is read-only"
        );
        atomic(&file, data)?
    }
    let data = fs::read(file)?;
    let content = text(&data);
    Ok(json!({"path":p["path"],"content":content,"is_binary":content.is_none(),"size":data.len()}))
}
fn section(name: &str) -> &'static str {
    if name.split('/').any(|x| x.eq_ignore_ascii_case("specs")) {
        "specs"
    } else {
        "plans"
    }
}
fn markdown(name: &str) -> bool {
    let name = name.to_lowercase();
    name.ends_with(".md") || name.ends_with(".markdown")
}
fn entry(path: &Path, name: &str) -> Result<Value> {
    let m = path.metadata()?;
    let at: chrono::DateTime<chrono::Utc> = m.modified()?.into();
    Ok(
        json!({"section":section(name),"name":path.file_name().and_then(|s|s.to_str()),"section_path":name,"relative_path":name,"size":m.len(),"updated_at":at.to_rfc3339()}),
    )
}
pub fn documents(root: &Path, t: &str, p: &Value, owner: &Path) -> Result<Value> {
    let names = arr(&p["roots"]).iter().map(s).collect::<Vec<_>>();
    ensure!(names.len() <= 32, "INVALID_DOCUMENT_ROOTS");
    let roots = names
        .iter()
        .map(|x| {
            if *x == "." {
                Ok(root.to_owned())
            } else {
                data_path(root, x)
            }
        })
        .collect::<Result<Vec<_>>>()?;
    if p["action"] == "list" {
        let mut result = json!({"task_id":t,"root_relative_path":names.join(", "),"configured":!roots.is_empty(),"baseline_available":false,"plans":[],"specs":[]});
        if roots.is_empty() || s(&p["initial_checkpoint"]).is_empty() {
            return Ok(result);
        }
        let dir = inside(s(&p["initial_checkpoint"]), &[owner.into()])?;
        if !dir.join("worktree.json").exists() {
            return Ok(result);
        }
        let saved = snapshot::manifest(root, owner, &dir)?;
        let old = snapshot::entries(&saved)?;
        result["baseline_available"] = json!(true);
        let mut pending = roots;
        let mut seen = std::collections::BTreeMap::new();
        while let Some(dir) = pending.pop() {
            for (name, folder) in children(&dir)? {
                if name.eq_ignore_ascii_case(".git") {
                    continue;
                }
                let path = child(&dir, &name)?;
                let rel = path
                    .strip_prefix(root)?
                    .to_string_lossy()
                    .replace('\\', "/");
                if folder {
                    if !snapshot::ignore(&rel, &saved["policy"]) {
                        pending.push(path)
                    }
                    continue;
                }
                if !markdown(&name) {
                    continue;
                }
                if let Some(previous) = old.get(&rel) {
                    let data = fs::read(&path)?;
                    let header = format!("blob {}\0", data.len());
                    let oid = s(&previous["oid"]);
                    let digest = if oid.len() == 64 {
                        hex::encode(
                            Sha256::new()
                                .chain_update(header)
                                .chain_update(data)
                                .finalize(),
                        )
                    } else {
                        hex::encode(
                            sha1::Sha1::new()
                                .chain_update(header)
                                .chain_update(data)
                                .finalize(),
                        )
                    };
                    if digest == oid {
                        continue;
                    }
                } else if snapshot::ignore(&rel, &saved["policy"]) {
                    continue;
                }
                seen.insert(
                    if cfg!(windows) {
                        rel.to_lowercase()
                    } else {
                        rel.clone()
                    },
                    entry(&path, &rel)?,
                );
            }
        }
        for v in seen.into_values() {
            result[s(&v["section"])].as_array_mut().unwrap().push(v)
        }
        return Ok(result);
    }
    let name = rel(s(&p["path"]))?;
    ensure!(
        !roots.is_empty() && markdown(&name),
        "INVALID_DOCUMENT_PATH"
    );
    let file = inside(data_path(root, &name)?, &roots)?;
    ensure!(p["section"] == section(&name), "INVALID_DOCUMENT_SECTION");
    if p["action"] == "save" {
        atomic(&file, s(&p["content"]))?
    }
    let mut v = entry(&file, &name)?;
    v["task_id"] = json!(t);
    v["content"] = json!(fs::read_to_string(file)?);
    Ok(v)
}

#[test]
fn previous_skill_inventory_is_read_only_and_current_inventory_wins() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let old = dir.path().join(".sdd-runtime-skills.json");
    save(&old, &json!({"items":[{"skill_id":"one"}]}))?;
    assert_eq!(items(dir.path())?[0]["skill_id"], "one");
    save(dir.path().join(MANIFEST), &json!({"items":[]}))?;
    assert!(items(dir.path())?.is_empty());
    assert!(old.exists());
    Ok(())
}
