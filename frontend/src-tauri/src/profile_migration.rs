use crate::common::*;

const LAST_DESKTOP: &str = "com.sddnative.desktop.tauri";
const SOURCES: [&str; 4] = [
    LAST_DESKTOP,
    "Tolfane",
    "com.sddnative.desktop",
    "TraceForge",
];

// WebView2 owns a collection of interdependent files. Transfer the unopened
// profile as one directory and never mix a new profile with an existing one.
#[cfg(windows)]
pub fn webview(home: &Path) -> Result<()> {
    let parent = home.parent().context("Invalid WebView data path")?;
    let dest = child(home, "EBWebView")?;
    if dest.try_exists()? {
        return Ok(());
    }
    let src = child(&child(parent, LAST_DESKTOP)?, "EBWebView")?;
    if src.is_dir() {
        fs::create_dir_all(home)?;
        fs::rename(src, dest).context("请先退出旧版客户端，再迁移 WebView 数据")?;
    }
    Ok(())
}

fn pinned(home: &Path) -> Result<Option<String>> {
    let marker = child(home, ".native-layout-v1")?;
    if !marker.try_exists()? {
        return Ok(None);
    }
    let prior = fs::read_to_string(marker)?;
    ensure!(
        prior.is_empty() || SOURCES.contains(&prior.as_str()),
        "Invalid desktop resource location"
    );
    Ok(Some(prior))
}

fn owns_resources(home: &Path) -> Result<bool> {
    Ok(child(home, "local-resources")?.is_dir()
        || child(home, "collaboration-client.json")?.is_file())
}

// Worktrees and checkout journals persist absolute paths. Keep their resource
// root stable, including when the previous desktop already migrated once.
pub fn migrate(home: &Path) -> Result<PathBuf> {
    let home = absolute(home)?;
    fs::create_dir_all(&home)?;
    let parent = home.parent().context("Invalid config path")?;
    let resolve = |name: &str| {
        if name.is_empty() {
            Ok(home.clone())
        } else {
            child(parent, name)
        }
    };
    if let Some(prior) = pinned(&home)? {
        return resolve(&prior);
    }
    let mut source = owns_resources(&home)?.then(String::new);
    for dir in SOURCES {
        let old = parent.join(dir);
        if old == home || !old.is_dir() {
            continue;
        }
        let old = absolute(&old)?;
        if source.is_none() {
            if let Some(name) = pinned(&old)?.filter(|x| !x.is_empty()) {
                let root = resolve(&name)?;
                ensure!(
                    root.is_dir(),
                    "Original desktop resource directory is missing"
                );
                source = Some(name);
            } else if owns_resources(&old)? {
                source = Some(dir.into());
            }
        }
        for name in ["config.json", "workspace-layouts", "diagram-shortcut"] {
            let src = child(&old, name)?;
            let dest = child(&home, name)?;
            if !src.exists() || dest.exists() {
                continue;
            }
            if src.is_file() {
                if name == "config.json" {
                    read(&src)?;
                }
                atomic(dest, fs::read(src)?)?;
            } else if name == "workspace-layouts" {
                let stage = tempfile::tempdir_in(&home)?;
                for file in walk(&src)? {
                    if file.ends_with(".json") {
                        atomic(child(stage.path(), &file)?, fs::read(child(&src, &file)?)?)?
                    }
                }
                fs::rename(stage.path(), dest)?;
            }
        }
    }
    let name = source.unwrap_or_default();
    let root = resolve(&name)?;
    atomic(child(&home, ".native-layout-v1")?, name)?;
    Ok(root)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newest_config_wins_and_original_checkout_identity_stays_pinned() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let prev = tmp.path().join(LAST_DESKTOP);
        let current = tmp.path().join("current");
        let origin = tmp.path().join("com.sddnative.desktop");
        save(origin.join("local-resources/id.json"), &json!("machine"))?;
        save(
            tmp.path().join("Tolfane/config.json"),
            &json!({"language":"en"}),
        )?;
        save(prev.join("config.json"), &json!({"language":"zh"}))?;
        save(
            prev.join("workspace-layouts/main.json"),
            &json!({"tabs":["a"]}),
        )?;
        atomic(prev.join(".native-layout-v1"), "com.sddnative.desktop")?;
        assert_eq!(migrate(&current)?, origin);
        assert_eq!(read(current.join("config.json"))?["language"], "zh");
        assert_eq!(
            read(current.join("workspace-layouts/main.json"))?["tabs"][0],
            "a"
        );
        atomic(prev.join(".native-layout-v1"), "../outside")?;
        assert_eq!(migrate(&current)?, origin);
        assert!(migrate(&tmp.path().join("other")).is_err());
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn existing_webview_data_is_never_replaced() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let src = tmp
            .path()
            .join(LAST_DESKTOP)
            .join("EBWebView/Default/Preferences");
        let dest = tmp.path().join("current");
        atomic(&src, "original")?;
        webview(&dest)?;
        atomic(&src, "other")?;
        webview(&dest)?;
        assert_eq!(
            fs::read_to_string(dest.join("EBWebView/Default/Preferences"))?,
            "original"
        );
        Ok(())
    }
}
