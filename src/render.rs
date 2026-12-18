use std::time::Duration;

use serde_json::Value;

use crate::tools::ToolOutcome;
use crate::truncate_chars;
use crate::tui::{Theme, char_width, paint};

const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
const PREVIEW_LINES: usize = 6;
const PREVIEW_CHARS: usize = 120;

fn more_lines_hint(count: usize) -> String {
    format!("… {count} more lines (see tool output)")
}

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
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\x1b' => match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    skip_csi(&mut chars);
                }
                Some(']' | 'P' | '_' | '^' | 'X') => {
                    chars.next();
                    skip_string(&mut chars);
                }
                Some('\n' | '\r') => {}
                Some(_) => {
                    chars.next();
                }
                None => {}
            },
            '\u{009b}' => skip_csi(&mut chars),
            '\u{009d}' | '\u{0090}' | '\u{009f}' | '\u{009e}' | '\u{0098}' => {
                skip_string(&mut chars);
            }
            _ => out.push(ch),
        }
    }
    out
}

fn skip_csi(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while let Some(&next) = chars.peek() {
        if ('\x40'..='\x7e').contains(&next) {
            chars.next();
            break;
        }
        if ('\x20'..='\x3f').contains(&next) {
            chars.next();
            continue;
        }
        break;
    }
}

/// Skips an OSC/DCS/APC/PM/SOS payload up to BEL, ST (`ESC \\`) or C1 ST. A
/// raw newline ends a malformed, unterminated string so the rest of a
/// multiline text is kept.
fn skip_string(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while let Some(&next) = chars.peek() {
        if next == '\n' || next == '\r' {
            break;
        }
        chars.next();
        if next == '\x07' || next == '\u{009c}' {
            break;
        }
        if next == '\x1b' && chars.peek() == Some(&'\\') {
            chars.next();
            break;
        }
    }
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
    code_lang: Option<String>,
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
            code_lang: None,
        }
    }

    pub fn in_code(&self) -> bool {
        self.code_lang.is_some()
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
        if let Some(info) = trimmed.strip_prefix("```") {
            if self.code_lang.is_some() {
                self.code_lang = None;
            } else {
                let tag = info.split_whitespace().next().unwrap_or("");
                self.code_lang = Some(tag.to_lowercase());
            }
            return None;
        }
        if let Some(tag) = self.code_lang.as_deref() {
            return Some(match code_lang(tag) {
                Some(lang) => highlight_code(line, lang, theme),
                None => paint(line, theme.dim),
            });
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CodeLang {
    Rust,
    Js,
    Python,
    Shell,
    CLike,
}

const RUST_KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub",
    "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true", "type",
    "unsafe", "use", "where", "while",
];
const JS_KEYWORDS: &[&str] = &[
    "async",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "default",
    "delete",
    "do",
    "else",
    "export",
    "extends",
    "false",
    "finally",
    "for",
    "from",
    "function",
    "if",
    "import",
    "in",
    "instanceof",
    "let",
    "new",
    "null",
    "of",
    "return",
    "static",
    "super",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "typeof",
    "undefined",
    "var",
    "void",
    "while",
    "with",
    "yield",
];
const PYTHON_KEYWORDS: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue",
    "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import",
    "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "self", "try",
    "while", "with", "yield",
];
const SHELL_KEYWORDS: &[&str] = &[
    "alias", "case", "cd", "do", "done", "echo", "elif", "else", "esac", "exit", "export", "fi",
    "for", "function", "if", "in", "local", "readonly", "return", "set", "shift", "source", "then",
    "trap", "unset", "while",
];
const C_LIKE_KEYWORDS: &[&str] = &[
    "auto",
    "bool",
    "break",
    "case",
    "catch",
    "chan",
    "char",
    "class",
    "const",
    "continue",
    "defer",
    "default",
    "do",
    "double",
    "else",
    "enum",
    "extern",
    "false",
    "float",
    "for",
    "func",
    "function",
    "go",
    "goto",
    "if",
    "import",
    "inline",
    "int",
    "interface",
    "let",
    "long",
    "map",
    "namespace",
    "new",
    "null",
    "nullptr",
    "package",
    "private",
    "protected",
    "public",
    "range",
    "register",
    "return",
    "short",
    "signed",
    "sizeof",
    "static",
    "struct",
    "switch",
    "template",
    "this",
    "throw",
    "true",
    "try",
    "type",
    "typedef",
    "typename",
    "union",
    "unsigned",
    "using",
    "var",
    "virtual",
    "void",
    "volatile",
    "while",
];

fn code_lang(tag: &str) -> Option<CodeLang> {
    match tag {
        "rust" | "rs" => Some(CodeLang::Rust),
        "js" | "javascript" | "jsx" | "ts" | "typescript" | "tsx" => Some(CodeLang::Js),
        "py" | "python" => Some(CodeLang::Python),
        "sh" | "bash" | "shell" | "zsh" | "console" => Some(CodeLang::Shell),
        "c" | "h" | "cpp" | "c++" | "cc" | "hpp" | "cs" | "csharp" | "java" | "go" | "kotlin"
        | "kt" | "swift" | "php" | "json" => Some(CodeLang::CLike),
        _ => None,
    }
}

impl CodeLang {
    fn keywords(self) -> &'static [&'static str] {
        match self {
            CodeLang::Rust => RUST_KEYWORDS,
            CodeLang::Js => JS_KEYWORDS,
            CodeLang::Python => PYTHON_KEYWORDS,
            CodeLang::Shell => SHELL_KEYWORDS,
            CodeLang::CLike => C_LIKE_KEYWORDS,
        }
    }

    fn hash_comment(self) -> bool {
        matches!(self, CodeLang::Python | CodeLang::Shell)
    }

    fn backtick_strings(self) -> bool {
        matches!(self, CodeLang::Js | CodeLang::Shell)
    }

    fn char_literals_only(self) -> bool {
        matches!(self, CodeLang::Rust)
    }
}

/// A Rust char literal (`'x'`, `'\n'`, `'\''`); a lifetime (`'a`) is not one.
fn char_literal_end(chars: &[char], start: usize) -> Option<usize> {
    match chars.get(start + 1)? {
        '\\' => {
            let end = quoted_end(chars, start, '\'')?;
            (end - start <= 12).then_some(end)
        }
        _ => (chars.get(start + 2) == Some(&'\'')).then_some(start + 3),
    }
}

fn quoted_end(chars: &[char], start: usize, quote: char) -> Option<usize> {
    let mut index = start + 1;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\\' {
            index += 2;
            continue;
        }
        if ch == quote {
            return Some(index + 1);
        }
        index += 1;
    }
    None
}

/// Colors comments, strings, numbers and keywords of one code line with the
/// theme colors; the plain text stays as it was.
fn highlight_code(line: &str, lang: CodeLang, theme: &Theme) -> String {
    let chars: Vec<char> = line.chars().collect();
    let base = theme.fg.or(theme.dim);
    let keyword_color = theme.keyword.or(theme.accent);
    let string_color = theme.string.or(theme.accent);
    let number_color = theme.number.or(theme.accent);
    let comment_color = theme.dim;
    let mut out = String::new();
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if lang.hash_comment() && ch == '#' {
            let rest: String = chars[index..].iter().collect();
            out.push_str(&paint(&rest, comment_color));
            break;
        }
        if !lang.hash_comment() && ch == '/' && chars.get(index + 1) == Some(&'/') {
            let rest: String = chars[index..].iter().collect();
            out.push_str(&paint(&rest, comment_color));
            break;
        }
        if !lang.hash_comment() && ch == '/' && chars.get(index + 1) == Some(&'*') {
            let mut end = chars.len();
            let mut probe = index + 2;
            while probe + 1 < chars.len() {
                if chars[probe] == '*' && chars[probe + 1] == '/' {
                    end = probe + 2;
                    break;
                }
                probe += 1;
            }
            let segment: String = chars[index..end].iter().collect();
            out.push_str(&paint(&segment, comment_color));
            index = end;
            continue;
        }
        let string_end = if ch == '"' || (lang.backtick_strings() && ch == '`') {
            quoted_end(&chars, index, ch)
        } else if ch == '\'' {
            if lang.char_literals_only() {
                char_literal_end(&chars, index)
            } else {
                quoted_end(&chars, index, ch)
            }
        } else {
            None
        };
        if let Some(end) = string_end {
            let segment: String = chars[index..end].iter().collect();
            out.push_str(&paint(&segment, string_color));
            index = end;
            continue;
        }
        if ch.is_ascii_digit() {
            let mut end = index + 1;
            while end < chars.len()
                && (chars[end].is_ascii_alphanumeric() || chars[end] == '_' || chars[end] == '.')
            {
                end += 1;
            }
            let segment: String = chars[index..end].iter().collect();
            out.push_str(&paint(&segment, number_color));
            index = end;
            continue;
        }
        if ch.is_ascii_alphabetic() || ch == '_' {
            let mut end = index + 1;
            while end < chars.len() && (chars[end].is_ascii_alphanumeric() || chars[end] == '_') {
                end += 1;
            }
            let word: String = chars[index..end].iter().collect();
            let color = if lang.keywords().contains(&word.as_str()) {
                keyword_color
            } else {
                base
            };
            out.push_str(&paint(&word, color));
            index = end;
            continue;
        }
        let mut end = index + 1;
        while end < chars.len() {
            let next = chars[end];
            let interesting = next.is_ascii_alphanumeric()
                || next == '_'
                || next == '"'
                || next == '\''
                || (lang.backtick_strings() && next == '`')
                || (lang.hash_comment() && next == '#')
                || (!lang.hash_comment() && next == '/');
            if interesting {
                break;
            }
            end += 1;
        }
        let segment: String = chars[index..end].iter().collect();
        out.push_str(&paint(&segment, base));
        index = end;
    }
    out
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
        "shell_input" => {
            let text = one_line(get("text"), 80);
            if text.is_empty() {
                "poll".to_owned()
            } else {
                text
            }
        }
        "shell_signal" => {
            let signal = get("signal");
            if signal.is_empty() {
                "(missing)".to_owned()
            } else {
                signal.to_owned()
            }
        }
        "edit" | "write" | "read" | "lsp_diagnostics" | "lsp_document_symbols" => {
            one_line(get("path"), 80)
        }
        "lsp_definition" | "lsp_references" | "lsp_hover" => {
            let line = value.get("line").and_then(Value::as_u64).unwrap_or(0);
            let character = value.get("character").and_then(Value::as_u64).unwrap_or(0);
            format!("{}:{line}:{character}", one_line(get("path"), 60))
        }
        "lsp_rename" => {
            let line = value.get("line").and_then(Value::as_u64).unwrap_or(0);
            let character = value.get("character").and_then(Value::as_u64).unwrap_or(0);
            format!(
                "{}:{line}:{character} → {}",
                one_line(get("path"), 60),
                one_line(get("new_name"), 40)
            )
        }
        "webfetch" => one_line(get("url"), 80),
        "mcp_list_resources" | "mcp_list_resource_templates" | "mcp_list_prompts" => {
            one_line(get("server"), 80)
        }
        "mcp_get_prompt" => {
            let server = get("server");
            let name = get("name");
            if server.is_empty() {
                one_line(name, 80)
            } else {
                format!("{} · {}", one_line(server, 40), one_line(name, 80))
            }
        }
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

/// Removed and added lines between two texts: the common leading and
/// trailing lines are trimmed, the rest is reported as removed then added.
fn line_diff<'a>(old: &'a str, new: &'a str) -> (Vec<&'a str>, Vec<&'a str>) {
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();
    let mut prefix = 0;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < old_lines.len() - prefix
        && suffix < new_lines.len() - prefix
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let removed = old_lines[prefix..old_lines.len() - suffix].to_vec();
    let added = new_lines[prefix..new_lines.len() - suffix].to_vec();
    (removed, added)
}

/// Diff preview lines for `edit` and `write` tool calls: removed lines are
/// painted red (`- `) and added lines green (`+ `), already ANSI-styled.
pub fn diff_preview(name: &str, args: &str, theme: &Theme) -> Vec<String> {
    let value: Value = serde_json::from_str(args).unwrap_or(Value::Null);
    let get = |key: &str| value.get(key).and_then(Value::as_str).unwrap_or("");
    let removed_color = theme.error;
    let added_color = theme.string.or(theme.accent);
    let mut raw: Vec<(bool, String)> = Vec::new();
    match name {
        "edit" => {
            let (removed, added) = line_diff(get("old"), get("new"));
            raw.extend(removed.into_iter().map(|line| (false, format!("- {line}"))));
            raw.extend(added.into_iter().map(|line| (true, format!("+ {line}"))));
        }
        "write" => {
            raw.extend(
                get("content")
                    .lines()
                    .map(|line| (true, format!("+ {line}"))),
            );
        }
        _ => return Vec::new(),
    }
    let total = raw.len();
    let mut lines: Vec<String> = raw
        .into_iter()
        .take(PREVIEW_LINES)
        .map(|(added, text)| {
            let text = truncate_chars(&text, PREVIEW_CHARS);
            paint(&text, if added { added_color } else { removed_color })
        })
        .collect();
    if total > PREVIEW_LINES {
        lines.push(paint(&more_lines_hint(total - PREVIEW_LINES), theme.dim));
    }
    lines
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
        lines.push(more_lines_hint(total - PREVIEW_LINES));
    }
    (icon, header, lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn theme() -> Theme {
        Theme {
            fg: Some((255, 255, 255)),
            accent: Some((0, 0, 255)),
            dim: Some((128, 128, 128)),
            error: Some((255, 0, 0)),
            keyword: Some((255, 0, 255)),
            string: Some((0, 255, 0)),
            number: Some((0, 255, 255)),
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
    fn highlight_code_colors_keywords_strings_comments_and_numbers() {
        let theme = theme();
        let line = highlight_code("let x = 42; // note", CodeLang::Rust, &theme);
        assert!(line.contains("\x1b[38;2;255;0;255mlet\x1b[0m"), "{line:?}");
        assert!(line.contains("\x1b[38;2;0;255;255m42\x1b[0m"), "{line:?}");
        assert!(
            line.contains("\x1b[38;2;128;128;128m// note\x1b[0m"),
            "{line:?}"
        );
        assert_eq!(strip_ansi(&line), "let x = 42; // note");
        assert_eq!(visible_width(&line), "let x = 42; // note".chars().count());

        let line = highlight_code("print(\"hi\")  # done", CodeLang::Python, &theme);
        assert!(line.contains("\x1b[38;2;0;255;0m\"hi\"\x1b[0m"), "{line:?}");
        assert!(
            line.contains("\x1b[38;2;128;128;128m# done\x1b[0m"),
            "{line:?}"
        );
        assert_eq!(strip_ansi(&line), "print(\"hi\")  # done");

        let line = highlight_code("fn main() { /* block */ }", CodeLang::Rust, &theme);
        assert!(
            line.contains("\x1b[38;2;128;128;128m/* block */\x1b[0m"),
            "{line:?}"
        );
        assert!(line.contains("\x1b[38;2;255;0;255mfn\x1b[0m"), "{line:?}");

        let line = highlight_code("const s = 'a\\'b'; // x", CodeLang::Js, &theme);
        assert!(
            line.contains("\x1b[38;2;0;255;0m'a\\'b'\x1b[0m"),
            "{line:?}"
        );
        assert_eq!(strip_ansi(&line), "const s = 'a\\'b'; // x");

        let line = highlight_code("let c = 'x'; let e = '\\n';", CodeLang::Rust, &theme);
        assert!(line.contains("\x1b[38;2;0;255;0m'x'\x1b[0m"), "{line:?}");
        assert!(line.contains("\x1b[38;2;0;255;0m'\\n'\x1b[0m"), "{line:?}");
        assert_eq!(strip_ansi(&line), "let c = 'x'; let e = '\\n';");

        let line = highlight_code("", CodeLang::Rust, &theme);
        assert_eq!(line, "");
        let line = highlight_code("// привет", CodeLang::Rust, &theme);
        assert!(
            line.contains("\x1b[38;2;128;128;128m// привет\x1b[0m"),
            "{line:?}"
        );
        assert_eq!(visible_width(&line), "// привет".chars().count());
    }

    #[test]
    fn highlight_code_does_not_treat_rust_lifetimes_as_strings() {
        let theme = theme();
        let line = highlight_code("fn foo<'a>(x: &'a str) {}", CodeLang::Rust, &theme);
        assert!(!line.contains("\x1b[38;2;0;255;0m"), "{line:?}");
        assert!(line.contains("\x1b[38;2;255;0;255mfn\x1b[0m"), "{line:?}");
        assert_eq!(strip_ansi(&line), "fn foo<'a>(x: &'a str) {}");

        let line = highlight_code("fn f<'a>() // don't", CodeLang::Rust, &theme);
        assert!(!line.contains("\x1b[38;2;0;255;0m"), "{line:?}");
        assert!(
            line.contains("\x1b[38;2;128;128;128m// don't\x1b[0m"),
            "{line:?}"
        );
        assert_eq!(strip_ansi(&line), "fn f<'a>() // don't");
    }

    #[test]
    fn markdown_highlights_fenced_code_by_language() {
        let theme = theme();
        let mut md = MarkdownLite::new();
        let rendered = md.feed(
            "```rust\nfn main() {}\n```\n```\nplain\n```\n```unknown\nraw\n```\n```ts title=demo\nconst x = 1;\n```\n",
            &theme,
        );
        let plain: Vec<String> = rendered.lines().map(strip_ansi).collect();
        assert_eq!(plain, vec!["fn main() {}", "plain", "raw", "const x = 1;"]);
        assert!(
            rendered.contains("\x1b[38;2;255;0;255mfn\x1b[0m"),
            "{rendered:?}"
        );
        assert!(
            rendered.contains("\x1b[38;2;255;0;255mconst\x1b[0m"),
            "{rendered:?}"
        );
        assert!(
            rendered.contains("\x1b[38;2;128;128;128mplain\x1b[0m"),
            "{rendered:?}"
        );
        assert!(
            rendered.contains("\x1b[38;2;128;128;128mraw\x1b[0m"),
            "{rendered:?}"
        );
        assert_eq!(
            visible_width(rendered.lines().next().unwrap()),
            "fn main() {}".chars().count()
        );
        assert!(!md.in_code());
    }

    #[test]
    fn strip_ansi_removes_csi_osc_and_two_byte_escapes() {
        assert_eq!(strip_ansi("\x1b[38;2;1;2;3mhi\x1b[0m!"), "hi!");
        assert_eq!(strip_ansi("plain"), "plain");
        assert_eq!(strip_ansi("\x1b[2~text"), "text");
        assert_eq!(strip_ansi("\x1b]0;title\x07ok"), "ok");
        assert_eq!(strip_ansi("a\x1b]8;;http://x\x1b\\b"), "ab");
        assert_eq!(strip_ansi("\x1b7text"), "text");
        assert_eq!(strip_ansi("a\x1bPpayload\x1b\\b"), "ab");
        assert_eq!(strip_ansi("a\x1b_payload\x1b\\b"), "ab");
        assert_eq!(strip_ansi("a\x1b^secret\x1b\\b"), "ab");
        assert_eq!(strip_ansi("a\u{009b}31mb"), "ab");
        assert_eq!(strip_ansi("a\u{009d}0;t\u{009c}b"), "ab");
        assert_eq!(strip_ansi("a\u{0090}payload\u{009c}b"), "ab");
        assert_eq!(strip_ansi("line1\x1b\nline2"), "line1\nline2");
        assert_eq!(strip_ansi("a\x1b[31\nhello"), "a\nhello");
        assert_eq!(strip_ansi("a\u{009b}31\nb"), "a\nb");
        assert_eq!(strip_ansi("a\x1b]0;t\nb"), "a\nb");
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
            tool_call_line("lsp_document_symbols", r#"{"path":"src/lib.rs"}"#),
            ("lsp_document_symbols".to_owned(), "src/lib.rs".to_owned())
        );
        assert_eq!(
            tool_call_line(
                "lsp_rename",
                r#"{"path":"src/lib.rs","line":12,"character":5,"new_name":"handle"}"#
            ),
            (
                "lsp_rename".to_owned(),
                "src/lib.rs:12:5 → handle".to_owned()
            )
        );
        assert_eq!(
            tool_call_line("mcp_list_prompts", r#"{"server":"srv"}"#),
            ("mcp_list_prompts".to_owned(), "srv".to_owned())
        );
        assert_eq!(
            tool_call_line(
                "mcp_get_prompt",
                r#"{"server":"srv","name":"greet","arguments":{"who":"x"}}"#
            ),
            ("mcp_get_prompt".to_owned(), "srv · greet".to_owned())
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
        assert_eq!(preview.last().unwrap(), "… 4 more lines (see tool output)");
    }

    #[test]
    fn long_tool_output_collapses_at_the_threshold_with_a_counter() {
        let lines: String = (0..PREVIEW_LINES)
            .map(|index| format!("line {index}"))
            .collect::<Vec<_>>()
            .join("\n");
        let (_, _, preview) = tool_result_lines(
            "grep",
            &ToolOutcome::ok(lines.clone()),
            Duration::from_millis(10),
        );
        assert_eq!(preview.len(), PREVIEW_LINES);
        assert!(!preview.iter().any(|line| line.contains("more lines")));

        let longer = format!("{lines}\nline {PREVIEW_LINES}");
        let (_, _, preview) =
            tool_result_lines("grep", &ToolOutcome::ok(longer), Duration::from_millis(10));
        assert_eq!(preview.len(), PREVIEW_LINES + 1);
        assert_eq!(preview.last().unwrap(), "… 1 more lines (see tool output)");

        let longer: String = (0..PREVIEW_LINES + 5)
            .map(|index| format!("line {index}"))
            .collect::<Vec<_>>()
            .join("\n");
        let (_, _, preview) =
            tool_result_lines("read", &ToolOutcome::ok(longer), Duration::from_millis(10));
        assert_eq!(preview.len(), PREVIEW_LINES + 1);
        assert_eq!(preview.last().unwrap(), "… 5 more lines (see tool output)");
    }

    #[test]
    fn diff_preview_marks_removed_lines_red_and_added_lines_green() {
        let theme = theme();
        let args = serde_json::json!({
            "path": "src/a.rs",
            "old": "fn a() {\n    old();\n    keep();\n}",
            "new": "fn a() {\n    new();\n    keep();\n}"
        })
        .to_string();
        let lines = diff_preview("edit", &args, &theme);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(strip_ansi(&lines[0]), "-     old();");
        assert!(lines[0].contains("\x1b[38;2;255;0;0m"), "{:?}", lines[0]);
        assert_eq!(strip_ansi(&lines[1]), "+     new();");
        assert!(lines[1].contains("\x1b[38;2;0;255;0m"), "{:?}", lines[1]);
        assert_eq!(visible_width(&lines[0]), "-     old();".chars().count());

        let args = serde_json::json!({"path": "b.txt", "content": "one\ntwo"}).to_string();
        let lines = diff_preview("write", &args, &theme);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(strip_ansi(&lines[0]), "+ one");
        assert!(lines[0].contains("\x1b[38;2;0;255;0m"), "{:?}", lines[0]);
        assert_eq!(strip_ansi(&lines[1]), "+ two");

        let args = serde_json::json!({"command": "echo hi"}).to_string();
        assert!(diff_preview("shell", &args, &theme).is_empty());
    }

    #[test]
    fn diff_preview_trims_context_and_caps_the_preview() {
        let theme = theme();
        let args = serde_json::json!({
            "old": "same\nremoved a\nremoved b\nsame tail",
            "new": "same\nadded a\nsame tail"
        })
        .to_string();
        let lines = diff_preview("edit", &args, &theme);
        let plain: Vec<String> = lines.iter().map(|line| strip_ansi(line)).collect();
        assert_eq!(plain, vec!["- removed a", "- removed b", "+ added a"]);

        let content: String = (0..9)
            .map(|index| format!("line {index}"))
            .collect::<Vec<_>>()
            .join("\n");
        let args = serde_json::json!({"content": content}).to_string();
        let lines = diff_preview("write", &args, &theme);
        assert_eq!(lines.len(), PREVIEW_LINES + 1);
        assert_eq!(
            strip_ansi(lines.last().unwrap()),
            "… 3 more lines (see tool output)"
        );

        let args = serde_json::json!({"old": "", "new": "a\nb"}).to_string();
        let lines = diff_preview("edit", &args, &theme);
        let plain: Vec<String> = lines.iter().map(|line| strip_ansi(line)).collect();
        assert_eq!(plain, vec!["+ a", "+ b"]);

        let args = serde_json::json!({"old": "same", "new": "same"}).to_string();
        assert!(diff_preview("edit", &args, &theme).is_empty());

        let args = serde_json::json!({"old": "a\r\nb", "new": "a\r\nc"}).to_string();
        let lines = diff_preview("edit", &args, &theme);
        let plain: Vec<String> = lines.iter().map(|line| strip_ansi(line)).collect();
        assert_eq!(plain, vec!["- b", "+ c"]);

        assert!(diff_preview("edit", "{not json", &theme).is_empty());
        let long = "x".repeat(150);
        let args = serde_json::json!({"content": long}).to_string();
        let lines = diff_preview("write", &args, &theme);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].starts_with("\x1b[38;2;0;255;0m+ "));
        assert_eq!(strip_ansi(&lines[0]).chars().count(), PREVIEW_CHARS + 1);
        assert!(strip_ansi(&lines[0]).ends_with('…'));
        assert!(lines[0].ends_with("\x1b[0m"));
    }
}
