use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

struct Job {
    line: String,
    id: u64,
    done: Sender<Result<Value, String>>,
}

pub struct Bridge {
    jobs: Sender<Job>,
    events: Receiver<Value>,
    next_id: u64,
    pub surface_id: String,
    pub surface_title: String,
    pub pane: u64,
    pub linked: Option<u64>,
    pub permissions: Vec<String>,
    pub theme: HashMap<String, String>,
    pub theme_changed: bool,
}

impl Bridge {
    pub fn connect_from_env() -> Result<Option<Bridge>, String> {
        let Some(pipe) = std::env::var_os("TKING_BRIDGE") else {
            return Ok(None);
        };
        let token = std::env::var("TKING_BRIDGE_TOKEN").unwrap_or_default();
        let pipe = pipe.to_string_lossy().into_owned();
        let mut bridge = Bridge::connect(&pipe, &token)?;
        bridge.hello()?;
        bridge
            .request(
                "events.subscribe",
                json!({"events": ["command_finished", "focus_changed", "pane_closed", "theme_changed"]}),
            )
            .ok();
        Ok(Some(bridge))
    }

    fn connect(pipe: &str, token: &str) -> Result<Bridge, String> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(pipe)
            .map_err(|err| format!("cannot open bridge {pipe}: {err}"))?;
        let (jobs_tx, jobs) = channel::<Job>();
        let (events_tx, events) = channel();
        thread::spawn(move || io_loop(file, jobs, events_tx));
        let _ = token;
        Ok(Bridge {
            jobs: jobs_tx,
            events,
            next_id: 0,
            surface_id: String::new(),
            surface_title: String::new(),
            pane: 0,
            linked: None,
            permissions: Vec::new(),
            theme: HashMap::new(),
            theme_changed: false,
        })
    }

    fn hello(&mut self) -> Result<(), String> {
        let token = std::env::var("TKING_BRIDGE_TOKEN").unwrap_or_default();
        let result = self.request("hello", json!({"token": token, "api": 2}))?;
        self.surface_id = result["surface"]["id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        self.surface_title = result["surface"]["title"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        self.pane = result["pane"].as_u64().unwrap_or(0);
        self.linked = result["linked"].as_u64();
        self.permissions = result["permissions"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        if let Some(theme) = result["theme"].as_object() {
            self.theme = theme
                .iter()
                .filter_map(|(key, value)| value.as_str().map(|v| (key.clone(), v.to_owned())))
                .collect();
        }
        Ok(())
    }

    pub fn has_permission(&self, permission: &str) -> bool {
        self.permissions.iter().any(|item| item == permission)
    }

    pub fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.next_id += 1;
        let id = self.next_id;
        let line = json!({"id": id, "method": method, "params": params}).to_string();
        let (done, reply) = channel();
        self.jobs
            .send(Job { line, id, done })
            .map_err(|_| "bridge closed".to_owned())?;
        let deadline = std::time::Instant::now() + Duration::from_secs(300);
        loop {
            if crate::cancel::poll() {
                return Err("cancelled".to_owned());
            }
            let remaining = deadline
                .checked_duration_since(std::time::Instant::now())
                .unwrap_or(Duration::ZERO);
            match reply.recv_timeout(remaining.min(Duration::from_millis(100))) {
                Ok(outcome) => return outcome,
                Err(RecvTimeoutError::Timeout) => {
                    if std::time::Instant::now() >= deadline {
                        return Err(format!("bridge request {method} timed out"));
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return Err("bridge closed".to_owned()),
            }
        }
    }
    pub fn poll_event(&self) -> Option<Value> {
        self.events.try_recv().ok()
    }

    pub fn wait_event(&self, name: &str, timeout: Duration) -> Option<Value> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let remaining = deadline.checked_duration_since(std::time::Instant::now())?;
            match self
                .events
                .recv_timeout(remaining.min(Duration::from_millis(100)))
            {
                Ok(value) => {
                    if value["event"].as_str() == Some(name) {
                        return Some(value);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return None,
            }
        }
    }

    pub fn context_pane(&mut self) -> Result<Value, String> {
        let mut params = json!({});
        if let Some(linked) = self.linked {
            params["pane"] = json!(linked);
        }
        self.request("context.pane", params)
    }

    pub fn context_pane_on(&mut self, pane: u64) -> Result<Value, String> {
        self.request("context.pane", json!({"pane": pane}))
    }

    /// Resolves the shell pane the agent should read and type into. After a
    /// restored layout the extension pane has no `linked` pane, so tking
    /// falls back to the focused pane, which can be the agent itself; in that
    /// case pick a shell pane from `workspace.list` instead.
    pub fn shell_target(&mut self) -> Option<u64> {
        if let Some(linked) = self.linked {
            return Some(linked);
        }
        let list = self.workspace_list().ok();
        if let Ok(context) = self.context_pane() {
            let pane = context["pane"].as_u64().unwrap_or(0);
            let other = pane != 0 && (self.pane == 0 || pane != self.pane);
            let shell = list.as_ref().is_none_or(|list| is_shell_pane(list, pane));
            if other && shell {
                return Some(pane);
            }
        }
        let list = list?;
        pick_shell_pane(&list, self.pane)
    }

    pub fn pane_run(&mut self, text: &str) -> Result<Value, String> {
        let mut params = json!({"text": text});
        if let Some(linked) = self.linked {
            params["pane"] = json!(linked);
        }
        self.request("pane.run", params)
    }

    pub fn pane_run_on(&mut self, pane: u64, text: &str) -> Result<Value, String> {
        self.request("pane.run", json!({"text": text, "pane": pane}))
    }

    pub fn pane_type(&mut self, text: &str) -> Result<u64, String> {
        if !self.has_permission("terminal.input") {
            return Err("terminal.input permission not granted".to_owned());
        }
        let mut params = json!({"text": text});
        if let Some(linked) = self.linked {
            params["pane"] = json!(linked);
        }
        let result = self.request("pane.type", params)?;
        result["pane"]
            .as_u64()
            .ok_or_else(|| "pane.type returned no pane".to_owned())
    }

    pub fn pane_type_on(&mut self, pane: u64, text: &str) -> Result<u64, String> {
        if !self.has_permission("terminal.input") {
            return Err("terminal.input permission not granted".to_owned());
        }
        let result = self.request("pane.type", json!({"text": text, "pane": pane}))?;
        result["pane"]
            .as_u64()
            .ok_or_else(|| "pane.type returned no pane".to_owned())
    }

    pub fn workspace_list(&mut self) -> Result<Value, String> {
        if !self.has_permission("workspace") {
            return Err("workspace permission not granted".to_owned());
        }
        self.request("workspace.list", json!({}))
    }

    pub fn workspace_open(&mut self, cwd: Option<&str>) -> Result<u64, String> {
        self.workspace_open_with(cwd, false)
    }

    /// Opens a new pane at `cwd`; `fullscreen` asks tking to zoom it.
    pub fn workspace_open_with(
        &mut self,
        cwd: Option<&str>,
        fullscreen: bool,
    ) -> Result<u64, String> {
        if !self.has_permission("workspace") {
            return Err("workspace permission not granted".to_owned());
        }
        let mut params = match cwd {
            Some(cwd) => json!({"cwd": cwd}),
            None => json!({}),
        };
        if fullscreen {
            params["fullscreen"] = json!(true);
        }
        let result = self.request("workspace.open", params)?;
        result["pane"]
            .as_u64()
            .ok_or_else(|| "workspace.open returned no pane".to_owned())
    }

    /// Zooms (`on: true`) or un-zooms (`on: false`) a pane; without `pane`
    /// the calling pane is used.
    pub fn workspace_zoom(&mut self, pane: Option<u64>, on: bool) -> Result<(u64, bool), String> {
        if !self.has_permission("workspace") {
            return Err("workspace permission not granted".to_owned());
        }
        let mut params = json!({"on": on});
        if let Some(pane) = pane {
            params["pane"] = json!(pane);
        }
        let result = self.request("workspace.zoom", params)?;
        match (result["pane"].as_u64(), result["zoomed"].as_bool()) {
            (Some(pane), Some(zoomed)) => Ok((pane, zoomed)),
            _ => Err("workspace.zoom returned no pane".to_owned()),
        }
    }

    /// Requests fullscreen for the agent: zooms the current pane when the
    /// bridge is attached to one, otherwise opens a fullscreen pane in the
    /// targeted shell's directory. Returns `(pane, opened)`.
    pub fn request_fullscreen(&mut self) -> Result<(u64, bool), String> {
        if self.pane != 0 {
            return self
                .workspace_zoom(None, true)
                .map(|(pane, _)| (pane, false));
        }
        let cwd = self.root_dir();
        self.workspace_open_with(cwd.as_deref(), true)
            .map(|pane| (pane, true))
    }

    fn root_dir(&mut self) -> Option<String> {
        let pane = self.shell_target()?;
        let value = self.context_pane_on(pane).ok()?;
        value["cwd"]
            .as_str()
            .filter(|cwd| !cwd.is_empty())
            .map(str::to_owned)
    }

    pub fn workspace_focus(&mut self, pane: u64) -> Result<u64, String> {
        if !self.has_permission("workspace") {
            return Err("workspace permission not granted".to_owned());
        }
        let result = self.request("workspace.focus", json!({"pane": pane}))?;
        result["pane"]
            .as_u64()
            .ok_or_else(|| "workspace.focus returned no pane".to_owned())
    }

    pub fn dialog_confirm(&mut self, title: &str, message: &str) -> Result<bool, String> {
        if !self.has_permission("dialogs") {
            return Err("dialog permission not granted".to_owned());
        }
        let result = self.request(
            "dialog.confirm",
            json!({"title": title, "message": message}),
        )?;
        Ok(result["confirmed"].as_bool().unwrap_or(false))
    }

    pub fn dialog_choose(
        &mut self,
        title: &str,
        message: &str,
        options: &[String],
    ) -> Result<Option<usize>, String> {
        if !self.has_permission("dialogs") {
            return Err("dialog permission not granted".to_owned());
        }
        let result = self.request(
            "dialog.choose",
            json!({"title": title, "message": message, "options": options}),
        )?;
        Ok(choose_index(&result))
    }

    pub fn notify(&mut self, title: &str, body: &str) -> Result<(), String> {
        if !self.has_permission("notify") {
            return Err("notify permission not granted".to_owned());
        }
        self.request("notify", json!({"title": title, "body": body}))?;
        Ok(())
    }
}

fn is_shell_pane(list: &Value, pane: u64) -> bool {
    list["panes"].as_array().is_some_and(|panes| {
        panes
            .iter()
            .any(|item| item["pane"].as_u64() == Some(pane) && item["extension"].is_null())
    })
}

fn pick_shell_pane(list: &Value, own_pane: u64) -> Option<u64> {
    let panes = list["panes"].as_array()?;
    let own_tab = panes
        .iter()
        .find(|pane| pane["pane"].as_u64() == Some(own_pane))
        .and_then(|pane| pane["tab"].as_u64());
    let shell = |pane: &Value| {
        pane["extension"].is_null() && pane["pane"].as_u64().is_some_and(|id| id != own_pane)
    };
    let same_tab = panes
        .iter()
        .find(|pane| shell(pane) && own_tab.is_some() && pane["tab"].as_u64() == own_tab);
    let focused = panes
        .iter()
        .find(|pane| shell(pane) && pane["focused"].as_bool() == Some(true));
    same_tab
        .or(focused)
        .or_else(|| panes.iter().find(|pane| shell(pane)))
        .and_then(|pane| pane["pane"].as_u64())
}

fn choose_index(value: &Value) -> Option<usize> {
    value["index"]
        .as_u64()
        .and_then(|index| usize::try_from(index).ok())
}

#[cfg(test)]
impl Bridge {
    pub(crate) fn fake(
        handler: impl Fn(&str, &Value) -> Result<Value, String> + Send + 'static,
    ) -> Bridge {
        let (jobs, receiver) = channel::<Job>();
        let (_events_tx, events) = channel();
        thread::spawn(move || {
            while let Ok(job) = receiver.recv() {
                let value: Value = serde_json::from_str(&job.line).unwrap_or(Value::Null);
                let method = value["method"].as_str().unwrap_or_default();
                let outcome = handler(method, &value["params"]);
                let _ = job.done.send(outcome);
            }
        });
        Bridge {
            jobs,
            events,
            next_id: 0,
            surface_id: String::new(),
            surface_title: String::new(),
            pane: 0,
            linked: None,
            permissions: vec!["workspace".to_owned(), "terminal.input".to_owned()],
            theme: HashMap::new(),
            theme_changed: false,
        }
    }
}

fn io_loop(file: File, jobs: Receiver<Job>, events: Sender<Value>) {
    let mut reader = BufReader::new(file);
    while let Ok(job) = jobs.recv() {
        let written = reader
            .get_mut()
            .write_all(job.line.as_bytes())
            .and_then(|_| reader.get_mut().write_all(b"\n"))
            .and_then(|_| reader.get_mut().flush());
        if let Err(err) = written {
            let _ = job.done.send(Err(format!("bridge write failed: {err}")));
            return;
        }
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => {
                    let _ = job.done.send(Err("bridge closed".to_owned()));
                    return;
                }
                Ok(_) => {}
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            if value.get("event").is_some() {
                if events.send(value).is_err() {
                    return;
                }
                continue;
            }
            if value["id"].as_u64() != Some(job.id) {
                continue;
            }
            let outcome = match value.get("error").and_then(Value::as_str) {
                Some(error) => Err(error.to_owned()),
                None => Ok(value.get("result").cloned().unwrap_or(Value::Null)),
            };
            let _ = job.done.send(outcome);
            break;
        }
    }
}
pub fn summarize_result(value: &Value, limit: usize) -> String {
    let text = value.to_string();
    if text.chars().count() <= limit {
        return text;
    }
    let mut out: String = text.chars().take(limit).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn workspace_and_pane_wrappers_call_the_bridge_methods() {
        let calls: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let log = calls.clone();
        let mut bridge = Bridge::fake(move |method, params| {
            log.lock()
                .unwrap()
                .push((method.to_owned(), params.clone()));
            Ok(match method {
                "workspace.list" => json!({"focused": 2, "active_tab": 0, "panes": []}),
                "workspace.open" => json!({"pane": 5}),
                "workspace.zoom" => json!({"pane": 12, "zoomed": params["on"]}),
                "workspace.focus" => json!({"pane": params["pane"]}),
                "pane.type" => json!({"pane": 2}),
                _ => Value::Null,
            })
        });
        bridge.linked = Some(1);
        let list = bridge.workspace_list().unwrap();
        assert_eq!(list["focused"], 2);
        assert_eq!(bridge.workspace_open(Some("C:\\Work")).unwrap(), 5);
        assert_eq!(bridge.workspace_open(None).unwrap(), 5);
        assert_eq!(bridge.workspace_focus(7).unwrap(), 7);
        assert_eq!(bridge.pane_type("cargo test").unwrap(), 2);
        let calls = calls.lock().unwrap();
        assert_eq!(calls[0], ("workspace.list".to_owned(), json!({})));
        assert_eq!(
            calls[1],
            ("workspace.open".to_owned(), json!({"cwd": "C:\\Work"}))
        );
        assert_eq!(calls[2], ("workspace.open".to_owned(), json!({})));
        assert_eq!(calls[3], ("workspace.focus".to_owned(), json!({"pane": 7})));
        assert_eq!(
            calls[4],
            (
                "pane.type".to_owned(),
                json!({"text": "cargo test", "pane": 1})
            )
        );
    }

    #[test]
    fn fullscreen_request_zooms_the_attached_pane_or_opens_one() {
        let calls: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let log = calls.clone();
        let mut bridge = Bridge::fake(move |method, params| {
            log.lock()
                .unwrap()
                .push((method.to_owned(), params.clone()));
            Ok(match method {
                "workspace.open" => json!({"pane": 9, "fullscreen": true}),
                "workspace.zoom" => json!({"pane": 12, "zoomed": params["on"]}),
                "workspace.list" => json!({
                    "panes": [
                        {"pane": 12, "tab": 0, "focused": true, "extension": "agent.agent"},
                        {"pane": 5, "tab": 0, "focused": false, "extension": null, "cwd": "C:\\Work"}
                    ]
                }),
                "context.pane" => json!({"pane": 5, "cwd": "C:\\Work"}),
                _ => Value::Null,
            })
        });

        // Attached to a pane: zoom that pane, no new pane.
        bridge.pane = 12;
        assert_eq!(bridge.request_fullscreen().unwrap(), (12, false));
        {
            let calls = calls.lock().unwrap();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0], ("workspace.zoom".to_owned(), json!({"on": true})));
        }

        // Not attached: open a fullscreen pane in the targeted shell's cwd.
        bridge.pane = 0;
        assert_eq!(bridge.request_fullscreen().unwrap(), (9, true));
        let calls = calls.lock().unwrap();
        assert_eq!(
            calls.last().unwrap(),
            &(
                "workspace.open".to_owned(),
                json!({"cwd": "C:\\Work", "fullscreen": true})
            )
        );
        assert!(calls.iter().any(|(method, _)| method == "workspace.list"));
    }

    #[test]
    fn workspace_zoom_sends_pane_and_on_and_reads_the_reply() {
        let calls: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let log = calls.clone();
        let mut bridge = Bridge::fake(move |method, params| {
            log.lock()
                .unwrap()
                .push((method.to_owned(), params.clone()));
            Ok(
                json!({"pane": params.get("pane").cloned().unwrap_or(json!(12)), "zoomed": params["on"]}),
            )
        });
        assert_eq!(bridge.workspace_zoom(None, true).unwrap(), (12, true));
        assert_eq!(bridge.workspace_zoom(Some(4), false).unwrap(), (4, false));
        let calls = calls.lock().unwrap();
        assert_eq!(calls[0], ("workspace.zoom".to_owned(), json!({"on": true})));
        assert_eq!(
            calls[1],
            ("workspace.zoom".to_owned(), json!({"on": false, "pane": 4}))
        );
        drop(calls);

        let mut bridge = Bridge::fake(|_, _| Ok(json!({"zoomed": true})));
        assert!(
            bridge
                .workspace_zoom(None, true)
                .unwrap_err()
                .contains("workspace.zoom returned no pane")
        );
        bridge.permissions.clear();
        assert!(
            bridge
                .workspace_zoom(None, true)
                .unwrap_err()
                .contains("workspace permission")
        );
    }

    #[test]
    fn workspace_wrappers_reject_replies_without_a_pane() {
        let mut bridge = Bridge::fake(|_, _| Ok(json!({})));
        assert!(
            bridge
                .workspace_open(None)
                .unwrap_err()
                .contains("workspace.open returned no pane")
        );
        assert!(
            bridge
                .workspace_focus(1)
                .unwrap_err()
                .contains("workspace.focus returned no pane")
        );
        assert!(
            bridge
                .pane_type("x")
                .unwrap_err()
                .contains("pane.type returned no pane")
        );
    }

    #[test]
    fn workspace_and_pane_wrappers_check_permissions() {
        let mut bridge = Bridge::fake(|_, _| Ok(json!({})));
        bridge.permissions.clear();
        assert!(
            bridge
                .workspace_list()
                .unwrap_err()
                .contains("workspace permission")
        );
        assert!(
            bridge
                .workspace_open(None)
                .unwrap_err()
                .contains("workspace permission")
        );
        assert!(
            bridge
                .workspace_focus(1)
                .unwrap_err()
                .contains("workspace permission")
        );
        assert!(
            bridge
                .pane_type("x")
                .unwrap_err()
                .contains("terminal.input permission")
        );
    }

    #[test]
    fn choose_index_reads_the_reply_and_treats_null_as_cancel() {
        assert_eq!(choose_index(&json!({"index": 2})), Some(2));
        assert_eq!(choose_index(&json!({"index": 0})), Some(0));
        assert_eq!(choose_index(&json!({"index": null})), None);
        assert_eq!(choose_index(&json!({})), None);
        assert_eq!(choose_index(&json!({"index": -1})), None);
    }

    #[test]
    fn result_summary_truncates_long_json() {
        let value = json!({"text": "abcdefghijklmnopqrstuvwxyz"});
        let summary = summarize_result(&value, 10);
        assert_eq!(summary.chars().count(), 11);
        assert!(summary.ends_with('…'));
        assert_eq!(summarize_result(&json!({"ok": true}), 100), "{\"ok\":true}");
    }

    #[test]
    fn pick_shell_pane_skips_the_agent_pane_and_prefers_its_tab() {
        let list = json!({
            "panes": [
                {"pane": 12, "tab": 0, "focused": true, "extension": "agent.agent", "cwd": null},
                {"pane": 5, "tab": 0, "focused": false, "extension": null, "cwd": "C:\\Users\\jouyj\\code\\tking"},
                {"pane": 7, "tab": 1, "focused": false, "extension": null, "cwd": "C:\\Users\\jouyj"}
            ]
        });
        assert_eq!(pick_shell_pane(&list, 12), Some(5));
        assert_eq!(pick_shell_pane(&list, 0), Some(5));
        assert_eq!(pick_shell_pane(&list, 99), Some(5));
        assert_eq!(pick_shell_pane(&json!({"panes": []}), 12), None);
    }

    #[test]
    fn shell_target_skips_a_focused_extension_pane() {
        let mut bridge = Bridge::fake(|method, _| match method {
            "context.pane" => Ok(json!({"pane": 20})),
            "workspace.list" => Ok(json!({
                "panes": [
                    {"pane": 12, "tab": 0, "focused": false, "extension": "agent.agent"},
                    {"pane": 20, "tab": 0, "focused": true, "extension": "omo.omo"},
                    {"pane": 5, "tab": 0, "focused": false, "extension": null}
                ]
            })),
            _ => Err("unexpected request".to_owned()),
        });
        bridge.pane = 12;
        assert_eq!(bridge.shell_target(), Some(5));
    }

    #[test]
    fn pick_shell_pane_falls_back_to_the_focused_shell() {
        let list = json!({
            "panes": [
                {"pane": 12, "tab": 0, "focused": true, "extension": "agent.agent", "cwd": null},
                {"pane": 7, "tab": 1, "focused": false, "extension": null, "cwd": "C:\\Users\\jouyj"}
            ]
        });
        assert_eq!(pick_shell_pane(&list, 12), Some(7));
        let focused = json!({
            "panes": [
                {"pane": 12, "tab": 0, "focused": false, "extension": "agent.agent", "cwd": null},
                {"pane": 8, "tab": 1, "focused": true, "extension": null, "cwd": "C:\\tmp"}
            ]
        });
        assert_eq!(pick_shell_pane(&focused, 12), Some(8));
    }
}
