use crate::common::*;
use crate::workspace_windows::{is_workspace, request};
use std::{
    collections::{BTreeMap, HashSet},
    sync::mpsc,
    thread,
};
use tauri::{AppHandle, Manager};
const HOME: &str = "/workspaces";
fn route(v: &Value) -> bool {
    let path = s(v);
    path.encode_utf16().count() <= 4096
        && !path.chars().any(|c| c.is_ascii_control() || c == '\\')
        && path.strip_prefix('/').is_some_and(|v| {
            matches!(
                v.split(['/', '?', '#']).next(),
                Some("workspaces" | "config" | "ops" | "knowledge" | "settings" | "provisioning")
            )
        })
}
fn point(v: &Value) -> bool {
    ["x", "y"]
        .iter()
        .all(|k| v[k].as_f64().is_some_and(|x| x.abs() <= 100000.))
}
fn rect(v: &Value) -> bool {
    point(v)
        && ["width", "height"]
            .iter()
            .all(|k| v[k].as_f64().is_some_and(|x| x > 0. && x <= 32768.))
}
fn tab(path: &str) -> Value {
    json!({"id":id(),"path":path})
}
fn single(label: &str, tab: &Value) -> Value {
    json!({"id":label,"tabs":[tab],"activeTabId":tab["id"]})
}
fn restore(raw: &Value) -> Option<Value> {
    let label = raw["id"].as_str()?;
    if !is_workspace(label) {
        return None;
    }
    let mut seen = HashSet::new();
    let tabs: Vec<_> = arr(&raw["tabs"])
        .iter()
        .filter_map(|t| {
            let id = t["id"].as_str()?;
            if uuid::Uuid::parse_str(id).is_err() || !route(&t["path"]) || !seen.insert(id) {
                return None;
            }
            let mut tab = json!({"id":id,"path":t["path"]});
            if let Some(title) = t["title"].as_str() {
                tab["title"] = json!(title.chars().take(160).collect::<String>())
            }
            Some(tab)
        })
        .take(40)
        .collect();
    let active = tabs
        .iter()
        .find(|t| t["id"] == raw["activeTabId"])
        .or_else(|| tabs.first())?;
    let mut w = json!({"id":label,"tabs":tabs,"activeTabId":active["id"]});
    if rect(&raw["placement"]) {
        w["placement"] = raw["placement"].clone()
    }
    Some(w)
}
fn remove(w: &mut Value, i: usize) {
    let main = w["id"] == "main";
    let active = w["activeTabId"] == w["tabs"][i]["id"];
    let tabs = w["tabs"].as_array_mut().unwrap();
    tabs.remove(i);
    if main && tabs.is_empty() {
        tabs.push(tab(HOME))
    }
    if active {
        w["activeTabId"] = tabs
            .get(i)
            .or_else(|| tabs.last())
            .map(|v| v["id"].clone())
            .unwrap_or_default()
    }
}
#[derive(Default)]
struct Layout {
    scope: String,
    windows: BTreeMap<String, Value>,
    strips: BTreeMap<String, Value>,
    hint: Value,
    revision: u64,
    dirty: bool,
}
trait Driver {
    fn act(&self, p: Value) -> Result<Value>;
    fn send(&self, id: &str, event: &str, p: Value);
}
impl Driver for AppHandle {
    fn act(&self, p: Value) -> Result<Value> {
        request(self, &p).map_err(anyhow::Error::msg)
    }
    fn send(&self, id: &str, event: &str, p: Value) {
        if let Some(w) = self.get_webview_window(id) {
            emit(&w, event, p)
        }
    }
}
impl Layout {
    fn path(&self, home: &Path) -> PathBuf {
        home.join("workspace-layouts")
            .join(format!("{}.json", sha(&self.scope)))
    }
    fn flush(&mut self, home: &Path) -> Result<()> {
        if self.dirty && !self.scope.is_empty() && !self.windows.is_empty() {
            save(
                self.path(home),
                &json!({"version":1,"windows":self.windows.values().collect::<Vec<_>>()}),
            )?
        }
        self.dirty = false;
        Ok(())
    }
    fn view(&self, id: &str) -> Value {
        self.windows.get(id).map_or(Value::Null,|w|json!({"id":id,"scope":self.scope,"revision":self.revision,"tabs":w["tabs"],"activeTabId":w["activeTabId"]}))
    }
    fn connect(&mut self, d: &impl Driver, home: &Path, label: &str, p: &Value) -> Result<Value> {
        let scope = s(&p["scope"]);
        let scope = if scope.len() <= 2048 { scope } else { "" };
        if self.scope == scope {
            return Ok(self.view(label));
        }
        if label != "main" {
            return Ok(Value::Null);
        }
        self.flush(home)?;
        for k in self.windows.keys().filter(|k| *k != "main") {
            let _ = d.act(json!({"action":"destroy","id":k}));
        }
        self.windows.clear();
        self.hint = Value::Null;
        self.strips.clear();
        self.scope = scope.into();
        if scope.is_empty() {
            return Ok(Value::Null);
        }
        let saved = read(self.path(home)).unwrap_or_default();
        let main = single(
            "main",
            &tab(if route(&p["path"]) {
                s(&p["path"])
            } else {
                HOME
            }),
        );
        self.windows.insert("main".into(), main);
        if saved["version"] == 1 {
            for w in arr(&saved["windows"]).iter().take(12).filter_map(restore) {
                self.windows.insert(s(&w["id"]).into(), w);
            }
        }
        for (k, w) in self.windows.clone() {
            if k == "main" {
                if rect(&w["placement"]) {
                    let _ = d.act(json!({"action":"restore","id":k,"placement":w["placement"]}));
                }
            } else if d
                .act(json!({"action":"create","id":k,"placement":w["placement"]}))
                .is_err()
            {
                self.windows.remove(&k);
                let tabs = self.windows.get_mut("main").unwrap()["tabs"]
                    .as_array_mut()
                    .unwrap();
                tabs.extend(arr(&w["tabs"]).iter().take(40 - tabs.len()).cloned());
            }
        }
        self.revision += 1;
        self.dirty = true;
        Ok(self.view(label))
    }
    fn command(&mut self, d: &impl Driver, home: &Path, label: &str, p: &Value) -> Result<Value> {
        if p["type"] == "connect" {
            return self.connect(d, home, label, p);
        }
        let Some(mut w) = self.windows.get(label).cloned() else {
            return Ok(Value::Null);
        };
        let mut receive = None;
        if p["type"] == "open" {
            ensure!(
                route(&p["path"]) && arr(&w["tabs"]).len() < 40,
                "Cannot open tab"
            );
            let t = tab(s(&p["path"]));
            w["activeTabId"] = t["id"].clone();
            w["tabs"].as_array_mut().unwrap().push(t);
        } else {
            let Some(i) = arr(&w["tabs"]).iter().position(|t| t["id"] == p["tabId"]) else {
                return Ok(self.view(label));
            };
            let t = &mut w["tabs"][i];
            match s(&p["type"]) {
                "select" => w["activeTabId"] = p["tabId"].clone(),
                "close" => remove(&mut w, i),
                "navigate" if route(&p["path"]) && p["path"] != t["path"] => {
                    t["path"] = p["path"].clone();
                    t.as_object_mut().unwrap().remove("title");
                }
                "title" if t["path"] == p["path"] && !s(&p["title"]).trim().is_empty() => {
                    t["title"] = json!(s(&p["title"]).trim().chars().take(160).collect::<String>())
                }
                "move" => {
                    let dest = &p["destination"];
                    let moving = t.clone();
                    if let Some(target) = dest["windowId"].as_str() {
                        let same = target == label;
                        if same && moving["id"] == dest["beforeTabId"] {
                            return Ok(self.view(label));
                        }
                        let to = if same {
                            w["tabs"].as_array_mut().unwrap().remove(i);
                            &mut w
                        } else {
                            receive = Some(target);
                            self.windows
                                .get_mut(target)
                                .context("The destination window has closed")?
                        };
                        let tabs = to["tabs"].as_array_mut().unwrap();
                        ensure!(tabs.len() < 40, "The destination window is full");
                        let j = tabs
                            .iter()
                            .position(|x| x["id"] == dest["beforeTabId"])
                            .unwrap_or(tabs.len());
                        tabs.insert(j, moving);
                        if !same {
                            remove(&mut w, i)
                        }
                    } else {
                        ensure!(
                            self.windows.len() < 12,
                            "There are too many workspace windows"
                        );
                        ensure!(
                            dest["position"].is_null() || point(&dest["position"]),
                            "Invalid window position"
                        );
                        let key = format!("workspace-{}", id());
                        d.act(json!({"action":"create","id":key,"position":dest["position"]}))?;
                        self.windows.insert(key.clone(), single(&key, &moving));
                        remove(&mut w, i);
                    }
                }
                _ => return Ok(self.view(label)),
            }
        }
        self.revision += 1;
        self.dirty = true;
        if arr(&w["tabs"]).is_empty() {
            self.windows.remove(label);
            self.strips.remove(label);
            d.act(json!({"action":"destroy","id":label}))?;
        } else {
            self.windows.insert(label.into(), w);
            d.send(
                label,
                "workspace-window:update",
                json!({"state":self.view(label)}),
            )
        }
        if let Some(target) = receive {
            d.send(
                target,
                "workspace-window:update",
                json!({"state":self.view(target),"receivedTabId":p["tabId"]}),
            );
            d.act(json!({"action":"focus","id":target}))?;
        }
        Ok(self.view(label))
    }
    fn hint(&mut self, d: &impl Driver, source: &str, dest: &Value) {
        let next = if dest["windowId"].is_string() {
            json!({"source":source,"windowId":dest["windowId"],"beforeTabId":dest["beforeTabId"]})
        } else {
            Value::Null
        };
        if self.hint == next {
            return;
        }
        if let Some(prev) = self.hint["windowId"].as_str() {
            if next["windowId"] != prev {
                d.send(prev, "workspace-window:drop-hint", Value::Null)
            }
        }
        if let Some(target) = next["windowId"].as_str() {
            d.send(
                target,
                "workspace-window:drop-hint",
                json!({"beforeTabId":next["beforeTabId"]}),
            )
        }
        self.hint = next
    }
    fn drag(&mut self, d: &impl Driver, source: &str, p: &Value) -> Result<Value> {
        if p["phase"] == "cancel"
            || !self
                .windows
                .get(source)
                .is_some_and(|v| arr(&v["tabs"]).iter().any(|t| t["id"] == p["tabId"]))
        {
            if self.hint["source"] == source {
                self.hint(d, source, &Value::Null)
            }
            return Ok(Value::Null);
        }
        let pt = d.act(json!({"action":"pointer"}))?;
        let key = s(&pt["windowId"]);
        let mut dest = Value::Null;
        if let Some(strip) = self.strips.get(key) {
            let num = |v: &Value| v.as_f64().unwrap_or_default();
            let x = num(&pt["local"]["x"]);
            let y = num(&pt["local"]["y"]);
            let bottom = num(&strip["y"]) + num(&strip["height"]);
            if x >= num(&strip["x"])
                && x < num(&strip["x"]) + num(&strip["width"])
                && y >= num(&strip["y"])
                && y < bottom
            {
                if self
                    .windows
                    .get(key)
                    .is_some_and(|v| key == source || arr(&v["tabs"]).len() < 40)
                {
                    let before = arr(&strip["tabs"])
                        .iter()
                        .find(|t| t["id"] != p["tabId"] && x < num(&t["midpoint"]));
                    dest = json!({"windowId":key});
                    if let Some(t) = before {
                        dest["beforeTabId"] = t["id"].clone()
                    }
                }
            } else if key == source && y > bottom + 36. && self.windows.len() < 12 {
                dest = json!({"position":pt["screen"]})
            }
        } else if key.is_empty() && self.windows.len() < 12 {
            dest = json!({"position":pt["screen"]})
        }
        self.hint(
            d,
            source,
            if p["phase"] == "preview" {
                &dest
            } else {
                &Value::Null
            },
        );
        Ok(dest)
    }
    fn handle(
        &mut self,
        d: &impl Driver,
        home: &Path,
        label: &str,
        name: &str,
        p: Value,
    ) -> Result<Value> {
        match name {
            "command" => return self.command(d, home, label, &p),
            "drag" => return self.drag(d, label, &p),
            "geometry" => {
                if let Some(w) = self.windows.get_mut(label) {
                    if rect(&p) {
                        w["placement"] = p;
                        self.dirty = true
                    }
                }
            }
            "closed" | "strip" if p.is_null() => {
                if name == "closed" {
                    self.windows.remove(label);
                    self.dirty = true
                }
                self.strips.remove(label);
                if self.hint["source"] == label || self.hint["windowId"] == label {
                    self.hint(d, label, &Value::Null)
                }
            }
            "strip" if rect(&p) && p["tabs"].is_array() && arr(&p["tabs"]).len() <= 40 => {
                self.strips.insert(label.into(), p);
            }
            _ => bail!("Invalid workspace request"),
        };
        Ok(Value::Null)
    }
}
// Serialize mutations away from the UI thread. Window callbacks never wait for an acknowledgement.
type Message = (String, String, Value, Option<mpsc::Sender<Result<Value>>>);
pub struct Windows(mpsc::Sender<Message>, Mutex<Option<thread::JoinHandle<()>>>);
impl Windows {
    pub fn start(app: AppHandle, home: PathBuf) -> Self {
        let (tx, rx) = mpsc::channel::<Message>();
        let worker = thread::spawn(move || {
            let mut state = Layout::default();
            loop {
                match rx.recv_timeout(Duration::from_millis(200)) {
                    Ok((label, name, p, tx)) => {
                        if name == "quit" {
                            break;
                        }
                        let r = state.handle(&app, &home, &label, &name, p);
                        if let Some(tx) = tx {
                            let _ = tx.send(r);
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        let _ = state.flush(&home);
                    }
                    Err(_) => break,
                }
            }
            let _ = state.flush(&home);
        });
        Self(tx, Mutex::new(Some(worker)))
    }
    pub fn event(&self, label: &str, name: &str, p: Value) {
        let _ = self.0.send((label.into(), name.into(), p, None));
    }
    pub fn command(&self, label: &str, name: &str, p: Value) -> Result<Value> {
        let (tx, rx) = mpsc::channel();
        self.0
            .send((label.into(), name.into(), p, Some(tx)))
            .map_err(|_| anyhow!("Window closed"))?;
        rx.recv()?
    }
    pub fn close(&self) {
        self.event("", "quit", Value::Null);
        if let Some(h) = self.1.lock().take() {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Mock(bool);
    impl Driver for Mock {
        fn act(&self, p: Value) -> Result<Value> {
            ensure!(!self.0 || p["action"] != "create", "window unavailable");
            Ok(Value::Null)
        }
        fn send(&self, _: &str, _: &str, _: Value) {}
    }
    #[test]
    fn reject_web_links_and_invalid_placements() {
        for path in [
            "//example.org",
            "/login",
            "javascript:x",
            "/workspaces\\a",
            "/workspaces\n",
            "/workspaces2",
        ] {
            assert!(!route(&json!(path)))
        }
        assert!(!rect(&json!({"width":-1,"height":800,"x":0,"y":0})));
        assert!(restore(&single("diagram", &tab(HOME))).is_none());
        assert!(restore(&single("task-float-1", &tab(HOME))).is_none());
    }
    #[test]
    fn tear_off_reorder_restore_merge_and_isolate_scope() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let connect = json!({"type":"connect","scope":"user","path":"/workspaces"});
        let mut l = Layout::default();
        let first = l.command(&Mock(false), root, "main", &connect)?["activeTabId"].clone();
        let tab = l.command(
            &Mock(false),
            root,
            "main",
            &json!({"type":"open","path":"/settings"}),
        )?["activeTabId"]
            .clone();
        let state=l.command(&Mock(false),root,"main",&json!({"type":"move","tabId":tab,"destination":{"windowId":"main","beforeTabId":first}}))?;
        assert_eq!(state["tabs"][0]["id"], tab);
        let move_tab =
            json!({"type":"move","tabId":tab,"destination":{"position":{"x":350,"y":20}}});
        assert!(l.command(&Mock(true), root, "main", &move_tab).is_err());
        assert_eq!(arr(&l.view("main")["tabs"]).len(), 2);
        l.command(&Mock(false), root, "main", &move_tab)?;
        assert_eq!(l.windows.len(), 2);
        let other = l.windows.keys().find(|k| *k != "main").unwrap().clone();
        l.flush(root)?;
        let mut restored = Layout::default();
        restored.command(&Mock(false), root, "main", &connect)?;
        assert_eq!(restored.view(&other)["activeTabId"], tab);
        restored.command(
            &Mock(false),
            root,
            &other,
            &json!({"type":"move","tabId":tab,"destination":{"windowId":"main"}}),
        )?;
        assert_eq!(restored.windows.len(), 1);
        assert_eq!(arr(&restored.view("main")["tabs"]).len(), 2);
        let mut fallback = Layout::default();
        let v = fallback.command(&Mock(true), root, "main", &connect)?;
        assert_eq!(arr(&v["tabs"]).len(), 2);
        let changed = fallback.command(
            &Mock(false),
            root,
            "main",
            &json!({"type":"connect","scope":"another"}),
        )?;
        assert_eq!(arr(&changed["tabs"]).len(), 1);
        Ok(())
    }
}
