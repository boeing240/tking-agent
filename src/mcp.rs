use std::collections::HashMap;
use std::fmt;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

use crate::cancel;
use crate::config::McpServerConfig;
use crate::provider::ToolSpec;
use crate::web;

const MAX_RESOURCE_PAGES: usize = 20;

pub struct McpManager {
    configs: Vec<McpServerConfig>,
    servers: HashMap<String, McpServer>,
    tools: Vec<ToolSpec>,
    started: bool,
}

struct McpServer {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
    next_id: u64,
    tools: Vec<ToolSpec>,
}

enum McpError {
    Transport(String),
    Remote(String),
    Cancelled,
}

impl fmt::Display for McpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            McpError::Transport(message) | McpError::Remote(message) => f.write_str(message),
            McpError::Cancelled => f.write_str("cancelled"),
        }
    }
}

impl McpManager {
    pub fn new(configs: Vec<McpServerConfig>) -> McpManager {
        McpManager {
            configs,
            servers: HashMap::new(),
            tools: Vec::new(),
            started: false,
        }
    }

    pub fn list_tools(&mut self) -> Vec<ToolSpec> {
        if self.started {
            return self.tools.clone();
        }
        self.started = true;
        let configs = self.configs.clone();
        for config in configs {
            if let Ok(server) = self.connect(&config) {
                self.servers.insert(config.name.clone(), server);
            }
        }
        self.refresh_tools();
        self.tools.clone()
    }

    fn connect(&self, config: &McpServerConfig) -> Result<McpServer, String> {
        let mut server = start_server(config)?;
        let result = server
            .request(
                "initialize",
                json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": {"name": "tking-agent", "version": env!("CARGO_PKG_VERSION")}
                }),
            )
            .and_then(|_| {
                server.notify("notifications/initialized", json!({}))?;
                server.request("tools/list", json!({}))
            });
        match result {
            Ok(value) => {
                server.tools = parse_tools(&config.name, &value);
                Ok(server)
            }
            Err(err) => {
                server.stop();
                Err(err.to_string())
            }
        }
    }

    fn refresh_tools(&mut self) {
        self.tools = self
            .configs
            .iter()
            .filter_map(|config| self.servers.get(&config.name))
            .flat_map(|server| server.tools.iter().cloned())
            .collect();
    }

    pub fn call(&mut self, full_name: &str, arguments: &Value) -> Result<String, String> {
        let rest = full_name
            .strip_prefix("mcp__")
            .ok_or_else(|| format!("not an mcp tool `{full_name}`"))?;
        let (server_name, tool_name) = rest
            .split_once("__")
            .ok_or_else(|| format!("bad mcp tool name `{full_name}`"))?;
        let result = self.request_with_reconnect(
            server_name,
            "tools/call",
            json!({"name": tool_name, "arguments": arguments}),
        )?;
        let mut parts = Vec::new();
        if let Some(content) = result["content"].as_array() {
            for item in content {
                if let Some(text) = item["text"].as_str() {
                    parts.push(text.to_owned());
                } else {
                    parts.push(item.to_string());
                }
            }
        }
        if parts.is_empty() {
            Ok(result.to_string())
        } else {
            Ok(parts.join("\n"))
        }
    }

    pub fn list_resources(&mut self, server_name: &str) -> Result<String, String> {
        let mut lines = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_RESOURCE_PAGES {
            let params = match &cursor {
                Some(cursor) => json!({"cursor": cursor}),
                None => json!({}),
            };
            let value = self.request_with_reconnect(server_name, "resources/list", params)?;
            if let Some(resources) = value["resources"].as_array() {
                for resource in resources {
                    lines.push(format_resource(resource));
                }
            }
            cursor = value["nextCursor"].as_str().map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }
        if lines.is_empty() {
            Ok("no resources".to_owned())
        } else {
            Ok(web::truncate_output(
                &lines.join("\n"),
                web::MAX_OUTPUT_CHARS,
            ))
        }
    }

    pub fn read_resource(&mut self, server_name: &str, uri: &str) -> Result<String, String> {
        let value =
            self.request_with_reconnect(server_name, "resources/read", json!({"uri": uri}))?;
        let mut parts = Vec::new();
        if let Some(contents) = value["contents"].as_array() {
            for item in contents {
                if let Some(text) = item["text"].as_str() {
                    parts.push(text.to_owned());
                } else if let Some(blob) = item["blob"].as_str() {
                    let mime = item["mimeType"]
                        .as_str()
                        .unwrap_or("application/octet-stream");
                    parts.push(format!("[binary {mime}: {} base64 chars]", blob.len()));
                } else {
                    parts.push(item.to_string());
                }
            }
        }
        let out = if parts.is_empty() {
            value.to_string()
        } else {
            parts.join("\n")
        };
        Ok(web::truncate_output(&out, web::MAX_OUTPUT_CHARS))
    }

    fn request_with_reconnect(
        &mut self,
        server_name: &str,
        method: &str,
        params: Value,
    ) -> Result<Value, String> {
        let server = self
            .servers
            .get_mut(server_name)
            .ok_or_else(|| format!("mcp server `{server_name}` is not running"))?;
        match server.request(method, params.clone()) {
            Ok(value) => Ok(value),
            Err(McpError::Remote(message)) => Err(message),
            Err(McpError::Cancelled) => Err("cancelled".to_owned()),
            Err(McpError::Transport(first)) => {
                let Some(config) = self
                    .configs
                    .iter()
                    .find(|config| config.name == server_name)
                    .cloned()
                else {
                    return Err(format!(
                        "{first}; mcp server `{server_name}` is not configured"
                    ));
                };
                if let Some(old) = self.servers.remove(server_name) {
                    old.stop();
                }
                match self.connect(&config) {
                    Ok(mut server) => {
                        let retry = server.request(method, params);
                        self.servers.insert(server_name.to_owned(), server);
                        self.refresh_tools();
                        retry.map_err(|err| err.to_string())
                    }
                    Err(err) => {
                        self.refresh_tools();
                        Err(format!("{first}; restart failed: {err}"))
                    }
                }
            }
        }
    }

    pub fn stop_all(&mut self) {
        for (_, server) in self.servers.drain() {
            server.stop();
        }
        self.refresh_tools();
    }
}

impl Drop for McpManager {
    fn drop(&mut self) {
        self.stop_all();
    }
}

impl McpServer {
    fn request(&mut self, method: &str, params: Value) -> Result<Value, McpError> {
        self.next_id += 1;
        let id = self.next_id;
        let line =
            json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string();
        writeln!(self.stdin, "{line}").map_err(|err| McpError::Transport(err.to_string()))?;
        self.stdin
            .flush()
            .map_err(|err| McpError::Transport(err.to_string()))?;
        loop {
            if cancel::poll() {
                return Err(McpError::Cancelled);
            }
            let reply = match self.lines.recv_timeout(Duration::from_millis(50)) {
                Ok(reply) => reply,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(McpError::Transport("mcp server closed stdout".to_owned()));
                }
            };
            let Ok(value) = serde_json::from_str::<Value>(reply.trim()) else {
                continue;
            };
            if value["id"].as_u64() != Some(id) {
                continue;
            }
            if let Some(error) = value.get("error") {
                return Err(McpError::Remote(format!("mcp error: {error}")));
            }
            return Ok(value.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    fn notify(&mut self, method: &str, params: Value) -> Result<(), McpError> {
        let line = json!({"jsonrpc": "2.0", "method": method, "params": params}).to_string();
        writeln!(self.stdin, "{line}").map_err(|err| McpError::Transport(err.to_string()))?;
        self.stdin
            .flush()
            .map_err(|err| McpError::Transport(err.to_string()))
    }

    fn stop(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start_server(config: &McpServerConfig) -> Result<McpServer, String> {
    let mut command = Command::new(&config.command);
    command
        .args(&config.args)
        .envs(&config.env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|err| format!("cannot start mcp server `{}`: {err}", config.name))?;
    let stdin = child.stdin.take().ok_or("no stdin")?;
    let stdout = child.stdout.take().ok_or("no stdout")?;
    let (tx, lines) = mpsc::channel();
    spawn_stdout_reader(stdout, tx);
    Ok(McpServer {
        child,
        stdin,
        lines,
        next_id: 0,
        tools: Vec::new(),
    })
}

fn parse_tools(server_name: &str, value: &Value) -> Vec<ToolSpec> {
    let mut tools = Vec::new();
    if let Some(list) = value["tools"].as_array() {
        for tool in list {
            let Some(name) = tool["name"].as_str() else {
                continue;
            };
            tools.push(ToolSpec {
                name: format!("mcp__{server_name}__{name}"),
                description: tool["description"].as_str().unwrap_or_default().to_owned(),
                parameters: tool
                    .get("inputSchema")
                    .cloned()
                    .unwrap_or_else(|| json!({"type": "object"})),
            });
        }
    }
    tools
}

fn format_resource(resource: &Value) -> String {
    let uri = resource["uri"].as_str().unwrap_or("");
    let name = resource["name"].as_str().unwrap_or("");
    let mime = resource["mimeType"].as_str().unwrap_or("");
    let description = resource["description"].as_str().unwrap_or("");
    let mut line = uri.to_owned();
    if !name.is_empty() && name != uri {
        line.push_str(&format!(" — {name}"));
    }
    if !mime.is_empty() {
        line.push_str(&format!(" ({mime})"));
    }
    if !description.is_empty() {
        line.push_str(&format!(": {description}"));
    }
    line
}

fn spawn_stdout_reader(stdout: ChildStdout, tx: Sender<String>) {
    thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if tx.send(line.clone()).is_err() {
                        break;
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_with_env(env: HashMap<String, String>) -> McpServerConfig {
        let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("mcp_server.ps1");
        McpServerConfig {
            name: "fixture".to_owned(),
            command: "powershell.exe".to_owned(),
            args: vec![
                "-NoProfile".to_owned(),
                "-ExecutionPolicy".to_owned(),
                "Bypass".to_owned(),
                "-File".to_owned(),
                script.to_string_lossy().into_owned(),
            ],
            env,
        }
    }

    fn fixture() -> McpServerConfig {
        fixture_with_env(HashMap::new())
    }

    fn tool_names(tools: &[ToolSpec]) -> Vec<String> {
        tools.iter().map(|tool| tool.name.clone()).collect()
    }

    #[test]
    fn lists_and_calls_tools_over_stdio() {
        let mut manager = McpManager::new(vec![fixture()]);
        let tools = manager.list_tools();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "mcp__fixture__echo");
        let result = manager
            .call("mcp__fixture__echo", &json!({"text": "hi"}))
            .unwrap();
        assert_eq!(result, "echo: hi");
        manager.stop_all();
    }

    #[test]
    fn lists_and_reads_resources() {
        let mut manager = McpManager::new(vec![fixture()]);
        manager.list_tools();
        let listed = manager.list_resources("fixture").unwrap();
        assert_eq!(
            listed,
            "fixture://note — Fixture note (text/plain): A note from the fixture\nfixture://data — Fixture data (application/octet-stream)"
        );
        assert_eq!(
            manager.read_resource("fixture", "fixture://note").unwrap(),
            "hello from fixture"
        );
        assert_eq!(
            manager.read_resource("fixture", "fixture://data").unwrap(),
            "[binary application/octet-stream: 4 base64 chars]"
        );
        let missing = manager
            .read_resource("fixture", "fixture://missing")
            .unwrap_err();
        assert!(missing.contains("resource not found"), "{missing}");
        assert!(manager.list_resources("absent").is_err());
        assert_eq!(
            manager
                .call("mcp__fixture__echo", &json!({"text": "still"}))
                .unwrap(),
            "echo: still"
        );
        manager.stop_all();
    }

    #[test]
    fn restarts_the_server_once_and_relists_tools_after_a_crash() {
        let dir =
            std::env::temp_dir().join(format!("tking-agent-mcp-crash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let crash = dir.join("crash");
        let mut env = HashMap::new();
        env.insert(
            "MCP_FIXTURE_CRASH_FILE".to_owned(),
            crash.to_string_lossy().into_owned(),
        );
        let mut manager = McpManager::new(vec![fixture_with_env(env)]);
        let initial = manager.list_tools();
        assert_eq!(
            tool_names(&initial),
            vec!["mcp__fixture__echo", "mcp__fixture__crash_once"]
        );
        let result = manager
            .call("mcp__fixture__crash_once", &json!({}))
            .unwrap();
        assert_eq!(result, "survived restart");
        assert!(crash.exists());
        let refreshed = manager.list_tools();
        let names = tool_names(&refreshed);
        assert!(
            names.contains(&"mcp__fixture__echo".to_owned()),
            "{names:?}"
        );
        assert!(
            names.contains(&"mcp__fixture__echo_after_restart".to_owned()),
            "{names:?}"
        );
        assert_eq!(
            manager
                .call("mcp__fixture__echo", &json!({"text": "again"}))
                .unwrap(),
            "echo: again"
        );
        manager.stop_all();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
