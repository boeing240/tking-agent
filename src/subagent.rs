use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::Value;

use crate::cancel::{self, CancelToken};
use crate::config::{Config, Policy};
use crate::provider::{Message, Provider, Request, StreamEvent, ToolCall, ToolSpec};
use crate::tools::{self, BackgroundTasks, PersistentShell, TodoItem, ToolContext, ToolOutcome};
use crate::worktree::Worktree;

pub const DEFAULT_STEPS: usize = 8;
pub const MAX_STEPS: usize = 32;
const OUTPUT_LIMIT: usize = 32_000;

struct WorkerState {
    messages: Vec<Message>,
    specs: Vec<ToolSpec>,
    todos: Vec<TodoItem>,
    background: BackgroundTasks,
    shell: PersistentShell,
    preloaded: String,
}

impl WorkerState {
    fn new(root: &Path, preloaded: &str) -> WorkerState {
        let mut specs = tools::specs();
        specs.retain(|spec| !agent_only_tool(&spec.name));
        WorkerState {
            messages: vec![Message::system(system_prompt(root, preloaded))],
            specs,
            todos: Vec::new(),
            background: BackgroundTasks::default(),
            shell: PersistentShell::new(root.to_path_buf()),
            preloaded: preloaded.to_owned(),
        }
    }

    fn set_root(&mut self, root: &Path) {
        self.shell.set_root(root.to_path_buf());
        if let Some(first) = self.messages.first_mut()
            && first.role == "system"
        {
            first.content = system_prompt(root, &self.preloaded);
        }
    }
}

fn system_prompt(root: &Path, preloaded: &str) -> String {
    let mut prompt = format!(
        "You are a focused subagent working in {}. Use tools to finish the task and reply with the final answer only.",
        root.display()
    );
    if !preloaded.is_empty() {
        prompt.push_str("\n\n");
        prompt.push_str(preloaded.trim_end());
    }
    prompt
}

fn agent_only_tool(name: &str) -> bool {
    matches!(
        name,
        "task"
            | "task_output"
            | "task_send"
            | "task_cancel"
            | "lsp_diagnostics"
            | "lsp_definition"
            | "lsp_references"
            | "lsp_hover"
            | "lsp_document_symbols"
            | "lsp_rename"
            | "mcp_list_resources"
            | "mcp_read_resource"
            | "mcp_list_resource_templates"
            | "mcp_list_prompts"
            | "mcp_get_prompt"
    )
}

/// One subagent setup: what it works on, which model runs it, and how much
/// of the configured prompt it gets preloaded. `run` and `spawn_background`
/// take it as a whole so a call site cannot swap two arguments of the same
/// type without the compiler noticing.
pub struct SubagentRequest {
    pub prompt: String,
    pub provider: Arc<dyn Provider>,
    pub config: Config,
    pub root: PathBuf,
    pub max_steps: usize,
    pub preloaded: String,
}

pub fn run(request: SubagentRequest) -> Result<String, String> {
    let SubagentRequest {
        prompt,
        provider,
        config,
        root,
        max_steps,
        preloaded,
    } = request;
    let mut state = WorkerState::new(&root, &preloaded);
    state.messages.push(Message::user(&prompt));
    let cancel = CancelToken::new(cancel::requested);
    run_loop(
        &mut state, &provider, &config, &root, max_steps, &cancel, None,
    )
}

fn run_loop(
    state: &mut WorkerState,
    provider: &Arc<dyn Provider>,
    config: &Config,
    root: &Path,
    max_steps: usize,
    cancel: &CancelToken,
    progress: Option<&dyn Fn(&str)>,
) -> Result<String, String> {
    let max_steps = max_steps.clamp(1, MAX_STEPS);
    let mut last_text = String::new();
    let mut last_tools: Vec<String> = Vec::new();
    for _ in 0..max_steps {
        if cancel.requested() {
            return Err("cancelled".to_owned());
        }
        let request = Request {
            model: provider.model().to_owned(),
            messages: state.messages.clone(),
            tools: state.specs.clone(),
            max_tokens: config.max_tokens,
        };
        let mut text = String::new();
        let mut calls: Vec<ToolCall> = Vec::new();
        for event in stream_step(provider, &request, cancel)? {
            match event {
                StreamEvent::Text(chunk) => {
                    if let Some(progress) = progress {
                        progress(&chunk);
                    }
                    text.push_str(&chunk);
                }
                StreamEvent::ToolCall(call) => calls.push(call),
                StreamEvent::Usage { .. } | StreamEvent::Done => {}
            }
        }
        if cancel.requested() {
            return Err("cancelled".to_owned());
        }
        if let Some(progress) = progress
            && !text.is_empty()
            && !text.ends_with('\n')
        {
            progress("\n");
        }
        let mut assistant = Message::assistant(text.clone());
        assistant.tool_calls = calls.clone();
        state.messages.push(assistant);
        if calls.is_empty() {
            return Ok(text);
        }
        if !text.trim().is_empty() {
            last_text = text;
        }
        for call in calls {
            if cancel.requested() {
                return Err("cancelled".to_owned());
            }
            let (label, detail) = crate::render::tool_call_line(&call.name, &call.arguments);
            let summary = if detail.is_empty() {
                label.clone()
            } else {
                format!("{label} · {detail}")
            };
            last_tools.push(summary);
            if last_tools.len() > 8 {
                last_tools.remove(0);
            }
            if let Some(progress) = progress {
                let line = if detail.is_empty() {
                    format!("● {label}\n")
                } else {
                    format!("● {label} · {detail}\n")
                };
                progress(&line);
            }
            let outcome = run_call(
                &call,
                config,
                root,
                &mut state.todos,
                &mut state.background,
                &mut state.shell,
                cancel,
            );
            let mut content = outcome.content;
            if content.chars().count() > 8000 {
                content = content.chars().take(8000).collect();
            }
            state.messages.push(Message::tool(call.id.clone(), content));
        }
    }
    partial_report(
        state,
        provider,
        config,
        max_steps,
        &last_text,
        &last_tools,
        cancel,
        progress,
    )
}

/// Called when the step budget ran out while the subagent was still calling
/// tools: asks the model for a partial report without tools so the caller gets
/// what was read instead of an empty answer, and falls back to the last
/// progress note or tool calls when that request fails or returns nothing.
#[allow(clippy::too_many_arguments)]
fn partial_report(
    state: &mut WorkerState,
    provider: &Arc<dyn Provider>,
    config: &Config,
    max_steps: usize,
    last_text: &str,
    last_tools: &[String],
    cancel: &CancelToken,
    progress: Option<&dyn Fn(&str)>,
) -> Result<String, String> {
    if cancel.requested() {
        return Err("cancelled".to_owned());
    }
    let notice = format!("[subagent reached the {max_steps}-step limit; partial report]\n");
    if let Some(progress) = progress {
        progress(&notice);
    }
    state.messages.push(Message::user(format!(
        "You have used all {max_steps} steps. Do not call any tools. Reply now with a concise partial report of what you have found or read so far."
    )));
    let request = Request {
        model: provider.model().to_owned(),
        messages: state.messages.clone(),
        tools: Vec::new(),
        max_tokens: config.max_tokens,
    };
    let mut text = String::new();
    match stream_step(provider, &request, cancel) {
        Ok(events) => {
            for event in events {
                if let StreamEvent::Text(chunk) = event {
                    if let Some(progress) = progress {
                        progress(&chunk);
                    }
                    text.push_str(&chunk);
                }
            }
        }
        Err(_) if cancel.requested() => return Err("cancelled".to_owned()),
        Err(_) => {}
    }
    if cancel.requested() {
        return Err("cancelled".to_owned());
    }
    let raw = text;
    let text = raw.trim();
    if !text.is_empty() {
        state.messages.push(Message::assistant(text.to_owned()));
        if let Some(progress) = progress
            && !raw.ends_with('\n')
        {
            progress("\n");
        }
        return Ok(format!("{notice}{text}"));
    }
    let mut report = format!("subagent stopped after {max_steps} steps before a final answer");
    if !last_text.trim().is_empty() {
        report.push_str("; last progress note:\n");
        report.push_str(last_text.trim());
    } else if !last_tools.is_empty() {
        report.push_str("; last tool calls: ");
        report.push_str(&last_tools.join(", "));
    }
    if let Some(progress) = progress {
        progress(&report);
        progress("\n");
    }
    state.messages.push(Message::assistant(report.clone()));
    Ok(format!("{notice}{report}"))
}

fn stream_step(
    provider: &Arc<dyn Provider>,
    request: &Request,
    cancel: &CancelToken,
) -> Result<Vec<StreamEvent>, String> {
    let (tx, rx) = mpsc::channel::<Result<StreamEvent, String>>();
    let provider = Arc::clone(provider);
    let request = request.clone();
    let stream_cancel = cancel.clone();
    thread::spawn(move || {
        let result = provider.stream(
            &request,
            &mut |event| {
                let _ = tx.send(Ok(event));
            },
            &stream_cancel,
        );
        if let Err(err) = result {
            let _ = tx.send(Err(err));
        }
    });
    let mut events = Vec::new();
    loop {
        if cancel.requested() {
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
    cancel: &CancelToken,
) -> ToolOutcome {
    if cancel.requested() {
        return ToolOutcome::err("cancelled");
    }
    match config.policy(&call.name) {
        Policy::Deny => ToolOutcome::err("permission denied"),
        Policy::Ask => ToolOutcome::err(format!(
            "permission denied: `{}` needs approval and a subagent cannot ask",
            call.name
        )),
        Policy::Allow => {
            if call.name.starts_with("mcp__") || agent_only_tool(&call.name) {
                return ToolOutcome::err(format!("`{}` is not available in a subagent", call.name));
            }
            let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
            let cancel_fn = || cancel.requested();
            let mut ctx = ToolContext {
                root: root.to_path_buf(),
                config,
                bridge: None,
                todos,
                background,
                shell,
                cancel: Some(&cancel_fn),
                tick: None,
                interactive: false,
            };
            tools::execute(&call.name, &args, &mut ctx)
        }
    }
}

enum AgentInput {
    Message(String),
    Cancel,
}

#[derive(Clone, PartialEq, Eq)]
enum AgentStatus {
    Running,
    Done,
    Cancelled,
    Failed(String),
}

impl AgentStatus {
    fn label(&self) -> String {
        match self {
            AgentStatus::Running => "running".to_owned(),
            AgentStatus::Done => "done".to_owned(),
            AgentStatus::Cancelled => "cancelled".to_owned(),
            AgentStatus::Failed(err) => format!("failed: {err}"),
        }
    }
}

struct AgentShared {
    status: AgentStatus,
    output: String,
    chars: usize,
    event: Option<String>,
}

pub struct BackgroundAgent {
    shared: Arc<Mutex<AgentShared>>,
    input: mpsc::Sender<AgentInput>,
    cancel: Arc<AtomicBool>,
}

impl BackgroundAgent {
    pub fn status(&self) -> String {
        let guard = self.shared.lock().unwrap_or_else(|err| err.into_inner());
        guard.status.label()
    }

    pub fn tail(&self, limit: usize) -> String {
        let guard = self.shared.lock().unwrap_or_else(|err| err.into_inner());
        tools::tail_chars(&guard.output, limit)
    }

    pub fn send(&self, message: &str) -> Result<(), String> {
        let mut guard = self.shared.lock().unwrap_or_else(|err| err.into_inner());
        if guard.status == AgentStatus::Cancelled {
            return Err("subagent is cancelled".to_owned());
        }
        if self
            .input
            .send(AgentInput::Message(message.to_owned()))
            .is_err()
        {
            return Err("subagent is not running".to_owned());
        }
        guard.status = AgentStatus::Running;
        Ok(())
    }

    pub fn cancel(&self) -> Result<(), String> {
        let mut guard = self.shared.lock().unwrap_or_else(|err| err.into_inner());
        if guard.status == AgentStatus::Cancelled {
            return Err("subagent is already cancelled".to_owned());
        }
        self.cancel.store(true, Ordering::SeqCst);
        guard.status = AgentStatus::Cancelled;
        drop(guard);
        let _ = self.input.send(AgentInput::Cancel);
        Ok(())
    }

    pub fn is_running(&self) -> bool {
        let guard = self.shared.lock().unwrap_or_else(|err| err.into_inner());
        guard.status == AgentStatus::Running
    }

    pub fn take_event(&self) -> Option<String> {
        let mut guard = self.shared.lock().unwrap_or_else(|err| err.into_inner());
        guard.event.take()
    }
}

pub fn spawn_background(request: SubagentRequest, worktree: Option<Worktree>) -> BackgroundAgent {
    let SubagentRequest {
        prompt,
        provider,
        config,
        root,
        max_steps,
        preloaded,
    } = request;
    let shared = Arc::new(Mutex::new(AgentShared {
        status: AgentStatus::Running,
        output: String::new(),
        chars: 0,
        event: None,
    }));
    let (input, receiver) = mpsc::channel::<AgentInput>();
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_shared = Arc::clone(&shared);
    let worker_cancel = Arc::clone(&cancel);
    thread::spawn(move || {
        let mut root = root;
        let mut worktree = worktree;
        let repo = worktree.as_ref().map(|wt| wt.repo.clone());
        let merge = worktree.as_ref().is_some_and(|wt| wt.merge_requested());
        let mut keep_branch = false;
        let mut state = WorkerState::new(&root, &preloaded);
        let mut next_prompt = Some(prompt);
        loop {
            let user_text = match next_prompt.take() {
                Some(text) => text,
                None => match receiver.recv() {
                    Ok(AgentInput::Message(text)) => {
                        let mut guard = worker_shared.lock().unwrap_or_else(|err| err.into_inner());
                        if guard.status != AgentStatus::Cancelled {
                            guard.status = AgentStatus::Running;
                        }
                        drop(guard);
                        text
                    }
                    Ok(AgentInput::Cancel) | Err(_) => {
                        mark_cancelled(&worker_shared);
                        break;
                    }
                },
            };
            if worker_cancel.load(Ordering::SeqCst) {
                mark_cancelled(&worker_shared);
                break;
            }
            if worktree.is_none()
                && let Some(repo) = repo.as_deref()
            {
                match Worktree::create_in_with(repo, merge) {
                    Ok(wt) => {
                        root = wt.path.clone();
                        state.set_root(&root);
                        worktree = Some(wt);
                    }
                    Err(err) => {
                        fail_worker(&worker_shared, &format!("cannot recreate worktree: {err}"));
                        continue;
                    }
                }
            }
            if let Some(wt) = worktree.as_mut()
                && !wt.is_attached()
            {
                if let Err(err) = wt.reattach() {
                    fail_worker(&worker_shared, &format!("cannot restore worktree: {err}"));
                    continue;
                }
                let path = wt.path.clone();
                state.set_root(&path);
            }
            state.messages.push(Message::user(user_text));
            let progress = {
                let shared = Arc::clone(&worker_shared);
                move |chunk: &str| append_output(&shared, chunk)
            };
            let cancel = CancelToken::flag(Arc::clone(&worker_cancel));
            let result = run_loop(
                &mut state,
                &provider,
                &config,
                &root,
                max_steps,
                &cancel,
                Some(&progress),
            );
            if worker_cancel.load(Ordering::SeqCst) {
                mark_cancelled(&worker_shared);
                break;
            }
            match result {
                Ok(_) => {
                    let mut merged = false;
                    if let Some(wt) = worktree.as_mut() {
                        state.shell.reset();
                        state.background.kill_all();
                        match wt.commit() {
                            Ok(report) => {
                                keep_branch = true;
                                let detached = match wt.detach(true) {
                                    Ok(()) => true,
                                    Err(err) => {
                                        append_output(
                                            &worker_shared,
                                            &format!("[worktree cleanup failed: {err}]\n"),
                                        );
                                        false
                                    }
                                };
                                if detached && wt.merge_requested() {
                                    match wt.merge_into_base() {
                                        Ok(summary) => {
                                            append_output(
                                                &worker_shared,
                                                &format!("\n{}\n", report.render_merged(&summary)),
                                            );
                                            merged = true;
                                        }
                                        Err(err) => {
                                            append_output(
                                                &worker_shared,
                                                &format!(
                                                    "\n{}\nmerge failed: {err} (branch {} kept)\n",
                                                    report.render(),
                                                    wt.branch
                                                ),
                                            );
                                        }
                                    }
                                } else {
                                    append_output(
                                        &worker_shared,
                                        &format!("\n{}\n", report.render()),
                                    );
                                }
                            }
                            Err(err) => {
                                let msg = format!(
                                    "worktree commit failed: {err} (worktree kept at {})",
                                    wt.path.display()
                                );
                                fail_worker(&worker_shared, &msg);
                                continue;
                            }
                        }
                    }
                    if merged {
                        worktree = None;
                        keep_branch = false;
                    }
                    let mut guard = worker_shared.lock().unwrap_or_else(|err| err.into_inner());
                    if guard.status == AgentStatus::Cancelled {
                        drop(guard);
                        break;
                    }
                    guard.status = AgentStatus::Done;
                    guard.event = Some("done".to_owned());
                }
                Err(err) if err == "cancelled" => {
                    mark_cancelled(&worker_shared);
                    break;
                }
                Err(err) => {
                    if let Some(wt) = worktree.as_mut() {
                        state.shell.reset();
                        state.background.kill_all();
                        let cleaned = wt.detach(keep_branch);
                        if let Err(clean_err) = &cleaned {
                            append_output(
                                &worker_shared,
                                &format!("[worktree cleanup failed: {clean_err}]\n"),
                            );
                        } else if keep_branch {
                            append_output(
                                &worker_shared,
                                "[worktree removed; uncommitted changes from the failed turn were discarded]\n",
                            );
                        } else {
                            worktree = None;
                        }
                    }
                    append_output(&worker_shared, &format!("error: {err}\n"));
                    let mut guard = worker_shared.lock().unwrap_or_else(|err| err.into_inner());
                    if guard.status == AgentStatus::Cancelled {
                        drop(guard);
                        break;
                    }
                    let label = format!("failed: {err}");
                    guard.status = AgentStatus::Failed(err);
                    guard.event = Some(label);
                }
            }
        }
        if let Some(mut wt) = worktree.take() {
            state.shell.reset();
            state.background.kill_all();
            if let Err(err) = wt.detach(keep_branch) {
                append_output(
                    &worker_shared,
                    &format!("[worktree cleanup failed: {err}]\n"),
                );
            }
        }
    });
    BackgroundAgent {
        shared,
        input,
        cancel,
    }
}

fn fail_worker(shared: &Arc<Mutex<AgentShared>>, err: &str) {
    append_output(shared, &format!("error: {err}\n"));
    let mut guard = shared.lock().unwrap_or_else(|err| err.into_inner());
    if guard.status == AgentStatus::Cancelled {
        return;
    }
    guard.status = AgentStatus::Failed(err.to_owned());
    guard.event = Some(format!("failed: {err}"));
}

fn mark_cancelled(shared: &Arc<Mutex<AgentShared>>) {
    let mut guard = shared.lock().unwrap_or_else(|err| err.into_inner());
    guard.status = AgentStatus::Cancelled;
}

fn append_output(shared: &Arc<Mutex<AgentShared>>, chunk: &str) {
    let mut guard = shared.lock().unwrap_or_else(|err| err.into_inner());
    guard.output.push_str(chunk);
    guard.chars += chunk.chars().count();
    if guard.chars > OUTPUT_LIMIT {
        let keep = OUTPUT_LIMIT - OUTPUT_LIMIT / 8;
        let drop = guard.chars - keep;
        guard.output = guard.output.chars().skip(drop).collect();
        guard.chars = keep;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use serde_json::json;

    use crate::provider::{StreamEvent, ToolSpec};

    #[test]
    fn subagent_specs_exclude_agent_only_and_resource_tools() {
        let state = WorkerState::new(&std::env::temp_dir(), "");
        let names: Vec<&str> = state.specs.iter().map(|spec| spec.name.as_str()).collect();
        assert!(!names.contains(&"task"));
        assert!(!names.contains(&"lsp_diagnostics"));
        assert!(!names.contains(&"lsp_definition"));
        assert!(!names.contains(&"lsp_references"));
        assert!(!names.contains(&"lsp_hover"));
        assert!(!names.contains(&"lsp_document_symbols"));
        assert!(!names.contains(&"lsp_rename"));
        assert!(!names.contains(&"mcp_list_resources"));
        assert!(!names.contains(&"mcp_read_resource"));
        assert!(!names.contains(&"mcp_list_resource_templates"));
        assert!(!names.contains(&"mcp_list_prompts"));
        assert!(!names.contains(&"mcp_get_prompt"));
        assert!(names.contains(&"read"));
    }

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
            _cancel: &CancelToken,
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
        let answer = run(SubagentRequest {
            prompt: "what is in a.txt?".to_owned(),
            provider: provider.clone(),
            config: config.clone(),
            root: root.to_path_buf(),
            max_steps: DEFAULT_STEPS,
            preloaded: "".to_owned(),
        })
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
        assert!(specs.iter().all(|spec| {
            spec.name != "task"
                && spec.name != "task_output"
                && spec.name != "task_send"
                && spec.name != "task_cancel"
        }));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn subagent_system_prompt_includes_preloaded_skills() {
        let root = std::env::temp_dir().join(format!(
            "tking-agent-subagent-preload-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let (provider, handle) = scripted(vec![vec![
            StreamEvent::Text("ok".to_owned()),
            StreamEvent::Done,
        ]]);
        let config = Config::default();
        let preloaded =
            "Preloaded skills for category `reviewer`:\n\n## review\nCheck every diff.\n";
        let answer = run(SubagentRequest {
            prompt: "hi".to_owned(),
            provider: provider.clone(),
            config: config.clone(),
            root: root.to_path_buf(),
            max_steps: DEFAULT_STEPS,
            preloaded: preloaded.to_owned(),
        })
        .unwrap();
        assert_eq!(answer, "ok");
        let requests = handle.requests.lock().unwrap();
        let system = requests[0]
            .messages
            .iter()
            .find(|message| message.role == "system")
            .unwrap();
        assert!(system.content.contains(preloaded.trim_end()));
        let mut state = WorkerState::new(&root, preloaded);
        state.set_root(&root);
        assert!(state.messages[0].content.contains("Check every diff."));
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
        let answer = run(SubagentRequest {
            prompt: "write a file".to_owned(),
            provider: provider.clone(),
            config: config.clone(),
            root: root.to_path_buf(),
            max_steps: DEFAULT_STEPS,
            preloaded: "".to_owned(),
        })
        .unwrap();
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
        let answer = run(SubagentRequest {
            prompt: "keep reading".to_owned(),
            provider: provider.clone(),
            config: config.clone(),
            root: root.to_path_buf(),
            max_steps: 2,
            preloaded: "".to_owned(),
        })
        .unwrap();
        assert!(
            answer.starts_with("[subagent reached the 2-step limit; partial report]\n"),
            "{answer}"
        );
        assert!(
            answer.contains("subagent stopped after 2 steps before a final answer"),
            "{answer}"
        );
        assert!(answer.contains("read · a.txt"), "{answer}");
        let requests = handle.requests.lock().unwrap();
        assert_eq!(requests.len(), 3);
        assert!(requests[2].tools.is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn subagent_returns_partial_report_when_steps_run_out() {
        let root = std::env::temp_dir().join(format!(
            "tking-agent-subagent-partial-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.txt"), "data\n").unwrap();
        let mut turns: Vec<Vec<StreamEvent>> =
            (0..10).map(|i| tool_turn(&format!("c{i}"))).collect();
        turns.push(vec![
            StreamEvent::Text("partial findings: a.txt has data".to_owned()),
            StreamEvent::Done,
        ]);
        let (provider, handle) = scripted(turns);
        let answer = run(SubagentRequest {
            prompt: "review a.txt".to_owned(),
            provider: provider.clone(),
            config: Config::default(),
            root: root.to_path_buf(),
            max_steps: 10,
            preloaded: "".to_owned(),
        })
        .unwrap();
        assert!(
            answer.starts_with("[subagent reached the 10-step limit; partial report]\n"),
            "{answer}"
        );
        assert!(
            answer.contains("partial findings: a.txt has data"),
            "{answer}"
        );
        let requests = handle.requests.lock().unwrap();
        assert_eq!(requests.len(), 11);
        assert!(requests[10].tools.is_empty());
        let nudge = requests[10].messages.last().unwrap();
        assert_eq!(nudge.role, "user");
        assert!(nudge.content.contains("10 steps"), "{}", nudge.content);
        assert!(
            nudge.content.contains("partial report"),
            "{}",
            nudge.content
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn subagent_falls_back_to_the_last_progress_note_when_the_partial_request_fails() {
        let root = std::env::temp_dir().join(format!(
            "tking-agent-subagent-partial-note-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.txt"), "data\n").unwrap();
        let (provider, _handle) = scripted(vec![vec![
            StreamEvent::Text("checking a.txt".to_owned()),
            StreamEvent::ToolCall(ToolCall {
                id: "c1".to_owned(),
                name: "read".to_owned(),
                arguments: json!({"path": "a.txt"}).to_string(),
            }),
            StreamEvent::Done,
        ]]);
        let answer = run(SubagentRequest {
            prompt: "review a.txt".to_owned(),
            provider: provider.clone(),
            config: Config::default(),
            root: root.to_path_buf(),
            max_steps: 1,
            preloaded: "".to_owned(),
        })
        .unwrap();
        assert!(
            answer.contains("subagent stopped after 1 steps before a final answer"),
            "{answer}"
        );
        assert!(
            answer.contains("last progress note:\nchecking a.txt"),
            "{answer}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    struct CancelInPartialProvider {
        cancel: Arc<AtomicBool>,
    }

    impl Provider for CancelInPartialProvider {
        fn name(&self) -> &str {
            "cancel-partial"
        }

        fn model(&self) -> &str {
            "cancel-partial-model"
        }

        fn stream(
            &self,
            request: &Request,
            on_event: &mut dyn FnMut(StreamEvent),
            _cancel: &CancelToken,
        ) -> Result<(), String> {
            if request.tools.is_empty() {
                self.cancel.store(true, Ordering::SeqCst);
                on_event(StreamEvent::Text("half".to_owned()));
                return Ok(());
            }
            on_event(StreamEvent::ToolCall(ToolCall {
                id: "c1".to_owned(),
                name: "read".to_owned(),
                arguments: json!({"path": "a.txt"}).to_string(),
            }));
            on_event(StreamEvent::Done);
            Ok(())
        }
    }

    #[test]
    fn cancelling_during_the_partial_report_returns_cancelled() {
        let root = background_root("partial-cancel");
        std::fs::write(root.join("a.txt"), "data\n").unwrap();
        let flag = Arc::new(AtomicBool::new(false));
        let provider: Arc<dyn Provider> = Arc::new(CancelInPartialProvider {
            cancel: Arc::clone(&flag),
        });
        let mut state = WorkerState::new(&root, "");
        state.messages.push(Message::user("review"));
        let cancel = CancelToken::flag(Arc::clone(&flag));
        let err = run_loop(
            &mut state,
            &provider,
            &Config::default(),
            &root,
            1,
            &cancel,
            None,
        )
        .unwrap_err();
        assert_eq!(err, "cancelled");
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
        let answer = run(SubagentRequest {
            prompt: "keep reading".to_owned(),
            provider: provider.clone(),
            config: config.clone(),
            root: root.to_path_buf(),
            max_steps: 100,
            preloaded: "".to_owned(),
        })
        .unwrap();
        assert!(
            answer.contains("subagent stopped after 32 steps before a final answer"),
            "{answer}"
        );
        assert_eq!(handle.requests.lock().unwrap().len(), MAX_STEPS + 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    fn wait_event(background: &mut BackgroundTasks, timeout: Duration) -> Option<tools::BgEvent> {
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            let mut events = background.drain_finished();
            if !events.is_empty() {
                return Some(events.remove(0));
            }
            thread::sleep(Duration::from_millis(20));
        }
        None
    }

    fn background_root(name: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!(
            "tking-agent-subagent-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn background_subagent_reports_output_and_finished_event() {
        let root = background_root("bg");
        let (provider, _handle) = scripted(vec![vec![
            StreamEvent::Text("bg answer".to_owned()),
            StreamEvent::Done,
        ]]);
        let agent = spawn_background(
            SubagentRequest {
                prompt: "say hi".to_owned(),
                provider,
                config: Config::default(),
                root: root.clone(),
                max_steps: DEFAULT_STEPS,
                preloaded: String::new(),
            },
            None,
        );
        let mut background = BackgroundTasks::default();
        let id = background.register_agent(agent);
        assert_eq!(id, 1);
        let event = wait_event(&mut background, Duration::from_secs(5)).expect("finished event");
        assert!(event.agent);
        assert_eq!(event.id, id);
        assert_eq!(event.status, "done");
        assert!(event.tail.contains("bg answer"), "{}", event.tail);
        let output = background.agent_output(id).unwrap();
        assert!(output.contains("status: done"), "{output}");
        assert!(output.contains("bg answer"), "{output}");
        assert_eq!(background.agents_running(), 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn background_subagent_reports_partial_report_at_step_limit() {
        let root = background_root("bg-partial");
        let (provider, _handle) = scripted(vec![
            tool_turn("c1"),
            vec![
                StreamEvent::Text("bg partial findings".to_owned()),
                StreamEvent::Done,
            ],
        ]);
        let agent = spawn_background(
            SubagentRequest {
                prompt: "review".to_owned(),
                provider,
                config: Config::default(),
                root: root.clone(),
                max_steps: 1,
                preloaded: String::new(),
            },
            None,
        );
        let mut background = BackgroundTasks::default();
        let id = background.register_agent(agent);
        let event = wait_event(&mut background, Duration::from_secs(5)).expect("finished event");
        assert_eq!(event.status, "done");
        assert!(event.tail.contains("bg partial findings"), "{}", event.tail);
        let output = background.agent_output(id).unwrap();
        assert!(output.contains("partial report"), "{output}");
        assert!(output.contains("bg partial findings"), "{output}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn background_subagent_receives_preloaded_skills() {
        let root = background_root("bg-preload");
        let (provider, handle) = scripted(vec![vec![
            StreamEvent::Text("bg ok".to_owned()),
            StreamEvent::Done,
        ]]);
        let preloaded =
            "Preloaded skills for category `reviewer`:\n\n## review\nCheck every diff.\n";
        let agent = spawn_background(
            SubagentRequest {
                prompt: "say hi".to_owned(),
                provider,
                config: Config::default(),
                root: root.clone(),
                max_steps: DEFAULT_STEPS,
                preloaded: preloaded.to_owned(),
            },
            None,
        );
        let mut background = BackgroundTasks::default();
        let id = background.register_agent(agent);
        let event = wait_event(&mut background, Duration::from_secs(5)).expect("finished event");
        assert_eq!(event.status, "done");
        assert_eq!(event.id, id);
        let requests = handle.requests.lock().unwrap();
        let system = requests[0]
            .messages
            .iter()
            .find(|message| message.role == "system")
            .unwrap();
        assert!(system.content.contains("Check every diff."));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn background_subagent_accepts_follow_up_message() {
        let root = background_root("send");
        let (provider, handle) = scripted(vec![
            vec![StreamEvent::Text("first".to_owned()), StreamEvent::Done],
            vec![StreamEvent::Text("second".to_owned()), StreamEvent::Done],
        ]);
        let agent = spawn_background(
            SubagentRequest {
                prompt: "start".to_owned(),
                provider,
                config: Config::default(),
                root: root.clone(),
                max_steps: DEFAULT_STEPS,
                preloaded: String::new(),
            },
            None,
        );
        let mut background = BackgroundTasks::default();
        let id = background.register_agent(agent);
        let first = wait_event(&mut background, Duration::from_secs(5)).expect("first event");
        assert!(first.tail.contains("first"), "{}", first.tail);
        assert_eq!(
            background.agent_send(id, "follow up").unwrap(),
            format!("sent message to subagent {id}")
        );
        let second = wait_event(&mut background, Duration::from_secs(5)).expect("second event");
        assert!(second.tail.contains("second"), "{}", second.tail);
        let requests = handle.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        let messages = &requests[1].messages;
        assert!(
            messages
                .iter()
                .any(|message| message.role == "user" && message.content == "follow up"),
            "{messages:?}"
        );
        assert!(
            messages
                .iter()
                .any(|message| message.role == "assistant" && message.content == "first"),
            "{messages:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    struct SlowProvider {
        started: Arc<AtomicBool>,
    }

    impl Provider for SlowProvider {
        fn name(&self) -> &str {
            "slow"
        }

        fn model(&self) -> &str {
            "slow-model"
        }

        fn stream(
            &self,
            _request: &Request,
            on_event: &mut dyn FnMut(StreamEvent),
            _cancel: &CancelToken,
        ) -> Result<(), String> {
            self.started.store(true, Ordering::SeqCst);
            for _ in 0..200 {
                on_event(StreamEvent::Text("working ".to_owned()));
                thread::sleep(Duration::from_millis(20));
            }
            on_event(StreamEvent::Done);
            Ok(())
        }
    }

    #[test]
    fn background_subagent_can_be_cancelled() {
        let root = background_root("cancel");
        let started = Arc::new(AtomicBool::new(false));
        let provider: Arc<dyn Provider> = Arc::new(SlowProvider {
            started: Arc::clone(&started),
        });
        let agent = spawn_background(
            SubagentRequest {
                prompt: "long job".to_owned(),
                provider,
                config: Config::default(),
                root: root.clone(),
                max_steps: DEFAULT_STEPS,
                preloaded: String::new(),
            },
            None,
        );
        let mut background = BackgroundTasks::default();
        let id = background.register_agent(agent);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !started.load(Ordering::SeqCst) {
            assert!(
                std::time::Instant::now() < deadline,
                "slow provider never started"
            );
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(background.agents_running(), 1);
        assert_eq!(
            background.agent_cancel(id).unwrap(),
            format!("cancelled subagent {id}")
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while background.agents_running() > 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "subagent did not stop"
            );
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            background
                .agent_output(id)
                .unwrap()
                .starts_with("status: cancelled"),
            "{}",
            background.agent_output(id).unwrap()
        );
        assert!(background.drain_finished().is_empty());
        assert!(background.agent_send(id, "too late").is_err());
        assert!(background.agent_cancel(id).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn background_subagent_output_keeps_status_with_long_output() {
        let root = background_root("long");
        let long = "x".repeat(20_000);
        let (provider, _handle) = scripted(vec![vec![StreamEvent::Text(long), StreamEvent::Done]]);
        let agent = spawn_background(
            SubagentRequest {
                prompt: "long job".to_owned(),
                provider,
                config: Config::default(),
                root: root.clone(),
                max_steps: DEFAULT_STEPS,
                preloaded: String::new(),
            },
            None,
        );
        let mut background = BackgroundTasks::default();
        let id = background.register_agent(agent);
        let event = wait_event(&mut background, Duration::from_secs(5)).expect("finished event");
        assert_eq!(event.status, "done");
        let output = background.agent_output(id).unwrap();
        assert!(
            output.starts_with("status: done\n"),
            "{}",
            output.chars().take(60).collect::<String>()
        );
        assert!(output.contains('…'), "tail marker expected");
        assert!(
            output.chars().count() <= "status: done\n".chars().count() + 16_001,
            "{}",
            output.chars().count()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cancelling_a_done_agent_keeps_its_pending_event() {
        let root = background_root("done-cancel");
        let (provider, _handle) = scripted(vec![vec![
            StreamEvent::Text("answer".to_owned()),
            StreamEvent::Done,
        ]]);
        let agent = spawn_background(
            SubagentRequest {
                prompt: "say hi".to_owned(),
                provider,
                config: Config::default(),
                root: root.clone(),
                max_steps: DEFAULT_STEPS,
                preloaded: String::new(),
            },
            None,
        );
        let mut background = BackgroundTasks::default();
        let id = background.register_agent(agent);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !background
            .agent_output(id)
            .unwrap()
            .starts_with("status: done")
        {
            assert!(std::time::Instant::now() < deadline, "agent never finished");
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            background.agent_cancel(id).unwrap(),
            format!("cancelled subagent {id}")
        );
        let events = background.drain_finished();
        assert_eq!(events.len(), 1, "pending completion event is preserved");
        assert_eq!(events[0].status, "done");
        assert!(events[0].tail.contains("answer"), "{}", events[0].tail);
        assert!(
            background
                .agent_output(id)
                .unwrap()
                .starts_with("status: cancelled")
        );
        assert!(background.agent_cancel(id).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    fn git_out(dir: &Path, args: &[&str]) -> std::process::Output {
        std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap()
    }

    fn git_repo(name: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!(
            "tking-agent-subagent-git-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        assert!(git_out(&root, &["init", "-q"]).status.success());
        std::fs::write(root.join("a.txt"), "base\n").unwrap();
        assert!(git_out(&root, &["add", "-A"]).status.success());
        assert!(
            git_out(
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
                ]
            )
            .status
            .success()
        );
        root
    }

    fn branch_exists(repo: &Path, branch: &str) -> bool {
        git_out(
            repo,
            &["rev-parse", "--verify", &format!("refs/heads/{branch}")],
        )
        .status
        .success()
    }

    #[test]
    fn background_isolated_subagent_uses_worktree_and_reopens_branch_on_follow_up() {
        let repo = git_repo("bg");
        let wt = Worktree::create(&repo).unwrap();
        let wt_path = wt.path.clone();
        let branch = wt.branch.clone();
        let (provider, _handle) = scripted(vec![
            vec![
                StreamEvent::ToolCall(ToolCall {
                    id: "c1".to_owned(),
                    name: "write".to_owned(),
                    arguments: json!({"path": "b.txt", "content": "first\n"}).to_string(),
                }),
                StreamEvent::Done,
            ],
            vec![
                StreamEvent::Text("first done".to_owned()),
                StreamEvent::Done,
            ],
            vec![
                StreamEvent::ToolCall(ToolCall {
                    id: "c2".to_owned(),
                    name: "write".to_owned(),
                    arguments: json!({"path": "c.txt", "content": "second\n"}).to_string(),
                }),
                StreamEvent::Done,
            ],
            vec![
                StreamEvent::Text("second done".to_owned()),
                StreamEvent::Done,
            ],
        ]);
        let mut config = Config::default();
        config.permissions.insert("write".to_owned(), Policy::Allow);
        let agent = spawn_background(
            SubagentRequest {
                prompt: "write b".to_owned(),
                provider,
                config,
                root: wt_path.clone(),
                max_steps: DEFAULT_STEPS,
                preloaded: String::new(),
            },
            Some(wt),
        );
        let mut background = BackgroundTasks::default();
        let id = background.register_agent(agent);
        let first = wait_event(&mut background, Duration::from_secs(10)).expect("first event");
        assert_eq!(first.status, "done", "{}", first.tail);
        assert!(first.tail.contains(&branch), "{}", first.tail);
        assert!(first.tail.contains("b.txt"), "{}", first.tail);
        assert!(!wt_path.exists(), "worktree removed after the turn");
        assert!(!repo.join("b.txt").exists(), "main tree untouched");
        assert!(branch_exists(&repo, &branch));

        assert_eq!(
            background.agent_send(id, "write c").unwrap(),
            format!("sent message to subagent {id}")
        );
        let second = wait_event(&mut background, Duration::from_secs(10)).expect("second event");
        assert_eq!(second.status, "done", "{}", second.tail);
        assert!(second.tail.contains("c.txt"), "{}", second.tail);
        assert!(!wt_path.exists());
        let files =
            String::from_utf8_lossy(&git_out(&repo, &["ls-tree", "--name-only", &branch]).stdout)
                .to_string();
        assert!(
            files.contains("b.txt") && files.contains("c.txt"),
            "{files}"
        );
        assert_eq!(
            background.agent_cancel(id).unwrap(),
            format!("cancelled subagent {id}")
        );
        assert!(
            branch_exists(&repo, &branch),
            "branch kept after successful work"
        );
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn cancelling_an_isolated_subagent_removes_worktree_and_branch() {
        let repo = git_repo("cancel");
        let wt = Worktree::create(&repo).unwrap();
        let wt_path = wt.path.clone();
        let branch = wt.branch.clone();
        let started = Arc::new(AtomicBool::new(false));
        let provider: Arc<dyn Provider> = Arc::new(SlowProvider {
            started: Arc::clone(&started),
        });
        let agent = spawn_background(
            SubagentRequest {
                prompt: "long job".to_owned(),
                provider,
                config: Config::default(),
                root: wt_path.clone(),
                max_steps: DEFAULT_STEPS,
                preloaded: String::new(),
            },
            Some(wt),
        );
        let mut background = BackgroundTasks::default();
        let id = background.register_agent(agent);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !started.load(Ordering::SeqCst) {
            assert!(
                std::time::Instant::now() < deadline,
                "slow provider never started"
            );
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            background.agent_cancel(id).unwrap(),
            format!("cancelled subagent {id}")
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while wt_path.exists() || branch_exists(&repo, &branch) {
            assert!(
                std::time::Instant::now() < deadline,
                "worktree or branch not cleaned up"
            );
            thread::sleep(Duration::from_millis(20));
        }
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn background_isolated_commit_failure_fails_turn_and_keeps_worktree() {
        let repo = git_repo("commit-fail");
        let wt = Worktree::create(&repo).unwrap();
        let wt_path = wt.path.clone();
        let branch = wt.branch.clone();
        let git_dir = std::path::PathBuf::from(
            String::from_utf8_lossy(
                &git_out(&wt_path, &["rev-parse", "--absolute-git-dir"]).stdout,
            )
            .trim(),
        );
        std::fs::write(wt_path.join("b.txt"), "work\n").unwrap();
        std::fs::write(git_dir.join("index.lock"), "").unwrap();
        let (provider, _handle) = scripted(vec![vec![
            StreamEvent::Text("done".to_owned()),
            StreamEvent::Done,
        ]]);
        let agent = spawn_background(
            SubagentRequest {
                prompt: "write".to_owned(),
                provider,
                config: Config::default(),
                root: wt_path.clone(),
                max_steps: DEFAULT_STEPS,
                preloaded: String::new(),
            },
            Some(wt),
        );
        let mut background = BackgroundTasks::default();
        let id = background.register_agent(agent);
        let event = wait_event(&mut background, Duration::from_secs(10)).expect("event");
        assert!(
            event.status.starts_with("failed: worktree commit failed"),
            "{}",
            event.status
        );
        assert!(
            event.status.contains(&wt_path.display().to_string()),
            "{}",
            event.status
        );
        assert!(
            wt_path.join("b.txt").is_file(),
            "worktree kept with uncommitted changes"
        );
        assert!(branch_exists(&repo, &branch));
        std::fs::remove_file(git_dir.join("index.lock")).unwrap();
        background.agent_cancel(id).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while wt_path.exists() || branch_exists(&repo, &branch) {
            assert!(
                std::time::Instant::now() < deadline,
                "worktree or branch not cleaned up after cancel"
            );
            thread::sleep(Duration::from_millis(20));
        }
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn background_isolated_merge_creates_fresh_worktree_on_follow_up() {
        let repo = git_repo("bg-merge-follow");
        let wt = Worktree::create_with(&repo, true).unwrap();
        let first_path = wt.path.clone();
        let branch = wt.branch.clone();
        let (provider, handle) = scripted(vec![
            vec![
                StreamEvent::ToolCall(ToolCall {
                    id: "c1".to_owned(),
                    name: "write".to_owned(),
                    arguments: json!({"path": "b.txt", "content": "first\n"}).to_string(),
                }),
                StreamEvent::Done,
            ],
            vec![
                StreamEvent::Text("first done".to_owned()),
                StreamEvent::Done,
            ],
            vec![
                StreamEvent::ToolCall(ToolCall {
                    id: "c2".to_owned(),
                    name: "write".to_owned(),
                    arguments: json!({"path": "c.txt", "content": "second\n"}).to_string(),
                }),
                StreamEvent::Done,
            ],
            vec![
                StreamEvent::Text("second done".to_owned()),
                StreamEvent::Done,
            ],
        ]);
        let mut config = Config::default();
        config.permissions.insert("write".to_owned(), Policy::Allow);
        let agent = spawn_background(
            SubagentRequest {
                prompt: "write b".to_owned(),
                provider,
                config,
                root: first_path.clone(),
                max_steps: DEFAULT_STEPS,
                preloaded: String::new(),
            },
            Some(wt),
        );
        let mut background = BackgroundTasks::default();
        let id = background.register_agent(agent);
        let first = wait_event(&mut background, Duration::from_secs(10)).expect("first event");
        assert_eq!(first.status, "done", "{}", first.tail);
        assert!(first.tail.contains("auto-merged"), "{}", first.tail);
        assert!(first.tail.contains(&branch), "{}", first.tail);
        assert_eq!(
            std::fs::read_to_string(repo.join("b.txt")).unwrap().trim(),
            "first"
        );
        assert!(!first_path.exists(), "old worktree removed");
        assert!(!branch_exists(&repo, &branch), "merged branch deleted");

        assert_eq!(
            background.agent_send(id, "write c").unwrap(),
            format!("sent message to subagent {id}")
        );
        let second = wait_event(&mut background, Duration::from_secs(10)).expect("second event");
        assert_eq!(second.status, "done", "{}", second.tail);
        assert!(second.tail.contains("auto-merged"), "{}", second.tail);
        assert_eq!(
            std::fs::read_to_string(repo.join("c.txt")).unwrap().trim(),
            "second"
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("b.txt")).unwrap().trim(),
            "first"
        );
        let branches =
            String::from_utf8_lossy(&git_out(&repo, &["branch", "--list", "tking-agent/*"]).stdout)
                .to_string();
        assert!(branches.is_empty(), "{branches}");
        let worktrees =
            String::from_utf8_lossy(&git_out(&repo, &["worktree", "list", "--porcelain"]).stdout)
                .to_string();
        assert_eq!(
            worktrees
                .lines()
                .filter(|line| line.starts_with("worktree "))
                .count(),
            1,
            "{worktrees}"
        );
        let requests = handle.requests.lock().unwrap();
        assert!(requests.len() >= 4, "{}", requests.len());
        let old_path = first_path.display().to_string();
        assert!(
            requests[0].messages[0].content.contains(&old_path),
            "{}",
            requests[0].messages[0].content
        );
        assert!(
            !requests[2].messages[0].content.contains(&old_path),
            "follow-up system prompt still names the removed worktree: {}",
            requests[2].messages[0].content
        );
        assert!(
            requests[2].messages[0].content.contains("worktrees"),
            "{}",
            requests[2].messages[0].content
        );
        drop(requests);
        background.agent_cancel(id).unwrap();
        let _ = std::fs::remove_dir_all(&repo);
    }

    struct DirtyingProvider {
        main: std::path::PathBuf,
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
            _cancel: &CancelToken,
        ) -> Result<(), String> {
            let _ = std::fs::write(self.main.join("a.txt"), "changed during run\n");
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

    #[test]
    fn background_isolated_merge_failure_keeps_branch_and_reports_stat() {
        let repo = git_repo("bg-merge-fail");
        let wt = Worktree::create_with(&repo, true).unwrap();
        let wt_path = wt.path.clone();
        let branch = wt.branch.clone();
        let provider: Arc<dyn Provider> = Arc::new(DirtyingProvider {
            main: repo.clone(),
            turns: Mutex::new(vec![
                vec![
                    StreamEvent::ToolCall(ToolCall {
                        id: "c1".to_owned(),
                        name: "write".to_owned(),
                        arguments: json!({"path": "b.txt", "content": "work\n"}).to_string(),
                    }),
                    StreamEvent::Done,
                ],
                vec![StreamEvent::Text("done".to_owned()), StreamEvent::Done],
            ]),
        });
        let mut config = Config::default();
        config.permissions.insert("write".to_owned(), Policy::Allow);
        let agent = spawn_background(
            SubagentRequest {
                prompt: "write b".to_owned(),
                provider,
                config,
                root: wt_path.clone(),
                max_steps: DEFAULT_STEPS,
                preloaded: String::new(),
            },
            Some(wt),
        );
        let mut background = BackgroundTasks::default();
        let id = background.register_agent(agent);
        let event = wait_event(&mut background, Duration::from_secs(10)).expect("event");
        assert_eq!(event.status, "done", "{}", event.tail);
        assert!(event.tail.contains("merge failed"), "{}", event.tail);
        assert!(event.tail.contains(&branch), "{}", event.tail);
        assert!(event.tail.contains("b.txt"), "{}", event.tail);
        assert!(
            branch_exists(&repo, &branch),
            "branch kept after merge failure"
        );
        assert!(!repo.join("b.txt").exists(), "main tree not merged");
        assert!(!wt_path.exists(), "worktree removed");
        background.agent_cancel(id).unwrap();
        let _ = std::fs::remove_dir_all(&repo);
    }
}
