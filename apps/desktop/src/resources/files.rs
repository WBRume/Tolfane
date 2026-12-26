use super::snapshot;
use crate::common::*;
use workspace_core::skills::children;

pub fn skills(root: &Path, p: &Value) -> Result<Value> {
    workspace_core::skills::execute(root, ".agents/skills", p)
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
