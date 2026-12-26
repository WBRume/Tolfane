#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

struct Profile {
    home: std::path::PathBuf,
    resources: std::path::PathBuf,
}
mod collaboration;
mod common;
mod diagram;
mod git;
#[cfg(windows)]
mod layout;
mod network;
mod process;
mod profile_migration;
mod resources;
mod speech;
mod system;
mod task_floats;
#[cfg(windows)]
mod workspace_windows;
use serde_json::{json, Value};
use tauri::Manager;
use tauri_plugin_opener::OpenerExt;
type Reply = Result<Value, String>;

#[tauri::command]
fn desktop_platform() -> &'static str {
    match std::env::consts::OS {
        "windows" => "win32",
        "macos" => "darwin",
        platform => platform,
    }
}

#[tauri::command]
async fn desktop_invoke(window: tauri::WebviewWindow, channel: String, payload: Value) -> Reply {
    let label = window.label();
    #[cfg(windows)]
    let allowed_window = workspace_windows::is_workspace(label);
    #[cfg(not(windows))]
    let allowed_window = label == "main";
    if !allowed_window {
        return Err("Desktop command is not allowed".into());
    }
    if label != "main" && channel.starts_with("task-float:") {
        return Err("The task float command requires the main window".into());
    }
    match channel.as_str() {
        channel if channel.starts_with("diagram:") => {
            return diagram::command(window.app_handle(), channel, &payload).await;
        }
        "task-float:prepare" => return task_floats::prepare(window.app_handle(), &payload).await,
        "task-float:place" => return task_floats::place(&window, payload).await,
        "task-float:close" => return task_floats::close(window.app_handle(), &payload),
        "attention:set" => {
            set_attention(&window, &payload)?;
            return Ok(json!({ "ok": true }));
        }
        #[cfg(windows)]
        "workspace-window:control" => return workspace_windows::control(&window, &payload),
        #[cfg(windows)]
        "workspace-window:move" => return workspace_windows::move_window(&window, &payload),
        #[cfg(windows)]
        "workspace-window:ready" => return workspace_windows::ready(&window),
        _ => {}
    }

    tauri::async_runtime::spawn_blocking(move || {
        dispatch(window, &channel, &payload).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}
fn dispatch(w: tauri::WebviewWindow, channel: &str, p: &Value) -> anyhow::Result<Value> {
    let profile = w.state::<Profile>();
    let home = &profile.home;
    let (domain, name) = channel
        .split_once(':')
        .ok_or_else(|| anyhow::anyhow!("Unknown command"))?;
    #[cfg(windows)]
    if domain == "workspace-window" && matches!(name, "command" | "strip" | "drag") {
        return w
            .state::<layout::Windows>()
            .command(w.label(), name, p.clone());
    }
    if channel == "git:select-directory" {
        return Ok(system::folder(&w));
    }
    let _work = process::Work::start()?;
    match domain {
        "git" => git::execute(&profile.resources, name, p),
        "process" => process::execute(w, name, p),
        "config" => system::config(home, name, p),
        "system" => system::execute(&w, home, name, p),
        "oauth" if name == "start" => network::oauth(&w, home, p),
        "webhooks" if name == "send" => Ok(network::webhook(p)),
        "speech" => speech::execute(dunce::simplified(&w.path().resource_dir()?), name, p),
        "resources" => w
            .state::<resources::Services>()
            .execute(&profile.resources, name, p),
        "collaboration" if name == "execute" => {
            w.state::<resources::Services>()
                .collaborate(w.app_handle(), &profile.resources, p)
        }
        _ => anyhow::bail!("Unknown desktop command"),
    }
}
#[tauri::command]
async fn desktop_save(window: tauri::WebviewWindow, request: tauri::ipc::Request<'_>) -> Reply {
    let label = window.label();
    #[cfg(windows)]
    let allowed = workspace_windows::is_workspace(label);
    #[cfg(not(windows))]
    let allowed = label == "main";
    if !(allowed || label == diagram::WINDOW) {
        return Err("Desktop command is not allowed".into());
    }
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else {
        return Err("invalid-data".into());
    };
    let name = request
        .headers()
        .get("x-save-name")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("download.bin");
    let name = percent_encoding::percent_decode_str(name)
        .decode_utf8_lossy()
        .into_owned();
    let bytes = bytes.clone();
    tauri::async_runtime::spawn_blocking(move || {
        Ok(system::download(&window, &name, &bytes).unwrap_or_else(
            |e| json!({"saved":false,"canceled":false,"savedPath":null,"error":e.to_string()}),
        ))
    })
    .await
    .map_err(|e| e.to_string())?
}
fn set_attention(window: &tauri::WebviewWindow, payload: &Value) -> Result<(), String> {
    let background = !window.is_focused().map_err(|e| e.to_string())?
        || window.is_minimized().map_err(|e| e.to_string())?;
    let flash = background && payload["flash"].as_bool().unwrap_or(false);
    window
        .request_user_attention(if flash {
            Some(tauri::UserAttentionType::Critical)
        } else {
            None
        })
        .map_err(|e| e.to_string())?;
    let count = if background {
        payload["hitlCount"].as_i64().unwrap_or(0).clamp(0, 99)
    } else {
        0
    };
    #[cfg(target_os = "windows")]
    window
        .set_overlay_icon(if count > 0 {
            Some(attention_dot())
        } else {
            None
        })
        .map_err(|e| e.to_string())?;
    #[cfg(target_os = "macos")]
    window
        .set_badge_label(if count > 0 {
            Some("●".to_owned())
        } else {
            None
        })
        .map_err(|e| e.to_string())?;
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let _ = count;
    Ok(())
}

#[cfg(target_os = "windows")]
fn attention_dot() -> tauri::image::Image<'static> {
    let mut rgba = Vec::with_capacity(16 * 16 * 4);
    for y in 0..16_i32 {
        for x in 0..16_i32 {
            let distance = (2 * x - 15).pow(2) + (2 * y - 15).pow(2);
            rgba.extend_from_slice(if distance <= 121 {
                &[245, 158, 11, 255]
            } else if distance <= 185 {
                &[255, 255, 255, 255]
            } else {
                &[0, 0, 0, 0]
            });
        }
    }
    tauri::image::Image::new_owned(rgba, 16, 16)
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_http::init())
        .manage(resources::Services::default())
        .manage(diagram::Diagram::default())
        .manage(task_floats::DetachedFloats::default())
        .invoke_handler(tauri::generate_handler![
            desktop_platform,
            desktop_invoke,
            desktop_save,
            task_floats::task_float_finish,
            task_floats::task_float_drag
        ])
        .on_window_event(|window, event| {
            #[cfg(windows)]
            workspace_windows::on_event(window, event);
            if matches!(event, tauri::WindowEvent::Destroyed) {
                task_floats::on_destroyed(window);
            }
            if matches!(event, tauri::WindowEvent::CloseRequested { .. }) {
                task_floats::on_close_requested(window);
            }
            let attention_window = window.label() == "main";
            #[cfg(windows)]
            let attention_window =
                attention_window || workspace_windows::is_secondary(window.label());
            if attention_window && matches!(event, tauri::WindowEvent::Focused(true)) {
                let _ = window.request_user_attention(None);
                #[cfg(target_os = "windows")]
                let _ = window.set_overlay_icon(None);
                #[cfg(target_os = "macos")]
                let _ = window.set_badge_label(None);
            }
        })
        .setup(|app| {
            let (home, resources) = match std::env::var_os("TOLFANE_DESKTOP_PROFILE") {
                Some(dir) => {
                    let home = common::absolute(std::path::Path::new(&dir))?;
                    std::fs::create_dir_all(&home)?;
                    (home.clone(), home)
                }
                None => {
                    let home = dunce::simplified(&app.path().app_config_dir()?).to_owned();
                    let resources = profile_migration::migrate(&home)?;
                    #[cfg(windows)]
                    if std::env::var_os("WEBVIEW2_USER_DATA_FOLDER").is_none() {
                        profile_migration::webview(dunce::simplified(
                            &app.path().app_local_data_dir()?,
                        ))?;
                    }
                    (home, resources)
                }
            };
            app.manage(Profile {
                home: home.clone(),
                resources,
            });
            #[cfg(windows)]
            app.manage(layout::Windows::start(app.handle().clone(), home));
            diagram::initialize(app.handle());
            let opener = app.handle().clone();
            let builder = tauri::WebviewWindowBuilder::from_config(
                app.handle(),
                &app.config().app.windows[0],
            )?;
            #[cfg(windows)]
            let builder = builder
                .decorations(false)
                .visible(false)
                .min_inner_size(720.0, 520.0)
                .on_document_title_changed(workspace_windows::update_title);
            builder
                .on_new_window(move |url, _| {
                    if matches!(url.scheme(), "http" | "https") {
                        let _ = opener.opener().open_url(url.as_str(), None::<&str>);
                    }
                    tauri::webview::NewWindowResponse::Deny
                })
                .on_navigation(task_floats::local_navigation)
                .on_page_load(|window, payload| {
                    if matches!(payload.event(), tauri::webview::PageLoadEvent::Started) {
                        task_floats::close_all(window.app_handle());
                    }
                })
                .build()?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("Failed to build Tolfane desktop")
        .run(|app, event| {
            if let tauri::RunEvent::Exit = event {
                process::shutdown();
                app.state::<resources::Services>().close();
                #[cfg(windows)]
                app.state::<layout::Windows>().close();
            }
        });
}

#[cfg(test)]
#[test]
fn python_collaboration_contract() -> anyhow::Result<()> {
    use common::*;
    let temp = tempfile::tempdir()?;
    let request = std::env::var_os("TOLFANE_CONTRACT_DIR").map(PathBuf::from);
    let root = request.as_deref().unwrap_or(temp.path());
    let home = root.join("desktop-state");
    resources::configure(&home, "collaboration")?;
    let mut runtime = collaboration::Collaboration::new(&home, None)?;
    if request.is_some() {
        let result = runtime.execute(&read(root.join("command.json"))?)?;
        save(root.join("response.json"), &result)?;
    } else {
        let first = runtime.execute(&json!({"kind":"describe","payload":{}}))?;
        drop(runtime);
        let mut runtime = collaboration::Collaboration::new(&home, None)?;
        let next = runtime.execute(&json!({"kind":"describe","payload":{}}))?;
        assert_eq!(first["client_id"], next["client_id"]);
        assert_ne!(first["instance_id"], next["instance_id"]);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
