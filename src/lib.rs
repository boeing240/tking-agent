pub mod bridge;
pub mod cancel;
pub mod config;
pub mod lsp;
pub mod mcp;
pub mod memory;
pub mod permission;
pub mod provider;
pub mod session;
pub mod skills;
pub mod slash;
pub mod subagent;
pub mod tools;
pub mod tui;
pub mod usage;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use serde_json::Value;

use crate::bridge::Bridge;
use crate::config::{Config, Policy};
use crate::lsp::LspManager;
use crate::mcp::McpManager;
use crate::permission::PermissionEngine;
use crate::provider::{Message, Provider, Request, StreamEvent, ToolCall, ToolSpec};
use crate::session::Session;
use crate::slash::SlashCommand;
use crate::tools::{BackgroundTasks, TodoItem, ToolContext, ToolOutcome};
use crate::tui::{InputAction, Tui};
use crate::usage::{Usage, estimate_tokens};

pub const COMPACT_TOKEN_LIMIT: u64 = 24_000;
const MAX_TURN_STEPS: usize = 24;

pub fn debug_log(message: &str) {
    if let Ok(path) = std::env::var("TKING_AGENT_DEBUG") {
        use std::io::Write;
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(file, "{message}");
        }
    }
}

pub struct Options {
    pub config_path: PathBuf,
    pub continue_session: bool,
    pub plan_mode: bool,
}

pub struct Agent {
    pub config: Config,
    pub provider_name: String,
    pub provider: Arc<dyn Provider>,
    pub root: PathBuf,
    pub session: Session,
    pub messages: Vec<Message>,
    pub bridge: Option<Bridge>,
    pub permissions: PermissionEngine,
    pub mcp: McpManager,
    pub lsp: LspManager,
    pub todos: Vec<TodoItem>,
    pub background: BackgroundTasks,
    pub usage: Usage,
    pub plan_mode: bool,
    pub context: Value,
    pub selection: Option<String>,
    pub quit_requested: bool,
}

impl Agent {
    pub fn new(options: &Options) -> Result<Agent, String> {
        let config = Config::load(&options.config_path)?;
        debug_log("config loaded");
        let provider_name = config.default_provider.clone();
        let provider = provider::create(&config, &provider_name)?;
        debug_log("provider created");
        let mut bridge = Bridge::connect_from_env()?;
        debug_log(if bridge.is_some() {
            "bridge connected"
        } else {
            "bridge absent"
        });
        let mut context = Value::Null;
        let mut selection = None;
        let mut root = std::env::current_dir().map_err(|err| err.to_string())?;
        if let Some(bridge) = bridge.as_mut()
            && let Ok(value) = bridge.context_pane()
        {
            if let Some(cwd) = value["cwd"].as_str()
                && Path::new(cwd).is_dir()
            {
                root = PathBuf::from(cwd);
            }
            selection = value["selection"]
                .as_str()
                .filter(|text| !text.is_empty())
                .map(str::to_owned);
            context = value;
        }
        let (session, messages) = if options.continue_session {
            match Session::latest(&root) {
                Some(info) => {
                    let session = Session::open(&root, &info.id)?;
                    let messages = session.load()?;
                    (session, messages)
                }
                None => (Session::new(&root)?, Vec::new()),
            }
        } else {
            (Session::new(&root)?, Vec::new())
        };
        let permissions = PermissionEngine::new(config.clone());
        let mcp = McpManager::new(config.mcp_servers.clone());
        let lsp = LspManager::new(config.lsp_servers.clone());
        let mut agent = Agent {
            config,
            provider_name,
            provider,
            root,
            session,
            messages,
            bridge,
            permissions,
            mcp,
            lsp,
            todos: Vec::new(),
            background: BackgroundTasks::default(),
            usage: Usage::default(),
            plan_mode: options.plan_mode,
            context,
            selection,
            quit_requested: false,
        };
        agent.mcp.list_tools();
        debug_log("mcp tools listed");
        Ok(agent)
    }

    pub fn switch_provider(&mut self, name: &str) -> Result<(), String> {
        let provider = provider::create(&self.config, name)?;
        self.provider = provider;
        self.provider_name = name.to_owned();
        Ok(())
    }

    pub fn new_session(&mut self) -> Result<(), String> {
        self.session = Session::new(&self.root)?;
        self.messages.clear();
        Ok(())
    }

    pub fn load_session(&mut self, id: Option<&str>) -> Result<(), String> {
        let id = match id {
            Some(id) => id.to_owned(),
            None => Session::latest(&self.root)
                .map(|info| info.id)
                .ok_or_else(|| "no sessions to resume".to_owned())?,
        };
        let session = Session::open(&self.root, &id)?;
        self.messages = session.load()?;
        self.session = session;
        Ok(())
    }

    pub fn attach_context(&mut self) {
        let Some(bridge) = self.bridge.as_mut() else {
            return;
        };
        if let Ok(value) = bridge.context_pane() {
            self.selection = value["selection"]
                .as_str()
                .filter(|text| !text.is_empty())
                .map(str::to_owned);
            self.context = value;
        }
    }

    pub fn process_bridge_events(&mut self, tui: &mut Tui) -> bool {
        let events: Vec<Value> = {
            let Some(bridge) = self.bridge.as_ref() else {
                return false;
            };
            let mut list = Vec::new();
            while let Some(event) = bridge.poll_event() {
                list.push(event);
            }
            list
        };
        let mut changed = false;
        for event in events {
            match event["event"].as_str().unwrap_or_default() {
                "focus_changed" | "command_finished" => {
                    self.attach_context();
                    changed = true;
                }
                "theme_changed" => {
                    if let Some(map) = event["params"].as_object() {
                        let map: HashMap<String, String> = map
                            .iter()
                            .filter_map(|(key, value)| {
                                value.as_str().map(|text| (key.clone(), text.to_owned()))
                            })
                            .collect();
                        tui.theme.apply_map(&map);
                        changed = true;
                    }
                }
                "pane_closed" => {
                    let pane = event["params"]["pane"].as_u64();
                    let linked = self.bridge.as_ref().and_then(|bridge| bridge.linked);
                    if pane.is_some() && pane == linked {
                        self.context = Value::Null;
                        self.selection = None;
                        tui.print_line("[linked pane closed]");
                    }
                    changed = true;
                }
                _ => {}
            }
        }
        changed
    }

    pub fn build_status(&self) -> String {
        let mut parts = vec![
            format!("agent {}", env!("CARGO_PKG_VERSION")),
            format!("{}/{}", self.provider_name, self.provider.model()),
            if self.plan_mode {
                "PLAN".to_owned()
            } else {
                "exec".to_owned()
            },
            format!(
                "tokens {}/{}",
                self.usage.input_tokens, self.usage.output_tokens
            ),
        ];
        if let Some(bridge) = &self.bridge {
            match bridge.linked {
                Some(linked) => parts.push(format!("pane {linked}")),
                None => parts.push(format!("pane {}", bridge.pane)),
            }
        }
        if let Some(cwd) = self.context["cwd"].as_str() {
            let name = Path::new(cwd)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| cwd.to_owned());
            parts.push(name);
        }
        if !self.todos.is_empty() {
            let done = self.todos.iter().filter(|item| item.done).count();
            parts.push(format!("todo {done}/{}", self.todos.len()));
        }
        parts.join(" · ")
    }

    pub fn update_status(&self, tui: &mut Tui) {
        tui.status = self.build_status();
    }

    pub fn shutdown(&mut self) {
        self.background.kill_all();
        self.mcp.stop_all();
        self.lsp.stop_all();
    }

    pub fn handle_slash(&mut self, line: &str, tui: &mut Tui) -> bool {
        let Some(command) = slash::parse(line) else {
            return false;
        };
        match command {
            SlashCommand::Model(None) => {
                let mut out = String::new();
                for provider in &self.config.providers {
                    let marker = if provider.name == self.provider_name {
                        "*"
                    } else {
                        " "
                    };
                    let kind = match provider.kind {
                        crate::config::ProviderKind::Openai => "openai",
                        crate::config::ProviderKind::Anthropic => "anthropic",
                    };
                    out.push_str(&format!(
                        "{marker} {} ({kind}) {} · {}\n",
                        provider.name, provider.model, provider.base_url
                    ));
                }
                tui.print_line(out.trim_end());
            }
            SlashCommand::Model(Some(name)) => match self.switch_provider(&name) {
                Ok(()) => {
                    tui.print_line(&format!("provider: {} ({})", name, self.provider.model()))
                }
                Err(err) => tui.print_line(&format!("error: {err}")),
            },
            SlashCommand::Clear => match self.new_session() {
                Ok(()) => tui.print_line(&format!("new session {}", self.session.id())),
                Err(err) => tui.print_line(&format!("error: {err}")),
            },
            SlashCommand::Resume(None) => {
                let list = Session::list(&self.root);
                if list.is_empty() {
                    tui.print_line("no sessions");
                } else {
                    let mut out = String::from("sessions:\n");
                    for info in list.iter().take(10) {
                        out.push_str(&format!("{}  {}\n", info.id, info.preview));
                    }
                    out.push_str("use /resume <id>");
                    tui.print_line(&out);
                }
            }
            SlashCommand::Resume(Some(id)) => match self.load_session(Some(&id)) {
                Ok(()) => tui.print_line(&format!(
                    "resumed session {} ({} messages)",
                    self.session.id(),
                    self.messages.len()
                )),
                Err(err) => tui.print_line(&format!("error: {err}")),
            },
            SlashCommand::Attach => {
                self.attach_context();
                tui.print_line(&format_context(
                    &self.context,
                    self.bridge.as_ref().and_then(|bridge| bridge.linked),
                ));
            }
            SlashCommand::Plan => {
                self.plan_mode = !self.plan_mode;
                tui.print_line(if self.plan_mode {
                    "plan mode on: read-only tools until the plan is accepted"
                } else {
                    "plan mode off"
                });
            }
            SlashCommand::Remember(text) => {
                if text.trim().is_empty() {
                    tui.print_line("usage: /remember <text>");
                } else {
                    let existing = memory::read("notes").unwrap_or_default();
                    let separator = if existing.is_empty() || existing.ends_with('\n') {
                        ""
                    } else {
                        "\n"
                    };
                    let content = format!("{existing}{separator}- {}\n", text.trim());
                    match memory::write("notes", &content) {
                        Ok(()) => tui.print_line("saved to memory note `notes`"),
                        Err(err) => tui.print_line(&format!("error: {err}")),
                    }
                }
            }
            SlashCommand::Usage => tui.print_line(&self.usage.summary()),
            SlashCommand::Help => tui.print_line(slash::help()),
            SlashCommand::Unknown(name) => {
                tui.print_line(&format!("unknown command /{name}\n{}", slash::help()))
            }
        }
        true
    }

    pub fn run_turn(&mut self, prompt: &str, tui: &mut Tui) -> Result<(), String> {
        cancel::reset();
        let content = quote_selection(prompt, self.selection.as_deref());
        let user_message = Message::user(content);
        self.session.append(&user_message)?;
        self.messages.push(user_message);
        self.maybe_compact(tui);
        for _ in 0..MAX_TURN_STEPS {
            let mut specs = tools::specs();
            if self.plan_mode {
                specs.retain(|spec| is_read_only(&spec.name));
            }
            let mcp_tools = self.mcp.list_tools();
            let mut all_tools: Vec<ToolSpec> = specs;
            all_tools.extend(
                mcp_tools
                    .into_iter()
                    .filter(|spec| !self.plan_mode || is_read_only(&spec.name)),
            );
            let mut messages = Vec::with_capacity(self.messages.len() + 1);
            messages.push(Message::system(self.system_prompt()));
            messages.extend(self.messages.clone());
            let request = Request {
                model: self.provider.model().to_owned(),
                messages: messages.clone(),
                tools: all_tools,
                max_tokens: self.config.max_tokens,
            };
            let (text, calls, cancelled) = self.stream_step(&request, tui)?;
            if cancelled {
                tui.print_line("[cancelled]");
                if !text.is_empty() {
                    let message = Message::assistant(text);
                    self.session.append(&message)?;
                    self.messages.push(message);
                }
                return Ok(());
            }
            let mut assistant = Message::assistant(text.clone());
            assistant.tool_calls = calls.clone();
            self.session.append(&assistant)?;
            self.messages.push(assistant);
            self.usage.apply_cost(self.provider.model(), &self.config);
            if calls.is_empty() {
                if self.plan_mode {
                    tui.print_line("[plan mode] accept the plan to execute it");
                    if tui.confirm("Accept plan and execute?") {
                        self.plan_mode = false;
                        return self.run_turn("Proceed with the plan.", tui);
                    }
                }
                return Ok(());
            }
            for call in &calls {
                let summary = summarize_call(call);
                tui.print_styled(&format!("● {summary}"), tui.theme.accent);
            }
            let outcomes = self.run_calls(&calls, tui);
            if cancel::requested() {
                tui.print_line("[cancelled]");
                return Ok(());
            }
            for (call, outcome) in calls.iter().zip(outcomes) {
                render_outcome(tui, &outcome);
                let mut content = outcome.content;
                if content.chars().count() > 16_000 {
                    content = content.chars().take(16_000).collect();
                }
                let message = Message::tool(call.id.clone(), content);
                self.session.append(&message)?;
                self.messages.push(message);
            }
        }
        tui.print_line(&format!("stopped after {MAX_TURN_STEPS} steps"));
        Ok(())
    }

    fn stream_step(
        &mut self,
        request: &Request,
        tui: &mut Tui,
    ) -> Result<(String, Vec<ToolCall>, bool), String> {
        let (tx, rx) = mpsc::channel::<Result<StreamEvent, String>>();
        let provider = Arc::clone(&self.provider);
        let request_clone = request.clone();
        let handle = thread::spawn(move || {
            let result = provider.stream(&request_clone, &mut |event| {
                let _ = tx.send(Ok(event));
            });
            if let Err(err) = result {
                let _ = tx.send(Err(err));
            }
        });
        let mut text = String::new();
        let mut calls = Vec::new();
        let mut turn_input = 0u64;
        let mut turn_output = 0u64;
        let mut streaming = false;
        let mut cancelled = false;
        loop {
            if event::poll(Duration::from_millis(20)).unwrap_or(false)
                && let Ok(Event::Key(key)) = event::read()
                && key.kind != KeyEventKind::Release
            {
                if key.code == KeyCode::Esc {
                    cancelled = true;
                    break;
                }
                if key.code == KeyCode::Char('c')
                    && key
                        .modifiers
                        .contains(crossterm::event::KeyModifiers::CONTROL)
                {
                    cancelled = true;
                    self.quit_requested = true;
                    break;
                }
            }
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok(Ok(StreamEvent::Text(chunk))) => {
                    streaming = true;
                    tui.stream_chunk(&chunk);
                    text.push_str(&chunk);
                }
                Ok(Ok(StreamEvent::ToolCall(call))) => calls.push(call),
                Ok(Ok(StreamEvent::Usage { input, output })) => {
                    turn_input += input;
                    turn_output += output;
                }
                Ok(Ok(StreamEvent::Done)) => {}
                Ok(Err(err)) => {
                    if streaming {
                        tui.end_stream();
                    }
                    return Err(err);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        if streaming {
            tui.end_stream();
        }
        if !cancelled {
            let _ = handle.join();
        }
        if !cancelled {
            if turn_input == 0 {
                turn_input = request
                    .messages
                    .iter()
                    .map(|message| estimate_tokens(&message.content))
                    .sum();
            }
            if turn_output == 0 {
                let mut out = text.clone();
                for call in &calls {
                    out.push_str(&call.name);
                    out.push_str(&call.arguments);
                }
                turn_output = estimate_tokens(&out);
            }
            self.usage.add(turn_input, turn_output);
            self.update_status(tui);
            tui.refresh_footer();
        }
        Ok((text, calls, cancelled))
    }

    fn run_calls(&mut self, calls: &[ToolCall], tui: &mut Tui) -> Vec<ToolOutcome> {
        let mut outcomes: Vec<Option<ToolOutcome>> = (0..calls.len()).map(|_| None).collect();
        let mut parallel: Vec<(usize, String)> = Vec::new();
        for (index, call) in calls.iter().enumerate() {
            if cancel::requested() {
                break;
            }
            match self.authorize(call, tui) {
                Ok(()) => {
                    if call.name == "task" {
                        let args: Value =
                            serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
                        let prompt = args["prompt"].as_str().unwrap_or_default().to_owned();
                        if prompt.trim().is_empty() {
                            outcomes[index] = Some(ToolOutcome::err("missing `prompt` argument"));
                        } else {
                            parallel.push((index, prompt));
                        }
                    } else {
                        outcomes[index] = Some(self.execute_call(call));
                    }
                }
                Err(reason) => outcomes[index] = Some(ToolOutcome::err(reason)),
            }
        }
        if !parallel.is_empty() {
            let provider = Arc::clone(&self.provider);
            let config = self.config.clone();
            let root = self.root.clone();
            let (tx, rx) = mpsc::channel();
            let total = parallel.len();
            for (index, prompt) in parallel {
                let provider = Arc::clone(&provider);
                let config = config.clone();
                let root = root.clone();
                let tx = tx.clone();
                thread::spawn(move || {
                    let outcome = match subagent::run(&prompt, &provider, &config, &root) {
                        Ok(text) => ToolOutcome::ok(text),
                        Err(err) => ToolOutcome::err(err),
                    };
                    let _ = tx.send((index, outcome));
                });
            }
            let mut received = 0;
            while received < total {
                if cancel::poll() {
                    break;
                }
                match rx.recv_timeout(Duration::from_millis(50)) {
                    Ok((index, outcome)) => {
                        outcomes[index] = Some(outcome);
                        received += 1;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        }
        outcomes
            .into_iter()
            .map(|outcome| outcome.unwrap_or_else(|| ToolOutcome::err("cancelled")))
            .collect()
    }

    fn authorize(&mut self, call: &ToolCall, tui: &mut Tui) -> Result<(), String> {
        if self.plan_mode && !is_read_only(&call.name) {
            return Err(format!(
                "plan mode is read-only; `{}` is disabled until the plan is accepted",
                call.name
            ));
        }
        match self.permissions.policy(&call.name) {
            Policy::Allow => Ok(()),
            Policy::Deny => Err(format!("permission denied by config: `{}`", call.name)),
            Policy::Ask => {
                let summary = format!(
                    "Allow `{}`?\n{}",
                    call.name,
                    truncate_chars(&call.arguments, 500)
                );
                let confirmed = if let Some(bridge) = self.bridge.as_mut() {
                    match bridge.dialog_confirm("Agent permission", &summary) {
                        Ok(value) => value,
                        Err(_) => tui.confirm(&format!("{} Allow?", summary.replace('\n', " "))),
                    }
                } else {
                    tui.confirm(&summary.replace('\n', " "))
                };
                if confirmed {
                    Ok(())
                } else {
                    Err(format!("permission denied by user: `{}`", call.name))
                }
            }
        }
    }

    fn execute_call(&mut self, call: &ToolCall) -> ToolOutcome {
        let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
        if call.name == "lsp_diagnostics" {
            let Some(path) = args["path"].as_str() else {
                return ToolOutcome::err("missing `path` argument");
            };
            return match tools::resolve(&self.root, path)
                .and_then(|full| self.lsp.diagnostics(&self.root, &full))
            {
                Ok(text) => ToolOutcome::ok(text),
                Err(err) => ToolOutcome::err(err),
            };
        }
        if call.name.starts_with("mcp__") {
            return match self.mcp.call(&call.name, &args) {
                Ok(text) => ToolOutcome::ok(text),
                Err(err) => ToolOutcome::err(err),
            };
        }
        let outcome = {
            let mut ctx = ToolContext {
                root: self.root.clone(),
                config: &self.config,
                bridge: self.bridge.as_mut(),
                todos: &mut self.todos,
                background: &mut self.background,
                interactive: true,
            };
            tools::execute(&call.name, &args, &mut ctx)
        };
        if !outcome.is_error
            && matches!(call.name.as_str(), "edit" | "write")
            && !self.config.lsp_servers.is_empty()
            && let Some(path) = args["path"].as_str()
            && let Ok(full) = tools::resolve(&self.root, path)
            && let Ok(report) = self.lsp.diagnostics(&self.root, &full)
        {
            return ToolOutcome::ok(format!("{}\n\ndiagnostics:\n{report}", outcome.content));
        }
        outcome
    }

    fn maybe_compact(&mut self, tui: &mut Tui) {
        let total: u64 = self
            .messages
            .iter()
            .map(|message| {
                estimate_tokens(&message.content)
                    + message
                        .tool_calls
                        .iter()
                        .map(|call| estimate_tokens(&call.name) + estimate_tokens(&call.arguments))
                        .sum::<u64>()
            })
            .sum();
        if total < COMPACT_TOKEN_LIMIT || self.messages.len() <= 8 {
            return;
        }
        let mut cut = self.messages.len() - 8;
        while cut < self.messages.len() && self.messages[cut].role != "user" {
            cut += 1;
        }
        if cut >= self.messages.len() || cut == 0 {
            return;
        }
        let summary = summarize_messages(&self.messages[..cut]);
        let keep = self.messages[cut..].to_vec();
        self.messages = vec![Message::system(summary)];
        self.messages.extend(keep);
        tui.print_line(&format!("[compacted {cut} earlier messages]"));
    }

    fn system_prompt(&self) -> String {
        let mut prompt = format!(
            "You are the Agent extension inside the tking terminal, working in {}.\n\
             Use the available tools to inspect and change the workspace. Prefer read, glob and grep before editing.\n\
             shell: visible=true runs the command in the linked tking pane where the user sees it; background=true starts a long job; default captures output.\n\
             Keep replies concise and actionable.\n",
            self.root.display()
        );
        if self.plan_mode {
            prompt.push_str(
                "Plan mode is ON: only read-only tools are available. Inspect the workspace and reply with a concrete step-by-step plan; do not claim to have changed files.\n",
            );
        }
        let skills = skills::list();
        if !skills.is_empty() {
            prompt.push_str("\nAvailable skills (load one with the skill tool):\n");
            for skill in skills {
                prompt.push_str(&format!("- {}: {}\n", skill.name, skill.description));
            }
        }
        let notes = memory::list();
        if !notes.is_empty() {
            prompt.push_str(&format!("\nMemory notes available: {}\n", notes.join(", ")));
        }
        prompt.push('\n');
        prompt.push_str(&format_context(
            &self.context,
            self.bridge.as_ref().and_then(|bridge| bridge.linked),
        ));
        prompt
    }
}

pub fn is_read_only(name: &str) -> bool {
    matches!(
        name,
        "read" | "glob" | "grep" | "skill" | "memory" | "todo" | "lsp_diagnostics" | "bash_output"
    )
}

pub fn quote_selection(prompt: &str, selection: Option<&str>) -> String {
    match selection {
        Some(text) if !text.trim().is_empty() => {
            let quoted = text
                .lines()
                .map(|line| format!("> {line}"))
                .collect::<Vec<_>>()
                .join("\n");
            format!("Selected text from the pane:\n{quoted}\n\n{prompt}")
        }
        _ => prompt.to_owned(),
    }
}

pub fn format_context(context: &Value, linked: Option<u64>) -> String {
    if !context.is_object() {
        return "Linked pane: none".to_owned();
    }
    let mut out = String::new();
    out.push_str(&format!(
        "Linked pane (id {}):\n",
        context["pane"].as_u64().or(linked).unwrap_or(0)
    ));
    if let Some(cwd) = context["cwd"].as_str() {
        out.push_str(&format!("cwd: {cwd}\n"));
    }
    if let Some(title) = context["title"].as_str() {
        out.push_str(&format!("title: {title}\n"));
    }
    if let (Some(cols), Some(rows)) = (context["cols"].as_u64(), context["rows"].as_u64()) {
        out.push_str(&format!("size: {cols}x{rows}\n"));
    }
    if let Some(last) = context
        .get("last_command")
        .filter(|value| value.is_object())
    {
        out.push_str(&format!(
            "last_command: {} (exit {}, {} ms)\n",
            last["command"].as_str().unwrap_or_default(),
            last["exit"].as_i64().unwrap_or(0),
            last["duration_ms"].as_u64().unwrap_or(0)
        ));
    }
    if let Some(selection) = context["selection"]
        .as_str()
        .filter(|text| !text.is_empty())
    {
        out.push_str(&format!("selection:\n{selection}\n"));
    }
    let lines: Vec<String> = context["viewport"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let mut end = lines.len();
    while end > 0 && lines[end - 1].trim().is_empty() {
        end -= 1;
    }
    let start = end.saturating_sub(30);
    if end > start {
        out.push_str("viewport (last lines):\n");
        for line in &lines[start..end] {
            out.push_str(line.trim_end());
            out.push('\n');
        }
    }
    out
}

fn summarize_messages(messages: &[Message]) -> String {
    let mut out = String::from("Summary of earlier conversation:\n");
    for message in messages {
        let text = truncate_chars(message.content.trim(), 200);
        let calls: Vec<String> = message
            .tool_calls
            .iter()
            .map(|call| format!("{}({})", call.name, truncate_chars(&call.arguments, 80)))
            .collect();
        if calls.is_empty() {
            out.push_str(&format!("{}: {}\n", message.role, text));
        } else {
            out.push_str(&format!(
                "{}: {} [tools: {}]\n",
                message.role,
                text,
                calls.join(", ")
            ));
        }
        if out.chars().count() > 4000 {
            break;
        }
    }
    truncate_chars(&out, 4000)
}

fn summarize_call(call: &ToolCall) -> String {
    format!("{}({})", call.name, truncate_chars(&call.arguments, 120))
}

fn render_outcome(tui: &mut Tui, outcome: &ToolOutcome) {
    let color = if outcome.is_error {
        tui.theme.error
    } else {
        tui.theme.dim
    };
    let text = truncate_lines(&outcome.content, 14, 1600);
    let indented = text
        .lines()
        .map(|line| format!("  {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    tui.print_styled(&indented, color);
}

pub fn truncate_chars(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(limit).collect();
    out.push('…');
    out
}

fn truncate_lines(text: &str, max_lines: usize, max_chars: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut out: String = lines
        .iter()
        .take(max_lines)
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    if lines.len() > max_lines {
        out.push_str(&format!("\n… ({} more lines)", lines.len() - max_lines));
    }
    truncate_chars(&out, max_chars)
}

pub fn welcome(agent: &Agent) -> String {
    let mut out = format!(
        "Agent {} · {}/{}\nroot: {}\n",
        env!("CARGO_PKG_VERSION"),
        agent.provider_name,
        agent.provider.model(),
        agent.root.display()
    );
    match &agent.bridge {
        Some(bridge) => {
            out.push_str(&format!(
                "linked pane: {} (bridge on)\npermissions: {}\n",
                bridge
                    .linked
                    .map(|pane| pane.to_string())
                    .unwrap_or_else(|| "focused".to_owned()),
                if bridge.permissions.is_empty() {
                    "none".to_owned()
                } else {
                    bridge.permissions.join(", ")
                }
            ));
        }
        None => out.push_str("bridge: off (standalone)\n"),
    }
    out.push_str("Enter send · Shift+Enter newline · Esc cancel · Ctrl+C quit · /help commands");
    out
}

pub fn input_action_name(action: &InputAction) -> &'static str {
    match action {
        InputAction::None => "none",
        InputAction::Submit(_) => "submit",
        InputAction::Cancel => "cancel",
        InputAction::Exit => "exit",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn context_formats_cwd_last_command_and_viewport_tail() {
        let mut lines: Vec<Value> = (0..40).map(|i| json!(format!("line {i}"))).collect();
        lines.push(json!(""));
        let context = json!({
            "pane": 3,
            "cwd": "C:\\Work",
            "title": "pwsh",
            "cols": 120,
            "rows": 30,
            "last_command": {"command": "cargo test", "exit": 0, "duration_ms": 1200},
            "selection": "picked",
            "viewport": lines
        });
        let text = format_context(&context, Some(2));
        assert!(text.contains("Linked pane (id 3)"));
        assert!(text.contains("cwd: C:\\Work"));
        assert!(text.contains("last_command: cargo test (exit 0, 1200 ms)"));
        assert!(text.contains("selection:\npicked"));
        assert!(text.contains("line 39"));
        assert!(!text.contains("line 9\n"));
        assert_eq!(format_context(&Value::Null, None), "Linked pane: none");
    }

    #[test]
    fn selection_is_quoted_into_the_prompt() {
        assert_eq!(quote_selection("explain", None), "explain");
        let quoted = quote_selection("explain", Some("a\nb"));
        assert_eq!(quoted, "Selected text from the pane:\n> a\n> b\n\nexplain");
    }

    #[test]
    fn read_only_tools_are_identified() {
        assert!(is_read_only("read"));
        assert!(is_read_only("glob"));
        assert!(!is_read_only("write"));
        assert!(!is_read_only("shell"));
        assert!(!is_read_only("mcp__x__y"));
    }

    #[test]
    fn compaction_keeps_recent_user_boundary_and_summarizes_old() {
        let mut messages = Vec::new();
        for i in 0..12 {
            messages.push(Message::user(format!("question {i} {}", "x".repeat(5000))));
            messages.push(Message::assistant(format!(
                "answer {i} {}",
                "y".repeat(5000)
            )));
        }
        let summary = summarize_messages(&messages[..16]);
        assert!(summary.starts_with("Summary of earlier conversation:"));
        assert!(summary.chars().count() <= 4001);
    }
}
