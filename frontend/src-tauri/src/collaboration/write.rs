use super::*;
use crate::git::{git, raw};
use transport::same;
pub fn scratch(b: &Value, r: &Value) -> Result<PathBuf> {
    let root = if b["directory_mode"] == "MAPPED" {
        r["git_dir"]
            .as_str()
            .context("COLLABORATION_REPOSITORY_IDENTITY_CHANGED")?
    } else {
        s(&b["task_root"])
    };
    child(Path::new(root), ".workspace-sync").context("COLLABORATION_BACKUP_DIRECTORY_LINKED")
}
pub fn directories(b: &Value) -> Result<Value> {
    let mut dirs = vec![];
    for r in arr(&b["repositories"]) {
        let p = scratch(b, r)?;
        if !dirs.contains(&p) {
            dirs.push(p)
        }
    }
    Ok(
        json!({"backup_directory":if dirs.len()==1{json!(dirs[0])}else{json!("")},"backup_directories":dirs}),
    )
}
pub fn history(dir: &Path, b: &Value) -> Result<Value> {
    let mut out = directories(b)?;
    let mut rows = vec![];
    if !b.is_null() {
        for name in walk(dir)? {
            if !name.ends_with(".json") {
                continue;
            }
            let v = read(child(dir, &name)?)?;
            if !v["expected"].is_object()
                || v["context"]["task_id"].is_string() && v["context"]["task_id"] != b["task_id"]
                || repo(b, rid(&v))["local_worktree_path"] != v["root"]
            {
                continue;
            }
            let mut item = json!({"operation_id":name.split('/').next(),"task_repository_id":rid(&v),"path":v["relative"],"sha256":v.get("actual_backup_sha256").unwrap_or(&v["expected"]["sha256"]),"state":v["state"],"backup_path":v["displaced"]});
            for key in ["context", "created_at"] {
                if let Some(x) = v.get(key) {
                    item[key] = x.clone()
                }
            }
            rows.push(item)
        }
    }
    out["backups"] = json!(rows);
    Ok(out)
}
fn form(root: &Path, name: &str) -> Result<Option<bool>> {
    let input = format!("{name}\0");
    let attr = String::from_utf8(raw(
        root,
        &["check-attr", "-z", "--stdin", "text", "eol"],
        &[],
        Some(input.as_bytes()),
    )?)?;
    let row: Vec<_> = attr.split_terminator('\0').collect();
    let auto = git(root, &["config", "--get", "core.autocrlf"])
        .unwrap_or_default()
        .to_lowercase();
    if row.len() != 6
        || !matches!(row[2], "auto" | "set")
            && !(row[2] == "unspecified" && matches!(auto.as_str(), "true" | "input"))
    {
        return Ok(None);
    }
    Ok(Some(row[5] == "crlf" || row[5] != "lf" && auto == "true"))
}
fn prune(dir: &Path) -> Result<()> {
    for e in fs::read_dir(dir)? {
        let path = e?.path();
        let m = path.symlink_metadata()?;
        ensure!(
            m.is_dir() && !link(&m),
            "COLLABORATION_PATH_STRUCTURE_CONFLICT"
        );
        prune(&path)?
    }
    fs::remove_dir(dir)?;
    Ok(())
}
fn record(journal: &Path, v: &mut Value, state: &str) -> Result<()> {
    v["state"] = json!(state);
    save(journal, v)
}
pub struct Change {
    pub key: String,
    pub name: String,
    pub local: Value,
    pub cloud: Value,
}
impl Change {
    pub fn apply(
        &self,
        objects: &mut objects::Objects,
        b: &Value,
        op: &str,
        context: &Value,
    ) -> Result<()> {
        let name = scan::safe(&self.name)?;
        let expected = &self.local;
        let target = &self.cloud;
        let r = repo(b, &self.key);
        let root = path(r);
        let dest = child(root, name)?;
        let scratch = scratch(b, r)?;
        let journal = objects
            .directory()
            .join("operations")
            .join(identifier(op)?)
            .join(format!("{}.json", sha(format!("{}:{name}", self.key))));
        let placeholder = || -> Result<()> {
            if expected["mode"] == "120000" || target["mode"] == "120000" {
                ensure!(
                    scan::tracked(root, false)?
                        .get(name)
                        .is_some_and(|x| x.0 == "120000"),
                    "COLLABORATION_PLACEHOLDER_TYPE_CHANGED"
                )
            }
            Ok(())
        };
        placeholder()?;
        let mut rec = if journal.exists() {
            let v = read(&journal)?;
            ensure!(
                v["root"] == json!(root)
                    && same(&v["expected"], expected)
                    && same(&v["target"], target),
                "COLLABORATION_OPERATION_ID_CONFLICT"
            );
            if v["state"] == "SUCCEEDED" {
                return Ok(());
            }
            ensure!(
                v["state"] != "CONCURRENT_CHANGE",
                "LOCAL_FILE_CHANGED_RECONFIRM"
            );
            v
        } else {
            fs::create_dir_all(&scratch)?;
            let token = format!(".workspace-sync-{}", id());
            let v = json!({"root":root,"task_repository_id":self.key,"relative":name,"expected":expected,"target":target,"displaced":scratch.join(format!("{token}-old")),"staged":scratch.join(format!("{token}-new")),"state":"PLANNED","created_at":now(),"context":context});
            save(&journal, &v)?;
            v
        };
        let displaced = inside(s(&rec["displaced"]), std::slice::from_ref(&scratch))?;
        let staged = inside(s(&rec["staged"]), std::slice::from_ref(&scratch))?;
        let observe = |objects: &mut objects::Objects| {
            scan::observe(
                root,
                name,
                expected["mode"]
                    .as_str()
                    .unwrap_or_else(|| s(&target["mode"])),
                objects,
            )
        };
        let result = (|| -> Result<()> {
            if rec["state"] == "PLANNED" {
                if expected.is_object() {
                    objects.get(s(&expected["sha256"]))?;
                }
                if expected.is_null() && target.is_object() && dest.is_dir() {
                    prune(&dest)?
                }
                ensure!(
                    same(&observe(objects)?, expected),
                    "LOCAL_FILE_CHANGED_RECONFIRM"
                );
                if target.is_object() {
                    let data = objects.get(s(&target["sha256"]))?;
                    ensure!(
                        target["size"] == data.len()
                            && sha(objects::normalized(&data)) == target["content_sha256"],
                        "CONTENT_OBJECT_SIZE_MISMATCH"
                    );
                    let bytes = if target["mode"] == "120000" {
                        data
                    } else {
                        objects::checkout(&data, form(root, name)?)
                    };
                    fs::create_dir_all(dest.parent().unwrap())?;
                    atomic(&staged, bytes)?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        fs::set_permissions(
                            &staged,
                            fs::Permissions::from_mode(if target["mode"] == "100755" {
                                0o755
                            } else {
                                0o644
                            }),
                        )?
                    }
                }
                record(&journal, &mut rec, "STAGED")?
            }
            if rec["state"] == "STAGED" && !displaced.exists() {
                ensure!(
                    same(&observe(objects)?, expected),
                    "LOCAL_FILE_CHANGED_RECONFIRM"
                );
                placeholder()?;
                if expected.is_object() {
                    fs::rename(&dest, &displaced)?
                }
                record(&journal, &mut rec, "MOVED")?
            }
            if displaced.exists() {
                let meta = displaced.symlink_metadata()?;
                ensure!(
                    meta.is_file() && !link(&meta),
                    "COLLABORATION_DISPLACED_TYPE_CHANGED"
                );
                let data = fs::read(&displaced)?;
                let v = objects::file(name, s(&expected["mode"]), &data)?;
                objects.put(&v, data)?;
                objects.flush()?;
                rec["actual_backup_sha256"] = v["sha256"].clone();
                save(&journal, &rec)?;
                if v["sha256"] != expected["sha256"] {
                    let _ = fs::hard_link(&displaced, &dest);
                    bail!("LOCAL_FILE_CHANGED_AT_REPLACEMENT_BOUNDARY")
                }
                if rec["state"] == "STAGED" {
                    record(&journal, &mut rec, "MOVED")?
                }
            } else {
                ensure!(
                    expected.is_null(),
                    "LOCAL_FILE_CHANGED_AT_REPLACEMENT_BOUNDARY"
                )
            }
            if rec["state"] == "MOVED" && !same(&observe(objects)?, target) {
                ensure!(
                    !dest.exists() && child(root, name)? == dest,
                    "LOCAL_FILE_CHANGED_AT_REPLACEMENT_BOUNDARY"
                );
                placeholder()?;
                if target.is_object() {
                    fs::hard_link(&staged, &dest)
                        .context("LOCAL_FILE_CHANGED_AT_REPLACEMENT_BOUNDARY")?;
                }
                record(&journal, &mut rec, "PLACED")?
            }
            if staged.exists() {
                fs::remove_file(&staged)?
            }
            let actual = scan::observe(root, name, s(&target["mode"]), objects)?;
            ensure!(
                same(&actual, target),
                "LOCAL_FILE_CHANGED_AFTER_REPLACEMENT"
            );
            record(&journal, &mut rec, "SUCCEEDED")
        })();
        if let Err(e) = &result {
            let error = e.to_string();
            if error.starts_with("LOCAL_FILE_CHANGED") {
                rec["state"] = json!("CONCURRENT_CHANGE")
            }
            rec["error"] = json!(error);
            save(journal, &rec)?
        }
        result
    }
}
