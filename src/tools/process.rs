use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::misc::cancel_check;
use super::{ToolContext, arg_bool, arg_str, arg_u64};
use crate::cancel;
use crate::subagent::BackgroundAgent;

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

pub(super) fn strip_prompt_tokens(text: &str) -> String {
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

pub(super) fn decode_codepage(bytes: &[u8], codepage: u32) -> String {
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

pub(super) struct ShellProcess {
    child: Child,
    stdin: ChildStdin,
    output: Arc<Mutex<Vec<u8>>>,
    pid: u32,
}

pub struct PersistentShell {
    root: PathBuf,
    pub(super) inner: Option<ShellProcess>,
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

pub(super) fn tool_shell(args: &Value, ctx: &mut ToolContext<'_>) -> Result<String, String> {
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

pub(super) fn tool_shell_input(args: &Value, ctx: &mut ToolContext<'_>) -> Result<String, String> {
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

pub(super) fn tool_shell_signal(args: &Value, ctx: &mut ToolContext<'_>) -> Result<String, String> {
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

pub(super) fn tool_bash_output(args: &Value, ctx: &mut ToolContext<'_>) -> Result<String, String> {
    let id = arg_u64(args, "task_id")?;
    let text = ctx.background.output(id)?;
    Ok(tail_chars(&text, 16_000))
}

pub(super) fn tool_bash_kill(args: &Value, ctx: &mut ToolContext<'_>) -> Result<String, String> {
    let id = arg_u64(args, "task_id")?;
    ctx.background.kill(id)
}
