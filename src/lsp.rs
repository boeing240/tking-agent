use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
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
        if self.configs.is_empty() {
            return Err("no language servers configured".to_owned());
        }
        let canonical_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let canonical_path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let relative = canonical_path.strip_prefix(&canonical_root).unwrap_or(path);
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
        let server = self
            .servers
            .get_mut(&config.name)
            .ok_or_else(|| "language server is not running".to_owned())?;
        let text = std::fs::read_to_string(&canonical_path)
            .map_err(|err| format!("cannot read {}: {err}", canonical_path.display()))?;
        let uri = file_uri(&canonical_path);
        let version = server.versions.get(&uri).copied().unwrap_or(0) + 1;
        if server.versions.contains_key(&uri) {
            server.notify(
                "textDocument/didChange",
                json!({
                    "textDocument": {"uri": uri, "version": version},
                    "contentChanges": [{"text": text}]
                }),
            )?;
        } else {
            server.notify(
                "textDocument/didOpen",
                json!({
                    "textDocument": {
                        "uri": uri,
                        "languageId": language,
                        "version": version,
                        "text": text
                    }
                }),
            )?;
        }
        server.versions.insert(uri.clone(), version);
        server.wait_diagnostics(&uri, Duration::from_millis(1500));
        let diagnostics = server.diagnostics.get(&uri).cloned().unwrap_or_default();
        Ok(format_diagnostics(relative, &diagnostics))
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
}
