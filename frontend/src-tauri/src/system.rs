use crate::{common::*, git::mapping_key};
use tauri::{Manager, WebviewWindow};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;
static CONFIG: Mutex<()> = Mutex::new(());
// Snapshot receipts, Git worktrees and indexes contain absolute paths. Keep
// the resource home in place and pin the choice once, even after an upgrade.
pub fn migrate(home: &Path) -> Result<PathBuf> {
    const SOURCES: [&str; 3] = ["Tolfane", "com.sddnative.desktop", "TraceForge"];
    fs::create_dir_all(home)?;
    let marker = home.join(".native-layout-v1");
    let parent = home.parent().context("Invalid config path")?;
    if marker.exists() {
        let prior = fs::read_to_string(marker)?;
        if prior.is_empty() {
            return Ok(home.into());
        }
        ensure!(
            SOURCES.contains(&prior.as_str()),
            "Invalid desktop resource location"
        );
        return child(parent, &prior);
    }
    let mut source = "";
    for dir in SOURCES {
        let old = parent.join(dir);
        if old == home || !old.is_dir() {
            continue;
        }
        let old = absolute(&old)?;
        if source.is_empty()
            && !home.join("local-resources").exists()
            && !home.join("collaboration-client.json").exists()
            && child(&old, "local-resources")?.is_dir()
        {
            source = dir;
        }
        for name in ["config.json", "workspace-layouts", "diagram-shortcut"] {
            let src = child(&old, name)?;
            let dest = child(home, name)?;
            if !src.exists() || dest.exists() {
                continue;
            }
            if src.is_file() {
                if name == "config.json" {
                    read(&src)?;
                }
                atomic(dest, fs::read(src)?)?;
            } else if name == "workspace-layouts" {
                let stage = tempfile::tempdir_in(home)?;
                for file in walk(&src)? {
                    if file.ends_with(".json") {
                        atomic(child(stage.path(), &file)?, fs::read(child(&src, &file)?)?)?
                    }
                }
                fs::rename(stage.path(), dest)?;
            }
        }
    }
    atomic(marker, source)?;
    Ok(if source.is_empty() {
        home.into()
    } else {
        parent.join(source)
    })
}
fn key(p: &Value) -> Result<String> {
    let ws = s(&p["workspaceId"]).trim();
    let url = mapping_key(s(&p["remoteUrl"]).trim());
    ensure!(
        !ws.is_empty() && !url.is_empty(),
        "workspaceId and remoteUrl are required"
    );
    Ok(format!("{ws}:{url}"))
}
pub fn config(home: &Path, name: &str, p: &Value) -> Result<Value> {
    let _lock = CONFIG.lock();
    let path = child(home, "config.json")?;
    let mut c = load(&path, json!({}))?;
    ensure!(c.is_object(), "Invalid desktop configuration");
    if name == "set" {
        for field in ["serverUrl", "token", "onboardingCompleted", "ide"] {
            if let Some(value) = p.get(field) {
                c[field] = value.clone()
            }
        }
    }
    if !c["repoMappings"].is_object() {
        c["repoMappings"] = json!({})
    }
    if !matches!(s(&c["ide"]["editor"]), "idea" | "vscode" | "pycharm") {
        c["ide"] = json!({"editor":"vscode"})
    }
    c["serverUrl"] = json!(c["serverUrl"]
        .as_str()
        .filter(|v| !v.is_empty())
        .unwrap_or("http://localhost:8000")
        .trim_end_matches('/'));
    if s(&c["token"]).is_empty() {
        c["token"] = Value::Null
    }
    c["onboardingCompleted"] = json!(c["onboardingCompleted"] == true);
    let result = match name {
        "get" => return Ok(c),
        "set" => c.clone(),
        "get-repo-mapping" => return Ok(c["repoMappings"][key(p)?].clone()),
        "set-repo-mapping" => {
            let k = key(p)?;
            ensure!(
                !s(&p["localPath"]).trim().is_empty(),
                "localPath is required"
            );
            let mut m =
                json!({"lastVerificationCommand":p["lastVerificationCommand"],"updatedAt":now()});
            for id in ["workspaceId", "remoteUrl", "localPath", "gitRemoteUrl"] {
                let text = s(&p[id]).trim();
                if !text.is_empty() {
                    m[id] = json!(text)
                }
            }
            c["repoMappings"][k] = m.clone();
            m
        }
        "remove-repo-mapping" => {
            json!({"removed":c["repoMappings"].as_object_mut().unwrap().remove(&key(p)?).is_some()})
        }
        _ => bail!("Unknown config command"),
    };
    save(path, &c)?;
    Ok(result)
}
fn target(root: &str, p: &Value) -> Result<(PathBuf, u64, u64)> {
    let name = s(&p["path"]);
    ensure!(
        Path::new(root).is_absolute()
            && !name.contains('\\')
            && rel(name).is_ok()
            && !name.split('/').any(|x| x.eq_ignore_ascii_case(".git")),
        "IDE_PATH_INVALID"
    );
    let file = child(Path::new(root), name).context("IDE_PATH_OUTSIDE_REPOSITORY")?;
    ensure!(file.is_file(), "IDE_FILE_MISSING");
    let pos = |k: &str| {
        p.get(k)
            .map_or(Some(1), Value::as_u64)
            .filter(|x| (1..=10000000).contains(x))
            .context("IDE_POSITION_INVALID")
    };
    Ok((file, pos("line")?, pos("column")?))
}
pub fn http(url: &str) -> Result<reqwest::Url> {
    let u = reqwest::Url::parse(url)?;
    ensure!(
        matches!(u.scheme(), "http" | "https")
            && u.host().is_some()
            && u.username().is_empty()
            && u.password().is_none(),
        "Only http(s) URLs can be opened externally"
    );
    Ok(u)
}
pub fn execute(w: &WebviewWindow, home: &Path, name: &str, p: &Value) -> Result<Value> {
    match name {
        "open-external" => w
            .opener()
            .open_url(http(s(&p["url"]))?.as_str(), None::<&str>)?,
        "open-path" => {
            let path = absolute(Path::new(s(&p["path"])))?;
            ensure!(path.exists(), "Invalid local path");
            w.opener().open_path(path.to_string_lossy(), None::<&str>)?
        }
        "open-in-ide" => {
            let c = config(home, "get", p)?;
            let m = &c["repoMappings"][key(p)?];
            ensure!(!m.is_null(), "IDE_MAPPING_REQUIRED");
            let (file, line, col) = target(s(&m["localPath"]), p)?;
            let ide = &c["ide"];
            let editor = s(&ide["editor"]);
            if editor == "vscode" {
                let url =
                    reqwest::Url::from_file_path(file).map_err(|_| anyhow!("IDE_PATH_INVALID"))?;
                w.opener().open_url(
                    format!("vscode://file{}:{line}:{col}", url.path()),
                    None::<&str>,
                )?
            } else {
                let default = if cfg!(windows) {
                    format!("{editor}64.exe")
                } else {
                    editor.to_owned()
                };
                let exe = [
                    s(&ide["executable"]),
                    s(&ide["launchers"][editor]),
                    &default,
                ]
                .into_iter()
                .map(str::trim)
                .find(|x| !x.is_empty())
                .unwrap();
                ensure!(
                    !exe.contains('\0')
                        && ![".bat", ".cmd"]
                            .iter()
                            .any(|ext| exe.to_lowercase().ends_with(ext)),
                    "IDE_EXECUTABLE_INVALID"
                );
                let mut child = crate::process::program(exe)
                    .arg("--line")
                    .arg(line.to_string())
                    .arg(file)
                    .spawn()
                    .context("IDE_LAUNCH_FAILED")?;
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
            }
        }
        _ => bail!("Unknown system operation"),
    }
    Ok(json!({"ok":true}))
}
pub fn folder(w: &WebviewWindow) -> Value {
    let path = w
        .dialog()
        .file()
        .set_title("Select local repository")
        .blocking_pick_folder()
        .map(|x| x.to_string());
    json!({"canceled":path.is_none(),"path":path})
}
pub fn download(w: &WebviewWindow, name: &str, bytes: &[u8]) -> Result<Value> {
    let filename = regex::Regex::new(r#"[\\/:*?"<>|\x00-\x1f]+"#)?
        .replace_all(name, "_")
        .chars()
        .take(200)
        .collect::<String>();
    let mut dialog = w
        .dialog()
        .file()
        .set_title("保存文件")
        .set_directory(w.path().download_dir()?)
        .set_file_name(&filename);
    dialog = match Path::new(&filename)
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase()
        .as_str()
    {
        "diagram" => dialog.add_filter("Tolfane 绘图", &["diagram"]),
        "svg" => dialog.add_filter("SVG 矢量图", &["svg"]),
        "png" => dialog.add_filter("PNG 图片", &["png"]),
        "zip" => dialog.add_filter("ZIP 压缩包", &["zip"]),
        "md" | "markdown" => dialog.add_filter("Markdown", &["md", "markdown"]),
        ext if !ext.is_empty() && ext.chars().all(|c| c.is_ascii_alphanumeric()) => {
            dialog.add_filter(format!("{} 文件", ext.to_ascii_uppercase()), &[ext])
        }
        _ => dialog,
    };
    dialog = dialog.add_filter("所有文件", &["*"]);
    let Some(file) = dialog.blocking_save_file() else {
        return Ok(json!({"saved":false,"canceled":true,"savedPath":null}));
    };
    let file = file.into_path()?;
    atomic(&file, bytes)?;
    Ok(json!({"saved":true,"canceled":false,"savedPath":file}))
}

#[cfg(test)]
#[test]
fn ide_paths_and_positions() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = &temp.path().to_string_lossy();
    atomic(temp.path().join("code a.java"), "class A{}")?;
    let (path, line, column) = target(root, &json!({"path":"code a.java","line":9}))?;
    assert!(path.is_file());
    assert_eq!((line, column), (9, 1));
    for repo in ["第一 仓", "第二 仓"] {
        let dir = temp.path().join(repo);
        fs::create_dir(&dir)?;
        atomic(dir.join("同名 A.java"), repo)?;
    }
    let (path, line, column) = target(
        &temp.path().join("第二 仓").to_string_lossy(),
        &json!({"path":"同名 A.java","line":11,"column":7}),
    )?;
    assert_eq!(fs::read_to_string(path)?, "第二 仓");
    assert_eq!((line, column), (11, 7));
    for v in [
        json!({"path":"../other"}),
        json!({"path":".git/config"}),
        json!({"path":"code a.java","line":0}),
        json!({"path":"code a.java","column":1.5}),
        json!({"path":"missing"}),
    ] {
        assert!(target(root, &v).is_err())
    }
    Ok(())
}
