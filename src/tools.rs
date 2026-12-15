use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::bridge::Bridge;
use crate::cancel;
use crate::config::Config;
use crate::provider::ToolSpec;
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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TodoItem {
    pub text: String,
    #[serde(default)]
    pub done: bool,
}

#[derive(Default)]
pub struct BackgroundTasks {
    next_id: u64,
    tasks: HashMap<u64, BgTask>,
}

struct BgTask {
    child: Child,
    stdout: Arc<Mutex<Vec<u8>>>,
    stderr: Arc<Mutex<Vec<u8>>>,
    status: Option<String>,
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
            task.status = Some(if status.success() {
                "exited 0".to_owned()
            } else {
                format!("exited {}", status.code().unwrap_or(-1))
            });
        }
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
        let text = if err.is_empty() {
            out
        } else if out.is_empty() {
            err
        } else {
            format!("{out}{err}")
        };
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
    }
}

fn kill_tree(child: &mut Child) {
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

fn decode_output(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => decode_codepage(bytes, windows::Win32::Globalization::CP_OEMCP),
    }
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

pub struct ToolContext<'a> {
    pub root: PathBuf,
    pub config: &'a Config,
    pub bridge: Option<&'a mut Bridge>,
    pub todos: &'a mut Vec<TodoItem>,
    pub background: &'a mut BackgroundTasks,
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
        "todo" => tool_todo(args, ctx),
        "skill" => tool_skill(args),
        "memory" => tool_memory(args),
        "bash_output" => tool_bash_output(args, ctx),
        "bash_kill" => tool_bash_kill(args, ctx),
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
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("cannot create {}: {err}", parent.display()))?;
    }
    fs::write(&path, &content).map_err(|err| format!("cannot write {}: {err}", path.display()))?;
    Ok(format!(
        "wrote {} bytes to {}",
        content.len(),
        display_relative(&ctx.root, &path)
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
    Ok(format!("edited {}", display_relative(&ctx.root, &path)))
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
        bridge.pane_run(&command)?;
        let target = bridge.linked;
        let deadline = Instant::now() + Duration::from_secs(120);
        let mut finished = None;
        while Instant::now() < deadline {
            if cancel::poll() {
                return Err("cancelled".to_owned());
            }
            if let Some(event) = bridge.poll_event() {
                if event["event"].as_str() == Some("command_finished") {
                    let pane = event["params"]["pane"].as_u64();
                    if target.is_none() || pane == target {
                        finished = Some(event);
                        break;
                    }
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
        if let Ok(pane) = bridge.context_pane() {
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
        .unwrap_or(30_000)
        .clamp(1_000, 600_000);
    run_shell_blocking(
        &ctx.root,
        &command,
        Duration::from_millis(timeout_ms),
        ctx.interactive,
    )
}

fn run_shell_blocking(
    root: &Path,
    command: &str,
    timeout: Duration,
    interactive: bool,
) -> Result<String, String> {
    let mut child = shell_command(root, command)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("cannot start command: {err}"))?;
    let output = Arc::new(Mutex::new(Vec::new()));
    let errors = Arc::new(Mutex::new(Vec::new()));
    let mut readers = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        let sink = Arc::clone(&output);
        readers.push(thread::spawn(move || {
            let _ = std::io::copy(&mut stdout.take(4_000_000), &mut Sink::new(sink));
        }));
    }
    if let Some(stderr) = child.stderr.take() {
        let sink = Arc::clone(&errors);
        readers.push(thread::spawn(move || {
            let _ = std::io::copy(&mut stderr.take(4_000_000), &mut Sink::new(sink));
        }));
    }
    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let mut cancelled = false;
    let status = loop {
        match child.try_wait().map_err(|err| err.to_string())? {
            Some(status) => break status,
            None => {
                let stop = if interactive {
                    cancel::poll()
                } else {
                    cancel::requested()
                };
                if stop {
                    cancelled = true;
                    kill_tree(&mut child);
                    break child.wait().map_err(|err| err.to_string())?;
                }
                if Instant::now() >= deadline {
                    timed_out = true;
                    kill_tree(&mut child);
                    break child.wait().map_err(|err| err.to_string())?;
                }
                thread::sleep(Duration::from_millis(20));
            }
        }
    };
    for reader in readers {
        let _ = reader.join();
    }
    if cancelled {
        return Err("cancelled".to_owned());
    }
    let out = decode_output(&output.lock().map(|guard| guard.clone()).unwrap_or_default());
    let err = decode_output(&errors.lock().map(|guard| guard.clone()).unwrap_or_default());
    let text = if err.is_empty() {
        out
    } else if out.is_empty() {
        err
    } else {
        format!("{out}{err}")
    };
    let mut result = format!(
        "exit: {}\n{}",
        status.code().unwrap_or(-1),
        tail_chars(&text, 16_000)
    );
    if timed_out {
        result = format!("timed out after {} ms\n{result}", timeout.as_millis());
    }
    Ok(result)
}

struct Sink {
    output: Arc<Mutex<Vec<u8>>>,
}

impl Sink {
    fn new(output: Arc<Mutex<Vec<u8>>>) -> Sink {
        Sink { output }
    }
}

impl Write for Sink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if let Ok(mut guard) = self.output.lock() {
            guard.extend_from_slice(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn tail_chars(text: &str, limit: usize) -> String {
    let count = text.chars().count();
    if count <= limit {
        return text.to_owned();
    }
    let skip = count - limit;
    let tail: String = text.chars().skip(skip).collect();
    format!("…{tail}")
}

fn tool_todo(args: &Value, ctx: &mut ToolContext<'_>) -> Result<String, String> {
    let items = args
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing array argument `items`".to_owned())?;
    let mut list = Vec::new();
    for item in items {
        if let Some(text) = item.as_str() {
            list.push(TodoItem {
                text: text.to_owned(),
                done: false,
            });
        } else if let Some(object) = item.as_object() {
            let text = object
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| "todo item needs `text`".to_owned())?;
            list.push(TodoItem {
                text: text.to_owned(),
                done: object.get("done").and_then(Value::as_bool).unwrap_or(false),
            });
        }
    }
    *ctx.todos = list;
    Ok(render_todos(ctx.todos))
}

pub fn render_todos(todos: &[TodoItem]) -> String {
    if todos.is_empty() {
        return "(no todos)".to_owned();
    }
    todos
        .iter()
        .map(|item| format!("[{}] {}", if item.done { "x" } else { " " }, item.text))
        .collect::<Vec<_>>()
        .join("\n")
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

fn tool_memory(args: &Value) -> Result<String, String> {
    let action = arg_str(args, "action")?;
    match action.as_str() {
        "list" => {
            let list = memory::list();
            if list.is_empty() {
                Ok("no notes".to_owned())
            } else {
                Ok(list.join("\n"))
            }
        }
        "read" => {
            let name = arg_str(args, "name")?;
            memory::read(&name)
        }
        "write" => {
            let name = arg_str(args, "name")?;
            let content = arg_str(args, "content")?;
            memory::write(&name, &content)?;
            Ok(format!("saved note `{name}`"))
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
            name: "todo".to_owned(),
            description: "Replace the session todo list.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "items": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "text": {"type": "string"},
                                "done": {"type": "boolean"}
                            },
                            "required": ["text"]
                        }
                    }
                },
                "required": ["items"]
            }),
        },
        ToolSpec {
            name: "task".to_owned(),
            description: "Delegate a self-contained task to a subagent with its own context and tools; returns its final answer.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "prompt": {"type": "string"},
                    "description": {"type": "string"}
                },
                "required": ["prompt"]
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
            description: "List, read or write durable memory notes.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["list", "read", "write"]},
                    "name": {"type": "string"},
                    "content": {"type": "string"}
                },
                "required": ["action"]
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
    ) -> ToolContext<'a> {
        ToolContext {
            root: root.to_path_buf(),
            config,
            bridge: None,
            todos,
            background,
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
        let result =
            run_shell_blocking(&root, "echo привет", Duration::from_secs(10), false).unwrap();
        assert!(result.contains("привет"), "{result}");
        let result =
            run_shell_blocking(&root, "nonexistent_cmd_xyz", Duration::from_secs(10), false)
                .unwrap();
        assert!(!result.contains('\u{fffd}'), "{result}");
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
        let mut ctx = context(&root, &config, &mut todos, &mut background);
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
        let mut ctx = context(&root, &config, &mut todos, &mut background);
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
        let mut ctx = context(&root, &config, &mut todos, &mut background);
        let result = execute(
            "todo",
            &json!({"items": [{"text": "first"}, {"text": "second", "done": true}]}),
            &mut ctx,
        );
        assert_eq!(result.content, "[ ] first\n[x] second");
        assert_eq!(todos.len(), 2);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn shell_runs_and_captures_exit_code() {
        let root = temp_root("shell");
        let config = Config::default();
        let mut todos = Vec::new();
        let mut background = BackgroundTasks::default();
        let mut ctx = context(&root, &config, &mut todos, &mut background);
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
        let mut ctx = context(&root, &config, &mut todos, &mut background);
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
}
