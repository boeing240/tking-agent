use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use serde_json::Value;

use crate::cancel;
use crate::config::{Config, Policy};
use crate::provider::{Message, Provider, Request, StreamEvent, ToolCall};
use crate::tools::{self, BackgroundTasks, PersistentShell, TodoItem, ToolContext, ToolOutcome};

pub const DEFAULT_STEPS: usize = 8;
pub const MAX_STEPS: usize = 32;

pub fn run(
    prompt: &str,
    provider: &Arc<dyn Provider>,
    config: &Config,
    root: &Path,
    max_steps: usize,
) -> Result<String, String> {
    let max_steps = max_steps.clamp(1, MAX_STEPS);
    let mut messages = vec![
        Message::system(format!(
            "You are a focused subagent working in {}. Use tools to finish the task and reply with the final answer only.",
            root.display()
        )),
        Message::user(prompt),
    ];
    let mut specs = tools::specs();
    specs.retain(|spec| spec.name != "task" && spec.name != "lsp_diagnostics");
    let mut todos = Vec::new();
    let mut background = BackgroundTasks::default();
    let mut shell = PersistentShell::new(root.to_path_buf());
    let mut last_text = String::new();
    for _ in 0..max_steps {
        if cancel::requested() {
            return Err("cancelled".to_owned());
        }
        let request = Request {
            model: provider.model().to_owned(),
            messages: messages.clone(),
            tools: specs.clone(),
            max_tokens: config.max_tokens,
        };
        let mut text = String::new();
        let mut calls: Vec<ToolCall> = Vec::new();
        for event in stream_step(provider, &request)? {
            match event {
                StreamEvent::Text(chunk) => text.push_str(&chunk),
                StreamEvent::ToolCall(call) => calls.push(call),
                StreamEvent::Usage { .. } | StreamEvent::Done => {}
            }
        }
        if cancel::requested() {
            return Err("cancelled".to_owned());
        }
        let mut assistant = Message::assistant(text.clone());
        assistant.tool_calls = calls.clone();
        messages.push(assistant);
        if calls.is_empty() {
            return Ok(text);
        }
        last_text = text;
        for call in calls {
            if cancel::requested() {
                return Err("cancelled".to_owned());
            }
            let outcome = run_call(&call, config, root, &mut todos, &mut background, &mut shell);
            let mut content = outcome.content;
            if content.chars().count() > 8000 {
                content = content.chars().take(8000).collect();
            }
            messages.push(Message::tool(call.id.clone(), content));
        }
    }
    Ok(if last_text.is_empty() {
        format!("subagent stopped after {max_steps} steps")
    } else {
        last_text
    })
}

fn stream_step(
    provider: &Arc<dyn Provider>,
    request: &Request,
) -> Result<Vec<StreamEvent>, String> {
    let (tx, rx) = mpsc::channel::<Result<StreamEvent, String>>();
    let provider = Arc::clone(provider);
    let request = request.clone();
    thread::spawn(move || {
        let result = provider.stream(&request, &mut |event| {
            let _ = tx.send(Ok(event));
        });
        if let Err(err) = result {
            let _ = tx.send(Err(err));
        }
    });
    let mut events = Vec::new();
    loop {
        if cancel::requested() {
            return Err("cancelled".to_owned());
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(Ok(StreamEvent::Done)) => return Ok(events),
            Ok(Ok(event)) => events.push(event),
            Ok(Err(err)) => return Err(err),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(events),
        }
    }
}

fn run_call(
    call: &ToolCall,
    config: &Config,
    root: &Path,
    todos: &mut Vec<TodoItem>,
    background: &mut BackgroundTasks,
    shell: &mut PersistentShell,
) -> ToolOutcome {
    if cancel::requested() {
        return ToolOutcome::err("cancelled");
    }
    match config.policy(&call.name) {
        Policy::Deny => ToolOutcome::err("permission denied"),
        Policy::Ask => ToolOutcome::err(format!(
            "permission denied: `{}` needs approval and a subagent cannot ask",
            call.name
        )),
        Policy::Allow => {
            if call.name.starts_with("mcp__")
                || call.name == "lsp_diagnostics"
                || call.name == "task"
            {
                return ToolOutcome::err(format!("`{}` is not available in a subagent", call.name));
            }
            let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
            let mut ctx = ToolContext {
                root: root.to_path_buf(),
                config,
                bridge: None,
                todos,
                background,
                shell,
                tick: None,
                interactive: false,
            };
            tools::execute(&call.name, &args, &mut ctx)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use serde_json::json;

    use crate::provider::{StreamEvent, ToolSpec};

    struct ScriptedProvider {
        turns: Mutex<Vec<Vec<StreamEvent>>>,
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
        ) -> Result<(), String> {
            self.requests.lock().unwrap().push(request.clone());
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

    fn scripted(turns: Vec<Vec<StreamEvent>>) -> (Arc<dyn Provider>, Arc<ScriptedProvider>) {
        let provider = Arc::new(ScriptedProvider {
            turns: Mutex::new(turns),
            requests: Mutex::new(Vec::new()),
        });
        let handle: Arc<dyn Provider> = provider.clone();
        (handle, provider)
    }

    #[test]
    fn subagent_runs_read_tool_and_returns_final_text() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-subagent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.txt"), "hello subagent\n").unwrap();
        let (provider, handle) = scripted(vec![
            vec![
                StreamEvent::Text("reading".to_owned()),
                StreamEvent::ToolCall(ToolCall {
                    id: "c1".to_owned(),
                    name: "read".to_owned(),
                    arguments: json!({"path": "a.txt"}).to_string(),
                }),
                StreamEvent::Done,
            ],
            vec![
                StreamEvent::Text("found hello".to_owned()),
                StreamEvent::Done,
            ],
        ]);
        let config = Config::default();
        let answer = run(
            "what is in a.txt?",
            &provider,
            &config,
            &root,
            DEFAULT_STEPS,
        )
        .unwrap();
        assert_eq!(answer, "found hello");
        let requests = handle.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        let tool_message = requests[1]
            .messages
            .iter()
            .find(|message| message.role == "tool")
            .unwrap();
        assert!(tool_message.content.contains("hello subagent"));
        let specs: &Vec<ToolSpec> = &requests[0].tools;
        assert!(specs.iter().all(|spec| spec.name != "task"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn subagent_denies_ask_tools_without_prompting() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-subagent-ask-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let (provider, handle) = scripted(vec![
            vec![
                StreamEvent::ToolCall(ToolCall {
                    id: "c1".to_owned(),
                    name: "write".to_owned(),
                    arguments: json!({"path": "x.txt", "content": "x"}).to_string(),
                }),
                StreamEvent::Done,
            ],
            vec![
                StreamEvent::Text("could not write".to_owned()),
                StreamEvent::Done,
            ],
        ]);
        let config = Config::default();
        let answer = run("write a file", &provider, &config, &root, DEFAULT_STEPS).unwrap();
        assert_eq!(answer, "could not write");
        let requests = handle.requests.lock().unwrap();
        let tool_message = requests[1]
            .messages
            .iter()
            .find(|message| message.role == "tool")
            .unwrap();
        assert!(tool_message.content.contains("needs approval"));
        assert!(!root.join("x.txt").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    fn tool_turn(id: &str) -> Vec<StreamEvent> {
        vec![
            StreamEvent::ToolCall(ToolCall {
                id: id.to_owned(),
                name: "read".to_owned(),
                arguments: json!({"path": "a.txt"}).to_string(),
            }),
            StreamEvent::Done,
        ]
    }

    #[test]
    fn subagent_stops_after_max_steps() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-subagent-steps-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.txt"), "data\n").unwrap();
        let (provider, handle) = scripted(vec![tool_turn("c1"), tool_turn("c2")]);
        let config = Config::default();
        assert_eq!(DEFAULT_STEPS, 8);
        assert_eq!(MAX_STEPS, 32);
        let answer = run("keep reading", &provider, &config, &root, 2).unwrap();
        assert_eq!(answer, "subagent stopped after 2 steps");
        assert_eq!(handle.requests.lock().unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn subagent_caps_max_steps_at_32() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-subagent-cap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.txt"), "data\n").unwrap();
        let turns = (0..MAX_STEPS)
            .map(|i| tool_turn(&format!("c{i}")))
            .collect();
        let (provider, handle) = scripted(turns);
        let config = Config::default();
        let answer = run("keep reading", &provider, &config, &root, 100).unwrap();
        assert_eq!(answer, "subagent stopped after 32 steps");
        assert_eq!(handle.requests.lock().unwrap().len(), MAX_STEPS);
        let _ = std::fs::remove_dir_all(&root);
    }
}
