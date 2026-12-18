use serde_json::Value;

use super::{ToolContext, arg_str, arg_u64};
use crate::cancel;
use crate::web;
use crate::{memory, skills};

pub(super) fn tool_skill(args: &Value) -> Result<String, String> {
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

pub(super) fn tool_memory(args: &Value, ctx: &mut ToolContext<'_>) -> Result<String, String> {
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

pub(super) fn tool_task_output(args: &Value, ctx: &mut ToolContext<'_>) -> Result<String, String> {
    let id = arg_u64(args, "task_id")?;
    ctx.background.agent_output(id)
}

pub(super) fn tool_task_send(args: &Value, ctx: &mut ToolContext<'_>) -> Result<String, String> {
    let id = arg_u64(args, "task_id")?;
    let message = arg_str(args, "message")?;
    if message.trim().is_empty() {
        return Err("empty `message`".to_owned());
    }
    ctx.background.agent_send(id, &message)
}

pub(super) fn tool_task_cancel(args: &Value, ctx: &mut ToolContext<'_>) -> Result<String, String> {
    let id = arg_u64(args, "task_id")?;
    ctx.background.agent_cancel(id)
}

pub(super) fn cancel_check<'a>(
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

pub(super) fn tool_webfetch(args: &Value, ctx: &mut ToolContext<'_>) -> Result<String, String> {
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
