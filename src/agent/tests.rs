mod chat;
mod compact;
mod config;
mod hooks;
mod prompt;
mod sessions;
mod tasks;
mod turn;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::bridge::Bridge;
use crate::config::{Config, HookConfig, Policy};
use crate::lsp::LspManager;
use crate::mcp::McpManager;
use crate::permission::PermissionEngine;
use crate::provider::{self, Message, Provider, Request, StreamEvent, ToolCall};
use crate::session::Session;
use crate::tools::{BackgroundTasks, PersistentShell, TodoItem, TodoStatus};
use crate::tui::{self, Tui};
use crate::usage::{Usage, estimate_tokens};
use crate::{cancel, slash};

use super::*;

fn test_agent(root: &Path, bridge: Option<Bridge>) -> Agent {
    let mut config = Config::default();
    config.providers.push(crate::config::ProviderConfig {
        name: "local".to_owned(),
        kind: crate::config::ProviderKind::Openai,
        base_url: "http://127.0.0.1:1".to_owned(),
        model: "local-model".to_owned(),
        context_window: None,
    });
    config.default_provider = "local".to_owned();
    let config_path = root.join("config.json");
    let provider = provider::create(&config, "local").unwrap();
    let session = Session::new(root).unwrap();
    Agent {
        config: config.clone(),
        config_path: config_path.clone(),
        config_stamp: crate::config::stamp(&config_path),
        provider_name: "local".to_owned(),
        provider,
        root: root.to_path_buf(),
        session,
        messages: Vec::new(),
        bridge,
        permissions: PermissionEngine::new(config),
        mcp: McpManager::new(Vec::new()),
        lsp: LspManager::new(Vec::new()),
        todos: Vec::new(),
        background: BackgroundTasks::default(),
        shell: PersistentShell::new(root.to_path_buf()),
        usage: Usage::default(),
        plan_mode: false,
        context: Value::Null,
        selection: None,
        quit_requested: false,
        startup_fullscreen: None,
        session_allow: HashSet::new(),
    }
}

fn mcp_fixture_config() -> crate::config::McpServerConfig {
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("mcp_server.ps1");
    crate::config::McpServerConfig {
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

fn lsp_fixture_config() -> crate::config::LspServerConfig {
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("lsp_server.ps1");
    crate::config::LspServerConfig {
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

fn recording_bridge(calls: Arc<Mutex<Vec<(String, Value)>>>) -> Bridge {
    let log = calls.clone();
    let mut bridge = Bridge::fake(move |method, params| {
        log.lock()
            .unwrap()
            .push((method.to_owned(), params.clone()));
        Ok(match method {
            "workspace.list" => json!({
                "focused": 3,
                "active_tab": 0,
                "panes": [
                    {"pane": 3, "tab": 0, "focused": true, "title": "pwsh", "cwd": "C:\\Work"},
                    {"pane": 4, "tab": 0, "focused": false, "title": null, "cwd": "C:\\Other"}
                ]
            }),
            "context.pane" => {
                json!({"pane": params.get("pane").cloned().unwrap_or(json!(3)), "cwd": "C:\\Work"})
            }
            "workspace.open" => json!({"pane": 9}),
            "workspace.zoom" => {
                json!({"pane": params.get("pane").cloned().unwrap_or(json!(3)), "zoomed": params["on"]})
            }
            "workspace.focus" => json!({"pane": params["pane"]}),
            "pane.type" => json!({"pane": 3}),
            _ => Value::Null,
        })
    });
    bridge.linked = Some(3);
    bridge
}

fn workspace_root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("tking-agent-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/main.rs"), "fn main() {}").unwrap();
    std::fs::create_dir_all(root.join("my folder")).unwrap();
    root
}

fn tool_step_provider(steps: usize, final_text: &str) -> Arc<ScriptedProvider> {
    let mut turns: Vec<Vec<StreamEvent>> = (0..steps)
        .map(|index| {
            vec![
                StreamEvent::ToolCall(ToolCall {
                    id: format!("call-{index}"),
                    name: "read".to_owned(),
                    arguments: json!({"path": "src/main.rs"}).to_string(),
                }),
                StreamEvent::Done,
            ]
        })
        .collect();
    turns.push(vec![
        StreamEvent::Text(final_text.to_owned()),
        StreamEvent::Done,
    ]);
    Arc::new(ScriptedProvider {
        turns: Mutex::new(turns),
        delay: Duration::ZERO,
        requests: Mutex::new(Vec::new()),
    })
}

struct ScriptedProvider {
    turns: Mutex<Vec<Vec<StreamEvent>>>,
    delay: Duration,
    requests: Mutex<Vec<Request>>,
}

impl Provider for ScriptedProvider {
    fn name(&self) -> &str {
        "scripted"
    }

    fn model(&self) -> &str {
        "scripted-model"
    }

    fn stream(
        &self,
        request: &Request,
        on_event: &mut dyn FnMut(StreamEvent),
        _cancel: &cancel::CancelToken,
    ) -> Result<(), String> {
        self.requests.lock().unwrap().push(request.clone());
        thread::sleep(self.delay);
        let mut turns = self.turns.lock().unwrap();
        if turns.is_empty() {
            return Err("no scripted turns left".to_owned());
        }
        for event in turns.remove(0) {
            on_event(event);
        }
        Ok(())
    }
}

struct ScriptedErrorProvider {
    turns: Mutex<Vec<Result<Vec<StreamEvent>, String>>>,
    requests: Mutex<Vec<Request>>,
}

impl Provider for ScriptedErrorProvider {
    fn name(&self) -> &str {
        "scripted"
    }

    fn model(&self) -> &str {
        "scripted-model"
    }

    fn stream(
        &self,
        request: &Request,
        on_event: &mut dyn FnMut(StreamEvent),
        _cancel: &cancel::CancelToken,
    ) -> Result<(), String> {
        self.requests.lock().unwrap().push(request.clone());
        let mut turns = self.turns.lock().unwrap();
        if turns.is_empty() {
            return Err("no scripted turns left".to_owned());
        }
        let events = turns.remove(0)?;
        for event in events {
            on_event(event);
        }
        Ok(())
    }
}

fn task_call(id: &str, name: &str, args: Value) -> ToolCall {
    ToolCall {
        id: id.to_owned(),
        name: name.to_owned(),
        arguments: args.to_string(),
    }
}

fn finished_events(agent: &Agent) -> usize {
    agent
        .messages
        .iter()
        .filter(|message| {
            message
                .content
                .contains("[background subagent 1 finished: done]")
        })
        .count()
}

fn git_run(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn git_repo(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "tking-agent-task-git-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    git_run(&root, &["init", "-q"]);
    std::fs::write(root.join("a.txt"), "committed\n").unwrap();
    git_run(&root, &["add", "-A"]);
    git_run(
        &root,
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@local",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-m",
            "init",
        ],
    );
    root
}

fn scripted_write_provider(content: &str, text: &str) -> Arc<ScriptedProvider> {
    Arc::new(ScriptedProvider {
        turns: Mutex::new(vec![
            vec![
                StreamEvent::ToolCall(ToolCall {
                    id: "c1".to_owned(),
                    name: "write".to_owned(),
                    arguments: json!({"path": "b.txt", "content": content}).to_string(),
                }),
                StreamEvent::Done,
            ],
            vec![StreamEvent::Text(text.to_owned()), StreamEvent::Done],
        ]),
        delay: Duration::from_millis(1),
        requests: Mutex::new(Vec::new()),
    })
}

struct DirtyingProvider {
    root: std::path::PathBuf,
    turns: Mutex<Vec<Vec<StreamEvent>>>,
}

impl Provider for DirtyingProvider {
    fn name(&self) -> &str {
        "scripted"
    }

    fn model(&self) -> &str {
        "scripted-model"
    }

    fn stream(
        &self,
        _request: &Request,
        on_event: &mut dyn FnMut(StreamEvent),
        _cancel: &cancel::CancelToken,
    ) -> Result<(), String> {
        let _ = std::fs::write(self.root.join("a.txt"), "changed during run\n");
        let mut turns = self.turns.lock().unwrap();
        if turns.is_empty() {
            return Err("no scripted turns left".to_owned());
        }
        for event in turns.remove(0) {
            on_event(event);
        }
        Ok(())
    }
}
