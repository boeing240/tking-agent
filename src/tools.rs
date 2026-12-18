mod fs;
mod misc;
mod process;
mod specs;
mod todo;

#[cfg(test)]
mod tests;

pub use fs::{glob_match, resolve};
pub use process::{BackgroundTasks, BgEvent, PersistentShell, tail_chars};
pub(crate) use process::{decode_output, kill_tree};
pub use specs::specs;
pub use todo::{TodoItem, TodoStatus, render_todos};

use std::path::PathBuf;

use serde_json::Value;

use crate::bridge::Bridge;
use crate::config::Config;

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
        "read" => fs::tool_read(args, ctx),
        "write" => fs::tool_write(args, ctx),
        "edit" => fs::tool_edit(args, ctx),
        "glob" => fs::tool_glob(args, ctx),
        "grep" => fs::tool_grep(args, ctx),
        "shell" => process::tool_shell(args, ctx),
        "shell_input" => process::tool_shell_input(args, ctx),
        "shell_signal" => process::tool_shell_signal(args, ctx),
        "todo" => todo::tool_todo(args, ctx),
        "skill" => misc::tool_skill(args),
        "memory" => misc::tool_memory(args, ctx),
        "bash_output" => process::tool_bash_output(args, ctx),
        "bash_kill" => process::tool_bash_kill(args, ctx),
        "task_output" => misc::tool_task_output(args, ctx),
        "task_send" => misc::tool_task_send(args, ctx),
        "task_cancel" => misc::tool_task_cancel(args, ctx),
        "webfetch" => misc::tool_webfetch(args, ctx),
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
