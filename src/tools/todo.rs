use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::ToolContext;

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

pub(super) fn tool_todo(args: &Value, ctx: &mut ToolContext<'_>) -> Result<String, String> {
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
