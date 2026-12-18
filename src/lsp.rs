use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

use crate::config::LspServerConfig;

pub struct LspManager {
    configs: Vec<LspServerConfig>,
    servers: HashMap<String, LspServer>,
}

struct PreparedDocument {
    server: String,
    uri: String,
    relative: PathBuf,
}

struct LspServer {
    child: Child,
    stdin: ChildStdin,
    incoming: Receiver<Value>,
    next_id: u64,
    versions: HashMap<String, i64>,
    diagnostics: HashMap<String, Vec<Value>>,
    updated: HashSet<String>,
}

impl LspManager {
    pub fn new(configs: Vec<LspServerConfig>) -> LspManager {
        LspManager {
            configs,
            servers: HashMap::new(),
        }
    }

    pub fn diagnostics(&mut self, root: &Path, path: &Path) -> Result<String, String> {
        let document = self.open_document(root, path)?;
        let server = self.server(&document.server)?;
        server.wait_diagnostics(&document.uri, Duration::from_millis(1500));
        let diagnostics = server
            .diagnostics
            .get(&document.uri)
            .cloned()
            .unwrap_or_default();
        Ok(format_diagnostics(&document.relative, &diagnostics))
    }

    pub fn definition(
        &mut self,
        root: &Path,
        path: &Path,
        line: u32,
        character: u32,
    ) -> Result<String, String> {
        let document = self.open_document(root, path)?;
        let result = self.server(&document.server)?.request(
            "textDocument/definition",
            position_params(&document.uri, line, character),
        )?;
        Ok(format_locations(root, &result, "no definition found"))
    }

    pub fn references(
        &mut self,
        root: &Path,
        path: &Path,
        line: u32,
        character: u32,
    ) -> Result<String, String> {
        let document = self.open_document(root, path)?;
        let mut params = position_params(&document.uri, line, character);
        params["context"] = json!({"includeDeclaration": true});
        let result = self
            .server(&document.server)?
            .request("textDocument/references", params)?;
        Ok(format_locations(root, &result, "no references found"))
    }

    pub fn hover(
        &mut self,
        root: &Path,
        path: &Path,
        line: u32,
        character: u32,
    ) -> Result<String, String> {
        let document = self.open_document(root, path)?;
        let result = self.server(&document.server)?.request(
            "textDocument/hover",
            position_params(&document.uri, line, character),
        )?;
        Ok(format_hover(&result))
    }

    pub fn document_symbols(&mut self, root: &Path, path: &Path) -> Result<String, String> {
        let document = self.open_document(root, path)?;
        let result = self.server(&document.server)?.request(
            "textDocument/documentSymbol",
            json!({"textDocument": {"uri": document.uri}}),
        )?;
        Ok(format_symbols(root, &document.relative, &result))
    }

    pub fn rename(
        &mut self,
        root: &Path,
        path: &Path,
        line: u32,
        character: u32,
        new_name: &str,
    ) -> Result<String, String> {
        if new_name.trim().is_empty() {
            return Err("`new_name` must not be empty".to_owned());
        }
        let document = self.open_document(root, path)?;
        let mut params = position_params(&document.uri, line, character);
        params["newName"] = json!(new_name);
        let result = self
            .server(&document.server)?
            .request("textDocument/rename", params)?;
        if result.is_null() {
            return Ok("no rename edits".to_owned());
        }
        let applied = apply_workspace_edit(root, &result)?;
        if applied.is_empty() {
            return Ok("no rename edits".to_owned());
        }
        {
            let server = self.server(&document.server)?;
            for file in &applied {
                server.sync_document(&file.path, &file.updated)?;
            }
        }
        let total: usize = applied.iter().map(|file| file.edits).sum();
        let mut lines = vec![format!(
            "renamed to `{new_name}`: {total} edits in {} file(s)",
            applied.len()
        )];
        for file in &applied {
            lines.push(format!("{}: {} edits", file.relative, file.edits));
        }
        Ok(lines.join("\n"))
    }

    fn server(&mut self, name: &str) -> Result<&mut LspServer, String> {
        self.servers
            .get_mut(name)
            .ok_or_else(|| "language server is not running".to_owned())
    }

    fn open_document(&mut self, root: &Path, path: &Path) -> Result<PreparedDocument, String> {
        if self.configs.is_empty() {
            return Err("no language servers configured".to_owned());
        }
        let canonical_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let canonical_path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let relative = canonical_path
            .strip_prefix(&canonical_root)
            .unwrap_or(path)
            .to_path_buf();
        let language = language_id(&canonical_path);
        let config = self
            .configs
            .iter()
            .find(|config| {
                config.languages.is_empty()
                    || config
                        .languages
                        .iter()
                        .any(|item| item == &language || item == &extension(&canonical_path))
            })
            .cloned()
            .ok_or_else(|| format!("no language server for {}", relative.display()))?;
        if !self.servers.contains_key(&config.name) {
            let server = LspServer::start(&config, root)?;
            self.servers.insert(config.name.clone(), server);
        }
        let server = self.server(&config.name)?;
        let text = std::fs::read_to_string(&canonical_path)
            .map_err(|err| format!("cannot read {}: {err}", canonical_path.display()))?;
        server.sync_document(&canonical_path, &text)?;
        Ok(PreparedDocument {
            server: config.name,
            uri: file_uri(&canonical_path),
            relative,
        })
    }

    pub fn stop_all(&mut self) {
        for (_, server) in self.servers.drain() {
            server.stop();
        }
    }
}

impl Drop for LspManager {
    fn drop(&mut self) {
        self.stop_all();
    }
}

impl LspServer {
    fn start(config: &LspServerConfig, root: &Path) -> Result<LspServer, String> {
        let mut command = Command::new(&config.command);
        command
            .args(&config.args)
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = command
            .spawn()
            .map_err(|err| format!("cannot start lsp server `{}`: {err}", config.name))?;
        let stdin = child.stdin.take().ok_or("no lsp stdin")?;
        let stdout = child.stdout.take().ok_or("no lsp stdout")?;
        let (tx, incoming) = channel();
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            while let Ok(Some(message)) = read_message(&mut reader) {
                if tx.send(message).is_err() {
                    break;
                }
            }
        });
        let mut server = LspServer {
            child,
            stdin,
            incoming,
            next_id: 0,
            versions: HashMap::new(),
            diagnostics: HashMap::new(),
            updated: HashSet::new(),
        };
        let root_uri = file_uri(root);
        server.request(
            "initialize",
            json!({
                "processId": std::process::id(),
                "rootUri": root_uri,
                "capabilities": {
                    "textDocument": {"publishDiagnostics": {}}
                }
            }),
        )?;
        server.notify("initialized", json!({}))?;
        Ok(server)
    }

    fn sync_document(&mut self, path: &Path, text: &str) -> Result<(), String> {
        let uri = file_uri(path);
        let version = self.versions.get(&uri).copied().unwrap_or(0) + 1;
        if self.versions.contains_key(&uri) {
            self.notify(
                "textDocument/didChange",
                json!({
                    "textDocument": {"uri": uri, "version": version},
                    "contentChanges": [{"text": text}]
                }),
            )?;
        } else {
            self.notify(
                "textDocument/didOpen",
                json!({
                    "textDocument": {
                        "uri": uri,
                        "languageId": language_id(path),
                        "version": version,
                        "text": text
                    }
                }),
            )?;
        }
        self.versions.insert(uri, version);
        Ok(())
    }

    fn send(&mut self, message: &Value) -> Result<(), String> {
        let body = serde_json::to_string(message).map_err(|err| err.to_string())?;
        write!(self.stdin, "Content-Length: {}\r\n\r\n", body.len())
            .map_err(|err| err.to_string())?;
        self.stdin
            .write_all(body.as_bytes())
            .map_err(|err| err.to_string())?;
        self.stdin.flush().map_err(|err| err.to_string())
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            if crate::cancel::poll() {
                return Err("cancelled".to_owned());
            }
            if std::time::Instant::now() >= deadline {
                return Err(format!("lsp request `{method}` timed out"));
            }
            match self.incoming.recv_timeout(Duration::from_millis(100)) {
                Ok(message) => {
                    if message.get("method").is_some() {
                        self.handle_notification(&message);
                        continue;
                    }
                    if message["id"].as_u64() != Some(id) {
                        continue;
                    }
                    if let Some(error) = message.get("error") {
                        return Err(format!("lsp error: {error}"));
                    }
                    return Ok(message.get("result").cloned().unwrap_or(Value::Null));
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    return Err("lsp server closed".to_owned());
                }
            }
        }
    }

    fn notify(&mut self, method: &str, params: Value) -> Result<(), String> {
        self.send(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
    }

    fn handle_notification(&mut self, message: &Value) {
        if message["method"].as_str() != Some("textDocument/publishDiagnostics") {
            return;
        }
        let Some(uri) = message["params"]["uri"].as_str() else {
            return;
        };
        let list = message["params"]["diagnostics"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        self.diagnostics.insert(uri.to_owned(), list);
        self.updated.insert(uri.to_owned());
    }

    fn wait_diagnostics(&mut self, uri: &str, timeout: Duration) {
        self.updated.remove(uri);
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if crate::cancel::requested() {
                return;
            }
            let remaining = match deadline.checked_duration_since(std::time::Instant::now()) {
                Some(remaining) => remaining,
                None => return,
            };
            match self
                .incoming
                .recv_timeout(remaining.min(Duration::from_millis(100)))
            {
                Ok(message) => {
                    self.handle_notification(&message);
                    if self.updated.contains(uri) {
                        return;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn stop(mut self) {
        let _ = self.request("shutdown", json!({}));
        let _ = self.notify("exit", json!({}));
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn read_message(reader: &mut BufReader<ChildStdout>) -> Result<Option<Value>, String> {
    let mut length = 0usize;
    let mut line = String::new();
    loop {
        line.clear();
        let read = reader.read_line(&mut line).map_err(|err| err.to_string())?;
        if read == 0 {
            return Ok(None);
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some(value) = trimmed.to_ascii_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().unwrap_or(0);
        }
    }
    if length == 0 {
        return Ok(None);
    }
    let mut buffer = vec![0u8; length];
    reader
        .read_exact(&mut buffer)
        .map_err(|err| err.to_string())?;
    let value = serde_json::from_slice(&buffer).map_err(|err| err.to_string())?;
    Ok(Some(value))
}

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_owned()
}

fn language_id(path: &Path) -> String {
    match extension(path).as_str() {
        "rs" => "rust",
        "ts" | "tsx" => "typescript",
        "js" | "jsx" => "javascript",
        "py" => "python",
        "json" => "json",
        "md" => "markdown",
        "toml" => "toml",
        "ps1" => "powershell",
        _ => "plaintext",
    }
    .to_owned()
}

fn file_uri(path: &Path) -> String {
    let full = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let text = full.to_string_lossy().replace('\\', "/");
    let text = text.strip_prefix("//?/").unwrap_or(&text);
    if text.starts_with('/') {
        format!("file://{text}")
    } else {
        format!("file:///{text}")
    }
}

/// Converts 1-based tool coordinates to 0-based LSP positions.
pub fn lsp_position(line: u64, character: u64) -> Result<(u32, u32), String> {
    if line == 0 || character == 0 {
        return Err("`line` and `character` are 1-based and must be at least 1".to_owned());
    }
    let line = u32::try_from(line - 1).map_err(|_| "`line` is too large".to_owned())?;
    let character =
        u32::try_from(character - 1).map_err(|_| "`character` is too large".to_owned())?;
    Ok((line, character))
}

fn position_params(uri: &str, line: u32, character: u32) -> Value {
    json!({
        "textDocument": {"uri": uri},
        "position": {"line": line, "character": character}
    })
}

const MAX_LOCATIONS: usize = 50;

fn format_locations(root: &Path, result: &Value, empty: &str) -> String {
    let items: Vec<&Value> = match result {
        Value::Array(items) => items.iter().collect(),
        Value::Object(_) => vec![result],
        _ => Vec::new(),
    };
    let mut lines: Vec<String> = items
        .iter()
        .filter_map(|item| format_location(root, item))
        .collect();
    if lines.is_empty() {
        return empty.to_owned();
    }
    if lines.len() > MAX_LOCATIONS {
        let extra = lines.len() - MAX_LOCATIONS;
        lines.truncate(MAX_LOCATIONS);
        lines.push(format!("… {extra} more"));
    }
    lines.join("\n")
}

fn format_location(root: &Path, item: &Value) -> Option<String> {
    let (uri, range) = if let Some(uri) = item["uri"].as_str() {
        (uri, &item["range"])
    } else {
        let uri = item["targetUri"].as_str()?;
        let range = if item["targetSelectionRange"].is_object() {
            &item["targetSelectionRange"]
        } else {
            &item["targetRange"]
        };
        (uri, range)
    };
    let path = path_from_uri(uri);
    let line = range["start"]["line"].as_u64().unwrap_or(0);
    let column = range["start"]["character"].as_u64().unwrap_or(0);
    let location = format!("{}:{}:{}", display_path(root, &path), line + 1, column + 1);
    match source_snippet(&path, line) {
        Some(snippet) => Some(format!("{location}: {snippet}")),
        None => Some(location),
    }
}

fn display_path(root: &Path, path: &Path) -> String {
    let canonical_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let full = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let shown = full.strip_prefix(&canonical_root).unwrap_or(&full);
    shown.to_string_lossy().replace('\\', "/")
}

fn source_snippet(path: &Path, line: u64) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let line = text.lines().nth(usize::try_from(line).ok()?)?;
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    const LIMIT: usize = 120;
    if trimmed.chars().count() <= LIMIT {
        Some(trimmed.to_owned())
    } else {
        let mut out: String = trimmed.chars().take(LIMIT).collect();
        out.push('…');
        Some(out)
    }
}

fn format_hover(result: &Value) -> String {
    let Some(contents) = result.get("contents") else {
        return "no hover information".to_owned();
    };
    let text = match contents {
        Value::String(text) => text.clone(),
        Value::Object(object) => object
            .get("value")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| match item {
                Value::String(text) => Some(text.clone()),
                Value::Object(object) => object
                    .get("value")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n\n"),
        _ => String::new(),
    };
    let text = text.trim();
    if text.is_empty() {
        return "no hover information".to_owned();
    }
    crate::web::truncate_output(text, crate::web::MAX_OUTPUT_CHARS)
}

const MAX_SYMBOLS: usize = 100;

fn symbol_kind(kind: u64) -> &'static str {
    match kind {
        1 => "file",
        2 => "module",
        3 => "namespace",
        4 => "package",
        5 => "class",
        6 => "method",
        7 => "property",
        8 => "field",
        9 => "constructor",
        10 => "enum",
        11 => "interface",
        12 => "function",
        13 => "variable",
        14 => "constant",
        15 => "string",
        16 => "number",
        17 => "boolean",
        18 => "array",
        19 => "object",
        20 => "key",
        21 => "null",
        22 => "enum member",
        23 => "struct",
        24 => "event",
        25 => "operator",
        26 => "type parameter",
        _ => "symbol",
    }
}

fn format_symbols(root: &Path, relative: &Path, result: &Value) -> String {
    let Some(items) = result.as_array() else {
        return "no symbols".to_owned();
    };
    let mut lines = Vec::new();
    for item in items {
        collect_symbol_lines(root, relative, item, 0, &mut lines);
    }
    if lines.is_empty() {
        return "no symbols".to_owned();
    }
    if lines.len() > MAX_SYMBOLS {
        let extra = lines.len() - MAX_SYMBOLS;
        lines.truncate(MAX_SYMBOLS);
        lines.push(format!("… {extra} more"));
    }
    lines.join("\n")
}

fn collect_symbol_lines(
    root: &Path,
    relative: &Path,
    symbol: &Value,
    depth: usize,
    lines: &mut Vec<String>,
) {
    let Some(name) = symbol["name"].as_str() else {
        return;
    };
    let file = match symbol["location"]["uri"].as_str() {
        Some(uri) => display_path(root, &path_from_uri(uri)),
        None => relative.to_string_lossy().replace('\\', "/"),
    };
    let range = if symbol["selectionRange"].is_object() {
        &symbol["selectionRange"]
    } else if symbol["location"]["range"].is_object() {
        &symbol["location"]["range"]
    } else {
        &symbol["range"]
    };
    let line = range["start"]["line"]
        .as_u64()
        .unwrap_or(0)
        .saturating_add(1);
    let column = range["start"]["character"]
        .as_u64()
        .unwrap_or(0)
        .saturating_add(1);
    let kind = symbol_kind(symbol["kind"].as_u64().unwrap_or(0));
    let indent = "  ".repeat(depth.min(16));
    lines.push(format!("{indent}{file}:{line}:{column}: {kind} {name}"));
    if let Some(children) = symbol["children"].as_array() {
        for child in children {
            collect_symbol_lines(root, relative, child, depth + 1, lines);
        }
    }
}

#[derive(Debug)]
struct AppliedFile {
    path: PathBuf,
    relative: String,
    updated: String,
    edits: usize,
}

fn apply_workspace_edit(root: &Path, edit: &Value) -> Result<Vec<AppliedFile>, String> {
    let mut raw: Vec<(String, Vec<Value>)> = Vec::new();
    if let Some(changes) = edit["documentChanges"].as_array() {
        for change in changes {
            if let Some(kind) = change["kind"].as_str() {
                return Err(format!(
                    "rename returned an unsupported resource operation `{kind}`"
                ));
            }
            let Some(uri) = change["textDocument"]["uri"].as_str() else {
                return Err("rename returned a document change without a uri".to_owned());
            };
            let Some(edits) = change["edits"].as_array() else {
                return Err(format!(
                    "rename returned a document change without edits for `{uri}`"
                ));
            };
            raw.push((uri.to_owned(), edits.clone()));
        }
    } else if let Some(changes) = edit["changes"].as_object() {
        for (uri, edits) in changes {
            let Some(edits) = edits.as_array() else {
                return Err(format!("rename returned malformed edits for `{uri}`"));
            };
            raw.push((uri.clone(), edits.clone()));
        }
    }
    let canonical_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let mut files: Vec<(PathBuf, Vec<Value>)> = Vec::new();
    for (uri, edits) in raw {
        if edits.is_empty() {
            continue;
        }
        let path = path_from_uri(&uri);
        let canonical = path
            .canonicalize()
            .map_err(|err| format!("cannot resolve {}: {err}", path.display()))?;
        if canonical.strip_prefix(&canonical_root).is_err() {
            return Err(format!(
                "rename touches a file outside the project: {}",
                path.display()
            ));
        }
        if let Some(existing) = files
            .iter_mut()
            .find(|(existing, _)| *existing == canonical)
        {
            existing.1.extend(edits);
        } else {
            files.push((canonical, edits));
        }
    }
    let mut pending: Vec<(PathBuf, String, String, usize)> = Vec::new();
    for (canonical, edits) in files {
        let text = std::fs::read_to_string(&canonical)
            .map_err(|err| format!("cannot read {}: {err}", canonical.display()))?;
        let updated = apply_text_edits(&text, &edits)?;
        pending.push((canonical, text, updated, edits.len()));
    }
    let mut applied = Vec::new();
    let mut written: Vec<usize> = Vec::new();
    for (index, (path, text, updated, count)) in pending.iter().enumerate() {
        if updated != text {
            if let Err(err) = std::fs::write(path, updated) {
                for previous in written.into_iter().rev() {
                    let (restore_path, original, _, _) = &pending[previous];
                    if let Err(restore_err) = std::fs::write(restore_path, original) {
                        return Err(format!(
                            "cannot write {}: {err}; failed to restore {}: {restore_err}",
                            path.display(),
                            restore_path.display()
                        ));
                    }
                }
                return Err(format!("cannot write {}: {err}", path.display()));
            }
            written.push(index);
        }
        let relative = path
            .strip_prefix(&canonical_root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        applied.push(AppliedFile {
            path: path.clone(),
            relative,
            updated: updated.clone(),
            edits: *count,
        });
    }
    applied.sort_by(|left, right| left.relative.cmp(&right.relative));
    Ok(applied)
}

fn apply_text_edits(text: &str, edits: &[Value]) -> Result<String, String> {
    let mut ranges: Vec<(usize, usize, &str)> = Vec::with_capacity(edits.len());
    for edit in edits {
        let range = &edit["range"];
        let start = edit_position(text, &range["start"])?;
        let end = edit_position(text, &range["end"])?;
        if end < start {
            return Err("rename returned an edit with an inverted range".to_owned());
        }
        let new_text = edit["newText"]
            .as_str()
            .ok_or_else(|| "rename returned an edit without `newText`".to_owned())?;
        ranges.push((start, end, new_text));
    }
    ranges.sort_by_key(|(start, end, _)| (*start, *end));
    for pair in ranges.windows(2) {
        if pair[1].0 < pair[0].1 {
            return Err("rename returned overlapping edits".to_owned());
        }
    }
    let mut updated = text.to_owned();
    for (start, end, new_text) in ranges.into_iter().rev() {
        updated.replace_range(start..end, new_text);
    }
    Ok(updated)
}

fn edit_position(text: &str, position: &Value) -> Result<usize, String> {
    let line = position["line"]
        .as_u64()
        .ok_or_else(|| "rename returned an edit position without `line`".to_owned())?;
    let character = position["character"]
        .as_u64()
        .ok_or_else(|| "rename returned an edit position without `character`".to_owned())?;
    position_offset(text, line, character)
}

fn position_offset(text: &str, line: u64, character: u64) -> Result<usize, String> {
    let mut offset = 0usize;
    for _ in 0..line {
        let Some(newline) = text[offset..].find('\n') else {
            return Err(format!(
                "edit line {} is out of range",
                line.saturating_add(1)
            ));
        };
        offset += newline + 1;
    }
    let line_end = text[offset..]
        .find('\n')
        .map(|index| offset + index)
        .unwrap_or(text.len());
    let content_end = if line_end > offset && text.as_bytes()[line_end - 1] == b'\r' {
        line_end - 1
    } else {
        line_end
    };
    let mut units = 0u64;
    for (index, ch) in text[offset..content_end].char_indices() {
        if units == character {
            return Ok(offset + index);
        }
        units += ch.len_utf16() as u64;
        if units > character {
            return Err("edit character splits a UTF-16 surrogate pair".to_owned());
        }
    }
    if units == character {
        return Ok(content_end);
    }
    Err(format!(
        "edit character {} is out of range on line {}",
        character.saturating_add(1),
        line.saturating_add(1)
    ))
}

fn path_from_uri(uri: &str) -> PathBuf {
    let rest = uri.strip_prefix("file://").unwrap_or(uri);
    let decoded = percent_decode(rest);
    let trimmed = if decoded.starts_with('/') && decoded.as_bytes().get(2) == Some(&b':') {
        &decoded[1..]
    } else {
        &decoded[..]
    };
    PathBuf::from(trimmed)
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).ok();
            if let Some(value) = hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
                out.push(value);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn format_diagnostics(relative: &Path, diagnostics: &[Value]) -> String {
    if diagnostics.is_empty() {
        return "no diagnostics".to_owned();
    }
    let name = relative.to_string_lossy().replace('\\', "/");
    diagnostics
        .iter()
        .map(|item| {
            let line = item["range"]["start"]["line"].as_u64().unwrap_or(0) + 1;
            let column = item["range"]["start"]["character"].as_u64().unwrap_or(0) + 1;
            let severity = match item["severity"].as_u64().unwrap_or(1) {
                1 => "error",
                2 => "warning",
                3 => "info",
                _ => "hint",
            };
            format!(
                "{name}:{line}:{column}: {severity}: {}",
                item["message"].as_str().unwrap_or_default()
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> LspServerConfig {
        let script = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("lsp_server.ps1");
        LspServerConfig {
            name: "fixture".to_owned(),
            command: "powershell.exe".to_owned(),
            args: vec![
                "-NoProfile".to_owned(),
                "-ExecutionPolicy".to_owned(),
                "Bypass".to_owned(),
                "-File".to_owned(),
                script.to_string_lossy().into_owned(),
            ],
            languages: vec!["rust".to_owned()],
        }
    }

    #[test]
    fn opens_a_file_and_returns_published_diagnostics() {
        let root = std::env::temp_dir().join(format!("tking-agent-lsp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("main.rs");
        std::fs::write(&file, "fn main() {}\n").unwrap();
        let mut manager = LspManager::new(vec![fixture()]);
        let report = manager.diagnostics(&root, &file).unwrap();
        assert!(
            report.contains("main.rs:1:1: warning: fixture diagnostic"),
            "{report}"
        );
        let report = manager.diagnostics(&root, &file).unwrap();
        assert!(report.contains("warning"), "{report}");
        manager.stop_all();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn file_uris_use_forward_slashes() {
        let uri = file_uri(Path::new("C:\\Work\\Demo\\a.rs"));
        assert!(uri.starts_with("file:///C:/"), "{uri}");
        assert!(uri.ends_with("a.rs"), "{uri}");
    }

    fn temp_root(name: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("tking-agent-lsp-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn converts_one_based_positions_to_lsp_positions() {
        assert_eq!(lsp_position(1, 1).unwrap(), (0, 0));
        assert_eq!(lsp_position(12, 7).unwrap(), (11, 6));
        assert!(lsp_position(0, 1).is_err());
        assert!(lsp_position(1, 0).is_err());
    }

    #[test]
    fn formats_locations_and_hover_contents() {
        let root = temp_root("format");
        std::fs::create_dir_all(root.join("src")).unwrap();
        let a = root.join("src").join("a.rs");
        let b = root.join("src").join("b.rs");
        std::fs::write(&a, "fn a() {}\nlet x = 1;\n").unwrap();
        std::fs::write(&b, "  fn b() {}\n").unwrap();
        let locations = json!([
            {
                "uri": file_uri(&a),
                "range": {
                    "start": {"line": 1, "character": 4},
                    "end": {"line": 1, "character": 5}
                }
            },
            {
                "targetUri": file_uri(&b),
                "targetSelectionRange": {
                    "start": {"line": 0, "character": 2},
                    "end": {"line": 0, "character": 4}
                }
            }
        ]);
        assert_eq!(
            format_locations(&root, &locations, "no definition found"),
            "src/a.rs:2:5: let x = 1;\nsrc/b.rs:1:3: fn b() {}"
        );
        assert_eq!(
            format_locations(&root, &Value::Null, "no definition found"),
            "no definition found"
        );
        assert_eq!(format_hover(&json!(null)), "no hover information");
        assert_eq!(format_hover(&json!({"contents": "plain"})), "plain");
        assert_eq!(
            format_hover(&json!({"contents": {"kind": "markdown", "value": "**bold**"}})),
            "**bold**"
        );
        assert_eq!(
            format_hover(&json!({"contents": [{"language": "rust", "value": "fn f()"}, "more"]})),
            "fn f()\n\nmore"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn definition_references_and_hover_use_the_fixture_server() {
        let root = temp_root("symbols");
        let file = root.join("main.rs");
        std::fs::write(&file, "fn main() {}\nfn other() {}\n").unwrap();
        let mut manager = LspManager::new(vec![fixture()]);
        assert_eq!(
            manager.definition(&root, &file, 0, 4).unwrap(),
            "main.rs:1:5: fn main() {}"
        );
        assert_eq!(
            manager.references(&root, &file, 0, 4).unwrap(),
            "main.rs:1:1: fn main() {}\nmain.rs:2:1: fn other() {}"
        );
        assert_eq!(
            manager.hover(&root, &file, 0, 4).unwrap(),
            "fn main() -> ()"
        );
        assert_eq!(
            manager.definition(&root, &file, 9, 0).unwrap(),
            "no definition found"
        );
        manager.stop_all();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn formats_document_symbols() {
        let root = temp_root("doc-symbols");
        let relative = Path::new("main.rs");
        let nested = json!([
            {
                "name": "main",
                "kind": 12,
                "selectionRange": {"start": {"line": 0, "character": 3}},
                "children": [
                    {"name": "x", "kind": 13, "selectionRange": {"start": {"line": 0, "character": 8}}}
                ]
            },
            {"name": "other", "kind": 12, "selectionRange": {"start": {"line": 1, "character": 3}}}
        ]);
        assert_eq!(
            format_symbols(&root, relative, &nested),
            "main.rs:1:4: function main\n  main.rs:1:9: variable x\nmain.rs:2:4: function other"
        );
        let other_file = root.join("lib.rs");
        std::fs::write(&other_file, "fn f() {}\n").unwrap();
        let flat = json!([
            {
                "name": "f",
                "kind": 12,
                "location": {
                    "uri": file_uri(&other_file),
                    "range": {"start": {"line": 0, "character": 3}}
                }
            },
            {"name": "weird", "kind": 99, "range": {"start": {"line": 2, "character": 0}}}
        ]);
        assert_eq!(
            format_symbols(&root, relative, &flat),
            "lib.rs:1:4: function f\nmain.rs:3:1: symbol weird"
        );
        assert_eq!(format_symbols(&root, relative, &Value::Null), "no symbols");
        assert_eq!(format_symbols(&root, relative, &json!([])), "no symbols");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn applies_text_edits_with_utf16_positions() {
        let text = "fn main() {}\r\nlet a = \"😀\";\n";
        let edits = vec![
            json!({"range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 7}}, "newText": "run"}),
            json!({"range": {"start": {"line": 1, "character": 9}, "end": {"line": 1, "character": 11}}, "newText": "b"}),
        ];
        assert_eq!(
            apply_text_edits(text, &edits).unwrap(),
            "fn run() {}\r\nlet a = \"b\";\n"
        );
        assert_eq!(
            apply_text_edits("abc", &[json!({"range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 3}}, "newText": "!"})]).unwrap(),
            "abc!"
        );
        let overlap = vec![
            json!({"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 2}}, "newText": "x"}),
            json!({"range": {"start": {"line": 0, "character": 1}, "end": {"line": 0, "character": 3}}, "newText": "y"}),
        ];
        assert!(
            apply_text_edits("abc", &overlap)
                .unwrap_err()
                .contains("overlapping")
        );
        let out_of_range = vec![
            json!({"range": {"start": {"line": 0, "character": 4}, "end": {"line": 0, "character": 4}}, "newText": "x"}),
        ];
        assert!(
            apply_text_edits("abc", &out_of_range)
                .unwrap_err()
                .contains("out of range")
        );
        let split = vec![
            json!({"range": {"start": {"line": 0, "character": 1}, "end": {"line": 0, "character": 1}}, "newText": "x"}),
        ];
        assert!(
            apply_text_edits("😀", &split)
                .unwrap_err()
                .contains("surrogate")
        );
    }

    #[test]
    fn workspace_edits_stay_inside_the_project_and_merge_document_changes() {
        let root = temp_root("workspace-edit");
        let file = root.join("a.rs");
        std::fs::write(&file, "fn a() {}\n").unwrap();
        let uri = file_uri(&file);
        let other_spelling = uri.replace("/a.rs", "/./a.rs");
        assert_ne!(uri, other_spelling);
        let edit = json!({
            "documentChanges": [
                {"textDocument": {"uri": uri}, "edits": [{"range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 4}}, "newText": "b"}]},
                {"textDocument": {"uri": other_spelling}, "edits": [{"range": {"start": {"line": 0, "character": 9}, "end": {"line": 0, "character": 9}}, "newText": " // b"}]}
            ]
        });
        let applied = apply_workspace_edit(&root, &edit).unwrap();
        assert_eq!(applied.len(), 1);
        assert_eq!(applied[0].relative, "a.rs");
        assert_eq!(applied[0].edits, 2);
        assert_eq!(applied[0].updated, "fn b() {} // b\n");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "fn b() {} // b\n");

        let outside = temp_root("workspace-edit-outside");
        let outside_file = outside.join("b.rs");
        std::fs::write(&outside_file, "fn b() {}\n").unwrap();
        let escape = json!({"changes": {file_uri(&outside_file): [{"range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 4}}, "newText": "c"}]}});
        let err = apply_workspace_edit(&root, &escape).unwrap_err();
        assert!(err.contains("outside the project"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&outside_file).unwrap(),
            "fn b() {}\n"
        );

        let partial = json!({"documentChanges": [
            {"textDocument": {"uri": file_uri(&file)}, "edits": [{"range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 4}}, "newText": "z"}]},
            {"textDocument": {"uri": file_uri(&outside_file)}, "edits": [{"range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 4}}, "newText": "z"}]}
        ]});
        let err = apply_workspace_edit(&root, &partial).unwrap_err();
        assert!(err.contains("outside the project"), "{err}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "fn b() {} // b\n");

        let resource = json!({"documentChanges": [{"kind": "create", "uri": file_uri(&file)}]});
        let err = apply_workspace_edit(&root, &resource).unwrap_err();
        assert!(err.contains("unsupported resource operation"), "{err}");
        let malformed = json!({"documentChanges": [{"textDocument": {"uri": file_uri(&file)}}]});
        let err = apply_workspace_edit(&root, &malformed).unwrap_err();
        assert!(err.contains("without edits"), "{err}");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn workspace_edit_rolls_back_written_files_when_a_later_write_fails() {
        let root = temp_root("workspace-rollback");
        let first = root.join("a.rs");
        let second = root.join("b.rs");
        std::fs::write(&first, "fn a() {}\n").unwrap();
        std::fs::write(&second, "fn b() {}\n").unwrap();
        let original = std::fs::metadata(&second).unwrap().permissions();
        let mut permissions = original.clone();
        permissions.set_readonly(true);
        std::fs::set_permissions(&second, permissions).unwrap();
        let edit = json!({"documentChanges": [
            {"textDocument": {"uri": file_uri(&first)}, "edits": [{"range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 4}}, "newText": "x"}]},
            {"textDocument": {"uri": file_uri(&second)}, "edits": [{"range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 4}}, "newText": "y"}]}
        ]});
        let result = apply_workspace_edit(&root, &edit);
        std::fs::set_permissions(&second, original).unwrap();
        let err = result.unwrap_err();
        assert!(err.contains("cannot write"), "{err}");
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "fn a() {}\n");
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "fn b() {}\n");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn document_symbols_and_rename_use_the_fixture_server() {
        let root = temp_root("rename");
        let file = root.join("main.rs");
        std::fs::write(&file, "fn main() {}\nfn other() {}\n").unwrap();
        let mut manager = LspManager::new(vec![fixture()]);
        assert_eq!(
            manager.document_symbols(&root, &file).unwrap(),
            "main.rs:1:4: function main\n  main.rs:1:9: variable x\nmain.rs:2:4: function other"
        );
        assert_eq!(
            manager.rename(&root, &file, 0, 3, "run").unwrap(),
            "renamed to `run`: 2 edits in 1 file(s)\nmain.rs: 2 edits"
        );
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "fn run() {}\nfn run() {}\n"
        );
        assert_eq!(
            manager
                .servers
                .get("fixture")
                .unwrap()
                .versions
                .get(&file_uri(&file))
                .copied(),
            Some(3)
        );
        assert_eq!(
            manager.rename(&root, &file, 9, 0, "run").unwrap(),
            "no rename edits"
        );
        let empty = manager.rename(&root, &file, 0, 3, "  ").unwrap_err();
        assert!(empty.contains("must not be empty"), "{empty}");
        manager.stop_all();
        let _ = std::fs::remove_dir_all(&root);
    }
}
