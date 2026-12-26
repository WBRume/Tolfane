//! Materialized skill directories shared by local and managed checkouts.
use crate::{atomic, child, data_path, link, load, save, sha};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::{fs, path::Path};
fn s(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}
fn arr(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}
fn id() -> uuid::Uuid {
    uuid::Uuid::new_v4()
}
fn copy_tree(source: &Path, dest: &Path) -> Result<()> {
    fs::create_dir_all(dest)?;
    for (name, dir) in children(source)? {
        let from = data_path(source, &name)?;
        let to = data_path(dest, &name)?;
        if dir {
            copy_tree(&from, &to)?;
        } else {
            ensure!(from.is_file(), "INVALID_SKILL_FILE");
            fs::copy(from, to)?;
        }
    }
    Ok(())
}
const MANIFEST: &str = ".workspace-runtime-skills.json";
fn items(dir: &Path) -> Result<Vec<Value>> {
    let m = load(child(dir, MANIFEST)?, json!({"items":[]}))?;
    Ok(arr(&m["items"]).to_vec())
}
pub fn children(dir: &Path) -> Result<Vec<(String, bool)>> {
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
pub fn execute(root: &Path, layout: &str, p: &Value) -> Result<Value> {
    ensure!(
        matches!(
            layout,
            ".agents/skills" | ".opencode/skills" | ".claude/skills" | ".dsh/skills"
        ),
        "INVALID_SKILLS_ROOT"
    );
    let dir = child(root, layout)?;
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
            let prefix = format!("{layout}/");
            let mut names = std::collections::HashSet::new();
            for f in p["files"].as_array().context("INVALID_FILES")? {
                let name = s(&f["path"])
                    .strip_prefix(&prefix)
                    .context("SKILL_FILE_OUTSIDE_LAYOUT")?;
                ensure!(
                    !name.contains('\\') && names.insert(name.to_lowercase()),
                    "DUPLICATE_SKILL_PATH"
                );
                let bytes = STANDARD.decode(s(&f["content"]))?;
                ensure!(sha(&bytes) == f["sha256"], "FILE_HASH_MISMATCH");
                atomic(data_path(tmp.path(), name)?, bytes)?;
            }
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
                    copy_tree(&child(&dir, &name)?, &child(tmp.path(), &name)?)?;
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
    ensure!(
        matches!(s(&p["action"]), "tree" | "read" | "write"),
        "INVALID_SKILL_ACTION"
    );
    let folder = s(&p["folder"]);
    ensure!(!folder.contains(['/', '\\']), "INVALID_SKILL_FOLDER");
    let root = child(&dir, folder)?;
    ensure!(root.is_dir(), "MISSING_RUNTIME_SKILL");
    if p["action"] == "tree" {
        return Ok(json!({"tree":tree(&root,"")?}));
    }
    let file = data_path(&root, s(&p["path"]))?;
    if p["action"] == "write" {
        let data = p["content"]
            .as_str()
            .context("MISSING_SKILL_TEXT")?
            .replace("\r\r\n", "\r\n");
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
#[test]
fn runtime_skills_follow_the_current_manifest() -> Result<()> {
    let dir = tempfile::tempdir()?;
    assert!(items(dir.path())?.is_empty());
    let path = dir.path().join(MANIFEST);
    save(&path, &json!({"items":[{"skill_id":"one"}]}))?;
    assert_eq!(items(dir.path())?[0]["skill_id"], "one");
    save(&path, &json!({"items":[]}))?;
    assert!(items(dir.path())?.is_empty());
    Ok(())
}
