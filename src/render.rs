use std::time::Duration;

use serde_json::Value;

use crate::tools::ToolOutcome;
use crate::truncate_chars;
use crate::tui::{Theme, char_width, paint};

const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
const PREVIEW_LINES: usize = 6;
const PREVIEW_CHARS: usize = 120;

pub fn spinner_frame(tick: usize) -> char {
    SPINNER[tick % SPINNER.len()]
}

pub fn format_elapsed(elapsed: Duration) -> String {
    let secs = elapsed.as_secs_f64();
    if secs < 60.0 {
        format!("{secs:.1}s")
    } else {
        let total = elapsed.as_secs();
        format!("{}m{:02}s", total / 60, total % 60)
    }
}

pub fn strip_ansi(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(ch);
    }
    out
}

pub fn visible_width(text: &str) -> usize {
    strip_ansi(text).chars().map(char_width).sum()
}

fn render_inline(text: &str, theme: &Theme) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    let mut bold = false;
    let mut code = false;
    let mut buffer = String::new();
    let flush = |out: &mut String, buffer: &mut String, bold: bool, code: bool| {
        if buffer.is_empty() {
            return;
        }
        if code {
            out.push_str(&paint(buffer, theme.accent));
        } else if bold {
            out.push_str("\x1b[1m");
            out.push_str(buffer);
            out.push_str("\x1b[22m");
        } else {
            out.push_str(buffer);
        }
        buffer.clear();
    };
    while let Some(ch) = chars.next() {
        if !code && ch == '*' && chars.peek() == Some(&'*') {
            chars.next();
            flush(&mut out, &mut buffer, bold, code);
            bold = !bold;
            continue;
        }
        if ch == '`' {
            flush(&mut out, &mut buffer, bold, code);
            code = !code;
            continue;
        }
        buffer.push(ch);
    }
    flush(&mut out, &mut buffer, bold, code);
    out
}

pub struct MarkdownLite {
    pending: String,
    in_code: bool,
}

impl Default for MarkdownLite {
    fn default() -> MarkdownLite {
        MarkdownLite::new()
    }
}

impl MarkdownLite {
    pub fn new() -> MarkdownLite {
        MarkdownLite {
            pending: String::new(),
            in_code: false,
        }
    }

    pub fn in_code(&self) -> bool {
        self.in_code
    }

    pub fn feed(&mut self, chunk: &str, theme: &Theme) -> String {
        self.pending.push_str(chunk);
        let mut out = String::new();
        while let Some(index) = self.pending.find('\n') {
            let line: String = self.pending.drain(..=index).collect();
            let line = line.trim_end_matches(['\r', '\n']);
            if let Some(rendered) = self.render_line(line, theme) {
                out.push_str(&rendered);
                out.push('\n');
            }
        }
        out
    }

    pub fn flush(&mut self, theme: &Theme) -> String {
        if self.pending.is_empty() {
            return String::new();
        }
        let line = std::mem::take(&mut self.pending);
        let line = line.trim_end_matches('\r');
        let mut out = String::new();
        if let Some(rendered) = self.render_line(line, theme) {
            out.push_str(&rendered);
            out.push('\n');
        }
        out
    }

    fn render_line(&mut self, line: &str, theme: &Theme) -> Option<String> {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            self.in_code = !self.in_code;
            return None;
        }
        if self.in_code {
            return Some(paint(line, theme.dim));
        }
        let hashes = line.chars().take_while(|ch| *ch == '#').count();
        if (1..=6).contains(&hashes) && line[hashes..].starts_with(' ') {
            let text = line[hashes..].trim_start();
            return Some(paint(
                &format!("\x1b[1m{}\x1b[22m", render_inline(text, theme)),
                theme.accent,
            ));
        }
        let indent_len = line.len() - trimmed.len();
        let (indent, rest) = line.split_at(indent_len);
        if let Some(item) = rest.strip_prefix("- ").or_else(|| rest.strip_prefix("* ")) {
            return Some(format!("{indent}• {}", render_inline(item, theme)));
        }
        Some(render_inline(line, theme))
    }
}

fn one_line(text: &str, limit: usize) -> String {
    let text = text.lines().next().unwrap_or("").trim();
    truncate_chars(text, limit)
}

pub fn tool_call_line(name: &str, args: &str) -> (String, String) {
    let value: Value = serde_json::from_str(args).unwrap_or(Value::Null);
    let get = |key: &str| value.get(key).and_then(Value::as_str).unwrap_or("");
    let detail = match name {
        "shell" => {
            let mut prefix = String::new();
            if value.get("visible").and_then(Value::as_bool) == Some(true) {
                prefix.push_str("visible · ");
            }
            if value.get("background").and_then(Value::as_bool) == Some(true) {
                prefix.push_str("background · ");
            }
            format!("{prefix}{}", one_line(get("command"), 80))
        }
        "edit" | "write" | "read" | "lsp_diagnostics" => one_line(get("path"), 80),
        "lsp_definition" | "lsp_references" | "lsp_hover" => {
            let line = value.get("line").and_then(Value::as_u64).unwrap_or(0);
            let character = value.get("character").and_then(Value::as_u64).unwrap_or(0);
            format!("{}:{line}:{character}", one_line(get("path"), 60))
        }
        "webfetch" => one_line(get("url"), 80),
        "mcp_list_resources" => one_line(get("server"), 80),
        "mcp_read_resource" => {
            let server = get("server");
            let uri = get("uri");
            if server.is_empty() {
                one_line(uri, 80)
            } else {
                format!("{} · {}", one_line(server, 40), one_line(uri, 80))
            }
        }
        "glob" => one_line(get("pattern"), 80),
        "grep" => {
            let path = get("path");
            if path.is_empty() {
                one_line(get("pattern"), 80)
            } else {
                format!("{} · {}", one_line(get("pattern"), 60), one_line(path, 40))
            }
        }
        "task" => {
            let description = get("description");
            let text = if description.is_empty() {
                one_line(get("prompt"), 80)
            } else {
                one_line(description, 80)
            };
            if value.get("background").and_then(Value::as_bool) == Some(true) {
                format!("background · {text}")
            } else {
                text
            }
        }
        "todo" => {
            if let Some(phases) = value["phases"].as_array() {
                let items: usize = phases
                    .iter()
                    .map(|phase| phase["items"].as_array().map(Vec::len).unwrap_or(0))
                    .sum();
                format!("{} phases · {items} items", phases.len())
            } else if let Some(items) = value["items"].as_array() {
                format!("{} items", items.len())
            } else if let Some(updates) = value["updates"].as_array() {
                format!("update {}", updates.len())
            } else {
                "update".to_owned()
            }
        }
        "memory" => format!("{} {}", get("action"), get("name"))
            .trim()
            .to_owned(),
        "skill" => one_line(get("name"), 60),
        "bash_output" | "bash_kill" | "task_output" | "task_cancel" => {
            format!("#{}", value["task_id"].as_u64().unwrap_or(0))
        }
        "task_send" => {
            let id = value["task_id"].as_u64().unwrap_or(0);
            let message = one_line(get("message"), 60);
            if message.is_empty() {
                format!("#{id}")
            } else {
                format!("#{id} · {message}")
            }
        }
        "ask_user" => one_line(get("question"), 80),
        _ => one_line(args, 80),
    };
    (name.to_owned(), detail)
}

fn parse_diff(content: &str) -> Option<(usize, usize)> {
    let start = content.find("(+")?;
    let rest = &content[start + 2..];
    let end = rest.find(')')?;
    let inner = &rest[..end];
    let (added, removed) = inner.split_once(" -")?;
    Some((added.trim().parse().ok()?, removed.trim().parse().ok()?))
}

pub fn tool_result_lines(
    name: &str,
    outcome: &ToolOutcome,
    elapsed: Duration,
) -> (String, String, Vec<String>) {
    let icon = if outcome.is_error { "✗" } else { "✓" }.to_owned();
    let time = format_elapsed(elapsed);
    let content_lines: Vec<&str> = outcome.content.lines().collect();
    let mut preview: Vec<String> = Vec::new();
    let timeout = (name == "shell" && outcome.is_error)
        .then(|| {
            content_lines
                .iter()
                .find_map(|line| line.strip_prefix("timed out after "))
        })
        .flatten();
    let header = if let Some(after) = timeout {
        preview.extend(
            content_lines
                .iter()
                .filter(|line| !line.starts_with("timed out after ") && !line.starts_with("exit: "))
                .map(|line| (*line).to_owned()),
        );
        format!("timed out after {after} · {time}")
    } else if outcome.is_error {
        preview.extend(content_lines.iter().map(|line| (*line).to_owned()));
        format!("error · {time}")
    } else if let Some((added, removed)) = parse_diff(&outcome.content) {
        format!("+{added} -{removed} · {time}")
    } else if name == "shell" {
        match content_lines
            .iter()
            .find_map(|line| line.strip_prefix("exit: "))
        {
            Some(code) => {
                for line in &content_lines {
                    if !line.starts_with("exit: ") {
                        preview.push((*line).to_owned());
                    }
                }
                format!("exit {code} · {time}")
            }
            None => {
                preview.extend(content_lines.iter().map(|line| (*line).to_owned()));
                time.clone()
            }
        }
    } else {
        preview.extend(content_lines.iter().map(|line| (*line).to_owned()));
        if name == "read" {
            format!("{} lines · {time}", content_lines.len())
        } else {
            time.clone()
        }
    };
    let total = preview.len();
    let mut lines: Vec<String> = preview
        .into_iter()
        .take(PREVIEW_LINES)
        .map(|line| truncate_chars(&line, PREVIEW_CHARS))
        .collect();
    if total > PREVIEW_LINES {
        lines.push(format!("… {} more lines", total - PREVIEW_LINES));
    }
    (icon, header, lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn theme() -> Theme {
        Theme {
            fg: None,
            accent: Some((0, 0, 255)),
            dim: Some((128, 128, 128)),
            error: Some((255, 0, 0)),
        }
    }

    #[test]
    fn spinner_cycles_and_elapsed_formats() {
        assert_eq!(spinner_frame(0), '⠋');
        assert_eq!(spinner_frame(10), '⠋');
        assert_ne!(spinner_frame(0), spinner_frame(1));
        assert_eq!(format_elapsed(Duration::from_millis(1250)), "1.2s");
        assert_eq!(format_elapsed(Duration::from_secs(65)), "1m05s");
    }

    #[test]
    fn markdown_streams_lines_and_styles_inline_markers() {
        let theme = theme();
        let mut md = MarkdownLite::new();
        assert_eq!(md.feed("hello", &theme), "");
        assert_eq!(md.flush(&theme), "hello\n");

        let mut md = MarkdownLite::new();
        let rendered = md.feed("# Title\n- item\n**bold** and `code`\n", &theme);
        let plain: Vec<String> = rendered.lines().map(strip_ansi).collect();
        assert_eq!(plain, vec!["Title", "• item", "bold and code"]);
        assert!(rendered.contains("\x1b[1mbold\x1b[22m"));
        assert!(rendered.contains("\x1b[38;2;0;0;255mcode\x1b[0m"));
        assert!(rendered.contains("\x1b[38;2;0;0;255m\x1b[1mTitle\x1b[22m\x1b[0m"));
    }

    #[test]
    fn markdown_code_blocks_toggle_and_skip_fences() {
        let theme = theme();
        let mut md = MarkdownLite::new();
        let rendered = md.feed("```\nlet x = 1;\n```\nafter\n", &theme);
        let plain: Vec<String> = rendered.lines().map(strip_ansi).collect();
        assert_eq!(plain, vec!["let x = 1;", "after"]);
        assert!(rendered.contains("\x1b[38;2;128;128;128mlet x = 1;\x1b[0m"));
        assert!(!md.in_code());
        md.feed("```\npartial", &theme);
        assert!(md.in_code());
        assert_eq!(strip_ansi(&md.flush(&theme)), "partial\n");
    }

    #[test]
    fn visible_width_ignores_ansi_and_counts_wide_characters() {
        assert_eq!(visible_width("привет"), 6);
        assert_eq!(visible_width("日本語"), 6);
        assert_eq!(visible_width("\x1b[1mbold\x1b[22m"), 4);
    }

    #[test]
    fn tool_call_lines_are_human_readable() {
        assert_eq!(
            tool_call_line("shell", r#"{"command":"cargo test"}"#),
            ("shell".to_owned(), "cargo test".to_owned())
        );
        assert_eq!(
            tool_call_line("edit", r#"{"path":"src/tui.rs","old":"a","new":"b"}"#),
            ("edit".to_owned(), "src/tui.rs".to_owned())
        );
        assert_eq!(
            tool_call_line(
                "task",
                r#"{"prompt":"do it","description":"read the repo"}"#
            ),
            ("task".to_owned(), "read the repo".to_owned())
        );
        assert_eq!(
            tool_call_line(
                "task",
                r#"{"prompt":"do it","description":"read the repo","background":true}"#
            ),
            ("task".to_owned(), "background · read the repo".to_owned())
        );
        assert_eq!(
            tool_call_line("task_output", r#"{"task_id":3}"#),
            ("task_output".to_owned(), "#3".to_owned())
        );
        assert_eq!(
            tool_call_line(
                "lsp_definition",
                r#"{"path":"src/lib.rs","line":12,"character":5}"#
            ),
            ("lsp_definition".to_owned(), "src/lib.rs:12:5".to_owned())
        );
        assert_eq!(
            tool_call_line("mcp_list_resources", r#"{"server":"srv"}"#),
            ("mcp_list_resources".to_owned(), "srv".to_owned())
        );
        assert_eq!(
            tool_call_line(
                "mcp_read_resource",
                r#"{"server":"srv","uri":"fixture://note"}"#
            ),
            (
                "mcp_read_resource".to_owned(),
                "srv · fixture://note".to_owned()
            )
        );
        assert_eq!(
            tool_call_line("task_send", r#"{"task_id":3,"message":"continue"}"#),
            ("task_send".to_owned(), "#3 · continue".to_owned())
        );
        assert_eq!(
            tool_call_line("shell", r#"{"command":"npm run dev","background":true}"#),
            ("shell".to_owned(), "background · npm run dev".to_owned())
        );
        assert_eq!(
            tool_call_line("ask_user", r#"{"question":"Which file?"}"#),
            ("ask_user".to_owned(), "Which file?".to_owned())
        );
        assert_eq!(
            tool_call_line(
                "todo",
                r#"{"phases":[{"name":"Plan","items":["a","b"]},{"name":"Build","items":["c"]}]}"#
            ),
            ("todo".to_owned(), "2 phases · 3 items".to_owned())
        );
        assert_eq!(
            tool_call_line("todo", r#"{"updates":[{"text":"a","status":"done"}]}"#),
            ("todo".to_owned(), "update 1".to_owned())
        );
    }

    #[test]
    fn tool_result_lines_show_icon_time_diff_and_preview_limit() {
        let ok = ToolOutcome::ok("edited src/tui.rs (+12 -3)");
        let (icon, header, preview) = tool_result_lines("edit", &ok, Duration::from_millis(400));
        assert_eq!(icon, "✓");
        assert_eq!(header, "+12 -3 · 0.4s");
        assert!(preview.is_empty());

        let shell = ToolOutcome::ok("exit: 0\nline1\nline2");
        let (icon, header, preview) = tool_result_lines("shell", &shell, Duration::from_secs(1));
        assert_eq!(icon, "✓");
        assert_eq!(header, "exit 0 · 1.0s");
        assert_eq!(preview, vec!["line1".to_owned(), "line2".to_owned()]);

        let error = ToolOutcome::err("boom");
        let (icon, header, preview) = tool_result_lines("write", &error, Duration::from_millis(50));
        assert_eq!(icon, "✗");
        assert_eq!(header, "error · 0.1s");
        assert_eq!(preview, vec!["boom".to_owned()]);

        let timeout = ToolOutcome::err("timed out after 4000 ms\nexit: -1\npartial output");
        let (icon, header, preview) =
            tool_result_lines("shell", &timeout, Duration::from_millis(4100));
        assert_eq!(icon, "✗");
        assert_eq!(header, "timed out after 4000 ms · 4.1s");
        assert_eq!(preview, vec!["partial output".to_owned()]);

        let many: String = (0..10)
            .map(|index| format!("line {index}"))
            .collect::<Vec<_>>()
            .join("\n");
        let outcome = ToolOutcome::ok(many);
        let (_, _, preview) = tool_result_lines("grep", &outcome, Duration::from_millis(10));
        assert_eq!(preview.len(), PREVIEW_LINES + 1);
        assert_eq!(preview.last().unwrap(), "… 4 more lines");
    }
}
