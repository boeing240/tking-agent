use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::bridge::Bridge;
use crate::cancel;
use crate::config::Config;
use crate::provider::ToolSpec;
use crate::subagent::BackgroundAgent;
use crate::web;
use crate::{memory, skills};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutcome {
    pub content: String,
    pub is_error: bool,
}

impl ToolOutcome {
    pub fn ok(content: impl Into<String>) -> ToolOutcome {
        ToolOutcome {
            content: content.into(),
            is_error: false,
        }
    }

    pub fn err(content: impl Into<String>) -> ToolOutcome {
        ToolOutcome {
            content: content.into(),
            is_error: true,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    #[default]
    Pending,
    InProgress,
    Done,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(from = "TodoItemRaw")]
pub struct TodoItem {
    pub text: String,
    pub status: TodoStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
}

impl TodoItem {
    pub fn is_done(&self) -> bool {
        self.status == TodoStatus::Done
    }
}

#[derive(Deserialize)]
struct TodoItemRaw {
    text: String,
    #[serde(default)]
    status: Option<TodoStatus>,
    #[serde(default)]
    done: Option<bool>,
    #[serde(default)]
    phase: Option<String>,
}

impl From<TodoItemRaw> for TodoItem {
    fn from(raw: TodoItemRaw) -> TodoItem {
        let status = match raw.status {
            Some(status) => status,
            None if raw.done == Some(true) => TodoStatus::Done,
            None => TodoStatus::Pending,
        };
        TodoItem {
            text: raw.text,
            status,
            phase: raw.phase,
        }
    }
}

#[derive(Default)]
pub struct BackgroundTasks {
    next_id: u64,
    tasks: HashMap<u64, BgTask>,
    agents: HashMap<u64, BackgroundAgent>,
}

struct BgTask {
    child: Child,
    stdout: Arc<Mutex<Vec<u8>>>,
    stderr: Arc<Mutex<Vec<u8>>>,
    status: Option<String>,
    notified: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BgEvent {
    pub id: u64,
    pub status: String,
    pub tail: String,
    pub agent: bool,
}

fn exit_label(status: &std::process::ExitStatus) -> String {
    if status.success() {
        "exited 0".to_owned()
    } else {
        format!("exited {}", status.code().unwrap_or(-1))
    }
}

fn task_text(task: &BgTask) -> String {
    let out = decode_output(
        &task
            .stdout
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default(),
    );
    let err = decode_output(
        &task
            .stderr
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default(),
    );
    if err.is_empty() {
        out
    } else if out.is_empty() {
        err
    } else {
        format!("{out}{err}")
    }
}

impl BackgroundTasks {
    pub fn spawn(&mut self, root: &Path, command: &str) -> Result<u64, String> {
        let mut child = shell_command(root, command)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| format!("cannot start command: {err}"))?;
        let stdout = Arc::new(Mutex::new(Vec::new()));
        if let Some(pipe) = child.stdout.take() {
            spawn_reader(pipe, Arc::clone(&stdout));
        }
        let stderr = Arc::new(Mutex::new(Vec::new()));
        if let Some(pipe) = child.stderr.take() {
            spawn_reader(pipe, Arc::clone(&stderr));
        }
        self.next_id += 1;
        let id = self.next_id;
        self.tasks.insert(
            id,
            BgTask {
                child,
                stdout,
                stderr,
                status: None,
                notified: false,
            },
        );
        Ok(id)
    }

    pub fn output(&mut self, id: u64) -> Result<String, String> {
        let task = self
            .tasks
            .get_mut(&id)
            .ok_or_else(|| format!("no background task {id}"))?;
        if task.status.is_none()
            && let Ok(Some(status)) = task.child.try_wait()
        {
            task.status = Some(exit_label(&status));
        }
        let text = task_text(task);
        let status = task.status.clone().unwrap_or_else(|| "running".to_owned());
        Ok(format!("status: {status}\n{text}"))
    }

    pub fn kill(&mut self, id: u64) -> Result<String, String> {
        let task = self
            .tasks
            .get_mut(&id)
            .ok_or_else(|| format!("no background task {id}"))?;
        kill_tree(&mut task.child);
        task.status = Some("killed".to_owned());
        Ok(format!("killed task {id}"))
    }

    pub fn kill_all(&mut self) {
        for task in self.tasks.values_mut() {
            if task.status.is_none() {
                kill_tree(&mut task.child);
            }
        }
        for agent in self.agents.values() {
            let _ = agent.cancel();
        }
    }

    pub fn running_count(&self) -> usize {
        self.tasks
            .values()
            .filter(|task| task.status.is_none())
            .count()
    }

    pub fn agents_running(&self) -> usize {
        self.agents
            .values()
            .filter(|agent| agent.is_running())
            .count()
    }

    pub fn register_agent(&mut self, agent: BackgroundAgent) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.agents.insert(id, agent);
        id
    }

    pub fn agent_output(&self, id: u64) -> Result<String, String> {
        let agent = self
            .agents
            .get(&id)
            .ok_or_else(|| format!("no background subagent {id}"))?;
        Ok(format!(
            "status: {}\n{}",
            agent.status(),
            agent.tail(16_000)
        ))
    }

    pub fn agent_send(&self, id: u64, message: &str) -> Result<String, String> {
        let agent = self
            .agents
            .get(&id)
            .ok_or_else(|| format!("no background subagent {id}"))?;
        agent.send(message)?;
        Ok(format!("sent message to subagent {id}"))
    }

    pub fn agent_cancel(&self, id: u64) -> Result<String, String> {
        let agent = self
            .agents
            .get(&id)
            .ok_or_else(|| format!("no background subagent {id}"))?;
        agent.cancel()?;
        Ok(format!("cancelled subagent {id}"))
    }

    pub fn drain_finished(&mut self) -> Vec<BgEvent> {
        let mut events = Vec::new();
        for (id, task) in self.tasks.iter_mut() {
            if task.notified {
                continue;
            }
            if task.status.is_none()
                && let Ok(Some(status)) = task.child.try_wait()
            {
                task.status = Some(exit_label(&status));
            }
            let Some(status) = task.status.clone() else {
                continue;
            };
            task.notified = true;
            if status == "killed" {
                continue;
            }
            let tail = tail_chars(&task_text(task), 400);
            events.push(BgEvent {
                id: *id,
                status,
                tail,
                agent: false,
            });
        }
        for (id, agent) in self.agents.iter() {
            let Some(status) = agent.take_event() else {
                continue;
            };
            events.push(BgEvent {
                id: *id,
                status,
                tail: agent.tail(400),
                agent: true,
            });
        }
        events.sort_by_key(|event| event.id);
        events
    }
}

impl Drop for BackgroundTasks {
    fn drop(&mut self) {
        self.kill_all();
    }
}

pub(crate) fn kill_tree(child: &mut Child) {
    let pid = child.id().to_string();
    let _ = Command::new("taskkill")
        .args(["/F", "/T", "/PID", &pid])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = child.kill();
    let _ = child.wait();
}

fn encode_command(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for ch in text.chars() {
        let code = ch as u32;
        if code < 0x80 {
            out.push(code as u8);
        } else if (0x0410..=0x042F).contains(&code) {
            out.push(0x80 + (code - 0x0410) as u8);
        } else if (0x0430..=0x043F).contains(&code) {
            out.push(0xA0 + (code - 0x0430) as u8);
        } else if (0x0440..=0x044F).contains(&code) {
            out.push(0xE0 + (code - 0x0440) as u8);
        } else if ch == 'Ё' {
            out.push(0xF0);
        } else if ch == 'ё' {
            out.push(0xF1);
        } else {
            out.push(b'?');
        }
    }
    out
}

fn clean_output(bytes: &[u8]) -> String {
    strip_prompt_tokens(&decode_output(bytes))
}

fn strip_prompt_tokens(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find(SHELL_TOKEN_PREFIX) {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + SHELL_TOKEN_PREFIX.len()..];
        let valid = after.find("__").filter(|&end| {
            end > 0
                && after[..end]
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || byte == b'_')
        });
        match valid {
            Some(end) => {
                rest = &after[end + 2..];
                if let Some(stripped) = rest.strip_prefix(' ') {
                    rest = stripped;
                }
            }
            None => {
                out.push_str(SHELL_TOKEN_PREFIX);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

pub(crate) fn decode_output(bytes: &[u8]) -> String {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_owned();
    }
    let mut out = String::new();
    for (index, line) in bytes.split(|&byte| byte == b'\n').enumerate() {
        if index > 0 {
            out.push('\n');
        }
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        match std::str::from_utf8(line) {
            Ok(text) => out.push_str(text),
            Err(_) => out.push_str(&decode_codepage(line, 866)),
        }
    }
    out
}

fn decode_codepage(bytes: &[u8], codepage: u32) -> String {
    use windows::Win32::Globalization::{MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar};
    if bytes.is_empty() {
        return String::new();
    }
    let flags = MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0);
    let len = unsafe { MultiByteToWideChar(codepage, flags, bytes, None) };
    if len <= 0 {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let mut wide = vec![0u16; len as usize];
    let written = unsafe { MultiByteToWideChar(codepage, flags, bytes, Some(&mut wide)) };
    if written <= 0 {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    String::from_utf16_lossy(&wide[..written as usize])
}

fn spawn_reader(mut reader: impl Read + Send + 'static, output: Arc<Mutex<Vec<u8>>>) {
    thread::spawn(move || {
        let mut buffer = [0u8; 1024];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(read) => {
                    if let Ok(mut guard) = output.lock() {
                        guard.extend_from_slice(&buffer[..read]);
                    }
                }
            }
        }
    });
}

fn shell_command(root: &Path, command: &str) -> Command {
    let mut cmd = Command::new("cmd");
    cmd.arg("/C")
        .arg(format!("chcp 65001>nul & {command}"))
        .current_dir(root);
    cmd
}

const SHELL_OUTPUT_LIMIT: usize = 4_000_000;
const SHELL_OUTPUT_SLACK: usize = 256 * 1024;
const SHELL_TOKEN_PREFIX: &str = "__TK_P_";

struct ShellProcess {
    child: Child,
    stdin: ChildStdin,
    output: Arc<Mutex<Vec<u8>>>,
    pid: u32,
}

pub struct PersistentShell {
    root: PathBuf,
    inner: Option<ShellProcess>,
    counter: u64,
    prompt_seq: u64,
    prompt: String,
    at_prompt: bool,
}

impl PersistentShell {
    pub fn new(root: PathBuf) -> PersistentShell {
        PersistentShell {
            root,
            inner: None,
            counter: 0,
            prompt_seq: 0,
            prompt: String::new(),
            at_prompt: false,
        }
    }

    pub fn set_root(&mut self, root: PathBuf) {
        if self.root != root {
            self.reset();
            self.root = root;
        }
    }

    fn write_stdin(&mut self, bytes: &[u8]) -> Result<(), String> {
        let Some(process) = self.inner.as_mut() else {
            return Err("shell is not running".to_owned());
        };
        let failed = process
            .stdin
            .write_all(bytes)
            .and_then(|_| process.stdin.flush())
            .is_err();
        if failed {
            self.reset();
            return Err("shell pipe closed; shell restarted".to_owned());
        }
        Ok(())
    }

    fn find_token(&self, token: &str) -> Option<usize> {
        if token.is_empty() {
            return None;
        }
        let process = self.inner.as_ref()?;
        let guard = process.output.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .windows(token.len())
            .position(|window| window == token.as_bytes())
    }

    fn buffer_len(&self) -> usize {
        self.inner
            .as_ref()
            .map(|process| {
                process
                    .output
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .len()
            })
            .unwrap_or(0)
    }

    fn take_through(&mut self, end: usize) -> Vec<u8> {
        let Some(process) = self.inner.as_mut() else {
            return Vec::new();
        };
        let mut guard = process.output.lock().unwrap_or_else(|e| e.into_inner());
        let take = end.min(guard.len());
        let bytes = guard[..take].to_vec();
        guard.drain(..take);
        bytes
    }

    fn take_output(&mut self) -> Vec<u8> {
        let len = self.buffer_len();
        self.take_through(len)
    }

    fn next_token(&mut self) -> String {
        self.prompt_seq += 1;
        let pid = self.inner.as_ref().map(|process| process.pid).unwrap_or(0);
        format!("{SHELL_TOKEN_PREFIX}{pid}_{}__", self.prompt_seq)
    }

    fn reconcile(&mut self) -> Vec<u8> {
        if self.at_prompt || self.inner.is_none() {
            return Vec::new();
        }
        let token = self.prompt.clone();
        let Some(pos) = self.find_token(&token) else {
            return Vec::new();
        };
        let bytes = self.take_through(pos + token.len());
        self.at_prompt = true;
        bytes[..pos].to_vec()
    }

    fn start(&mut self) -> Result<(), String> {
        use std::os::windows::process::CommandExt;
        let mut child = Command::new("cmd")
            .args(["/Q", "/D", "/V:ON", "/K", "chcp 866>nul"])
            .current_dir(&self.root)
            .creation_flags(0x0800_0000)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| format!("cannot start command: {err}"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "shell has no stdin".to_owned())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "shell has no stdout".to_owned())?;
        let output = Arc::new(Mutex::new(Vec::new()));
        spawn_shell_reader(stdout, Arc::clone(&output));
        let pid = child.id();
        self.inner = Some(ShellProcess {
            pid,
            child,
            stdin,
            output,
        });
        let token = self.next_token();
        let line = format!("prompt {token}\r\n");
        self.write_stdin(&encode_command(&line))?;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(pos) = self.find_token(&token) {
                let _ = self.take_through(pos + token.len());
                self.prompt = token;
                self.at_prompt = true;
                return Ok(());
            }
            if Instant::now() >= deadline {
                self.reset();
                return Err("shell did not start (no prompt)".to_owned());
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn reset(&mut self) {
        self.at_prompt = false;
        self.prompt.clear();
        if let Some(mut process) = self.inner.take() {
            kill_tree(&mut process.child);
        }
    }

    pub fn run(
        &mut self,
        command: &str,
        timeout: Duration,
        cancel: &dyn Fn() -> bool,
        tick: &mut dyn FnMut(),
    ) -> Result<String, String> {
        if self.inner.is_none() {
            self.start()?;
        }
        let prior_text = clean_output(&self.reconcile());
        if !self.at_prompt {
            return Err(
                "shell is busy with an interactive command; use shell_input to send input or shell_signal to interrupt"
                    .to_owned(),
            );
        }
        self.counter += 1;
        let pid = self.inner.as_ref().map(|process| process.pid).unwrap_or(0);
        let marker = format!("__TK_END_{pid}_{}__", self.counter);
        let single_line = command.replace("\r\n", " & ").replace('\n', " & ");
        let token = self.next_token();
        let command_line = format!("prompt {token}& {single_line} 2>&1\r\n");
        let marker_line = format!("echo {marker}!ERRORLEVEL!\r\n");
        self.write_stdin(&encode_command(&command_line))?;
        self.write_stdin(&encode_command(&marker_line))?;
        self.prompt = token.clone();
        self.at_prompt = false;
        let deadline = Instant::now() + timeout;
        loop {
            let parsed = {
                let process = self.inner.as_ref().expect("shell started");
                let guard = process.output.lock().unwrap_or_else(|e| e.into_inner());
                find_marker(&guard, marker.as_bytes())
            };
            if let Some((code, start, consumed)) = parsed {
                let bytes = self.take_through(consumed);
                let mut text = prior_text.clone();
                text.push_str(&clean_output(&bytes[..start.min(bytes.len())]));
                self.consume_prompt_after_marker(&token, cancel, tick)?;
                return Ok(format!(
                    "exit: {code}\n{}",
                    tail_chars(text.trim_end_matches(['\r', '\n']), 16_000)
                ));
            }
            if cancel() {
                self.reset();
                return Err("cancelled".to_owned());
            }
            if Instant::now() >= deadline {
                let bytes = self.take_output();
                self.reset();
                let mut text = prior_text.clone();
                text.push_str(&clean_output(&bytes));
                return Err(format!(
                    "timed out after {} ms\nexit: -1\n{}",
                    timeout.as_millis(),
                    tail_chars(text.trim_end_matches(['\r', '\n']), 16_000)
                ));
            }
            let exited = self
                .inner
                .as_mut()
                .and_then(|process| process.child.try_wait().ok().flatten());
            if let Some(status) = exited {
                thread::sleep(Duration::from_millis(20));
                let (bytes, marker_found) = {
                    let process = self.inner.as_ref().expect("shell started");
                    let guard = process.output.lock().unwrap_or_else(|e| e.into_inner());
                    (guard.clone(), find_marker(&guard, marker.as_bytes()))
                };
                if let Some((code, start, _)) = marker_found {
                    self.reset();
                    let mut text = prior_text.clone();
                    text.push_str(&clean_output(&bytes[..start.min(bytes.len())]));
                    return Ok(format!(
                        "exit: {code}\n{}",
                        tail_chars(text.trim_end_matches(['\r', '\n']), 16_000)
                    ));
                }
                self.reset();
                let mut text = prior_text.clone();
                text.push_str(&clean_output(&bytes));
                return Ok(format!(
                    "exit: {}\n{}",
                    status.code().unwrap_or(-1),
                    tail_chars(text.trim_end_matches(['\r', '\n']), 16_000)
                ));
            }
            tick();
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn consume_prompt_after_marker(
        &mut self,
        token: &str,
        cancel: &dyn Fn() -> bool,
        tick: &mut dyn FnMut(),
    ) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            if let Some(pos) = self.find_token(token) {
                let _ = self.take_through(pos + token.len());
                self.at_prompt = true;
                return Ok(());
            }
            if cancel() {
                self.reset();
                return Err("cancelled".to_owned());
            }
            if Instant::now() >= deadline {
                break;
            }
            tick();
            thread::sleep(Duration::from_millis(5));
        }
        // The command may have changed PROMPT; re-arm a fresh token at the prompt.
        let fresh = self.next_token();
        let line = format!("prompt {fresh}\r\n");
        self.write_stdin(&encode_command(&line))?;
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            if let Some(pos) = self.find_token(&fresh) {
                let _ = self.take_through(pos + fresh.len());
                self.prompt = fresh;
                self.at_prompt = true;
                return Ok(());
            }
            if cancel() {
                self.reset();
                return Err("cancelled".to_owned());
            }
            if Instant::now() >= deadline {
                self.reset();
                return Ok(());
            }
            tick();
            thread::sleep(Duration::from_millis(5));
        }
    }

    pub fn input(
        &mut self,
        text: &str,
        enter: bool,
        wait: Duration,
        cancel: &dyn Fn() -> bool,
        tick: &mut dyn FnMut(),
    ) -> Result<String, String> {
        if self.inner.is_none() {
            self.start()?;
        }
        let prior = self.reconcile();
        if text.is_empty() {
            if self.at_prompt {
                return Ok(format!(
                    "status: idle\n{}",
                    tail_chars(clean_output(&prior).trim_end_matches(['\r', '\n']), 16_000)
                ));
            }
            return self.wait_for_prompt(wait, cancel, tick, prior);
        }
        if self.at_prompt {
            if !enter {
                let raw = encode_command(text);
                self.write_stdin(&raw)?;
                self.at_prompt = false;
                return Ok(format!(
                    "status: running\n{}",
                    tail_chars(clean_output(&prior).trim_end_matches(['\r', '\n']), 16_000)
                ));
            }
            let token = self.next_token();
            let line = format!("prompt {token}& {text}\r\n");
            self.write_stdin(&encode_command(&line))?;
            self.prompt = token;
            self.at_prompt = false;
            return self.wait_for_prompt(wait, cancel, tick, prior);
        }
        let mut payload = encode_command(text);
        if enter {
            payload.extend_from_slice(b"\r\n");
        }
        self.write_stdin(&payload)?;
        self.wait_for_prompt(wait, cancel, tick, prior)
    }

    fn wait_for_prompt(
        &mut self,
        wait: Duration,
        cancel: &dyn Fn() -> bool,
        tick: &mut dyn FnMut(),
        prior: Vec<u8>,
    ) -> Result<String, String> {
        let token = self.prompt.clone();
        let deadline = Instant::now() + wait;
        let quiet = Duration::from_millis(250);
        let mut last_len = 0usize;
        let mut last_change = Instant::now();
        loop {
            if let Some(pos) = self.find_token(&token) {
                let bytes = self.take_through(pos + token.len());
                self.at_prompt = true;
                let mut output = clean_output(&prior);
                output.push_str(&clean_output(&bytes[..pos]));
                return Ok(format!(
                    "status: idle\n{}",
                    tail_chars(output.trim_end_matches(['\r', '\n']), 16_000)
                ));
            }
            let exited = self
                .inner
                .as_mut()
                .and_then(|process| process.child.try_wait().ok().flatten());
            if let Some(status) = exited {
                thread::sleep(Duration::from_millis(20));
                let bytes = self.take_output();
                self.reset();
                let mut output = clean_output(&prior);
                output.push_str(&clean_output(&bytes));
                return Ok(format!(
                    "status: exited ({})\n{}",
                    status.code().unwrap_or(-1),
                    tail_chars(output.trim_end_matches(['\r', '\n']), 16_000)
                ));
            }
            let len = self.buffer_len();
            if len != last_len {
                last_len = len;
                last_change = Instant::now();
            }
            if cancel() {
                self.reset();
                return Err("cancelled".to_owned());
            }
            let now = Instant::now();
            if (len > 0 && now.duration_since(last_change) >= quiet) || now >= deadline {
                let bytes = self.take_output();
                let mut output = clean_output(&prior);
                output.push_str(&clean_output(&bytes));
                return Ok(format!(
                    "status: running\n{}",
                    tail_chars(output.trim_end_matches(['\r', '\n']), 16_000)
                ));
            }
            tick();
            thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn signal(
        &mut self,
        signal: &str,
        grace: Duration,
        cancel: &dyn Fn() -> bool,
        tick: &mut dyn FnMut(),
    ) -> Result<String, String> {
        match signal {
            "interrupt" => {
                if self.inner.is_none() {
                    return Err("shell is not running".to_owned());
                }
                let prior = self.reconcile();
                if self.at_prompt {
                    let output = clean_output(&prior);
                    let output = output.trim_end_matches(['\r', '\n']);
                    if output.is_empty() {
                        return Ok("shell is idle".to_owned());
                    }
                    return Ok(format!("shell is idle\n{}", tail_chars(output, 16_000)));
                }
                let pid = self.inner.as_ref().map(|process| process.pid).unwrap_or(0);
                let children = child_pids(pid);
                let killed_children = !children.is_empty();
                for child in children {
                    kill_tree_pid(child);
                }
                let token = self.prompt.clone();
                let deadline = Instant::now() + grace;
                loop {
                    if let Some(pos) = self.find_token(&token) {
                        let bytes = self.take_through(pos + token.len());
                        self.at_prompt = true;
                        let mut output = clean_output(&prior);
                        output.push_str(&clean_output(&bytes[..pos]));
                        let message = if killed_children {
                            "interrupted; shell is at the prompt"
                        } else {
                            "shell is idle"
                        };
                        return Ok(format!(
                            "{message}\n{}",
                            tail_chars(output.trim_end_matches(['\r', '\n']), 16_000)
                        ));
                    }
                    if cancel() {
                        self.reset();
                        return Err("cancelled".to_owned());
                    }
                    if Instant::now() >= deadline {
                        break;
                    }
                    tick();
                    thread::sleep(Duration::from_millis(10));
                }
                let bytes = self.take_output();
                self.reset();
                let mut output = clean_output(&prior);
                output.push_str(&clean_output(&bytes));
                Ok(format!(
                    "interrupted; killed the shell and its children (it restarts on the next call)\n{}",
                    tail_chars(output.trim_end_matches(['\r', '\n']), 16_000)
                ))
            }
            "kill" => {
                if self.inner.is_none() {
                    return Ok("shell is not running".to_owned());
                }
                let prior = self.reconcile();
                let bytes = self.take_output();
                self.reset();
                let mut output = clean_output(&prior);
                output.push_str(&clean_output(&bytes));
                Ok(format!(
                    "killed the shell and its children (it restarts on the next call)\n{}",
                    tail_chars(output.trim_end_matches(['\r', '\n']), 16_000)
                ))
            }
            other => Err(format!("unknown signal `{other}` (use interrupt or kill)")),
        }
    }
}

impl Drop for PersistentShell {
    fn drop(&mut self) {
        self.reset();
    }
}

fn spawn_shell_reader(mut reader: impl Read + Send + 'static, output: Arc<Mutex<Vec<u8>>>) {
    thread::spawn(move || {
        let mut buffer = [0u8; 1024];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(read) => {
                    if let Ok(mut guard) = output.lock() {
                        guard.extend_from_slice(&buffer[..read]);
                        if guard.len() > SHELL_OUTPUT_LIMIT + SHELL_OUTPUT_SLACK {
                            let excess = guard.len() - SHELL_OUTPUT_LIMIT;
                            guard.drain(..excess);
                        }
                    }
                }
            }
        }
    });
}

fn child_pids(parent: u32) -> Vec<u32> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    let Ok(snapshot) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return Vec::new();
    };
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut children = Vec::new();
    unsafe {
        if Process32FirstW(snapshot, &mut entry).is_ok() {
            loop {
                if entry.th32ParentProcessID == parent {
                    children.push(entry.th32ProcessID);
                }
                if Process32NextW(snapshot, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snapshot);
    }
    children
}

fn kill_tree_pid(pid: u32) {
    let _ = Command::new("taskkill")
        .args(["/F", "/T", "/PID", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn find_marker(buffer: &[u8], marker: &[u8]) -> Option<(i32, usize, usize)> {
    let position = buffer.windows(marker.len()).position(|w| w == marker)?;
    let after = position + marker.len();
    let newline = buffer[after..].iter().position(|&byte| byte == b'\n')?;
    let digits = &buffer[after..after + newline];
    let code = std::str::from_utf8(digits)
        .ok()
        .map(|text| text.trim())
        .and_then(|text| text.parse::<i32>().ok())
        .unwrap_or(0);
    Some((code, position, after + newline + 1))
}

pub struct ToolContext<'a> {
    pub root: PathBuf,
    pub config: &'a Config,
    pub bridge: Option<&'a mut Bridge>,
    pub todos: &'a mut Vec<TodoItem>,
    pub background: &'a mut BackgroundTasks,
    pub shell: &'a mut PersistentShell,
    pub cancel: Option<&'a dyn Fn() -> bool>,
    pub tick: Option<&'a mut dyn FnMut()>,
    pub interactive: bool,
}

pub fn execute(call_name: &str, args: &Value, ctx: &mut ToolContext<'_>) -> ToolOutcome {
    match execute_inner(call_name, args, ctx) {
        Ok(text) => ToolOutcome::ok(text),
        Err(text) => ToolOutcome::err(text),
    }
}

fn execute_inner(name: &str, args: &Value, ctx: &mut ToolContext<'_>) -> Result<String, String> {
    match name {
        "read" => tool_read(args, ctx),
        "write" => tool_write(args, ctx),
        "edit" => tool_edit(args, ctx),
        "glob" => tool_glob(args, ctx),
        "grep" => tool_grep(args, ctx),
        "shell" => tool_shell(args, ctx),
        "shell_input" => tool_shell_input(args, ctx),
        "shell_signal" => tool_shell_signal(args, ctx),
        "todo" => tool_todo(args, ctx),
        "skill" => tool_skill(args),
        "memory" => tool_memory(args, ctx),
        "bash_output" => tool_bash_output(args, ctx),
        "bash_kill" => tool_bash_kill(args, ctx),
        "task_output" => tool_task_output(args, ctx),
        "task_send" => tool_task_send(args, ctx),
        "task_cancel" => tool_task_cancel(args, ctx),
        "webfetch" => tool_webfetch(args, ctx),
        other => Err(format!("unknown tool `{other}`")),
    }
}

fn arg_str(args: &Value, key: &str) -> Result<String, String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("missing string argument `{key}`"))
}

fn arg_bool(args: &Value, key: &str, default: bool) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn arg_u64(args: &Value, key: &str) -> Result<u64, String> {
    args.get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("missing number argument `{key}`"))
}

pub fn resolve(root: &Path, path: &str) -> Result<PathBuf, String> {
    if path.is_empty() {
        return Err("empty path".to_owned());
    }
    let candidate = if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        root.join(path)
    };
    let root_canon = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let mut probe = candidate.clone();
    let mut suffix = Vec::new();
    while !probe.exists() {
        let Some(name) = probe.file_name().map(|name| name.to_os_string()) else {
            break;
        };
        suffix.push(name);
        if !probe.pop() {
            break;
        }
    }
    let mut full = probe.canonicalize().unwrap_or(probe);
    for part in suffix.iter().rev() {
        full.push(part);
    }
    if !full.starts_with(&root_canon) {
        return Err(format!("path `{path}` is outside the project"));
    }
    Ok(full)
}

fn tool_read(args: &Value, ctx: &mut ToolContext<'_>) -> Result<String, String> {
    let path = resolve(&ctx.root, &arg_str(args, "path")?)?;
    let text = fs::read_to_string(&path)
        .map_err(|err| format!("cannot read {}: {err}", path.display()))?;
    let offset = args
        .get("offset")
        .and_then(Value::as_u64)
        .unwrap_or(1)
        .max(1) as usize;
    let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(2000) as usize;
    let mut out = String::new();
    for (index, line) in text.lines().enumerate() {
        let number = index + 1;
        if number < offset {
            continue;
        }
        if number >= offset + limit {
            out.push_str(&format!("… (truncated at line {number})\n"));
            break;
        }
        out.push_str(&format!("{number:>4}: {line}\n"));
    }
    if out.is_empty() {
        out.push_str("(empty file)");
    }
    Ok(out)
}

fn tool_write(args: &Value, ctx: &mut ToolContext<'_>) -> Result<String, String> {
    let path = resolve(&ctx.root, &arg_str(args, "path")?)?;
    let content = arg_str(args, "content")?;
    let old_lines = fs::read_to_string(&path)
        .map(|text| text.lines().count())
        .unwrap_or(0);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("cannot create {}: {err}", parent.display()))?;
    }
    fs::write(&path, &content).map_err(|err| format!("cannot write {}: {err}", path.display()))?;
    Ok(format!(
        "wrote {} bytes to {} (+{} -{})",
        content.len(),
        display_relative(&ctx.root, &path),
        content.lines().count(),
        old_lines
    ))
}

fn tool_edit(args: &Value, ctx: &mut ToolContext<'_>) -> Result<String, String> {
    let path = resolve(&ctx.root, &arg_str(args, "path")?)?;
    let old = arg_str(args, "old")?;
    let new = arg_str(args, "new")?;
    let replace_all = arg_bool(args, "replace_all", false);
    let text = fs::read_to_string(&path)
        .map_err(|err| format!("cannot read {}: {err}", path.display()))?;
    let count = text.matches(&old).count();
    if count == 0 {
        return Err("old text not found".to_owned());
    }
    if count > 1 && !replace_all {
        return Err(format!(
            "old text appears {count} times; add context or set replace_all"
        ));
    }
    let updated = if replace_all {
        text.replace(&old, &new)
    } else {
        text.replacen(&old, &new, 1)
    };
    fs::write(&path, updated).map_err(|err| format!("cannot write {}: {err}", path.display()))?;
    Ok(format!(
        "edited {} (+{} -{})",
        display_relative(&ctx.root, &path),
        new.lines().count(),
        old.lines().count()
    ))
}

fn display_relative(root: &Path, path: &Path) -> String {
    let canonical_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let relative = path
        .strip_prefix(root)
        .or_else(|_| path.strip_prefix(&canonical_root))
        .unwrap_or(path);
    let text = relative.to_string_lossy().replace('\\', "/");
    text.strip_prefix("//?/").unwrap_or(&text).to_owned()
}

fn tool_glob(args: &Value, ctx: &mut ToolContext<'_>) -> Result<String, String> {
    let pattern = arg_str(args, "pattern")?;
    let mut results = Vec::new();
    walk_files(&ctx.root, &ctx.root, &mut results, 5000)?;
    let mut matched: Vec<String> = results
        .into_iter()
        .filter(|path| glob_match(&pattern, path))
        .collect();
    matched.sort();
    matched.truncate(200);
    if matched.is_empty() {
        return Ok("no files matched".to_owned());
    }
    Ok(matched.join("\n"))
}

fn walk_files(root: &Path, dir: &Path, out: &mut Vec<String>, limit: usize) -> Result<(), String> {
    if out.len() >= limit {
        return Ok(());
    }
    let entries =
        fs::read_dir(dir).map_err(|err| format!("cannot read {}: {err}", dir.display()))?;
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            if matches!(name.as_str(), ".git" | "target" | "node_modules" | "dist") {
                continue;
            }
            walk_files(root, &path, out, limit)?;
        } else {
            out.push(display_relative(root, &path));
        }
        if out.len() >= limit {
            break;
        }
    }
    Ok(())
}

pub fn glob_match(pattern: &str, path: &str) -> bool {
    let pat: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    match_segments(&pat, &parts)
}

fn match_segments(pat: &[&str], parts: &[&str]) -> bool {
    if pat.is_empty() {
        return parts.is_empty();
    }
    if pat[0] == "**" {
        return match_segments(&pat[1..], parts)
            || (!parts.is_empty() && match_segments(pat, &parts[1..]));
    }
    if parts.is_empty() || !match_segment(pat[0], parts[0]) {
        return false;
    }
    match_segments(&pat[1..], &parts[1..])
}

fn match_segment(pat: &str, text: &str) -> bool {
    let pat: Vec<char> = pat.chars().collect();
    let text: Vec<char> = text.chars().collect();
    fn inner(pat: &[char], text: &[char]) -> bool {
        if pat.is_empty() {
            return text.is_empty();
        }
        match pat[0] {
            '*' => inner(&pat[1..], text) || (!text.is_empty() && inner(pat, &text[1..])),
            '?' => !text.is_empty() && inner(&pat[1..], &text[1..]),
            ch => !text.is_empty() && text[0] == ch && inner(&pat[1..], &text[1..]),
        }
    }
    inner(&pat, &text)
}

fn tool_grep(args: &Value, ctx: &mut ToolContext<'_>) -> Result<String, String> {
    let pattern = arg_str(args, "pattern")?;
    let case_insensitive = arg_bool(args, "case_insensitive", false);
    let base = match args.get("path").and_then(Value::as_str) {
        Some(path) if !path.is_empty() => resolve(&ctx.root, path)?,
        _ => ctx.root.clone(),
    };
    let needle = if case_insensitive {
        pattern.to_lowercase()
    } else {
        pattern.clone()
    };
    let mut files = Vec::new();
    if base.is_file() {
        files.push(display_relative(&ctx.root, &base));
    } else {
        walk_files(&ctx.root, &base, &mut files, 5000)?;
    }
    let mut out = Vec::new();
    for relative in files {
        if out.len() >= 200 {
            break;
        }
        let full = ctx.root.join(&relative);
        let Ok(metadata) = fs::metadata(&full) else {
            continue;
        };
        if metadata.len() > 2_000_000 {
            continue;
        }
        let Ok(text) = fs::read_to_string(&full) else {
            continue;
        };
        for (index, line) in text.lines().enumerate() {
            let haystack = if case_insensitive {
                line.to_lowercase()
            } else {
                line.to_owned()
            };
            if haystack.contains(&needle) {
                out.push(format!("{relative}:{}: {}", index + 1, line.trim_end()));
                if out.len() >= 200 {
                    break;
                }
            }
        }
    }
    if out.is_empty() {
        return Ok("no matches".to_owned());
    }
    Ok(out.join("\n"))
}

fn tool_shell(args: &Value, ctx: &mut ToolContext<'_>) -> Result<String, String> {
    let command = arg_str(args, "command")?;
    let visible = arg_bool(args, "visible", false);
    let background = arg_bool(args, "background", false);
    if visible {
        let Some(bridge) = ctx.bridge.as_deref_mut() else {
            return Err("visible shell needs the tking bridge".to_owned());
        };
        if !bridge.has_permission("terminal.input") {
            return Err("terminal.input permission not granted".to_owned());
        }
        let Some(target_pane) = bridge.shell_target() else {
            return Err(
                "visible shell needs a shell pane in tking; run the command without visible"
                    .to_owned(),
            );
        };
        bridge.pane_run_on(target_pane, &command)?;
        let deadline = Instant::now() + Duration::from_secs(120);
        let mut finished = None;
        while Instant::now() < deadline {
            if cancel::poll() {
                return Err("cancelled".to_owned());
            }
            if let Some(event) = bridge.poll_event() {
                if event["event"].as_str() == Some("command_finished")
                    && event["params"]["pane"].as_u64() == Some(target_pane)
                {
                    finished = Some(event);
                    break;
                }
                continue;
            }
            thread::sleep(Duration::from_millis(50));
        }
        let Some(event) = finished else {
            return Err("visible command did not finish in time".to_owned());
        };
        let exit = event["params"]["exit"].as_i64().unwrap_or(-1);
        let mut output = format!(
            "exit: {exit}\ncommand: {}\n",
            event["params"]["command"].as_str().unwrap_or(&command)
        );
        if let Ok(pane) = bridge.context_pane_on(target_pane) {
            if let Some(text) = pane["viewport"].as_str() {
                output.push_str("viewport:\n");
                output.push_str(&tail_chars(text, 4000));
            } else if let Some(lines) = pane["viewport"].as_array() {
                let text: Vec<String> = lines
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect();
                output.push_str("viewport:\n");
                output.push_str(&tail_chars(&text.join("\n"), 4000));
            }
        }
        return Ok(output);
    }
    if background {
        let id = ctx.background.spawn(&ctx.root, &command)?;
        return Ok(format!("started background task {id}"));
    }
    let timeout_ms = args
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(ctx.config.shell_timeout_ms)
        .clamp(1_000, 600_000);
    let interactive = ctx.interactive;
    let cancel_fn = cancel_check(ctx.cancel, interactive);
    let mut idle = || {};
    let tick: &mut dyn FnMut() = match ctx.tick.as_deref_mut() {
        Some(tick) => tick,
        None => &mut idle,
    };
    ctx.shell.run(
        &command,
        Duration::from_millis(timeout_ms),
        &cancel_fn,
        tick,
    )
}

fn tool_shell_input(args: &Value, ctx: &mut ToolContext<'_>) -> Result<String, String> {
    let text = args.get("text").and_then(Value::as_str).unwrap_or("");
    let enter = arg_bool(args, "enter", true);
    let wait_ms = args
        .get("wait_ms")
        .and_then(Value::as_u64)
        .unwrap_or(2_000)
        .clamp(100, 30_000);
    let interactive = ctx.interactive;
    let cancel_fn = cancel_check(ctx.cancel, interactive);
    let mut idle = || {};
    let tick: &mut dyn FnMut() = match ctx.tick.as_deref_mut() {
        Some(tick) => tick,
        None => &mut idle,
    };
    ctx.shell.input(
        text,
        enter,
        Duration::from_millis(wait_ms),
        &cancel_fn,
        tick,
    )
}

fn tool_shell_signal(args: &Value, ctx: &mut ToolContext<'_>) -> Result<String, String> {
    let signal = arg_str(args, "signal")?;
    let interactive = ctx.interactive;
    let cancel_fn = cancel_check(ctx.cancel, interactive);
    let mut idle = || {};
    let tick: &mut dyn FnMut() = match ctx.tick.as_deref_mut() {
        Some(tick) => tick,
        None => &mut idle,
    };
    ctx.shell
        .signal(&signal, Duration::from_millis(500), &cancel_fn, tick)
}

pub fn tail_chars(text: &str, limit: usize) -> String {
    let count = text.chars().count();
    if count <= limit {
        return text.to_owned();
    }
    let skip = count - limit;
    let tail: String = text.chars().skip(skip).collect();
    format!("…{tail}")
}

fn parse_todo_status(value: Option<&Value>) -> Result<Option<TodoStatus>, String> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => match text.as_str() {
            "pending" => Ok(Some(TodoStatus::Pending)),
            "in_progress" => Ok(Some(TodoStatus::InProgress)),
            "done" => Ok(Some(TodoStatus::Done)),
            other => Err(format!(
                "unknown todo status `{other}` (use pending, in_progress or done)"
            )),
        },
        Some(_) => Err("todo `status` must be a string".to_owned()),
    }
}

fn parse_todo_item(item: &Value, phase: Option<&str>) -> Result<TodoItem, String> {
    if let Some(text) = item.as_str() {
        return Ok(TodoItem {
            text: text.to_owned(),
            status: TodoStatus::Pending,
            phase: phase.map(str::to_owned),
        });
    }
    let object = item
        .as_object()
        .ok_or_else(|| "todo item needs `text`".to_owned())?;
    let text = object
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| "todo item needs `text`".to_owned())?;
    let status = match parse_todo_status(object.get("status"))? {
        Some(status) => status,
        None if object.get("done").and_then(Value::as_bool) == Some(true) => TodoStatus::Done,
        None => TodoStatus::Pending,
    };
    let phase = object
        .get("phase")
        .and_then(Value::as_str)
        .or(phase)
        .map(str::to_owned);
    Ok(TodoItem {
        text: text.to_owned(),
        status,
        phase,
    })
}

fn tool_todo(args: &Value, ctx: &mut ToolContext<'_>) -> Result<String, String> {
    if let Some(phases) = args.get("phases") {
        let phases = phases
            .as_array()
            .ok_or_else(|| "`phases` must be an array".to_owned())?;
        let mut list = Vec::new();
        for phase in phases {
            let object = phase
                .as_object()
                .ok_or_else(|| "todo phase needs `name` and `items`".to_owned())?;
            let name = object
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| "todo phase needs `name`".to_owned())?;
            let items = object
                .get("items")
                .and_then(Value::as_array)
                .ok_or_else(|| "todo phase needs `items`".to_owned())?;
            for item in items {
                list.push(parse_todo_item(item, Some(name))?);
            }
        }
        *ctx.todos = list;
        return Ok(render_todos(ctx.todos));
    }
    if let Some(items) = args.get("items") {
        let items = items
            .as_array()
            .ok_or_else(|| "missing array argument `items`".to_owned())?;
        let mut list = Vec::new();
        for item in items {
            list.push(parse_todo_item(item, None)?);
        }
        *ctx.todos = list;
        return Ok(render_todos(ctx.todos));
    }
    if let Some(updates) = args.get("updates") {
        let updates = updates
            .as_array()
            .ok_or_else(|| "`updates` must be an array".to_owned())?;
        let mut changes = Vec::new();
        let mut missing = Vec::new();
        for update in updates {
            let object = update
                .as_object()
                .ok_or_else(|| "todo update needs `text` and `status`".to_owned())?;
            let text = object
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| "todo update needs `text`".to_owned())?;
            let status = parse_todo_status(object.get("status"))?
                .ok_or_else(|| "todo update needs `status`".to_owned())?;
            let Some(index) = ctx
                .todos
                .iter()
                .position(|item| item.text.trim() == text.trim())
            else {
                missing.push(text.to_owned());
                continue;
            };
            changes.push((index, status));
        }
        if !missing.is_empty() {
            return Err(format!("unknown todo item: {}", missing.join(", ")));
        }
        for (index, status) in changes {
            ctx.todos[index].status = status;
        }
        return Ok(render_todos(ctx.todos));
    }
    Err("missing `phases`, `items` or `updates`".to_owned())
}

pub fn render_todos(todos: &[TodoItem]) -> String {
    if todos.is_empty() {
        return "(no todos)".to_owned();
    }
    let mut lines = Vec::new();
    for item in todos.iter().filter(|item| item.phase.is_none()) {
        lines.push(render_todo_line(item, 0));
    }
    let mut phases: Vec<&str> = Vec::new();
    for item in todos {
        if let Some(phase) = &item.phase
            && !phases.contains(&phase.as_str())
        {
            phases.push(phase);
        }
    }
    for phase in phases {
        lines.push(format!("## {phase}"));
        for item in todos
            .iter()
            .filter(|item| item.phase.as_deref() == Some(phase))
        {
            lines.push(render_todo_line(item, 2));
        }
    }
    lines.join("\n")
}

fn render_todo_line(item: &TodoItem, indent: usize) -> String {
    let mark = match item.status {
        TodoStatus::Pending => " ",
        TodoStatus::InProgress => "~",
        TodoStatus::Done => "x",
    };
    format!("{}[{mark}] {}", " ".repeat(indent), item.text)
}

fn tool_skill(args: &Value) -> Result<String, String> {
    match args.get("name").and_then(Value::as_str) {
        Some(name) if !name.is_empty() => skills::load(name),
        _ => {
            let list = skills::list();
            if list.is_empty() {
                return Ok("no skills installed".to_owned());
            }
            Ok(list
                .into_iter()
                .map(|skill| format!("{}: {}", skill.name, skill.description))
                .collect::<Vec<_>>()
                .join("\n"))
        }
    }
}

fn tool_memory(args: &Value, ctx: &mut ToolContext<'_>) -> Result<String, String> {
    let action = arg_str(args, "action")?;
    let scope_arg = args.get("scope").and_then(Value::as_str);
    match action.as_str() {
        "list" => {
            let list = memory::list_for(&ctx.root);
            if list.is_empty() {
                Ok("no notes".to_owned())
            } else {
                Ok(list
                    .into_iter()
                    .map(|note| format!("{}/{}", note.scope.label(), note.name))
                    .collect::<Vec<_>>()
                    .join("\n"))
            }
        }
        "read" => {
            let name = arg_str(args, "name")?;
            let scope = scope_arg.map(memory::Scope::parse).transpose()?;
            memory::read_for(&ctx.root, scope, &name)
        }
        "write" => {
            let name = arg_str(args, "name")?;
            let content = arg_str(args, "content")?;
            let scope = match scope_arg {
                Some(text) => memory::Scope::parse(text)?,
                None => memory::Scope::Project,
            };
            memory::write_for(&ctx.root, scope, &name, &content)?;
            Ok(format!("saved {} note `{name}`", scope.label()))
        }
        other => Err(format!("unknown memory action `{other}`")),
    }
}

fn tool_bash_output(args: &Value, ctx: &mut ToolContext<'_>) -> Result<String, String> {
    let id = arg_u64(args, "task_id")?;
    let text = ctx.background.output(id)?;
    Ok(tail_chars(&text, 16_000))
}

fn tool_bash_kill(args: &Value, ctx: &mut ToolContext<'_>) -> Result<String, String> {
    let id = arg_u64(args, "task_id")?;
    ctx.background.kill(id)
}

fn tool_task_output(args: &Value, ctx: &mut ToolContext<'_>) -> Result<String, String> {
    let id = arg_u64(args, "task_id")?;
    ctx.background.agent_output(id)
}

fn tool_task_send(args: &Value, ctx: &mut ToolContext<'_>) -> Result<String, String> {
    let id = arg_u64(args, "task_id")?;
    let message = arg_str(args, "message")?;
    if message.trim().is_empty() {
        return Err("empty `message`".to_owned());
    }
    ctx.background.agent_send(id, &message)
}

fn tool_task_cancel(args: &Value, ctx: &mut ToolContext<'_>) -> Result<String, String> {
    let id = arg_u64(args, "task_id")?;
    ctx.background.agent_cancel(id)
}

fn cancel_check<'a>(
    extra: Option<&'a dyn Fn() -> bool>,
    interactive: bool,
) -> impl Fn() -> bool + 'a {
    move || {
        if let Some(check) = extra {
            return check();
        }
        if interactive {
            cancel::poll()
        } else {
            cancel::requested()
        }
    }
}

fn tool_webfetch(args: &Value, ctx: &mut ToolContext<'_>) -> Result<String, String> {
    let url = arg_str(args, "url")?;
    let format = args
        .get("format")
        .and_then(Value::as_str)
        .unwrap_or("markdown");
    if !matches!(format, "markdown" | "text") {
        return Err(format!(
            "unknown format `{format}`: use `markdown` or `text`"
        ));
    }
    let cancel_fn = cancel_check(ctx.cancel, ctx.interactive);
    let fetched = web::fetch(&url, ctx.config.allow_local, web::MAX_BYTES, &cancel_fn)?;
    let body = String::from_utf8_lossy(&fetched.body).into_owned();
    if fetched.status >= 400 {
        return Err(format!(
            "HTTP {}: {}",
            fetched.status,
            body.trim().chars().take(400).collect::<String>()
        ));
    }
    let content_type = fetched.content_type.to_ascii_lowercase();
    let is_html = content_type.contains("text/html")
        || content_type.contains("application/xhtml")
        || (content_type.is_empty() && body.trim_start().starts_with('<'));
    let mut out = if is_html {
        if format == "text" {
            web::html_to_text(&body)
        } else {
            web::html_to_markdown(&body)
        }
    } else {
        body
    };
    if fetched.truncated {
        out.push_str(&format!(
            "\n… (response truncated at {} bytes)",
            web::MAX_BYTES
        ));
    }
    if out.trim().is_empty() {
        out = "(empty response)".to_owned();
    }
    Ok(web::truncate_output(&out, web::MAX_OUTPUT_CHARS))
}

pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "read".to_owned(),
            description: "Read a text file with line numbers; offset and limit are optional.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "offset": {"type": "number"},
                    "limit": {"type": "number"}
                },
                "required": ["path"]
            }),
        },
        ToolSpec {
            name: "write".to_owned(),
            description: "Create or overwrite a file with the given content.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "content": {"type": "string"}
                },
                "required": ["path", "content"]
            }),
        },
        ToolSpec {
            name: "edit".to_owned(),
            description: "Replace an exact text block in a file; fails when the block is missing or ambiguous.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "old": {"type": "string"},
                    "new": {"type": "string"},
                    "replace_all": {"type": "boolean"}
                },
                "required": ["path", "old", "new"]
            }),
        },
        ToolSpec {
            name: "glob".to_owned(),
            description: "Find project files matching a glob pattern such as **/*.rs.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {"pattern": {"type": "string"}},
                "required": ["pattern"]
            }),
        },
        ToolSpec {
            name: "grep".to_owned(),
            description: "Search project files for a literal text pattern.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string"},
                    "path": {"type": "string"},
                    "case_insensitive": {"type": "boolean"}
                },
                "required": ["pattern"]
            }),
        },
        ToolSpec {
            name: "shell".to_owned(),
            description: "Run a shell command. visible=true types it into the linked tking pane; background=true returns a task id.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": {"type": "string"},
                    "visible": {"type": "boolean"},
                    "background": {"type": "boolean"},
                    "timeout_ms": {"type": "number"}
                },
                "required": ["command"]
            }),
        },
        ToolSpec {
            name: "shell_input".to_owned(),
            description: "Send input to an interactive command in the persistent shell and return its new output; empty text only polls output. Status is idle when the shell is back at the prompt, running while the command is still alive.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "text": {"type": "string"},
                    "enter": {"type": "boolean"},
                    "wait_ms": {"type": "number"}
                }
            }),
        },
        ToolSpec {
            name: "shell_signal".to_owned(),
            description: "Signal the persistent shell: interrupt kills the child processes of the running command (the shell keeps its cwd and environment when the prompt returns within 500 ms, otherwise the shell tree is killed), kill terminates the shell and its children; a killed shell restarts on the next call.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "signal": {"type": "string", "enum": ["interrupt", "kill"]}
                },
                "required": ["signal"]
            }),
        },
        ToolSpec {
            name: "todo".to_owned(),
            description: "Maintain the session todo list: `phases: [{name, items}]` or `items` replaces the list; `updates: [{text, status}]` changes item statuses in place (pending, in_progress, done).".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "phases": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "name": {"type": "string"},
                                "items": {
                                    "type": "array",
                                    "items": {
                                        "type": "object",
                                        "properties": {
                                            "text": {"type": "string"},
                                            "status": {"type": "string", "enum": ["pending", "in_progress", "done"]},
                                            "done": {"type": "boolean"}
                                        },
                                        "required": ["text"]
                                    }
                                }
                            },
                            "required": ["name", "items"]
                        }
                    },
                    "items": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "text": {"type": "string"},
                                "status": {"type": "string", "enum": ["pending", "in_progress", "done"]},
                                "done": {"type": "boolean"},
                                "phase": {"type": "string"}
                            },
                            "required": ["text"]
                        }
                    },
                    "updates": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "text": {"type": "string"},
                                "status": {"type": "string", "enum": ["pending", "in_progress", "done"]}
                            },
                            "required": ["text", "status"]
                        }
                    }
                }
            }),
        },
        ToolSpec {
            name: "task".to_owned(),
            description: "Delegate a self-contained task to a subagent with its own context and tools; returns its final answer. Optional category picks a configured preset (default provider/profile, max_steps and preloaded skills), provider picks a configured provider, profile picks a configured model profile, and max_steps limits tool steps (default 8, max 32); explicit arguments override the category. background=true returns a task id instead of waiting; isolate=true runs in a temporary git worktree on branch tking-agent/<id>; merge=true (with isolate) merges that branch into the main working tree after a successful run when the main tree is still clean and HEAD has not moved.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "prompt": {"type": "string"},
                    "description": {"type": "string"},
                    "category": {"type": "string", "description": "Category preset from config categories; supplies default provider/profile, max_steps and preloaded skills."},
                    "provider": {"type": "string", "description": "Provider name from config; defaults to the current provider."},
                    "profile": {"type": "string", "description": "Model profile name from config profiles; cannot be combined with provider."},
                    "max_steps": {"type": "integer", "minimum": 1, "maximum": 32, "description": "Maximum tool steps for the subagent (default 8, max 32)."},
                    "background": {"type": "boolean", "description": "Run the subagent in the background; returns a task id."},
                    "isolate": {"type": "boolean", "description": "Run the subagent in a temporary git worktree on branch tking-agent/<id>; requires a git repository."},
                    "merge": {"type": "boolean", "description": "With isolate=true, merge the subagent branch into the main working tree after a successful run if the main tree is still clean and HEAD has not moved; on conflict or error the merge is aborted and the branch is kept."}
                },
                "required": ["prompt"]
            }),
        },
        ToolSpec {
            name: "task_output".to_owned(),
            description: "Read the current output and status of a background subagent.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {"task_id": {"type": "number"}},
                "required": ["task_id"]
            }),
        },
        ToolSpec {
            name: "task_send".to_owned(),
            description: "Send a follow-up message to a background subagent and continue it.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "task_id": {"type": "number"},
                    "message": {"type": "string"}
                },
                "required": ["task_id", "message"]
            }),
        },
        ToolSpec {
            name: "task_cancel".to_owned(),
            description: "Stop a background subagent.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {"task_id": {"type": "number"}},
                "required": ["task_id"]
            }),
        },
        ToolSpec {
            name: "skill".to_owned(),
            description: "List installed skills or load one skill's instructions by name.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {"name": {"type": "string"}}
            }),
        },
        ToolSpec {
            name: "memory".to_owned(),
            description: "List, read or write durable memory notes; scope is project (default) or global.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["list", "read", "write"]},
                    "name": {"type": "string"},
                    "content": {"type": "string"},
                    "scope": {"type": "string", "enum": ["project", "global"]}
                },
                "required": ["action"]
            }),
        },
        ToolSpec {
            name: "ask_user".to_owned(),
            description: "Ask the user a question; optionally offer choices and allow a free-text answer.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "question": {"type": "string"},
                    "options": {"type": "array", "items": {"type": "string"}},
                    "allow_free_text": {"type": "boolean"}
                },
                "required": ["question"]
            }),
        },
        ToolSpec {
            name: "bash_output".to_owned(),
            description: "Read the current output and status of a background shell task.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {"task_id": {"type": "number"}},
                "required": ["task_id"]
            }),
        },
        ToolSpec {
            name: "bash_kill".to_owned(),
            description: "Stop a background shell task.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {"task_id": {"type": "number"}},
                "required": ["task_id"]
            }),
        },
        ToolSpec {
            name: "lsp_diagnostics".to_owned(),
            description: "Ask the configured language server for diagnostics of a project file.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {"path": {"type": "string"}},
                "required": ["path"]
            }),
        },
        ToolSpec {
            name: "lsp_definition".to_owned(),
            description: "Find the definition of the symbol at a 1-based line and character in a project file.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "line": {"type": "number"},
                    "character": {"type": "number"}
                },
                "required": ["path", "line", "character"]
            }),
        },
        ToolSpec {
            name: "lsp_references".to_owned(),
            description: "Find all references to the symbol at a 1-based line and character in a project file.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "line": {"type": "number"},
                    "character": {"type": "number"}
                },
                "required": ["path", "line", "character"]
            }),
        },
        ToolSpec {
            name: "lsp_hover".to_owned(),
            description: "Get hover information (type, docs) for the symbol at a 1-based line and character in a project file.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "line": {"type": "number"},
                    "character": {"type": "number"}
                },
                "required": ["path", "line", "character"]
            }),
        },
        ToolSpec {
            name: "lsp_document_symbols".to_owned(),
            description: "List the symbols (functions, types, fields) defined in a project file.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {"path": {"type": "string"}},
                "required": ["path"]
            }),
        },
        ToolSpec {
            name: "lsp_rename".to_owned(),
            description: "Rename the symbol at a 1-based line and character in a project file, applying the language server's edits to the affected files.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "line": {"type": "number"},
                    "character": {"type": "number"},
                    "new_name": {"type": "string"}
                },
                "required": ["path", "line", "character", "new_name"]
            }),
        },
        ToolSpec {
            name: "mcp_list_resources".to_owned(),
            description: "List the resources exposed by a configured MCP server.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {"server": {"type": "string"}},
                "required": ["server"]
            }),
        },
        ToolSpec {
            name: "mcp_read_resource".to_owned(),
            description: "Read one resource (by URI) from a configured MCP server.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "server": {"type": "string"},
                    "uri": {"type": "string"}
                },
                "required": ["server", "uri"]
            }),
        },
        ToolSpec {
            name: "mcp_list_resource_templates".to_owned(),
            description: "List the resource templates exposed by a configured MCP server.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {"server": {"type": "string"}},
                "required": ["server"]
            }),
        },
        ToolSpec {
            name: "mcp_list_prompts".to_owned(),
            description: "List the prompt templates exposed by a configured MCP server.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {"server": {"type": "string"}},
                "required": ["server"]
            }),
        },
        ToolSpec {
            name: "mcp_get_prompt".to_owned(),
            description: "Render one prompt template (by name) from a configured MCP server; `arguments` is an object of string values.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "server": {"type": "string"},
                    "name": {"type": "string"},
                    "arguments": {"type": "object"}
                },
                "required": ["server", "name"]
            }),
        },
        ToolSpec {
            name: "webfetch".to_owned(),
            description: "Fetch an http or https URL and return its content; HTML is converted to markdown-lite (default) or plain text (`format`: markdown | text). Local addresses are refused unless allow_local is enabled in config.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "url": {"type": "string"},
                    "format": {"type": "string", "enum": ["markdown", "text"]}
                },
                "required": ["url"]
            }),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("tking-agent-tools-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn context<'a>(
        root: &Path,
        config: &'a Config,
        todos: &'a mut Vec<TodoItem>,
        background: &'a mut BackgroundTasks,
        shell: &'a mut PersistentShell,
    ) -> ToolContext<'a> {
        ToolContext {
            root: root.to_path_buf(),
            config,
            bridge: None,
            todos,
            background,
            shell,
            cancel: None,
            tick: None,
            interactive: false,
        }
    }

    #[test]
    fn output_decodes_utf8_and_oem_codepage() {
        assert_eq!(decode_output("привет".as_bytes()), "привет");
        assert_eq!(
            decode_codepage(&[0x8f, 0xe0, 0xa8, 0xa2, 0xa5, 0xe2], 866),
            "Привет"
        );
    }

    #[test]
    fn shell_output_has_no_replacement_characters() {
        let root = temp_root("codepage");
        let mut shell = PersistentShell::new(root.clone());
        let result = shell
            .run(
                "echo привет",
                Duration::from_secs(10),
                &|| false,
                &mut || {},
            )
            .unwrap();
        assert!(result.contains("привет"), "{result}");
        let result = shell
            .run(
                "nonexistent_cmd_xyz",
                Duration::from_secs(10),
                &|| false,
                &mut || {},
            )
            .unwrap();
        assert!(!result.contains('\u{fffd}'), "{result}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn persistent_shell_keeps_cd_and_reports_exit_code() {
        let root = temp_root("persist");
        fs::create_dir_all(root.join("sub")).unwrap();
        let mut shell = PersistentShell::new(root.clone());
        let first = shell
            .run("cd sub", Duration::from_secs(10), &|| false, &mut || {})
            .unwrap();
        assert!(first.contains("exit: 0"), "{first}");
        let second = shell
            .run("cd", Duration::from_secs(10), &|| false, &mut || {})
            .unwrap();
        assert!(second.contains("sub"), "{second}");
        let failed = shell
            .run("exit /b 7", Duration::from_secs(10), &|| false, &mut || {})
            .unwrap();
        assert!(failed.contains("exit: 7"), "{failed}");
        let alive = shell
            .run(
                "echo still-here",
                Duration::from_secs(10),
                &|| false,
                &mut || {},
            )
            .unwrap();
        assert!(alive.contains("still-here"), "{alive}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn persistent_shell_timeout_recreates_the_shell() {
        let root = temp_root("timeout");
        fs::create_dir_all(root.join("sub")).unwrap();
        let mut shell = PersistentShell::new(root.clone());
        let before = shell
            .run("cd sub", Duration::from_secs(10), &|| false, &mut || {})
            .unwrap();
        assert!(before.contains("exit: 0"));
        let timed_out = shell
            .run(
                "ping -n 20 127.0.0.1 >nul",
                Duration::from_millis(500),
                &|| false,
                &mut || {},
            )
            .unwrap_err();
        assert!(timed_out.contains("timed out"), "{timed_out}");
        assert!(timed_out.contains("exit: -1"), "{timed_out}");
        let after = shell
            .run("cd", Duration::from_secs(10), &|| false, &mut || {})
            .unwrap();
        assert!(
            !after.contains("sub"),
            "a new shell starts in the project root: {after}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn persistent_shell_cancel_returns_error_and_resets() {
        let root = temp_root("cancel");
        let mut shell = PersistentShell::new(root.clone());
        let result = shell.run(
            "ping -n 20 127.0.0.1 >nul",
            Duration::from_secs(30),
            &|| true,
            &mut || {},
        );
        assert_eq!(result.unwrap_err(), "cancelled");
        assert!(shell.inner.is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn persistent_shell_input_drives_an_interactive_command() {
        let root = temp_root("shell-input");
        let mut shell = PersistentShell::new(root.clone());
        let prompt = shell
            .input(
                "set /p name=Name: ",
                true,
                Duration::from_millis(600),
                &|| false,
                &mut || {},
            )
            .unwrap();
        assert!(prompt.contains("status: running"), "{prompt}");
        assert!(prompt.contains("Name: "), "{prompt}");
        let done = shell
            .input("bob", true, Duration::from_secs(5), &|| false, &mut || {})
            .unwrap();
        assert!(done.contains("status: idle"), "{done}");
        let echoed = shell
            .input(
                "echo [%name%]",
                true,
                Duration::from_secs(5),
                &|| false,
                &mut || {},
            )
            .unwrap();
        assert!(echoed.contains("status: idle"), "{echoed}");
        assert!(echoed.contains("[bob]"), "{echoed}");
        let regular = shell
            .run(
                "echo regular",
                Duration::from_secs(10),
                &|| false,
                &mut || {},
            )
            .unwrap();
        assert!(regular.contains("regular"), "{regular}");
        let again = shell
            .input(
                "set /p other=Other: ",
                true,
                Duration::from_millis(600),
                &|| false,
                &mut || {},
            )
            .unwrap();
        assert!(again.contains("status: running"), "{again}");
        assert!(again.contains("Other: "), "{again}");
        let answered = shell
            .input("done", true, Duration::from_secs(5), &|| false, &mut || {})
            .unwrap();
        assert!(answered.contains("status: idle"), "{answered}");
        let polled = shell
            .input("", true, Duration::from_millis(200), &|| false, &mut || {})
            .unwrap();
        assert!(polled.starts_with("status: idle"), "{polled}");
        let partial = shell
            .input(
                "echo par",
                false,
                Duration::from_millis(200),
                &|| false,
                &mut || {},
            )
            .unwrap();
        assert!(partial.contains("status: running"), "{partial}");
        let completed = shell
            .input(
                "tial-line",
                true,
                Duration::from_secs(5),
                &|| false,
                &mut || {},
            )
            .unwrap();
        assert!(completed.contains("status: idle"), "{completed}");
        assert!(completed.contains("partial-line"), "{completed}");
        let literal = shell
            .input(
                "echo __TK_PROMPT__",
                true,
                Duration::from_secs(5),
                &|| false,
                &mut || {},
            )
            .unwrap();
        assert!(literal.contains("status: idle"), "{literal}");
        assert!(literal.contains("__TK_PROMPT__"), "{literal}");
        let exited = shell
            .input("exit", true, Duration::from_secs(5), &|| false, &mut || {})
            .unwrap();
        assert!(exited.contains("status: exited"), "{exited}");
        let restarted = shell
            .run(
                "echo restarted",
                Duration::from_secs(10),
                &|| false,
                &mut || {},
            )
            .unwrap();
        assert!(restarted.contains("restarted"), "{restarted}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn persistent_shell_signal_interrupts_and_kills_a_busy_shell() {
        let root = temp_root("shell-signal");
        let mut shell = PersistentShell::new(root.clone());
        assert!(
            shell
                .signal(
                    "interrupt",
                    Duration::from_millis(200),
                    &|| false,
                    &mut || {}
                )
                .unwrap_err()
                .contains("not running")
        );
        let started = shell
            .input(
                "ping -n 20 127.0.0.1 >nul",
                true,
                Duration::from_millis(300),
                &|| false,
                &mut || {},
            )
            .unwrap();
        assert!(started.contains("status: running"), "{started}");
        let busy = shell
            .run("echo x", Duration::from_secs(5), &|| false, &mut || {})
            .unwrap_err();
        assert!(busy.contains("busy"), "{busy}");
        let polled = shell
            .input("", true, Duration::from_millis(200), &|| false, &mut || {})
            .unwrap();
        assert!(polled.contains("status: running"), "{polled}");
        let interrupted = shell
            .signal(
                "interrupt",
                Duration::from_millis(500),
                &|| false,
                &mut || {},
            )
            .unwrap();
        assert!(interrupted.contains("at the prompt"), "{interrupted}");
        let after = shell
            .input(
                "echo after-signal",
                true,
                Duration::from_secs(5),
                &|| false,
                &mut || {},
            )
            .unwrap();
        assert!(after.contains("status: idle"), "{after}");
        assert!(after.contains("after-signal"), "{after}");
        assert_eq!(
            shell
                .signal(
                    "interrupt",
                    Duration::from_millis(200),
                    &|| false,
                    &mut || {}
                )
                .unwrap(),
            "shell is idle"
        );
        let builtin = shell
            .input(
                "set /p waiting=Wait: ",
                true,
                Duration::from_millis(600),
                &|| false,
                &mut || {},
            )
            .unwrap();
        assert!(builtin.contains("status: running"), "{builtin}");
        let fallback = shell
            .signal(
                "interrupt",
                Duration::from_millis(200),
                &|| false,
                &mut || {},
            )
            .unwrap();
        assert!(fallback.contains("killed the shell"), "{fallback}");
        let revived = shell
            .input(
                "echo revived",
                true,
                Duration::from_secs(5),
                &|| false,
                &mut || {},
            )
            .unwrap();
        assert!(revived.contains("revived"), "{revived}");
        let killed = shell
            .signal("kill", Duration::from_millis(200), &|| false, &mut || {})
            .unwrap();
        assert!(killed.contains("killed the shell"), "{killed}");
        assert!(
            shell
                .signal("bogus", Duration::from_millis(200), &|| false, &mut || {})
                .is_err()
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn prompt_tokens_are_stripped_from_output() {
        assert_eq!(
            strip_prompt_tokens("hello\r\n\r\n__TK_P_1234_7__ "),
            "hello\r\n\r\n"
        );
        assert_eq!(
            strip_prompt_tokens("__TK_PROMPT__ stays"),
            "__TK_PROMPT__ stays"
        );
        assert_eq!(strip_prompt_tokens("a __TK_P_x__ b"), "a __TK_P_x__ b");
    }

    #[test]
    fn persistent_shell_reconciles_a_command_that_finished_between_calls() {
        let root = temp_root("shell-stale");
        let mut shell = PersistentShell::new(root.clone());
        let started = shell
            .input(
                "ping -n 2 127.0.0.1 >nul",
                true,
                Duration::from_millis(100),
                &|| false,
                &mut || {},
            )
            .unwrap();
        assert!(started.contains("status: running"), "{started}");
        thread::sleep(Duration::from_millis(1800));
        let next = shell
            .input(
                "echo after-stale",
                true,
                Duration::from_secs(5),
                &|| false,
                &mut || {},
            )
            .unwrap();
        assert!(next.contains("status: idle"), "{next}");
        assert!(next.contains("after-stale"), "{next}");
        let started = shell
            .input(
                "ping -n 2 127.0.0.1 >nul",
                true,
                Duration::from_millis(100),
                &|| false,
                &mut || {},
            )
            .unwrap();
        assert!(started.contains("status: running"), "{started}");
        thread::sleep(Duration::from_millis(1800));
        let interrupted = shell
            .signal(
                "interrupt",
                Duration::from_millis(200),
                &|| false,
                &mut || {},
            )
            .unwrap();
        assert!(interrupted.contains("shell is idle"), "{interrupted}");
        let after = shell
            .input(
                "echo still-works",
                true,
                Duration::from_secs(5),
                &|| false,
                &mut || {},
            )
            .unwrap();
        assert!(after.contains("status: idle"), "{after}");
        assert!(after.contains("still-works"), "{after}");
        let started = shell
            .input(
                "ping -n 2 127.0.0.1 >nul & echo late-output",
                true,
                Duration::from_millis(100),
                &|| false,
                &mut || {},
            )
            .unwrap();
        assert!(started.contains("status: running"), "{started}");
        thread::sleep(Duration::from_millis(1800));
        let via_run = shell
            .run(
                "echo via-run",
                Duration::from_secs(10),
                &|| false,
                &mut || {},
            )
            .unwrap();
        assert!(via_run.contains("late-output"), "{via_run}");
        assert!(via_run.contains("via-run"), "{via_run}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn persistent_shell_recovers_when_a_command_changes_the_prompt() {
        let root = temp_root("shell-prompt-change");
        fs::create_dir_all(root.join("sub")).unwrap();
        let mut shell = PersistentShell::new(root.clone());
        let cd = shell
            .run("cd sub", Duration::from_secs(10), &|| false, &mut || {})
            .unwrap();
        assert!(cd.contains("exit: 0"), "{cd}");
        let changed = shell
            .run("prompt $G", Duration::from_secs(10), &|| false, &mut || {})
            .unwrap();
        assert!(changed.contains("exit: 0"), "{changed}");
        let cwd = shell
            .run("cd", Duration::from_secs(10), &|| false, &mut || {})
            .unwrap();
        assert!(cwd.contains("sub"), "{cwd}");
        let after = shell
            .run(
                "echo after-prompt-change",
                Duration::from_secs(10),
                &|| false,
                &mut || {},
            )
            .unwrap();
        assert!(after.contains("after-prompt-change"), "{after}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn shell_input_and_signal_tools_round_trip() {
        let root = temp_root("shell-input-tool");
        let config = Config::default();
        let mut todos = Vec::new();
        let mut background = BackgroundTasks::default();
        let mut shell = PersistentShell::new(root.clone());
        let mut ctx = context(&root, &config, &mut todos, &mut background, &mut shell);
        let out = execute(
            "shell_input",
            &json!({"text": "set /p answer=Ask: ", "wait_ms": 600}),
            &mut ctx,
        );
        assert!(!out.is_error, "{}", out.content);
        assert!(out.content.contains("status: running"), "{}", out.content);
        let done = execute("shell_input", &json!({"text": "42"}), &mut ctx);
        assert!(!done.is_error, "{}", done.content);
        assert!(done.content.contains("status: idle"), "{}", done.content);
        let echoed = execute("shell_input", &json!({"text": "echo %answer%"}), &mut ctx);
        assert!(!echoed.is_error, "{}", echoed.content);
        assert!(echoed.content.contains("42"), "{}", echoed.content);
        let kill = execute("shell_signal", &json!({"signal": "kill"}), &mut ctx);
        assert!(!kill.is_error, "{}", kill.content);
        assert!(
            kill.content.contains("killed the shell"),
            "{}",
            kill.content
        );
        let missing = execute("shell_signal", &json!({}), &mut ctx);
        assert!(missing.is_error, "{}", missing.content);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn glob_matching_supports_double_star_and_questions() {
        assert!(glob_match("**/*.rs", "src/main.rs"));
        assert!(glob_match("src/*.rs", "src/main.rs"));
        assert!(!glob_match("src/*.rs", "src/deep/main.rs"));
        assert!(glob_match("a?c.txt", "abc.txt"));
        assert!(!glob_match("a?c.txt", "ac.txt"));
    }

    #[test]
    fn read_write_edit_glob_grep_round_trip() {
        let root = temp_root("files");
        let config = Config::default();
        let mut todos = Vec::new();
        let mut background = BackgroundTasks::default();
        let mut shell = PersistentShell::new(root.clone());
        let mut ctx = context(&root, &config, &mut todos, &mut background, &mut shell);
        assert!(
            !execute(
                "write",
                &json!({"path": "notes/a.txt", "content": "one\ntwo\nthree\n"}),
                &mut ctx
            )
            .is_error
        );
        let read = execute(
            "read",
            &json!({"path": "notes/a.txt", "offset": 2, "limit": 1}),
            &mut ctx,
        );
        assert_eq!(read.content, "   2: two\n… (truncated at line 3)\n");
        let edit = execute(
            "edit",
            &json!({"path": "notes/a.txt", "old": "two", "new": "TWO"}),
            &mut ctx,
        );
        assert!(!edit.is_error);
        let glob = execute("glob", &json!({"pattern": "**/*.txt"}), &mut ctx);
        assert_eq!(glob.content, "notes/a.txt");
        let grep = execute("grep", &json!({"pattern": "TWO"}), &mut ctx);
        assert_eq!(grep.content, "notes/a.txt:2: TWO");
        let outside = execute("read", &json!({"path": "../outside.txt"}), &mut ctx);
        assert!(outside.is_error);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edit_reports_ambiguous_matches() {
        let root = temp_root("edit");
        let config = Config::default();
        let mut todos = Vec::new();
        let mut background = BackgroundTasks::default();
        let mut shell = PersistentShell::new(root.clone());
        let mut ctx = context(&root, &config, &mut todos, &mut background, &mut shell);
        execute(
            "write",
            &json!({"path": "a.txt", "content": "x x"}),
            &mut ctx,
        );
        let result = execute(
            "edit",
            &json!({"path": "a.txt", "old": "x", "new": "y"}),
            &mut ctx,
        );
        assert!(result.is_error);
        assert!(result.content.contains("2 times"));
        let result = execute(
            "edit",
            &json!({"path": "a.txt", "old": "x", "new": "y", "replace_all": true}),
            &mut ctx,
        );
        assert!(!result.is_error);
        let read = execute("read", &json!({"path": "a.txt"}), &mut ctx);
        assert!(read.content.contains("y y"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn todo_skill_and_memory_tools_work() {
        let root = temp_root("todo");
        let config = Config::default();
        let mut todos = Vec::new();
        let mut background = BackgroundTasks::default();
        let mut shell = PersistentShell::new(root.clone());
        let mut ctx = context(&root, &config, &mut todos, &mut background, &mut shell);
        let result = execute(
            "todo",
            &json!({"items": [{"text": "first"}, {"text": "second", "done": true}]}),
            &mut ctx,
        );
        assert_eq!(result.content, "[ ] first\n[x] second");
        let written = execute(
            "memory",
            &json!({"action": "write", "name": "note1", "content": "project fact"}),
            &mut ctx,
        );
        assert!(!written.is_error, "{}", written.content);
        assert!(written.content.contains("project"));
        let read = execute(
            "memory",
            &json!({"action": "read", "name": "note1"}),
            &mut ctx,
        );
        assert_eq!(read.content, "project fact");
        let listed = execute("memory", &json!({"action": "list"}), &mut ctx);
        assert!(
            listed.content.contains("project/note1"),
            "{}",
            listed.content
        );
        assert_eq!(todos.len(), 2);
        let _ = fs::remove_dir_all(memory::dir_for(&root, memory::Scope::Project));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn todo_phases_group_and_updates_patch_statuses() {
        let root = temp_root("todo-phases");
        let config = Config::default();
        let mut todos = Vec::new();
        let mut background = BackgroundTasks::default();
        let mut shell = PersistentShell::new(root.clone());
        let mut ctx = context(&root, &config, &mut todos, &mut background, &mut shell);
        let listed = execute(
            "todo",
            &json!({
                "phases": [
                    {"name": "Plan", "items": ["read code", {"text": "design", "status": "done"}]},
                    {"name": "Build", "items": [{"text": "write", "status": "in_progress"}, {"text": "test"}]}
                ]
            }),
            &mut ctx,
        );
        assert!(!listed.is_error, "{}", listed.content);
        assert_eq!(
            listed.content,
            "## Plan\n  [ ] read code\n  [x] design\n## Build\n  [~] write\n  [ ] test"
        );
        assert_eq!(ctx.todos.len(), 4);
        assert_eq!(ctx.todos[0].phase.as_deref(), Some("Plan"));
        assert_eq!(ctx.todos[2].status, TodoStatus::InProgress);

        let updated = execute(
            "todo",
            &json!({"updates": [
                {"text": "read code", "status": "done"},
                {"text": "test", "status": "in_progress"}
            ]}),
            &mut ctx,
        );
        assert!(!updated.is_error, "{}", updated.content);
        assert_eq!(ctx.todos.len(), 4);
        assert_eq!(ctx.todos[0].status, TodoStatus::Done);
        assert_eq!(ctx.todos[3].status, TodoStatus::InProgress);
        assert!(
            updated
                .content
                .contains("## Build\n  [~] write\n  [~] test")
        );

        let missing = execute(
            "todo",
            &json!({"updates": [{"text": "nope", "status": "done"}]}),
            &mut ctx,
        );
        assert!(missing.is_error);
        assert!(missing.content.contains("unknown todo item: nope"));
        assert_eq!(ctx.todos[2].status, TodoStatus::InProgress);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn todo_items_read_the_legacy_done_format() {
        let old: TodoItem = serde_json::from_str(r#"{"text":"legacy","done":true}"#).unwrap();
        assert_eq!(old.status, TodoStatus::Done);
        assert_eq!(old.phase, None);
        let open: TodoItem = serde_json::from_str(r#"{"text":"open","done":false}"#).unwrap();
        assert_eq!(open.status, TodoStatus::Pending);
        let phased: TodoItem =
            serde_json::from_str(r#"{"text":"ship","status":"in_progress","phase":"0.4.0"}"#)
                .unwrap();
        assert_eq!(phased.status, TodoStatus::InProgress);
        assert_eq!(phased.phase.as_deref(), Some("0.4.0"));
        let json = serde_json::to_string(&phased).unwrap();
        assert!(json.contains("\"status\":\"in_progress\""), "{json}");
        assert!(!json.contains("\"done\""), "{json}");
    }

    #[test]
    fn shell_runs_and_captures_exit_code() {
        let root = temp_root("shell");
        let config = Config::default();
        let mut todos = Vec::new();
        let mut background = BackgroundTasks::default();
        let mut shell = PersistentShell::new(root.clone());
        let mut ctx = context(&root, &config, &mut todos, &mut background, &mut shell);
        let result = execute("shell", &json!({"command": "echo hello-shell"}), &mut ctx);
        assert!(!result.is_error, "{}", result.content);
        assert!(result.content.contains("exit: 0"));
        assert!(result.content.contains("hello-shell"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn background_shell_reports_output_and_can_be_killed() {
        let root = temp_root("background");
        let config = Config::default();
        let mut todos = Vec::new();
        let mut background = BackgroundTasks::default();
        let mut shell = PersistentShell::new(root.clone());
        let mut ctx = context(&root, &config, &mut todos, &mut background, &mut shell);
        let started = execute(
            "shell",
            &json!({"command": "echo bg-line && ping -n 3 127.0.0.1 >nul", "background": true}),
            &mut ctx,
        );
        assert!(!started.is_error);
        let id: u64 = started
            .content
            .split_whitespace()
            .last()
            .unwrap()
            .parse()
            .unwrap();
        thread::sleep(Duration::from_millis(600));
        let output = execute("bash_output", &json!({"task_id": id}), &mut ctx);
        assert!(output.content.contains("bg-line"), "{}", output.content);
        let killed = execute("bash_kill", &json!({"task_id": id}), &mut ctx);
        assert!(killed.content.contains("killed"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn task_tools_report_missing_subagents_and_empty_messages() {
        let root = temp_root("tasktools");
        let config = Config::default();
        let mut todos = Vec::new();
        let mut background = BackgroundTasks::default();
        let mut shell = PersistentShell::new(root.clone());
        let mut ctx = context(&root, &config, &mut todos, &mut background, &mut shell);
        let missing = execute("task_output", &json!({"task_id": 99}), &mut ctx);
        assert!(missing.is_error);
        assert!(missing.content.contains("no background subagent 99"));
        let empty = execute(
            "task_send",
            &json!({"task_id": 99, "message": "  "}),
            &mut ctx,
        );
        assert!(empty.is_error);
        assert!(empty.content.contains("empty `message`"));
        let cancel = execute("task_cancel", &json!({"task_id": 99}), &mut ctx);
        assert!(cancel.is_error);
        assert!(cancel.content.contains("no background subagent 99"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn shell_honours_the_context_cancel_callback() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let root = temp_root("shellctxcancel");
        let config = Config::default();
        let mut todos = Vec::new();
        let mut background = BackgroundTasks::default();
        let mut shell = PersistentShell::new(root.clone());
        let flag = Arc::new(AtomicBool::new(false));
        let flag_clone = Arc::clone(&flag);
        let cancel = move || flag_clone.load(Ordering::SeqCst);
        let setter = thread::spawn(move || {
            thread::sleep(Duration::from_millis(200));
            flag.store(true, Ordering::SeqCst);
        });
        let started = Instant::now();
        let outcome = {
            let mut ctx = ToolContext {
                root: root.clone(),
                config: &config,
                bridge: None,
                todos: &mut todos,
                background: &mut background,
                shell: &mut shell,
                cancel: Some(&cancel),
                tick: None,
                interactive: true,
            };
            execute(
                "shell",
                &json!({"command": "ping -n 30 127.0.0.1 >nul"}),
                &mut ctx,
            )
        };
        setter.join().unwrap();
        assert!(outcome.is_error, "{}", outcome.content);
        assert!(outcome.content.contains("cancelled"), "{}", outcome.content);
        assert!(started.elapsed() < Duration::from_secs(5));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn background_tasks_report_finished_events_once() {
        let root = temp_root("bgevent");
        let mut background = BackgroundTasks::default();
        let id = background.spawn(&root, "echo bg-done").unwrap();
        assert_eq!(background.running_count(), 1);
        let mut events = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while events.is_empty() && Instant::now() < deadline {
            events = background.drain_finished();
            if events.is_empty() {
                thread::sleep(Duration::from_millis(50));
            }
        }
        assert_eq!(events.len(), 1, "one finished event");
        assert_eq!(events[0].id, id);
        assert_eq!(events[0].status, "exited 0");
        assert!(!events[0].agent);
        assert!(events[0].tail.contains("bg-done"), "{}", events[0].tail);
        assert!(background.drain_finished().is_empty());
        assert_eq!(background.running_count(), 0);
        let _ = fs::remove_dir_all(&root);
    }

    fn serve_once(status: &'static str, content_type: &'static str, body: &'static str) -> u16 {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buffer = [0u8; 2048];
                let mut request = Vec::new();
                loop {
                    match stream.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(read) => {
                            request.extend_from_slice(&buffer[..read]);
                            if request.windows(4).any(|window| window == b"\r\n\r\n") {
                                break;
                            }
                        }
                    }
                }
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        port
    }

    #[test]
    fn webfetch_converts_html_and_guards_local_urls_and_errors() {
        let root = temp_root("webfetch");
        let mut config = Config::default();
        let mut todos = Vec::new();
        let mut background = BackgroundTasks::default();
        let mut shell = PersistentShell::new(root.clone());
        {
            let mut ctx = context(&root, &config, &mut todos, &mut background, &mut shell);
            let bad_scheme = execute("webfetch", &json!({"url": "file:///C:/x"}), &mut ctx);
            assert!(bad_scheme.is_error);
            assert!(
                bad_scheme.content.contains("http"),
                "{}",
                bad_scheme.content
            );
            let blocked = execute("webfetch", &json!({"url": "http://127.0.0.1:1/"}), &mut ctx);
            assert!(blocked.is_error);
            assert!(blocked.content.contains("local"), "{}", blocked.content);
            let bad_format = execute(
                "webfetch",
                &json!({"url": "http://127.0.0.1:1/", "format": "pdf"}),
                &mut ctx,
            );
            assert!(bad_format.is_error);
            assert!(
                bad_format.content.contains("format"),
                "{}",
                bad_format.content
            );
        }
        config.allow_local = true;
        let mut ctx = context(&root, &config, &mut todos, &mut background, &mut shell);
        let port = serve_once(
            "200 OK",
            "text/html; charset=utf-8",
            "<h1>Hello &amp; bye</h1><p>Body <b>text</b></p><script>x()</script>",
        );
        let md = execute(
            "webfetch",
            &json!({"url": format!("http://127.0.0.1:{port}/")}),
            &mut ctx,
        );
        assert!(!md.is_error, "{}", md.content);
        assert!(md.content.contains("# Hello & bye"), "{}", md.content);
        assert!(md.content.contains("**text**"), "{}", md.content);
        assert!(!md.content.contains("<script"), "{}", md.content);
        let port = serve_once("200 OK", "text/html", "<h1>Hello</h1><p>Body</p>");
        let text = execute(
            "webfetch",
            &json!({"url": format!("http://127.0.0.1:{port}/"), "format": "text"}),
            &mut ctx,
        );
        assert!(!text.is_error, "{}", text.content);
        assert!(text.content.contains("Hello"), "{}", text.content);
        assert!(!text.content.contains('<'), "{}", text.content);
        let port = serve_once("404 Not Found", "text/plain", "missing page");
        let missing = execute(
            "webfetch",
            &json!({"url": format!("http://127.0.0.1:{port}/")}),
            &mut ctx,
        );
        assert!(missing.is_error);
        assert!(missing.content.contains("HTTP 404"), "{}", missing.content);
        assert!(
            missing.content.contains("missing page"),
            "{}",
            missing.content
        );
        let _ = fs::remove_dir_all(&root);
    }
}
