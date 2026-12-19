use std::collections::{HashMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::io::AsRawHandle;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Pipes::PeekNamedPipe;

struct Job {
    line: String,
    id: u64,
    done: Sender<Result<Value, String>>,
    /// A flush barrier: written after the jobs queued before it, then
    /// acknowledged so the caller knows the pipe has them.
    barrier: bool,
}

/// Push commands tking sends without an `id` (`agent.input`). The pipe's
/// I/O thread fills it; the agent-mode frontend reads input from it, and
/// the cancel latch reads it too while a turn blocks.
#[derive(Default)]
pub struct Inbox {
    inputs: Mutex<VecDeque<Value>>,
    others: Mutex<VecDeque<Value>>,
    ready: Condvar,
}

impl Inbox {
    pub fn new() -> Inbox {
        Inbox::default()
    }

    pub(crate) fn push(&self, value: Value) {
        if value["command"].as_str() == Some("agent.input") {
            self.inputs.lock().unwrap().push_back(value);
            self.ready.notify_all();
        } else {
            self.others.lock().unwrap().push_back(value);
        }
    }

    /// The next `agent.input` command, if one is waiting.
    pub fn pop_input(&self) -> Option<Value> {
        self.inputs.lock().unwrap().pop_front()
    }

    /// Puts commands back in front of the queue in their original order, so
    /// a reader that only wanted a cancel key leaves the rest for the
    /// frontend.
    pub fn push_front_inputs(&self, commands: Vec<Value>) {
        if commands.is_empty() {
            return;
        }
        let mut inputs = self.inputs.lock().unwrap();
        for command in commands.into_iter().rev() {
            inputs.push_front(command);
        }
        self.ready.notify_all();
    }

    /// Waits up to `wait` for an `agent.input` command to arrive; `true`
    /// when one is waiting.
    pub fn wait_input(&self, wait: Duration) -> bool {
        let queue = self.inputs.lock().unwrap();
        if !queue.is_empty() || wait.is_zero() {
            return !queue.is_empty();
        }
        let (queue, _) = self
            .ready
            .wait_timeout_while(queue, wait, |queue| queue.is_empty())
            .unwrap();
        !queue.is_empty()
    }

    /// Commands that are not input (`agent.frame` and friends): kept so the
    /// agent loop can see them.
    pub fn take_others(&self) -> Vec<Value> {
        self.others.lock().unwrap().drain(..).collect()
    }
}

/// A handle to a live bridge: the job queue, the closed flag and the request
/// ids. The agent keeps the [`Bridge`] itself (events and requests); the
/// agent-mode frontend works through this link, so both share one pipe and
/// one reply matcher.
#[derive(Clone)]
pub struct BridgeLink {
    jobs: Sender<Job>,
    closed: Arc<AtomicBool>,
    next_id: Arc<AtomicU64>,
    pub pane: u64,
    pub linked: Option<u64>,
    pub permissions: Vec<String>,
}

impl BridgeLink {
    pub fn has_permission(&self, permission: &str) -> bool {
        self.permissions.iter().any(|item| item == permission)
    }

    pub fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        let line = json!({"id": id, "method": method, "params": params}).to_string();
        let (done, reply) = channel();
        self.jobs
            .send(Job {
                line,
                id,
                done,
                barrier: false,
            })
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

    /// Sends a push command without an `id` (`agent.frame`, `agent.exit`) on
    /// the shared I/O thread. Fails once the pipe is closed.
    pub fn send_command(&self, command: &str, params: Value) -> Result<(), String> {
        if self.closed.load(Ordering::SeqCst) {
            return Err("bridge closed".to_owned());
        }
        self.jobs
            .send(Job {
                line: json!({"command": command, "params": params}).to_string(),
                id: 0,
                done: channel().0,
                barrier: false,
            })
            .map_err(|_| "bridge closed".to_owned())
    }

    /// Wait until every job queued before this call has been written to the
    /// pipe, or `timeout` passes. The process exits right after the UI loop,
    /// so the last frame and `agent.exit` need this before returning.
    pub fn flush(&self, timeout: Duration) {
        if self.closed.load(Ordering::SeqCst) {
            return;
        }
        let (done, reply) = channel();
        if self
            .jobs
            .send(Job {
                line: String::new(),
                id: 0,
                done,
                barrier: true,
            })
            .is_err()
        {
            return;
        }
        let _ = reply.recv_timeout(timeout);
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    pub fn context_pane(&self) -> Result<Value, String> {
        let mut params = json!({});
        if let Some(linked) = self.linked {
            params["pane"] = json!(linked);
        }
        self.request("context.pane", params)
    }
}

pub struct Bridge {
    jobs: Sender<Job>,
    events: Receiver<Value>,
    commands: Arc<Inbox>,
    closed: Arc<AtomicBool>,
    next_id: Arc<AtomicU64>,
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
        let jobs_tx_client = jobs_tx.clone();
        let (events_tx, events) = channel();
        let commands = Arc::new(Inbox::new());
        let closed = Arc::new(AtomicBool::new(false));
        let closed_reader = Arc::clone(&closed);
        let io_commands = Arc::clone(&commands);
        thread::spawn(move || io_loop(file, jobs, events_tx, io_commands, closed_reader));
        let _ = token;
        Ok(Bridge {
            jobs: jobs_tx_client,
            events,
            commands,
            closed,
            next_id: Arc::new(AtomicU64::new(0)),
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

    /// A cloneable handle to this bridge for the agent-mode frontend: same
    /// pipe, same request ids, the pane identity from `hello`.
    pub fn link(&self) -> BridgeLink {
        BridgeLink {
            jobs: self.jobs.clone(),
            closed: Arc::clone(&self.closed),
            next_id: Arc::clone(&self.next_id),
            pane: self.pane,
            linked: self.linked,
            permissions: self.permissions.clone(),
        }
    }

    /// The push commands tking sends on this bridge (`agent.input`).
    pub fn inbox(&self) -> Arc<Inbox> {
        Arc::clone(&self.commands)
    }

    pub fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.link().request(method, params)
    }

    pub fn poll_event(&self) -> Option<Value> {
        self.events.try_recv().ok()
    }

    /// Sends a push command without an `id` (`agent.frame`, `agent.exit`) on
    /// the shared I/O thread. Fails once the pipe is closed.
    pub fn send_command(&self, command: &str, params: Value) -> Result<(), String> {
        self.link().send_command(command, params)
    }

    /// Wait until every job queued before this call has been written to the
    /// pipe, or `timeout` passes. The process exits right after the UI loop,
    /// so the last frame and `agent.exit` need this before returning.
    pub fn flush(&self, timeout: Duration) {
        self.link().flush(timeout);
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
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
        Bridge::fake_with_commands(handler, Arc::new(Inbox::new()))
    }

    pub(crate) fn fake_with_commands(
        handler: impl Fn(&str, &Value) -> Result<Value, String> + Send + 'static,
        commands: Arc<Inbox>,
    ) -> Bridge {
        let (jobs, receiver) = channel::<Job>();
        let (_events_tx, events) = channel();
        thread::spawn(move || {
            while let Ok(job) = receiver.recv() {
                if job.barrier {
                    let _ = job.done.send(Ok(Value::Null));
                    continue;
                }
                if job.id == 0 {
                    continue;
                }
                let value: Value = serde_json::from_str(&job.line).unwrap_or(Value::Null);
                let method = value["method"].as_str().unwrap_or_default();
                let outcome = handler(method, &value["params"]);
                let _ = job.done.send(outcome);
            }
        });
        Bridge {
            jobs,
            events,
            commands,
            closed: Arc::new(AtomicBool::new(false)),
            next_id: Arc::new(AtomicU64::new(0)),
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

/// One thread owns every pipe operation: a synchronous Windows named pipe
/// blocks `WriteFile` while another handle has a pending `ReadFile`, so the
/// outgoing requests/commands and the incoming replies, events and push
/// commands are polled in turn: drain the job queue, then `PeekNamedPipe`
/// and read only what is already there.
fn io_loop(
    file: File,
    jobs: Receiver<Job>,
    events: Sender<Value>,
    commands: Arc<Inbox>,
    closed: Arc<AtomicBool>,
) {
    let handle = HANDLE(file.as_raw_handle());
    let mut pending: VecDeque<Job> = VecDeque::new();
    let mut buffer: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        loop {
            match jobs.try_recv() {
                Ok(job) => {
                    if job.barrier {
                        let _ = job.done.send(Ok(Value::Null));
                        continue;
                    }
                    let written = (&file)
                        .write_all(job.line.as_bytes())
                        .and_then(|_| (&file).write_all(b"\n"))
                        .and_then(|_| (&file).flush());
                    if let Err(err) = written {
                        let _ = job.done.send(Err(format!("bridge write failed: {err}")));
                        closed.store(true, Ordering::SeqCst);
                        return;
                    }
                    if job.id != 0 {
                        pending.push_back(job);
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    closed.store(true, Ordering::SeqCst);
                    return;
                }
            }
        }
        let mut available = 0u32;
        // SAFETY: `handle` belongs to `file`, which outlives the call.
        if unsafe { PeekNamedPipe(handle, None, 0, None, Some(&mut available), None) }.is_err() {
            closed.store(true, Ordering::SeqCst);
            for job in pending.drain(..) {
                let _ = job.done.send(Err("bridge closed".to_owned()));
            }
            return;
        }
        if available == 0 {
            thread::sleep(Duration::from_millis(2));
            continue;
        }
        match (&file).read(&mut chunk) {
            Ok(0) | Err(_) => {
                closed.store(true, Ordering::SeqCst);
                for job in pending.drain(..) {
                    let _ = job.done.send(Err("bridge closed".to_owned()));
                }
                return;
            }
            Ok(count) => buffer.extend_from_slice(&chunk[..count]),
        }
        while let Some(end) = buffer.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = buffer.drain(..=end).collect();
            handle_line(&line, &mut pending, &events, &commands);
        }
    }
}

fn handle_line(line: &[u8], pending: &mut VecDeque<Job>, events: &Sender<Value>, commands: &Inbox) {
    let text = String::from_utf8_lossy(line);
    let Ok(value) = serde_json::from_str::<Value>(text.trim()) else {
        return;
    };
    if value.get("event").is_some() {
        let _ = events.send(value);
        return;
    }
    if value.get("command").is_some() {
        commands.push(value);
        return;
    }
    let id = value["id"].as_u64();
    let Some(index) = pending.iter().position(|job| Some(job.id) == id) else {
        return;
    };
    let job = pending.remove(index).unwrap();
    let outcome = match value.get("error").and_then(Value::as_str) {
        Some(error) => Err(error.to_owned()),
        None => Ok(value.get("result").cloned().unwrap_or(Value::Null)),
    };
    let _ = job.done.send(outcome);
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
    use std::io::BufRead;
    use std::os::windows::io::FromRawHandle;
    use std::sync::{Arc, Mutex};
    use windows::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE, PIPE_WAIT,
    };
    use windows::core::PCWSTR;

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

    #[test]
    fn input_commands_wait_in_the_inbox_and_other_commands_are_kept_apart() {
        let inbox = Inbox::new();
        inbox.push(json!({"command": "agent.input", "params": {"kind": "paste", "text": "a"}}));
        inbox.push(json!({"command": "agent.input", "params": {"kind": "paste", "text": "b"}}));
        inbox.push(json!({"command": "agent.other", "params": {}}));
        assert!(inbox.wait_input(Duration::from_millis(50)));
        assert_eq!(inbox.pop_input().unwrap()["params"]["text"], "a");
        assert_eq!(inbox.pop_input().unwrap()["params"]["text"], "b");
        assert!(!inbox.wait_input(Duration::from_millis(10)));
        let others = inbox.take_others();
        assert_eq!(others.len(), 1);
        assert_eq!(others[0]["command"], "agent.other");
    }

    #[test]
    fn lines_are_split_into_events_commands_and_replies() {
        let (events_tx, events_rx) = channel();
        let commands = Inbox::new();
        let (done_tx, done_rx) = channel::<Result<Value, String>>();
        let mut pending: VecDeque<Job> = VecDeque::new();
        pending.push_back(Job {
            line: String::new(),
            id: 1,
            done: done_tx,
            barrier: false,
        });
        let mut buffer: Vec<u8> = Vec::new();
        for line in [
            json!({"event": "theme_changed", "params": {"a": "b"}}),
            json!({"command": "agent.input", "params": {"kind": "paste", "text": "x"}}),
            json!({"id": 1, "result": {"ok": true}}),
        ] {
            buffer.extend_from_slice(line.to_string().as_bytes());
            buffer.push(b'\n');
        }
        while let Some(end) = buffer.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = buffer.drain(..=end).collect();
            handle_line(&line, &mut pending, &events_tx, &commands);
        }
        assert_eq!(events_rx.try_recv().unwrap()["event"], "theme_changed");
        assert_eq!(
            commands.pop_input().unwrap()["params"]["text"],
            Value::String("x".to_owned())
        );
        assert_eq!(done_rx.try_recv().unwrap().unwrap()["ok"], true);
        assert!(pending.is_empty());
    }

    /// A named pipe server for one client: creates the pipe, accepts one
    /// connection and hands the server end to `serve`. The second value
    /// becomes ready once the pipe exists and a client may connect.
    fn pipe_server(
        name: String,
        serve: impl FnOnce(&mut File) + Send + 'static,
    ) -> (thread::JoinHandle<()>, Receiver<()>) {
        let (ready_tx, ready_rx) = channel();
        let handle = thread::spawn(move || {
            let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
            // SAFETY: `wide` is a NUL-terminated pipe name.
            let handle = unsafe {
                CreateNamedPipeW(
                    PCWSTR(wide.as_ptr()),
                    PIPE_ACCESS_DUPLEX,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                    1,
                    64 * 1024,
                    64 * 1024,
                    0,
                    None,
                )
            };
            assert!(!handle.is_invalid(), "cannot create {name}");
            let _ = ready_tx.send(());
            // SAFETY: the handle was just created.
            let _ = unsafe { ConnectNamedPipe(handle, None) };
            // SAFETY: the open pipe end belongs to this File from now on.
            let mut file =
                unsafe { File::from_raw_handle(handle.0 as std::os::windows::io::RawHandle) };
            serve(&mut file);
        });
        (handle, ready_rx)
    }

    #[test]
    fn the_io_thread_serves_requests_events_commands_and_flushes() {
        let name = format!(r"\\.\pipe\tking-agent-test-{}-1", std::process::id());
        let (seen_tx, seen_rx) = channel::<String>();
        let (server, ready) = pipe_server(name.clone(), move |file| {
            let mut reader = std::io::BufReader::new(file.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            seen_tx.send(line.clone()).unwrap();
            file.write_all(b"{\"id\":1,\"result\":{\"pane\":7}}\n")
                .unwrap();
            file.write_all(
                b"{\"event\":\"theme_changed\",\"params\":{}}\n{\"command\":\"agent.input\",\"params\":{\"kind\":\"paste\",\"text\":\"hi\"}}\n",
            )
            .unwrap();
            file.flush().unwrap();
            line.clear();
            reader.read_line(&mut line).unwrap();
            seen_tx.send(line).unwrap();
            let mut sink = [0u8; 64];
            while matches!(reader.read(&mut sink), Ok(count) if count > 0) {}
        });
        ready.recv_timeout(Duration::from_secs(2)).unwrap();
        let mut bridge = Bridge::connect(&name, "token").unwrap();
        let result = bridge
            .request("hello", json!({"token": "token", "api": 2}))
            .unwrap();
        assert_eq!(result["pane"], 7);
        let hello = seen_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(hello.contains("\"method\":\"hello\""), "{hello}");
        let inbox = bridge.inbox();
        assert!(inbox.wait_input(Duration::from_secs(2)));
        assert_eq!(inbox.pop_input().unwrap()["params"]["text"], "hi");
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut event = None;
        while std::time::Instant::now() < deadline && event.is_none() {
            event = bridge.poll_event();
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(event.unwrap()["event"], "theme_changed");
        bridge
            .send_command("agent.frame", json!({"ansi": "x"}))
            .unwrap();
        bridge.flush(Duration::from_secs(2));
        let frame = seen_rx
            .recv_timeout(Duration::from_millis(500))
            .expect("the frame is on the pipe once flush returns");
        assert!(frame.contains("agent.frame"), "{frame}");
        drop(bridge);
        server.join().unwrap();
    }

    #[test]
    fn a_closed_pipe_marks_the_bridge_closed_and_fails_pending_requests() {
        let name = format!(r"\\.\pipe\tking-agent-test-{}-2", std::process::id());
        let (server, ready) = pipe_server(name.clone(), |file| {
            // Read the request, then close without answering.
            let mut line = String::new();
            let _ = std::io::BufReader::new(file).read_line(&mut line);
        });
        ready.recv_timeout(Duration::from_secs(2)).unwrap();
        let mut bridge = Bridge::connect(&name, "token").unwrap();
        let error = bridge.request("hello", json!({})).unwrap_err();
        assert!(error.contains("bridge closed"), "{error}");
        assert!(bridge.is_closed());
        assert!(
            bridge
                .send_command("agent.frame", json!({"ansi": ""}))
                .unwrap_err()
                .contains("bridge closed")
        );
        server.join().unwrap();
    }

    #[test]
    fn a_closed_pipe_stops_the_agent_mode_frontend() {
        use crate::frontend::{BridgeFrontend, Frontend};
        crate::cancel::reset();
        let name = format!(r"\\.\pipe\tking-agent-test-{}-3", std::process::id());
        let (close_tx, close_rx) = channel::<()>();
        let (server, ready) = pipe_server(name.clone(), move |file| {
            let mut reader = std::io::BufReader::new(file.try_clone().unwrap());
            let mut line = String::new();
            // `BridgeFrontend::new` asks the pane for its size.
            reader.read_line(&mut line).unwrap();
            file.write_all(b"{\"id\":1,\"result\":{\"cols\":80,\"rows\":24}}\n")
                .unwrap();
            file.flush().unwrap();
            // Returning closes the pipe: tking closed the pane.
            let _ = close_rx.recv_timeout(Duration::from_secs(3));
        });
        ready.recv_timeout(Duration::from_secs(2)).unwrap();
        let mut bridge = Bridge::connect(&name, "token").unwrap();
        bridge.pane = 7;
        let mut frontend = BridgeFrontend::new(bridge.link(), bridge.inbox()).unwrap();
        assert!(!frontend.is_closed());
        drop(close_tx);
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !frontend.is_closed() && std::time::Instant::now() < deadline {
            assert!(frontend.poll(Duration::from_millis(50)).is_none());
        }
        assert!(frontend.is_closed());
        // The latch itself is process-global: other tests reset it, so only
        // check the frontend's own state here.
        crate::cancel::reset();
        server.join().unwrap();
    }
}
