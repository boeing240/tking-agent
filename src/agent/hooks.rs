use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::config::HookConfig;
use crate::provider::ToolCall;
use crate::tools::{self, ToolOutcome};
use crate::tui::Tui;

use super::Agent;
use super::chat::truncate_chars;

impl Agent {
    pub(super) fn run_pre_tool_hooks(&self, call: &ToolCall, tui: &mut Tui) -> Result<(), String> {
        for hook in self
            .config
            .hooks
            .pre_tool
            .iter()
            .filter(|hook| hook.matches(&call.name))
        {
            let run = run_hook(&self.root, hook, "pre_tool", call, None);
            if let Some(error) = run.error {
                tui.print_line(&format!(
                    "⚠ pre_tool hook blocked {}: {}{}",
                    call.name,
                    hook_preview(&error),
                    hook_detail(&run.output)
                ));
                return Err(if run.output.is_empty() {
                    format!("blocked by pre_tool hook: {error}")
                } else {
                    format!("blocked by pre_tool hook: {error}: {}", run.output)
                });
            }
            if run.exit_code != Some(0) {
                let code = run.exit_code.unwrap_or(-1);
                let reason = if run.output.is_empty() {
                    format!("blocked by pre_tool hook (exit {code})")
                } else {
                    format!("blocked by pre_tool hook (exit {code}): {}", run.output)
                };
                tui.print_line(&format!(
                    "⚠ pre_tool hook blocked {} (exit {code}){}",
                    call.name,
                    hook_detail(&run.output)
                ));
                return Err(reason);
            }
            if !run.output.is_empty() {
                tui.print_line(&format!(
                    "hook pre_tool {} · {}",
                    call.name,
                    hook_preview(&run.output)
                ));
            }
        }
        Ok(())
    }

    pub(super) fn run_post_tool_hooks(
        &self,
        call: &ToolCall,
        outcome: &ToolOutcome,
        tui: &mut Tui,
    ) {
        for hook in self
            .config
            .hooks
            .post_tool
            .iter()
            .filter(|hook| hook.matches(&call.name))
        {
            let run = run_hook(&self.root, hook, "post_tool", call, Some(outcome));
            if let Some(error) = run.error {
                let detail = hook_detail(&run.output);
                tui.print_line(&format!(
                    "⚠ post_tool hook failed for {}: {}{detail}",
                    call.name,
                    hook_preview(&error)
                ));
                continue;
            }
            if run.exit_code != Some(0) {
                let code = run.exit_code.unwrap_or(-1);
                tui.print_line(&format!(
                    "⚠ post_tool hook failed for {} (exit {code}){}",
                    call.name,
                    hook_detail(&run.output)
                ));
                continue;
            }
            if !run.output.is_empty() {
                tui.print_line(&format!(
                    "hook post_tool {} · {}",
                    call.name,
                    hook_preview(&run.output)
                ));
            }
        }
    }
}

const HOOK_OUTPUT_LIMIT: usize = 2_000;
const HOOK_FEED_LINE_LIMIT: usize = 160;

struct HookRun {
    exit_code: Option<i32>,
    output: String,
    error: Option<String>,
}

fn hook_payload(event: &str, call: &ToolCall, outcome: Option<&ToolOutcome>) -> String {
    let arguments: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
    let mut payload = json!({
        "hook": event,
        "tool": call.name,
        "arguments": arguments,
    });
    if let Some(outcome) = outcome {
        payload["result"] = json!({
            "ok": !outcome.is_error,
            "is_error": outcome.is_error,
            "output": truncate_chars(&outcome.content, HOOK_OUTPUT_LIMIT),
        });
    }
    serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_owned())
}

fn run_hook(
    root: &Path,
    hook: &HookConfig,
    event: &str,
    call: &ToolCall,
    outcome: Option<&ToolOutcome>,
) -> HookRun {
    use std::os::windows::process::CommandExt;
    let payload = hook_payload(event, call, outcome);
    let mut command = Command::new("cmd");
    command
        .arg("/S")
        .arg("/C")
        .raw_arg(format!("\"chcp 65001>nul & {}\"", hook.command))
        .current_dir(root)
        .creation_flags(0x0800_0000)
        .env("TKING_AGENT_HOOK_EVENT", event)
        .env("TKING_AGENT_TOOL", &call.name)
        .env("TKING_AGENT_TOOL_ARGS", &call.arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(outcome) = outcome {
        command.env(
            "TKING_AGENT_TOOL_OK",
            if outcome.is_error { "false" } else { "true" },
        );
        command.env(
            "TKING_AGENT_TOOL_OUTPUT",
            truncate_chars(&outcome.content.replace('\0', " "), HOOK_OUTPUT_LIMIT),
        );
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) => {
            return HookRun {
                exit_code: None,
                output: String::new(),
                error: Some(format!("cannot start hook: {err}")),
            };
        }
    };
    if let Some(mut stdin) = child.stdin.take() {
        thread::spawn(move || {
            use std::io::Write;
            let _ = stdin.write_all(payload.as_bytes());
            let _ = stdin.flush();
        });
    }
    let (tx, rx) = mpsc::channel::<(u8, Vec<u8>)>();
    if let Some(mut pipe) = child.stdout.take() {
        let tx = tx.clone();
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            let _ = tx.send((0, bytes));
        });
    }
    if let Some(mut pipe) = child.stderr.take() {
        let tx = tx.clone();
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            let _ = tx.send((1, bytes));
        });
    }
    drop(tx);
    let timeout_ms = hook.timeout_ms.max(1);
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let mut timed_out = false;
    let mut wait_error = None;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(err) => {
                wait_error = Some(format!("cannot wait for hook: {err}"));
                break None;
            }
        }
        if Instant::now() >= deadline {
            timed_out = true;
            break None;
        }
        thread::sleep(Duration::from_millis(10));
    };
    if timed_out || wait_error.is_some() {
        tools::kill_tree(&mut child);
    }
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let drain_deadline = deadline.max(Instant::now() + Duration::from_millis(200));
    let mut received = 0;
    while received < 2 {
        let remaining = drain_deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match rx.recv_timeout(remaining) {
            Ok((0, bytes)) => {
                stdout = bytes;
                received += 1;
            }
            Ok((_, bytes)) => {
                stderr = bytes;
                received += 1;
            }
            Err(_) => break,
        }
    }
    let mut output = tools::decode_output(&stdout);
    let stderr = tools::decode_output(&stderr);
    if !stderr.trim().is_empty() {
        if !output.trim().is_empty() {
            output.push('\n');
        }
        output.push_str(&stderr);
    }
    let output = truncate_chars(output.trim(), HOOK_OUTPUT_LIMIT);
    HookRun {
        exit_code: status.and_then(|status| status.code()),
        output,
        error: wait_error.or_else(|| timed_out.then(|| format!("timed out after {timeout_ms} ms"))),
    }
}

fn hook_preview(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    truncate_chars(line, HOOK_FEED_LINE_LIMIT)
}

fn hook_detail(output: &str) -> String {
    if output.trim().is_empty() {
        String::new()
    } else {
        format!(" · {}", hook_preview(output))
    }
}
