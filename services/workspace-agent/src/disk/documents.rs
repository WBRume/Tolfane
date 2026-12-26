use super::*;
fn markdown(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("md") || s.eq_ignore_ascii_case("markdown"))
}
fn section(name: &str) -> &'static str {
    if name
        .rsplit_once('/')
        .is_some_and(|(dir, _)| dir.split('/').any(|s| s.eq_ignore_ascii_case("specs")))
    {
        "specs"
    } else {
        "plans"
    }
}
fn entry(t: &Task, path: &Path) -> Result<Value> {
    let name = inventory::relative(&t.root, path)?;
    let m = blobs::open(path)?.metadata()?;
    let date: chrono::DateTime<chrono::Utc> = m.modified()?.into();
    Ok(
        json!({"section":section(&name),"name":path.file_name().and_then(|s|s.to_str()),"section_path":name,"relative_path":name,"size":m.len(),"updated_at":date.to_rfc3339()}),
    )
}
fn scan(t: &Task, roots: &[&str], plans: bool) -> Result<Vec<(String, PathBuf)>> {
    let mut names = BTreeSet::new();
    let mut files = vec![];
    for name in roots {
        let root = join(&t.root, name)?;
        if !root.try_exists()? {
            continue;
        }
        let mut walk = walkdir::WalkDir::new(root)
            .follow_links(false)
            .sort_by_file_name()
            .into_iter();
        while let Some(e) = walk.next() {
            t.check()?;
            let e = e?;
            let path = e.path();
            let basename = e.file_name().to_string_lossy();
            if link(&path.symlink_metadata()?)
                || basename.eq_ignore_ascii_case(".git")
                || basename.eq_ignore_ascii_case("git~1")
                || (plans && e.file_type().is_dir() && inventory::excluded(&basename))
            {
                if e.file_type().is_dir() {
                    walk.skip_current_dir()
                }
                continue;
            }
            if !e.file_type().is_file() || !markdown(path) {
                continue;
            }
            let rel = inventory::relative(&t.root, path)?;
            if names.insert(rel.to_lowercase()) {
                files.push((rel, absolute(path)?));
            }
        }
    }
    files.sort_by_cached_key(|(name, _)| name.to_lowercase());
    Ok(files)
}
pub fn rules(t: &Task, p: &Value) -> Result<Value> {
    let mut result = vec![];
    for (name, path) in scan(t, &strings(&p["entries"])?, false)? {
        let bytes = blobs::read(&path, blobs::MAX)?;
        let content = String::from_utf8_lossy(&bytes).replace('\u{fffd}', "");
        result.push(json!({"path":name,"content":content}));
    }
    Ok(json!(result))
}
pub fn execute(t: &Task, p: &Value) -> Result<Value> {
    let roots = strings(&p["roots"])?;
    let dirs = roots
        .iter()
        .map(|s| join(&t.root, s))
        .collect::<Result<Vec<_>>>()?;
    match required(p, "action")? {
        "list" => {
            let mut result = json!({"task_id":t.id,"root_relative_path":roots.join(", "),"configured":!roots.is_empty(),"baseline_available":false,"plans":[],"specs":[]});
            let Some(initial) = p["initial"]
                .as_str()
                .filter(|s| !s.is_empty() && !roots.is_empty())
            else {
                return Ok(result);
            };
            let path = snapshot::checkpoint(t, initial)?;
            if !child(&path, "worktree.json")?.try_exists()? {
                return Ok(result);
            }
            let baseline = snapshot::read(t, &path)?;
            result["baseline_available"] = json!(true);
            for (name, file) in scan(t, &roots, true)? {
                if baseline["files"][&name]["sha256"] != blobs::hash(&file)?.raw {
                    result[section(&name)]
                        .as_array_mut()
                        .context("plans")?
                        .push(entry(t, &file)?);
                }
            }
            Ok(result)
        }
        "read" | "save" => {
            let name = rel(required(p, "path")?)?;
            let path = inside(data_path(&t.root, &name)?, &dirs)?;
            ensure!(
                markdown(&path) && p["section"] == section(&name) && !dirs.contains(&path),
                "invalid document"
            );
            let content = if p["action"] == "save" {
                let content = p["content"].as_str().context("missing content")?;
                atomic(&path, content.as_bytes())?;
                content.to_string()
            } else {
                String::from_utf8(blobs::read(&path, blobs::MAX)?)?
                    .replace("\r\n", "\n")
                    .replace('\r', "\n")
            };
            let mut output = entry(t, &path)?;
            output["content"] = json!(content);
            output["task_id"] = json!(t.id);
            Ok(output)
        }
        _ => bail!("invalid document action"),
    }
}
pub fn asset(t: &Task, p: &Value, delete: bool) -> Result<Value> {
    let (name, version) = (required(p, "name")?, required(p, "version_id")?);
    let source = binary::asset(t.node, t.id, required(p, "asset_id")?, version, name)?;
    if delete {
        if source.is_file() {
            fs::remove_file(source)?;
        }
        return Ok(Value::Null);
    }
    let dest = child(&t.root, &format!(".workspace-meta/spec/{version}/{name}"))?;
    let directory = dest.parent().context("asset folder")?;
    fs::create_dir_all(directory)?;
    let mut temp = tempfile::NamedTempFile::new_in(directory)?;
    let info = blobs::process(blobs::open(&source)?, &mut temp, "", blobs::PRIVATE_MAX)?;
    temp.as_file().sync_all()?;
    if let Err(e) = temp.persist_noclobber(&dest) {
        if e.error.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(e.error.into());
        }
        ensure!(
            blobs::hash(&dest)?.raw == info.raw,
            "spec version immutable"
        );
    }
    Ok(json!(portable(&dest)?))
}
