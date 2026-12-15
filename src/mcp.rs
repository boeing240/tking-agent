use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

use crate::cancel;
use crate::config::McpServerConfig;
use crate::provider::ToolSpec;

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
            let Ok(mut server) = self.start_server(&config) else {
                continue;
            };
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
                    if let Some(list) = value["tools"].as_array() {
                        for tool in list {
                            let Some(name) = tool["name"].as_str() else {
                                continue;
                            };
                            let full = format!("mcp__{}__{}", config.name, name);
                            self.tools.push(ToolSpec {
                                name: full,
                                description: tool["description"]
                                    .as_str()
                                    .unwrap_or_default()
                                    .to_owned(),
                                parameters: tool
                                    .get("inputSchema")
                                    .cloned()
                                    .unwrap_or_else(|| json!({"type": "object"})),
                            });
                        }
                    }
                    self.servers.insert(config.name.clone(), server);
                }
                Err(_) => {
                    server.stop();
                }
            }
        }
        self.tools.clone()
    }

    fn start_server(&self, config: &McpServerConfig) -> Result<McpServer, String> {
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
        })
    }

    pub fn call(&mut self, full_name: &str, arguments: &Value) -> Result<String, String> {
        let rest = full_name
            .strip_prefix("mcp__")
            .ok_or_else(|| format!("not an mcp tool `{full_name}`"))?;
        let (server_name, tool_name) = rest
            .split_once("__")
            .ok_or_else(|| format!("bad mcp tool name `{full_name}`"))?;
        let server = self
            .servers
            .get_mut(server_name)
            .ok_or_else(|| format!("mcp server `{server_name}` is not running"))?;
        let result = server.request(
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

    pub fn stop_all(&mut self) {
        for (_, server) in self.servers.drain() {
            server.stop();
        }
    }
}

impl Drop for McpManager {
    fn drop(&mut self) {
        self.stop_all();
    }
}

impl McpServer {
    fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.next_id += 1;
        let id = self.next_id;
        let line =
            json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string();
        writeln!(self.stdin, "{line}").map_err(|err| err.to_string())?;
        self.stdin.flush().map_err(|err| err.to_string())?;
        loop {
            if cancel::poll() {
                return Err("cancelled".to_owned());
            }
            let reply = match self.lines.recv_timeout(Duration::from_millis(50)) {
                Ok(reply) => reply,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    return Err("mcp server closed stdout".to_owned());
                }
            };
            let Ok(value) = serde_json::from_str::<Value>(reply.trim()) else {
                continue;
            };
            if value["id"].as_u64() != Some(id) {
                continue;
            }
            if let Some(error) = value.get("error") {
                return Err(format!("mcp error: {error}"));
            }
            return Ok(value.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    fn notify(&mut self, method: &str, params: Value) -> Result<(), String> {
        let line = json!({"jsonrpc": "2.0", "method": method, "params": params}).to_string();
        writeln!(self.stdin, "{line}").map_err(|err| err.to_string())?;
        self.stdin.flush().map_err(|err| err.to_string())
    }

    fn stop(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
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

    fn fixture() -> McpServerConfig {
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
            env: HashMap::new(),
        }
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
}
