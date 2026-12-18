pub mod bridge;
pub mod cancel;
pub mod config;
pub mod input;
pub mod instructions;
pub mod lsp;
pub mod mcp;
pub mod memory;
pub mod permission;
pub mod provider;
pub mod render;
pub mod session;
pub mod skills;
pub mod slash;
pub mod subagent;
pub mod tools;
pub mod tui;
pub mod usage;
pub mod web;
pub mod worktree;

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use serde_json::{Value, json};

use crate::bridge::Bridge;
use crate::config::{Config, HookConfig, Policy};
use crate::input::ctrl_letter;
use crate::lsp::LspManager;
use crate::mcp::McpManager;
use crate::permission::PermissionEngine;
use crate::provider::{Message, Provider, Request, StreamEvent, ToolCall, ToolSpec};
use crate::session::{Session, SessionInfo};
use crate::slash::SlashCommand;
use crate::tools::{
    BackgroundTasks, PersistentShell, TodoItem, TodoStatus, ToolContext, ToolOutcome,
};
use crate::tui::{InputAction, PickerItem, Tui};
use crate::usage::{Usage, estimate_bytes, estimate_tokens};

const DEFAULT_CONTEXT_WINDOW: u64 = 32_000;
const DEFAULT_COMPACT_AT: f64 = 0.75;
const MIN_COMPACT_KEEP: usize = 4;
const NOTIFY_AFTER: Duration = Duration::from_secs(15);
const NOTIFY_ERROR_CHARS: usize = 160;

/// How a turn ended, so the completion notification can say what happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TurnOutcome {
    Finished,
    Cancelled,
    StepLimit(usize),
}

struct PendingTask {
    index: usize,
    prompt: String,
    provider: Arc<dyn Provider>,
    max_steps: usize,
    preloaded: String,
    started: Instant,
    worktree: Option<worktree::Worktree>,
}

struct TaskPlan {
    provider: Arc<dyn Provider>,
    max_steps: usize,
    preloaded: String,
}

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
    pub resume: Option<String>,
    pub plan_mode: bool,
}

fn root_with_cwd(root: PathBuf, value: &Value) -> PathBuf {
    if let Some(cwd) = value["cwd"].as_str()
        && Path::new(cwd).is_dir()
    {
        return PathBuf::from(cwd);
    }
    root
}

/// The project root the agent works in: the linked tking pane's cwd when the
/// bridge provides one, else the current directory.
pub fn resolve_root(bridge: Option<&mut Bridge>) -> PathBuf {
    let root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    if let Some(bridge) = bridge
        && let Some(pane) = bridge.shell_target()
        && let Ok(value) = bridge.context_pane_on(pane)
    {
        return root_with_cwd(root, &value);
    }
    root
}

pub struct Agent {
    pub config: Config,
    config_path: PathBuf,
    config_stamp: config::Stamp,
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
    pub shell: PersistentShell,
    pub usage: Usage,
    pub plan_mode: bool,
    pub context: Value,
    pub selection: Option<String>,
    pub quit_requested: bool,
    session_allow: HashSet<String>,
}

impl Agent {
    pub fn new(options: &Options) -> Result<Agent, String> {
        let (config, config_stamp) = Config::load_stamped(&options.config_path)?;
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
            && let Some(pane) = bridge.shell_target()
            && let Ok(value) = bridge.context_pane_on(pane)
        {
            root = root_with_cwd(root, &value);
            selection = value["selection"]
                .as_str()
                .filter(|text| !text.is_empty())
                .map(str::to_owned);
            context = value;
        }
        let (session, messages) = if let Some(query) = options.resume.as_deref() {
            let session = Session::resolve(&root, query)?;
            let messages = session.load()?;
            (session, messages)
        } else if options.continue_session {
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
        let shell = PersistentShell::new(root.clone());
        let mut agent = Agent {
            config,
            config_path: options.config_path.clone(),
            config_stamp,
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
            shell,
            usage: Usage::default(),
            plan_mode: options.plan_mode,
            context,
            selection,
            quit_requested: false,
            session_allow: HashSet::new(),
        };
        agent.mcp.list_tools();
        debug_log("mcp tools listed");
        Ok(agent)
    }

    pub fn reload_if_changed(&mut self, tui: &mut Tui) -> bool {
        let current = config::stamp(&self.config_path);
        if current == self.config_stamp {
            return false;
        }
        self.config_stamp = current;
        let reloaded = match Config::load(&self.config_path) {
            Ok(config) => config,
            Err(err) => {
                tui.print_line(&format!("config reload failed: {err}"));
                return false;
            }
        };
        let previous = std::mem::replace(&mut self.config, reloaded);
        self.permissions = PermissionEngine::new(self.config.clone());
        if self.config.resolve_model(&self.provider_name)
            != previous.resolve_model(&self.provider_name)
        {
            match provider::create(&self.config, &self.provider_name) {
                Ok(provider) => self.provider = provider,
                Err(err) => tui.print_line(&format!("provider reload failed: {err}")),
            }
        }
        if self.config.mcp_servers != previous.mcp_servers {
            self.mcp.stop_all();
            self.mcp = McpManager::new(self.config.mcp_servers.clone());
            self.mcp.list_tools();
        }
        if self.config.lsp_servers != previous.lsp_servers {
            self.lsp.stop_all();
            self.lsp = LspManager::new(self.config.lsp_servers.clone());
        }
        self.usage.reprice(&self.config);
        tui.print_line("config reloaded");
        true
    }

    pub fn switch_provider(&mut self, name: &str) -> Result<(), String> {
        let provider = provider::create(&self.config, name)?;
        self.provider = provider;
        self.provider_name = name.to_owned();
        self.config.default_provider = name.to_owned();
        Ok(())
    }

    fn persist_default_selection(&mut self) -> Result<(), String> {
        config::save_default_selection(&self.config_path, &self.config)?;
        self.config_stamp = config::stamp(&self.config_path);
        Ok(())
    }

    fn switch_model(&mut self, name: &str, tui: &mut Tui) {
        match self.switch_provider(name) {
            Ok(()) => {
                tui.print_line(&format!("model: {} ({})", name, self.provider.model()));
                if let Err(err) = self.persist_default_selection() {
                    tui.print_line(&format!("warning: default model not saved: {err}"));
                }
            }
            Err(err) => tui.print_line(&format!("error: {err}")),
        }
    }

    fn task_provider(
        &self,
        name: Option<&str>,
        profile: Option<&str>,
    ) -> Result<Arc<dyn Provider>, String> {
        if let Some(profile) = profile {
            return provider::create_profile(&self.config, profile);
        }
        match name {
            Some(name) if name != self.provider_name => provider::create(&self.config, name),
            _ => Ok(Arc::clone(&self.provider)),
        }
    }

    fn task_plan(&self, task: &TaskArgs) -> Result<TaskPlan, String> {
        self.task_plan_in(task, &config::skills_dir())
    }

    /// Resolves the subagent setup for one `task` call: a configured category
    /// supplies the default provider/profile, `max_steps` and preloaded
    /// skills; explicit arguments win over the category.
    fn task_plan_in(&self, task: &TaskArgs, skills_dir: &Path) -> Result<TaskPlan, String> {
        let mut provider = task.provider.clone();
        let mut profile = task.profile.clone();
        let mut max_steps = task.max_steps;
        let mut preloaded = String::new();
        if let Some(name) = task.category.as_deref() {
            let category = self
                .config
                .categories
                .get(name)
                .ok_or_else(|| format!("unknown category `{name}`"))?;
            if category.provider.is_some() && category.profile.is_some() {
                return Err(format!(
                    "category `{name}` cannot set both `provider` and `profile`"
                ));
            }
            if category.max_steps == Some(0) {
                return Err(format!(
                    "category `{name}` `max_steps` must be a positive integer"
                ));
            }
            if provider.is_none() && profile.is_none() {
                provider = category.provider.clone();
                profile = category.profile.clone();
            }
            if max_steps.is_none() {
                max_steps = category.max_steps;
            }
            preloaded = skills::preload_prompt(skills_dir, name, &category.skills)?;
        }
        let max_steps = max_steps
            .unwrap_or(subagent::DEFAULT_STEPS)
            .clamp(1, subagent::MAX_STEPS);
        let provider = self.task_provider(provider.as_deref(), profile.as_deref())?;
        Ok(TaskPlan {
            provider,
            max_steps,
            preloaded,
        })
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

    pub fn fork_session(&mut self, id: Option<&str>) -> Result<String, String> {
        let (source, forked, messages) = match id {
            Some(id) => {
                let (forked, messages) = Session::fork(&self.root, id)?;
                (id.to_owned(), forked, messages)
            }
            None => {
                let source = self.session.id().to_owned();
                let (forked, messages) = if Session::exists(&self.root, &source) {
                    Session::fork(&self.root, &source)?
                } else {
                    (
                        Session::from_messages(&self.root, &self.messages, &source)?,
                        self.messages.clone(),
                    )
                };
                (source, forked, messages)
            }
        };
        self.session = forked;
        self.messages = messages;
        Ok(source)
    }

    fn resume_session(&mut self, id: &str, tui: &mut Tui) {
        match self.load_session(Some(id)) {
            Ok(()) => tui.print_line(&format!(
                "resumed session {} ({} messages)",
                self.session.id(),
                self.messages.len()
            )),
            Err(err) => tui.print_line(&format!("error: {err}")),
        }
    }

    fn open_in_tking(&mut self, path: Option<&str>) -> Result<String, String> {
        let path = path
            .map(|path| path.trim().trim_matches('"').trim())
            .filter(|path| !path.is_empty())
            .ok_or_else(|| "usage: /open <path>".to_owned())?;
        let candidate = Path::new(path);
        let full = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            self.root.join(candidate)
        };
        let (dir, file) = if full.is_dir() {
            (full, None)
        } else if full.is_file() {
            let parent = full
                .parent()
                .map(Path::to_path_buf)
                .ok_or_else(|| format!("cannot open {}", full.display()))?;
            (parent, Some(full))
        } else {
            return Err(format!("no such path: {}", full.display()));
        };
        let Some(bridge) = self.bridge.as_mut() else {
            return Err("no tking bridge (run the agent inside tking)".to_owned());
        };
        let dir_text = dir.to_string_lossy().into_owned();
        let pane = bridge.workspace_open(Some(&dir_text))?;
        Ok(match file {
            Some(file) => format!("opened pane {pane} at {dir_text} for {}", file.display()),
            None => format!("opened pane {pane} at {dir_text}"),
        })
    }

    fn list_tking_panes(&mut self) -> Result<String, String> {
        let Some(bridge) = self.bridge.as_mut() else {
            return Err("no tking bridge (run the agent inside tking)".to_owned());
        };
        let value = bridge.workspace_list()?;
        Ok(format_panes(&value))
    }

    fn focus_tking_pane(&mut self, id: Option<&str>) -> Result<String, String> {
        let id = id.ok_or_else(|| "usage: /focus <pane id>".to_owned())?;
        let pane: u64 = id.parse().map_err(|_| format!("invalid pane id `{id}`"))?;
        let Some(bridge) = self.bridge.as_mut() else {
            return Err("no tking bridge (run the agent inside tking)".to_owned());
        };
        let pane = bridge.workspace_focus(pane)?;
        Ok(format!("focused pane {pane}"))
    }

    fn type_in_tking_pane(&mut self, text: Option<&str>) -> Result<String, String> {
        let text = text
            .filter(|text| !text.is_empty())
            .ok_or_else(|| "usage: /type <text>".to_owned())?;
        let Some(bridge) = self.bridge.as_mut() else {
            return Err("no tking bridge (run the agent inside tking)".to_owned());
        };
        let Some(pane) = bridge.shell_target() else {
            return Err("no shell pane in tking to type into".to_owned());
        };
        let result = bridge.pane_type_on(pane, text)?;
        Ok(format!("typed into pane {result}"))
    }

    pub fn attach_context(&mut self) {
        if let Some(bridge) = self.bridge.as_mut()
            && let Some(pane) = bridge.shell_target()
            && let Ok(value) = bridge.context_pane_on(pane)
        {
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
        format!(
            "agent {} · {}/{} · {}",
            env!("CARGO_PKG_VERSION"),
            self.provider_name,
            self.provider.model(),
            if self.plan_mode { "PLAN" } else { "exec" }
        )
    }

    pub fn build_status_right(&self) -> Vec<String> {
        let (input, output, cost) = self.usage.display(self.provider.model(), &self.config);
        let mut parts = vec![format!("tokens {input}/{output}"), format!("${cost:.4}")];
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
        if let Some(badge) = todo_badge(&self.todos) {
            parts.push(badge);
        }
        let running = self.background.running_count();
        if running > 0 {
            parts.push(format!("bg {running}"));
        }
        let agents = self.background.agents_running();
        if agents > 0 {
            parts.push(format!("agents {agents}"));
        }
        parts
    }

    pub fn update_status(&self, tui: &mut Tui) {
        tui.status = self.build_status();
        tui.status_plan = self.plan_mode;
        tui.status_right = self.build_status_right();
        tui.providers = self
            .config
            .providers
            .iter()
            .map(|provider| provider.name.clone())
            .collect();
        let mut profiles: Vec<String> = self.config.profiles.keys().cloned().collect();
        profiles.sort();
        tui.profiles = profiles;
    }

    pub fn refresh_sessions(&self, tui: &mut Tui) {
        tui.sessions = display_sessions(&self.root)
            .into_iter()
            .take(20)
            .map(|info| {
                let pin = if info.pinned { "★ " } else { "" };
                let detail = format!(
                    "{pin}{} · {} messages · {}",
                    session::format_time(info.updated),
                    info.messages,
                    truncate_chars(info.display_title(), 48)
                );
                (info.id, detail)
            })
            .collect();
        tui.custom_commands = slash::load_custom();
    }

    fn delete_session(&mut self, args: Option<&str>, tui: &mut Tui) {
        let mut id: Option<&str> = None;
        let mut yes = false;
        for token in args.unwrap_or_default().split_whitespace() {
            match token {
                "--yes" | "-y" => yes = true,
                _ if id.is_none() => id = Some(token),
                _ => {
                    tui.print_line("usage: /delete <id> [--yes]");
                    return;
                }
            }
        }
        let Some(id) = id else {
            tui.print_line("usage: /delete <id> [--yes]");
            return;
        };
        if !Session::exists(&self.root, id) {
            tui.print_line(&format!("error: no session `{id}`"));
            return;
        }
        if !yes {
            if !tui.is_interactive() {
                tui.print_line("delete needs confirmation: /delete <id> --yes");
                return;
            }
            let label = display_sessions(&self.root)
                .into_iter()
                .find(|info| info.id == id)
                .map(|info| {
                    format!(
                        "{id} · {} · {} messages · {}",
                        session::format_time(info.updated),
                        info.messages,
                        truncate_chars(info.display_title(), 48)
                    )
                })
                .unwrap_or_else(|| id.to_owned());
            let options = ["Delete".to_owned(), "Cancel".to_owned()];
            let message = format!("Delete session {label}? This cannot be undone.");
            if self.choose(tui, "Delete session", &message, &options) != Some(0) {
                tui.print_line("delete cancelled");
                return;
            }
        }
        let was_current = self.session.id() == id;
        match Session::delete(&self.root, id) {
            Ok(()) => {
                if was_current {
                    match self.new_session() {
                        Ok(()) => tui.print_line(&format!(
                            "deleted session {id} (new session {})",
                            self.session.id()
                        )),
                        Err(err) => tui.print_line(&format!(
                            "deleted session {id}, but could not start a new one: {err}"
                        )),
                    }
                } else {
                    tui.print_line(&format!("deleted session {id}"));
                }
            }
            Err(err) => tui.print_line(&format!("error: {err}")),
        }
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
                let entries = self.model_choices();
                if entries.is_empty() {
                    tui.print_line("no providers configured");
                } else {
                    let options: Vec<String> =
                        entries.iter().map(|(_, label)| label.clone()).collect();
                    match self.choose(tui, "Model", "Choose a provider or profile", &options) {
                        Some(index) => {
                            let name = entries[index].0.clone();
                            self.switch_model(&name, tui);
                        }
                        None => tui.print_line("model unchanged"),
                    }
                }
            }
            SlashCommand::Model(Some(name)) => self.switch_model(&name, tui),
            SlashCommand::Clear => match self.new_session() {
                Ok(()) => tui.print_line(&format!("new session {}", self.session.id())),
                Err(err) => tui.print_line(&format!("error: {err}")),
            },
            SlashCommand::Compact => self.compact_now(tui),
            SlashCommand::Resume(None) => {
                let list = display_sessions(&self.root);
                if list.is_empty() {
                    tui.print_line("no sessions");
                } else {
                    let shown: Vec<_> = list.iter().take(20).collect();
                    let options: Vec<String> =
                        shown.iter().map(|info| session_option(info, 40)).collect();
                    match self.choose(tui, "Resume session", "Choose a session to load", &options) {
                        Some(index) => {
                            let id = shown[index].id.clone();
                            self.resume_session(&id, tui);
                        }
                        None => tui.print_line("no session loaded"),
                    }
                }
            }
            SlashCommand::Resume(Some(query)) => {
                if Session::exists(&self.root, &query) {
                    self.resume_session(&query, tui);
                } else {
                    let matches = Session::search(&self.root, &query);
                    if matches.is_empty() {
                        tui.print_line(&format!("no sessions match `{query}`"));
                    } else {
                        let shown: Vec<_> = matches.iter().take(20).collect();
                        let needle = normalize_whitespace(&query);
                        let mut options = Vec::with_capacity(shown.len());
                        let mut highlights = Vec::with_capacity(shown.len());
                        for item in &shown {
                            let id = item.info.id.as_str();
                            let time = session::format_time(item.info.updated);
                            let count = format!("{} messages", item.info.messages);
                            let snippet = truncate_chars(item.snippet.trim(), 80);
                            let option = format!("{id} · {time} · {count} · {snippet}");
                            let mut ranges = find_ci_matches(id, &needle);
                            let snippet_offset = id.chars().count()
                                + 3
                                + time.chars().count()
                                + 3
                                + count.chars().count()
                                + 3;
                            ranges.extend(find_ci_matches(&snippet, &needle).into_iter().map(
                                |(start, end)| (start + snippet_offset, end + snippet_offset),
                            ));
                            options.push(option);
                            highlights.push(ranges);
                        }
                        let message = format!("Sessions matching `{query}`");
                        match self.choose_highlighted(
                            tui,
                            "Resume session",
                            &message,
                            &options,
                            Some(&highlights),
                        ) {
                            Some(index) => {
                                let id = shown[index].info.id.clone();
                                self.resume_session(&id, tui);
                            }
                            None => tui.print_line("no session loaded"),
                        }
                    }
                }
            }
            SlashCommand::Sessions(query) => {
                let list = display_sessions(&self.root);
                if list.is_empty() {
                    tui.print_line("no sessions");
                } else {
                    let items = session_picker_items(&list);
                    let query = query.unwrap_or_default();
                    if !tui.is_interactive() {
                        let matched = tui::filter_picker(&items, &query);
                        if matched.is_empty() {
                            tui.print_line(&format!("no sessions match `{}`", query.trim()));
                        } else {
                            let text = matched
                                .iter()
                                .map(|&index| items[index].label.as_str())
                                .collect::<Vec<_>>()
                                .join("\n");
                            tui.print_line(&text);
                        }
                    } else {
                        let message = "type to filter · ↑/↓ select · Enter load · Esc cancel";
                        match tui.pick_filtered("Sessions", message, &items, &query) {
                            Some(index) => {
                                let id = list[index].id.clone();
                                self.resume_session(&id, tui);
                            }
                            None => tui.print_line("no session loaded"),
                        }
                    }
                }
            }
            SlashCommand::Fork(target) => match self.fork_session(target.as_deref()) {
                Ok(source) => tui.print_line(&format!(
                    "forked {source} -> {} ({} messages)",
                    self.session.id(),
                    self.messages.len()
                )),
                Err(err) => tui.print_line(&format!("error: {err}")),
            },
            SlashCommand::Rename(title) => {
                match title
                    .as_deref()
                    .map(str::trim)
                    .filter(|title| !title.is_empty())
                {
                    Some(title) => match Session::rename(&self.root, self.session.id(), title) {
                        Ok(()) => tui.print_line(&format!(
                            "renamed session {} to \"{title}\"",
                            self.session.id()
                        )),
                        Err(err) => tui.print_line(&format!("error: {err}")),
                    },
                    None => tui.print_line("usage: /rename <title>"),
                }
            }
            SlashCommand::Delete(args) => self.delete_session(args.as_deref(), tui),
            SlashCommand::Pin(id) => {
                let target = id
                    .as_deref()
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .unwrap_or_else(|| self.session.id())
                    .to_owned();
                if target != self.session.id() && !Session::exists(&self.root, &target) {
                    tui.print_line(&format!("error: no session `{target}`"));
                } else {
                    let pinned = !Session::meta(&self.root, &target).pinned;
                    match Session::set_pinned(&self.root, &target, pinned) {
                        Ok(()) => tui.print_line(&format!(
                            "{} session {target}",
                            if pinned { "pinned" } else { "unpinned" }
                        )),
                        Err(err) => tui.print_line(&format!("error: {err}")),
                    }
                }
            }
            SlashCommand::Attach => {
                self.attach_context();
                tui.print_line(&format_context(
                    &self.context,
                    self.bridge.as_ref().and_then(|bridge| bridge.linked),
                ));
            }
            SlashCommand::Open(path) => match self.open_in_tking(path.as_deref()) {
                Ok(message) => tui.print_line(&message),
                Err(err) => tui.print_line(&format!("error: {err}")),
            },
            SlashCommand::Panes => match self.list_tking_panes() {
                Ok(text) => tui.print_line(&text),
                Err(err) => tui.print_line(&format!("error: {err}")),
            },
            SlashCommand::Focus(id) => match self.focus_tking_pane(id.as_deref()) {
                Ok(message) => tui.print_line(&message),
                Err(err) => tui.print_line(&format!("error: {err}")),
            },
            SlashCommand::Type(text) => match self.type_in_tking_pane(text.as_deref()) {
                Ok(message) => tui.print_line(&message),
                Err(err) => tui.print_line(&format!("error: {err}")),
            },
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
                    let existing =
                        memory::read_for(&self.root, Some(memory::Scope::Project), "notes")
                            .unwrap_or_default();
                    let separator = if existing.is_empty() || existing.ends_with('\n') {
                        ""
                    } else {
                        "\n"
                    };
                    let content = format!("{existing}{separator}- {}\n", text.trim());
                    match memory::write_for(&self.root, memory::Scope::Project, "notes", &content) {
                        Ok(()) => tui.print_line("saved to project memory note `notes`"),
                        Err(err) => tui.print_line(&format!("error: {err}")),
                    }
                }
            }
            SlashCommand::Todos => tui.print_line(&tools::render_todos(&self.todos)),
            SlashCommand::Usage => tui.print_line(&self.usage.summary()),
            SlashCommand::Help => tui.print_line(&slash::help_with(&tui.custom_commands)),
            SlashCommand::Unknown(name) => {
                let wanted = name.to_lowercase();
                let custom = tui
                    .custom_commands
                    .iter()
                    .find(|command| command.name == wanted)
                    .cloned()
                    .or_else(|| {
                        slash::load_custom()
                            .into_iter()
                            .find(|command| command.name == wanted)
                    });
                match custom {
                    Some(command) => {
                        let prompt = command.expand(slash::arguments(line));
                        let accent = tui.theme.accent;
                        tui.print_styled(&format!("> {prompt}"), accent);
                        if tui.is_interactive() {
                            tui.begin_turn();
                        }
                        let result = self.run_turn(&prompt, tui);
                        if tui.is_interactive() {
                            tui.end_turn();
                        }
                        if let Err(err) = result {
                            tui.print_styled(&format!("error: {err}"), tui.theme.error);
                        }
                    }
                    None => tui.print_line(&format!(
                        "unknown command /{name}\n{}",
                        slash::help_with(&tui.custom_commands)
                    )),
                }
            }
        }
        self.update_status(tui);
        self.refresh_sessions(tui);
        true
    }

    pub fn run_turn(&mut self, prompt: &str, tui: &mut Tui) -> Result<(), String> {
        let started = Instant::now();
        let result = self.run_turn_inner(prompt, tui);
        tui.clear_phase();
        let body = turn_notification(&result);
        self.notify_turn_finished(started.elapsed(), &body);
        self.update_status(tui);
        self.refresh_sessions(tui);
        result.map(|_| ())
    }

    fn notify_turn_finished(&mut self, elapsed: Duration, body: &str) {
        let allowed = self
            .bridge
            .as_ref()
            .map(|bridge| bridge.has_permission("notify"))
            .unwrap_or(false);
        if !should_notify(elapsed, allowed) {
            return;
        }
        if let Some(bridge) = self.bridge.as_mut() {
            let _ = bridge.notify("tking-agent", body);
        }
    }

    fn run_turn_inner(&mut self, prompt: &str, tui: &mut Tui) -> Result<TurnOutcome, String> {
        cancel::reset();
        self.reload_if_changed(tui);
        let content = quote_selection(prompt, self.selection.as_deref());
        let user_message = Message::user(content);
        self.session.append(&user_message)?;
        self.messages.push(user_message);
        self.maybe_compact(tui);
        let mut overflow_retried = false;
        let step_limit = self
            .config
            .max_turn_steps
            .map(|steps| steps as usize)
            .filter(|steps| *steps > 0);
        let mut steps = 0usize;
        loop {
            if let Some(limit) = step_limit
                && steps >= limit
            {
                tui.print_styled(
                    &format!("stopped after {limit} steps (max_turn_steps in config)"),
                    tui.theme.error,
                );
                return Ok(TurnOutcome::StepLimit(limit));
            }
            steps += 1;
            self.drain_background_events(tui)?;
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
            tui.set_phase("thinking");
            let (text, calls, cancelled) = match self.stream_step(&request, tui) {
                Ok(step) => step,
                Err(err) if !overflow_retried && is_context_overflow(&err) => {
                    overflow_retried = true;
                    tui.print_line("[context limit reached, compacting]");
                    match self.compact(tui, true) {
                        Compaction::Compacted => continue,
                        Compaction::Cancelled => {
                            tui.print_line("[cancelled]");
                            return Ok(TurnOutcome::Cancelled);
                        }
                        Compaction::Skipped => return Err(err),
                    }
                }
                Err(err) => return Err(err),
            };
            if cancelled {
                tui.print_line("[cancelled]");
                if !text.is_empty() {
                    let message = Message::assistant(text);
                    self.session.append(&message)?;
                    self.messages.push(message);
                }
                return Ok(TurnOutcome::Cancelled);
            }
            let mut assistant = Message::assistant(text.clone());
            assistant.tool_calls = calls.clone();
            self.session.append(&assistant)?;
            self.messages.push(assistant);
            if calls.is_empty() {
                if self.plan_mode {
                    tui.print_line("[plan mode] accept the plan to execute it");
                    let options = PLAN_OPTIONS.map(str::to_owned);
                    let index = self.choose(
                        tui,
                        "Plan ready",
                        "Accept the plan, edit it, or cancel?",
                        &options,
                    );
                    let choice = apply_plan_choice(&mut self.plan_mode, index);
                    match choice {
                        PlanChoice::Accept => {
                            return self.run_turn_inner("Proceed with the plan.", tui);
                        }
                        PlanChoice::Edit => {
                            tui.set_input_hint("Describe what to add or change in the plan");
                            tui.print_line(
                                "[plan mode] tell me what to add or change in the plan, then send",
                            );
                            return Ok(TurnOutcome::Finished);
                        }
                        PlanChoice::Cancel => {
                            tui.print_line("[plan mode] plan not accepted; still in plan mode");
                            return Ok(TurnOutcome::Finished);
                        }
                    }
                }
                return Ok(TurnOutcome::Finished);
            }
            for call in &calls {
                let (label, detail) = render::tool_call_line(&call.name, &call.arguments);
                let line = if detail.is_empty() {
                    format!("● {label}")
                } else {
                    format!("● {label} · {detail}")
                };
                tui.print_styled(&line, tui.theme.accent);
            }
            let outcomes = self.run_calls(&calls, tui);
            if cancel::requested() {
                tui.print_line("[cancelled]");
                return Ok(TurnOutcome::Cancelled);
            }
            for (call, (outcome, elapsed)) in calls.iter().zip(outcomes) {
                render_outcome(tui, call, &outcome, elapsed);
                let mut content = outcome.content;
                if content.chars().count() > 16_000 {
                    content = content.chars().take(16_000).collect();
                }
                let message = Message::tool(call.id.clone(), content);
                self.session.append(&message)?;
                self.messages.push(message);
            }
        }
    }

    fn stream_step(
        &mut self,
        request: &Request,
        tui: &mut Tui,
    ) -> Result<(String, Vec<ToolCall>, bool), String> {
        let result = self.stream_step_inner(request, tui);
        self.usage.clear_live();
        self.update_status(tui);
        tui.refresh_footer();
        result
    }

    fn stream_step_inner(
        &mut self,
        request: &Request,
        tui: &mut Tui,
    ) -> Result<(String, Vec<ToolCall>, bool), String> {
        let (tx, rx) = mpsc::channel::<Result<StreamEvent, String>>();
        let provider = Arc::clone(&self.provider);
        let request_clone = request.clone();
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let stream_cancel = cancel::CancelToken::flag(Arc::clone(&cancel_flag));
        let handle = thread::spawn(move || {
            let result = provider.stream(
                &request_clone,
                &mut |event| {
                    let _ = tx.send(Ok(event));
                },
                &stream_cancel,
            );
            if let Err(err) = result {
                let _ = tx.send(Err(err));
            }
        });
        let estimate_input: u64 = request.messages.iter().map(estimate_message).sum();
        self.usage.set_live(estimate_input, 0);
        tui.status_right = self.build_status_right();
        tui.refresh_footer();
        let mut text = String::new();
        let mut calls = Vec::new();
        let mut turn_input = 0u64;
        let mut turn_output = 0u64;
        let mut streaming = false;
        let mut cancelled = false;
        loop {
            tui.tick();
            if cancel::take_resized() {
                tui.resize();
            }
            self.drain_background_events(tui)?;
            if event::poll(Duration::from_millis(20)).unwrap_or(false) {
                match event::read() {
                    Ok(Event::Key(key)) if key.kind != KeyEventKind::Release => {
                        if key.code == KeyCode::Esc {
                            cancel_flag.store(true, Ordering::SeqCst);
                            cancelled = true;
                            break;
                        }
                        if ctrl_letter(&key) == Some('c') {
                            cancel_flag.store(true, Ordering::SeqCst);
                            cancelled = true;
                            self.quit_requested = true;
                            break;
                        }
                    }
                    Ok(Event::Resize(_, _)) => tui.resize(),
                    _ => {}
                }
            }
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok(Ok(StreamEvent::Text(chunk))) => {
                    text.push_str(&chunk);
                    self.usage
                        .set_live(estimate_input, estimate_stream_output(&text, &calls));
                    tui.status_right = self.build_status_right();
                    if !streaming {
                        streaming = true;
                        tui.set_phase("streaming");
                    }
                    tui.stream_chunk(&chunk);
                }
                Ok(Ok(StreamEvent::ToolCall(call))) => {
                    calls.push(call);
                    self.usage
                        .set_live(estimate_input, estimate_stream_output(&text, &calls));
                    tui.status_right = self.build_status_right();
                    tui.refresh_footer();
                }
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
                turn_input = estimate_input;
            }
            if turn_output == 0 {
                turn_output = estimate_stream_output(&text, &calls);
            }
            self.usage
                .add_for(&request.model, turn_input, turn_output, &self.config);
        }
        Ok((text, calls, cancelled))
    }

    fn run_calls(&mut self, calls: &[ToolCall], tui: &mut Tui) -> Vec<(ToolOutcome, Duration)> {
        let mut outcomes: Vec<Option<(ToolOutcome, Duration)>> =
            (0..calls.len()).map(|_| None).collect();
        let mut parallel: Vec<PendingTask> = Vec::new();
        let mut ran = vec![false; calls.len()];
        for (index, call) in calls.iter().enumerate() {
            if cancel::requested() {
                break;
            }
            tui.set_phase("waiting for approval");
            match self.authorize(call, tui) {
                Ok(()) => {
                    if let Err(reason) = self.run_pre_tool_hooks(call, tui) {
                        outcomes[index] = Some((ToolOutcome::err(reason), Duration::ZERO));
                        continue;
                    }
                    ran[index] = true;
                    if call.name == "task" {
                        let args: Value =
                            serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
                        match task_args(&args) {
                            Ok(task) => match self.task_plan(&task) {
                                Ok(TaskPlan {
                                    provider,
                                    max_steps,
                                    preloaded,
                                }) => {
                                    let prepared = if task.isolate {
                                        worktree::Worktree::create_with(&self.root, task.merge).map(
                                            |wt| {
                                                let path = wt.path.clone();
                                                (path, Some(wt))
                                            },
                                        )
                                    } else {
                                        Ok((self.root.clone(), None))
                                    };
                                    match prepared {
                                        Ok((root, worktree)) => {
                                            if task.background {
                                                let started = Instant::now();
                                                let handle = subagent::spawn_background(
                                                    task.prompt,
                                                    provider,
                                                    self.config.clone(),
                                                    root,
                                                    max_steps,
                                                    worktree,
                                                    preloaded,
                                                );
                                                let id = self.background.register_agent(handle);
                                                outcomes[index] = Some((
                                                    ToolOutcome::ok(format!(
                                                        "started background subagent {id}"
                                                    )),
                                                    started.elapsed(),
                                                ));
                                                self.update_status(tui);
                                                tui.refresh_footer();
                                            } else {
                                                parallel.push(PendingTask {
                                                    index,
                                                    prompt: task.prompt,
                                                    provider,
                                                    max_steps,
                                                    preloaded,
                                                    started: Instant::now(),
                                                    worktree,
                                                });
                                            }
                                        }
                                        Err(err) => {
                                            outcomes[index] =
                                                Some((ToolOutcome::err(err), Duration::ZERO));
                                        }
                                    }
                                }
                                Err(err) => {
                                    outcomes[index] = Some((ToolOutcome::err(err), Duration::ZERO));
                                }
                            },
                            Err(err) => {
                                outcomes[index] = Some((ToolOutcome::err(err), Duration::ZERO));
                            }
                        }
                    } else {
                        tui.set_phase(&format!("running {}", call.name));
                        let started = Instant::now();
                        let outcome = self.execute_call(call, tui);
                        outcomes[index] = Some((outcome, started.elapsed()));
                        self.update_status(tui);
                        tui.refresh_footer();
                    }
                }
                Err(reason) => {
                    outcomes[index] = Some((ToolOutcome::err(reason), Duration::ZERO));
                }
            }
        }
        if !parallel.is_empty() {
            tui.set_phase("running task");
            let config = self.config.clone();
            let root = self.root.clone();
            let (tx, rx) = mpsc::channel();
            let total = parallel.len();
            let mut starts: HashMap<usize, Instant> = HashMap::new();
            let abandoned = Arc::new(AtomicBool::new(false));
            for task in parallel {
                starts.insert(task.index, task.started);
                let config = config.clone();
                let base_root = root.clone();
                let abandoned = Arc::clone(&abandoned);
                let tx = tx.clone();
                thread::spawn(move || {
                    let task_root = task
                        .worktree
                        .as_ref()
                        .map(|wt| wt.path.clone())
                        .unwrap_or(base_root);
                    let result = subagent::run(
                        &task.prompt,
                        &task.provider,
                        &config,
                        &task_root,
                        task.max_steps,
                        &task.preloaded,
                    );
                    let result = if abandoned.load(Ordering::SeqCst) || cancel::requested() {
                        Err("cancelled".to_owned())
                    } else {
                        result
                    };
                    let outcome = match (result, task.worktree) {
                        (Ok(text), Some(mut wt)) => match wt.commit() {
                            Ok(report) => {
                                let mut content = format!("{text}\n\n{}", report.render());
                                let mut detached = true;
                                if let Err(err) = wt.detach(true) {
                                    detached = false;
                                    content
                                        .push_str(&format!("\n[worktree cleanup failed: {err}]"));
                                }
                                if detached && wt.merge_requested() {
                                    match wt.merge_into_base() {
                                        Ok(summary) => {
                                            content = format!(
                                                "{text}\n\n{}",
                                                report.render_merged(&summary)
                                            );
                                        }
                                        Err(err) => {
                                            content.push_str(&format!(
                                                "\nmerge failed: {err} (branch {} kept)",
                                                wt.branch
                                            ));
                                        }
                                    }
                                }
                                ToolOutcome::ok(content)
                            }
                            Err(err) => ToolOutcome::err(format!(
                                "worktree commit failed: {err} (worktree kept at {})",
                                wt.path.display()
                            )),
                        },
                        (Ok(text), None) => ToolOutcome::ok(text),
                        (Err(err), Some(mut wt)) => {
                            let mut content = err;
                            if let Err(clean_err) = wt.detach(false) {
                                content
                                    .push_str(&format!("\n[worktree cleanup failed: {clean_err}]"));
                            }
                            ToolOutcome::err(content)
                        }
                        (Err(err), None) => ToolOutcome::err(err),
                    };
                    let _ = tx.send((task.index, outcome));
                });
            }
            let mut received = 0;
            while received < total {
                if cancel::take_resized() {
                    tui.resize();
                }
                tui.tick();
                let _ = self.drain_background_events(tui);
                if cancel::poll() {
                    abandoned.store(true, Ordering::SeqCst);
                    break;
                }
                match rx.recv_timeout(Duration::from_millis(50)) {
                    Ok((index, outcome)) => {
                        let elapsed = starts
                            .get(&index)
                            .map(|start| start.elapsed())
                            .unwrap_or_default();
                        outcomes[index] = Some((outcome, elapsed));
                        received += 1;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        }
        let resolved: Vec<(ToolOutcome, Duration)> = outcomes
            .into_iter()
            .map(|outcome| {
                outcome.unwrap_or_else(|| (ToolOutcome::err("cancelled"), Duration::ZERO))
            })
            .collect();
        if !cancel::requested() {
            for (index, (outcome, _)) in resolved.iter().enumerate() {
                if ran[index] {
                    self.run_post_tool_hooks(&calls[index], outcome, tui);
                }
            }
        }
        resolved
    }

    fn choose(
        &mut self,
        tui: &mut Tui,
        title: &str,
        message: &str,
        options: &[String],
    ) -> Option<usize> {
        self.choose_highlighted(tui, title, message, options, None)
    }

    fn choose_highlighted(
        &mut self,
        tui: &mut Tui,
        title: &str,
        message: &str,
        options: &[String],
        highlights: Option<&[Vec<(usize, usize)>]>,
    ) -> Option<usize> {
        if let Some(bridge) = self.bridge.as_mut()
            && let Ok(index) = bridge.dialog_choose(title, message, options)
        {
            return index;
        }
        tui.set_phase("waiting for approval");
        let result = tui.choose_highlighted(title, message, options, highlights);
        tui.clear_phase();
        result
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
                if self.session_allow.contains(&call.name) {
                    return Ok(());
                }
                let (label, detail) = render::tool_call_line(&call.name, &call.arguments);
                let message = if detail.is_empty() {
                    format!("Allow `{label}`?")
                } else {
                    format!("Allow `{label}`?\n{detail}")
                };
                let options = [
                    "Allow once".to_owned(),
                    "Allow for session".to_owned(),
                    "Deny".to_owned(),
                ];
                match self.choose(tui, "Agent permission", &message, &options) {
                    Some(0) => Ok(()),
                    Some(1) => {
                        self.session_allow.insert(call.name.clone());
                        Ok(())
                    }
                    _ => Err(format!("permission denied by user: `{}`", call.name)),
                }
            }
        }
    }

    fn execute_call(&mut self, call: &ToolCall, tui: &mut Tui) -> ToolOutcome {
        let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
        if call.name == "ask_user" {
            return self.ask_user(&args, tui);
        }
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
        if matches!(
            call.name.as_str(),
            "lsp_definition" | "lsp_references" | "lsp_hover"
        ) {
            let Some(path) = args["path"].as_str() else {
                return ToolOutcome::err("missing `path` argument");
            };
            let Some(line) = args["line"].as_u64() else {
                return ToolOutcome::err("missing `line` argument");
            };
            let Some(character) = args["character"].as_u64() else {
                return ToolOutcome::err("missing `character` argument");
            };
            let (line, character) = match lsp::lsp_position(line, character) {
                Ok(position) => position,
                Err(err) => return ToolOutcome::err(err),
            };
            let full = match tools::resolve(&self.root, path) {
                Ok(full) => full,
                Err(err) => return ToolOutcome::err(err),
            };
            let result = match call.name.as_str() {
                "lsp_definition" => self.lsp.definition(&self.root, &full, line, character),
                "lsp_references" => self.lsp.references(&self.root, &full, line, character),
                _ => self.lsp.hover(&self.root, &full, line, character),
            };
            return match result {
                Ok(text) => ToolOutcome::ok(text),
                Err(err) => ToolOutcome::err(err),
            };
        }
        if call.name == "lsp_document_symbols" {
            let Some(path) = args["path"].as_str() else {
                return ToolOutcome::err("missing `path` argument");
            };
            return match tools::resolve(&self.root, path)
                .and_then(|full| self.lsp.document_symbols(&self.root, &full))
            {
                Ok(text) => ToolOutcome::ok(text),
                Err(err) => ToolOutcome::err(err),
            };
        }
        if call.name == "lsp_rename" {
            let Some(path) = args["path"].as_str() else {
                return ToolOutcome::err("missing `path` argument");
            };
            let Some(line) = args["line"].as_u64() else {
                return ToolOutcome::err("missing `line` argument");
            };
            let Some(character) = args["character"].as_u64() else {
                return ToolOutcome::err("missing `character` argument");
            };
            let Some(new_name) = args["new_name"].as_str() else {
                return ToolOutcome::err("missing `new_name` argument");
            };
            let (line, character) = match lsp::lsp_position(line, character) {
                Ok(position) => position,
                Err(err) => return ToolOutcome::err(err),
            };
            let full = match tools::resolve(&self.root, path) {
                Ok(full) => full,
                Err(err) => return ToolOutcome::err(err),
            };
            return match self
                .lsp
                .rename(&self.root, &full, line, character, new_name)
            {
                Ok(text) => ToolOutcome::ok(text),
                Err(err) => ToolOutcome::err(err),
            };
        }
        if call.name == "mcp_list_resources" {
            let Some(server) = args["server"].as_str() else {
                return ToolOutcome::err("missing `server` argument");
            };
            return match self.mcp.list_resources(server) {
                Ok(text) => ToolOutcome::ok(text),
                Err(err) => ToolOutcome::err(err),
            };
        }
        if call.name == "mcp_read_resource" {
            let Some(server) = args["server"].as_str() else {
                return ToolOutcome::err("missing `server` argument");
            };
            let Some(uri) = args["uri"].as_str() else {
                return ToolOutcome::err("missing `uri` argument");
            };
            return match self.mcp.read_resource(server, uri) {
                Ok(text) => ToolOutcome::ok(text),
                Err(err) => ToolOutcome::err(err),
            };
        }
        if call.name == "mcp_list_resource_templates" {
            let Some(server) = args["server"].as_str() else {
                return ToolOutcome::err("missing `server` argument");
            };
            return match self.mcp.list_resource_templates(server) {
                Ok(text) => ToolOutcome::ok(text),
                Err(err) => ToolOutcome::err(err),
            };
        }
        if call.name == "mcp_list_prompts" {
            let Some(server) = args["server"].as_str() else {
                return ToolOutcome::err("missing `server` argument");
            };
            return match self.mcp.list_prompts(server) {
                Ok(text) => ToolOutcome::ok(text),
                Err(err) => ToolOutcome::err(err),
            };
        }
        if call.name == "mcp_get_prompt" {
            let Some(server) = args["server"].as_str() else {
                return ToolOutcome::err("missing `server` argument");
            };
            let Some(name) = args["name"].as_str() else {
                return ToolOutcome::err("missing `name` argument");
            };
            return match self.mcp.get_prompt(server, name, &args["arguments"]) {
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
            let mut tick = || tui.tick();
            let mut ctx = ToolContext {
                root: self.root.clone(),
                config: &self.config,
                bridge: self.bridge.as_mut(),
                todos: &mut self.todos,
                background: &mut self.background,
                shell: &mut self.shell,
                cancel: None,
                tick: Some(&mut tick),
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

    fn run_pre_tool_hooks(&self, call: &ToolCall, tui: &mut Tui) -> Result<(), String> {
        for hook in self
            .config
            .hooks
            .pre_tool
            .iter()
            .filter(|hook| hook.matches(&call.name))
        {
            let run = run_hook(&self.root, hook, "pre_tool", call, None);
            if let Some(error) = run.error {
                tui.print_line(&format!(
                    "⚠ pre_tool hook blocked {}: {}{}",
                    call.name,
                    hook_preview(&error),
                    hook_detail(&run.output)
                ));
                return Err(if run.output.is_empty() {
                    format!("blocked by pre_tool hook: {error}")
                } else {
                    format!("blocked by pre_tool hook: {error}: {}", run.output)
                });
            }
            if run.exit_code != Some(0) {
                let code = run.exit_code.unwrap_or(-1);
                let reason = if run.output.is_empty() {
                    format!("blocked by pre_tool hook (exit {code})")
                } else {
                    format!("blocked by pre_tool hook (exit {code}): {}", run.output)
                };
                tui.print_line(&format!(
                    "⚠ pre_tool hook blocked {} (exit {code}){}",
                    call.name,
                    hook_detail(&run.output)
                ));
                return Err(reason);
            }
            if !run.output.is_empty() {
                tui.print_line(&format!(
                    "hook pre_tool {} · {}",
                    call.name,
                    hook_preview(&run.output)
                ));
            }
        }
        Ok(())
    }

    fn run_post_tool_hooks(&self, call: &ToolCall, outcome: &ToolOutcome, tui: &mut Tui) {
        for hook in self
            .config
            .hooks
            .post_tool
            .iter()
            .filter(|hook| hook.matches(&call.name))
        {
            let run = run_hook(&self.root, hook, "post_tool", call, Some(outcome));
            if let Some(error) = run.error {
                let detail = hook_detail(&run.output);
                tui.print_line(&format!(
                    "⚠ post_tool hook failed for {}: {}{detail}",
                    call.name,
                    hook_preview(&error)
                ));
                continue;
            }
            if run.exit_code != Some(0) {
                let code = run.exit_code.unwrap_or(-1);
                tui.print_line(&format!(
                    "⚠ post_tool hook failed for {} (exit {code}){}",
                    call.name,
                    hook_detail(&run.output)
                ));
                continue;
            }
            if !run.output.is_empty() {
                tui.print_line(&format!(
                    "hook post_tool {} · {}",
                    call.name,
                    hook_preview(&run.output)
                ));
            }
        }
    }

    fn ask_user(&mut self, args: &Value, tui: &mut Tui) -> ToolOutcome {
        let question = args["question"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_owned();
        if question.is_empty() {
            return ToolOutcome::err("missing `question` argument");
        }
        let options: Vec<String> = args["options"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let allow_free = args["allow_free_text"].as_bool().unwrap_or(true);
        if options.is_empty() {
            return match tui.ask_text(&question) {
                Some(answer) => ToolOutcome::ok(answer),
                None => ToolOutcome::err("user cancelled"),
            };
        }
        let mut choices = options.clone();
        if allow_free {
            choices.push("Other…".to_owned());
        }
        match self.choose(tui, "Question", &question, &choices) {
            Some(index) if index < options.len() => ToolOutcome::ok(options[index].clone()),
            Some(_) => match tui.ask_text("Your answer") {
                Some(answer) => ToolOutcome::ok(answer),
                None => ToolOutcome::err("user cancelled"),
            },
            None => ToolOutcome::err("user cancelled"),
        }
    }

    fn context_window(&self) -> u64 {
        self.config
            .resolve_model(&self.provider_name)
            .ok()
            .and_then(|provider| provider.context_window)
            .map(u64::from)
            .unwrap_or(DEFAULT_CONTEXT_WINDOW)
    }

    fn compact_provider(&self) -> Arc<dyn Provider> {
        let configured = self
            .config
            .compact_profile
            .as_deref()
            .filter(|name| self.config.profile(name).is_some())
            .or_else(|| self.config.profile("smol").map(|_| "smol"));
        match configured {
            Some(name) if name != self.provider_name => {
                provider::create(&self.config, name).unwrap_or_else(|_| Arc::clone(&self.provider))
            }
            _ => Arc::clone(&self.provider),
        }
    }

    fn model_choices(&self) -> Vec<(String, String)> {
        let mut entries = Vec::new();
        let mut profiles: Vec<&String> = self.config.profiles.keys().collect();
        profiles.sort();
        for name in profiles {
            let profile = &self.config.profiles[name];
            let marker = if name == &self.provider_name {
                "* "
            } else {
                "  "
            };
            let model = self
                .config
                .resolve_model(name)
                .map(|provider| provider.model)
                .unwrap_or_else(|_| "?".to_owned());
            entries.push((
                name.clone(),
                format!("{marker}{name} → {}/{}", profile.provider, model),
            ));
        }
        for provider in &self.config.providers {
            let marker = if provider.name == self.provider_name {
                "* "
            } else {
                "  "
            };
            let kind = match provider.kind {
                crate::config::ProviderKind::Openai => "openai",
                crate::config::ProviderKind::Anthropic => "anthropic",
            };
            entries.push((
                provider.name.clone(),
                format!(
                    "{marker}{} ({kind}) {} · {}",
                    provider.name, provider.model, provider.base_url
                ),
            ));
        }
        entries
    }

    pub fn drain_background_events(&mut self, tui: &mut Tui) -> Result<bool, String> {
        let mut drained = false;
        for event in self.background.drain_finished() {
            drained = true;
            let content = if event.agent {
                format!(
                    "[background subagent {} finished: {}]\n{}",
                    event.id, event.status, event.tail
                )
            } else {
                format!(
                    "[background task {} finished: {}]\n{}",
                    event.id, event.status, event.tail
                )
            };
            tui.print_styled(&content, tui.theme.dim);
            let message = Message::user(content);
            self.session.append(&message)?;
            self.messages.push(message);
        }
        if drained {
            self.update_status(tui);
            tui.refresh_footer();
        }
        Ok(drained)
    }

    /// Manual `/compact`: summarizes everything before the last user turn
    /// even when the automatic threshold was not reached. The current turn
    /// stays intact when it fits the keep budget; otherwise only the last
    /// user prompt is kept, the same fallback as overflow recovery.
    fn compact_now(&mut self, tui: &mut Tui) {
        let Some(last_user) = self
            .messages
            .iter()
            .rposition(|message| message.role == "user")
        else {
            tui.print_line("[nothing to compact]");
            return;
        };
        let has_older = self.messages[..last_user]
            .iter()
            .any(|message| message.role != "system");
        if !has_older {
            tui.print_line("[nothing to compact]");
            return;
        }
        let interactive = tui.is_interactive();
        if interactive {
            tui.begin_turn();
        }
        let _ = self.compact(tui, true);
        if interactive {
            tui.end_turn();
        }
    }

    fn maybe_compact(&mut self, tui: &mut Tui) {
        let window = self.context_window();
        let compact_at = self
            .config
            .compact_at
            .unwrap_or(DEFAULT_COMPACT_AT)
            .clamp(0.1, 0.95);
        let threshold = (window as f64 * compact_at) as u64;
        let total: u64 = self.messages.iter().map(estimate_message).sum();
        if total < threshold || self.messages.len() <= MIN_COMPACT_KEEP {
            return;
        }
        let _ = self.compact(tui, false);
    }

    /// Summarizes older messages and keeps the recent ones. With `force` the
    /// size threshold is skipped and the history is always cut down: the last
    /// user prompt is kept, and when the current turn (assistant/tool steps)
    /// exceeds the keep budget the whole history is summarized down to that
    /// prompt, so a provider context-overflow error makes progress.
    fn compact(&mut self, tui: &mut Tui, force: bool) -> Compaction {
        let keep_budget = ((self.context_window() as f64 * 0.25) as u64).max(1);
        if force {
            let Some(last_user) = self
                .messages
                .iter()
                .rposition(|message| message.role == "user")
            else {
                return Compaction::Skipped;
            };
            let suffix_tokens: u64 = self.messages[last_user..]
                .iter()
                .map(estimate_message)
                .sum();
            let has_older_history = self.messages[..last_user]
                .iter()
                .any(|message| message.role != "system");
            let (old, keep, summarized) =
                if last_user > 0 && has_older_history && suffix_tokens <= keep_budget {
                    (
                        self.messages[..last_user].to_vec(),
                        self.messages[last_user..].to_vec(),
                        last_user,
                    )
                } else if self.messages.len() > 1 {
                    // The current turn alone is too large: summarize the whole
                    // history (including current assistant/tool steps) and keep
                    // only the last user prompt so the retry has a small history.
                    (
                        self.messages.clone(),
                        vec![self.messages[last_user].clone()],
                        self.messages.len() - 1,
                    )
                } else {
                    return Compaction::Skipped;
                };
            return self.apply_compaction(tui, old, keep, summarized);
        }
        let mut kept = 0usize;
        let mut kept_tokens = 0u64;
        let mut cut = self.messages.len();
        while cut > 0 {
            let tokens = estimate_message(&self.messages[cut - 1]);
            if kept >= MIN_COMPACT_KEEP && kept_tokens + tokens > keep_budget {
                break;
            }
            kept += 1;
            kept_tokens += tokens;
            cut -= 1;
        }
        let original_cut = cut;
        while cut < self.messages.len() && self.messages[cut].role != "user" {
            cut += 1;
        }
        if cut >= self.messages.len() {
            let mut back = original_cut;
            while back > 0 && self.messages[back].role != "user" {
                back -= 1;
            }
            if back == 0 || self.messages[back].role != "user" {
                cut = 0;
            } else {
                cut = back;
            }
        }
        if cut == 0 || cut >= self.messages.len() {
            return Compaction::Skipped;
        }
        let old = self.messages[..cut].to_vec();
        let keep = self.messages[cut..].to_vec();
        self.apply_compaction(tui, old, keep, cut)
    }

    fn apply_compaction(
        &mut self,
        tui: &mut Tui,
        old: Vec<Message>,
        keep: Vec<Message>,
        summarized: usize,
    ) -> Compaction {
        let previous = self.messages.clone();
        let summary = match self.summarize_with_model(&old, tui) {
            SummaryOutcome::Summary(text) => text,
            SummaryOutcome::Cancelled => {
                tui.print_line("[compaction cancelled]");
                return Compaction::Cancelled;
            }
            SummaryOutcome::Failed => summarize_messages(&old),
        };
        self.messages = vec![Message::system(summary)];
        self.messages.extend(keep);
        if let Err(err) = self.session.rewrite(&self.messages) {
            self.messages = previous;
            tui.print_line(&format!("session save failed: {err}"));
            return Compaction::Skipped;
        }
        tui.print_line(&format!("[compacted {summarized} earlier messages]"));
        Compaction::Compacted
    }

    fn summarize_with_model(&mut self, messages: &[Message], tui: &mut Tui) -> SummaryOutcome {
        let provider = self.compact_provider();
        let model = provider.model().to_owned();
        let mut input = Vec::with_capacity(messages.len() + 1);
        input.push(Message::system(
            "You summarize earlier conversation for an ongoing coding session. Keep file paths, decisions, commands, errors and open tasks. Reply with a concise summary only.",
        ));
        input.extend(messages.iter().cloned());
        let request = Request {
            model: model.clone(),
            messages: input,
            tools: Vec::new(),
            max_tokens: self.config.max_tokens,
        };
        let (tx, rx) = mpsc::channel::<Result<StreamEvent, String>>();
        let request_clone = request.clone();
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let stream_cancel = cancel::CancelToken::flag(Arc::clone(&cancel_flag));
        let handle = thread::spawn(move || {
            let result = provider.stream(
                &request_clone,
                &mut |event| {
                    let _ = tx.send(Ok(event));
                },
                &stream_cancel,
            );
            if let Err(err) = result {
                let _ = tx.send(Err(err));
            }
        });
        tui.set_phase("compacting");
        let mut text = String::new();
        let mut cancelled = false;
        let mut failed = false;
        loop {
            tui.tick();
            if cancel::take_resized() {
                tui.resize();
            }
            if event::poll(Duration::from_millis(20)).unwrap_or(false) {
                match event::read() {
                    Ok(Event::Key(key))
                        if key.kind != KeyEventKind::Release && key.code == KeyCode::Esc =>
                    {
                        cancel_flag.store(true, Ordering::SeqCst);
                        cancelled = true;
                        break;
                    }
                    Ok(Event::Resize(_, _)) => tui.resize(),
                    _ => {}
                }
            }
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok(Ok(StreamEvent::Text(chunk))) => text.push_str(&chunk),
                Ok(Ok(StreamEvent::Usage { input, output })) => {
                    self.usage.add_for(&model, input, output, &self.config);
                    self.update_status(tui);
                    tui.refresh_footer();
                }
                Ok(Ok(_)) => {}
                Ok(Err(_)) => {
                    failed = true;
                    break;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        tui.clear_phase();
        if cancelled {
            return SummaryOutcome::Cancelled;
        }
        let _ = handle.join();
        let text = text.trim();
        if failed || text.is_empty() {
            return SummaryOutcome::Failed;
        }
        SummaryOutcome::Summary(format!(
            "Summary of earlier conversation: {}",
            truncate_chars(text, 6000)
        ))
    }

    fn system_prompt(&self) -> String {
        let mut prompt = format!(
            "You are the Agent extension inside the tking terminal, working in {}.\n\
             Use the available tools to inspect and change the workspace. Prefer read, glob and grep before editing.\n\
             shell: visible=true runs the command in the linked tking pane where the user sees it; background=true starts a long job; default captures output.\n\
             shell_input/shell_signal: drive an interactive command in the persistent shell (empty text polls output) and interrupt it.\n\
             task: delegate to a subagent with its own context; category=<name> applies a configured preset (provider/profile, max_steps, preloaded skills); background=true starts it in the background and returns a task id (poll with task_output, follow up with task_send, stop with task_cancel).\n\
             todo: keep a phase plan (phases: [{{name, items}}], each item {{text, status: pending|in_progress|done}}); use updates to change statuses without rewriting the list.\n\
             Keep replies concise and actionable.\n",
            self.root.display()
        );
        if self.plan_mode {
            prompt.push_str(
                "Plan mode is ON: only read-only tools are available. Inspect the workspace and reply with a concrete step-by-step plan; do not claim to have changed files.\n",
            );
        }
        let instructions = instructions::prompt_section(&instructions::load(&self.root));
        if !instructions.is_empty() {
            prompt.push('\n');
            prompt.push_str(&instructions);
        }
        let skills = skills::list();
        if !skills.is_empty() {
            prompt.push_str("\nAvailable skills (load one with the skill tool):\n");
            for skill in skills {
                prompt.push_str(&format!("- {}: {}\n", skill.name, skill.description));
            }
        }
        if !self.config.categories.is_empty() {
            prompt.push_str("\nAvailable task categories (task category=\"<name>\"):\n");
            let mut categories: Vec<(&String, &config::CategoryConfig)> =
                self.config.categories.iter().collect();
            categories.sort_by(|a, b| a.0.cmp(b.0));
            for (name, category) in categories {
                let description = category
                    .description
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                if description.is_empty() {
                    prompt.push_str(&format!("- {name}\n"));
                } else {
                    prompt.push_str(&format!("- {name}: {description}\n"));
                }
            }
        }
        let memory = memory::prompt_section(&self.root);
        if !memory.is_empty() {
            prompt.push_str(&memory);
        }
        prompt.push('\n');
        prompt.push_str(&format_context(
            &self.context,
            self.bridge.as_ref().and_then(|bridge| bridge.linked),
        ));
        prompt
    }
}

pub fn todo_badge(todos: &[TodoItem]) -> Option<String> {
    if todos.is_empty() {
        return None;
    }
    let done = todos.iter().filter(|item| item.is_done()).count();
    let mut label = format!("todo {done}/{}", todos.len());
    let current = todos
        .iter()
        .find(|item| item.status == TodoStatus::InProgress)
        .or_else(|| todos.iter().find(|item| !item.is_done()));
    if let Some(current) = current {
        let text = truncate_chars(current.text.trim(), 24);
        match current
            .phase
            .as_deref()
            .map(str::trim)
            .filter(|phase| !phase.is_empty())
        {
            Some(phase) => {
                label.push_str(&format!(": {} · {text}", truncate_chars(phase, 16)));
            }
            None => label.push_str(&format!(": {text}")),
        }
    }
    Some(label)
}

const PLAN_OPTIONS: [&str; 3] = ["Accept plan", "Edit plan", "Cancel"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlanChoice {
    Accept,
    Edit,
    Cancel,
}

fn apply_plan_choice(plan_mode: &mut bool, index: Option<usize>) -> PlanChoice {
    match index {
        Some(0) => {
            *plan_mode = false;
            PlanChoice::Accept
        }
        Some(1) => PlanChoice::Edit,
        _ => PlanChoice::Cancel,
    }
}

pub fn is_read_only(name: &str) -> bool {
    matches!(
        name,
        "read"
            | "glob"
            | "grep"
            | "skill"
            | "memory"
            | "todo"
            | "lsp_diagnostics"
            | "lsp_definition"
            | "lsp_references"
            | "lsp_hover"
            | "lsp_document_symbols"
            | "bash_output"
            | "task_output"
            | "ask_user"
            | "mcp_list_resources"
            | "mcp_read_resource"
            | "mcp_list_resource_templates"
            | "mcp_list_prompts"
            | "mcp_get_prompt"
            | "webfetch"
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

pub fn format_panes(value: &Value) -> String {
    let panes = value["panes"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    if panes.is_empty() {
        return "no panes".to_owned();
    }
    panes
        .iter()
        .map(|pane| {
            let marker = if pane["focused"].as_bool().unwrap_or(false) {
                "*"
            } else {
                " "
            };
            let id = pane["pane"].as_u64().unwrap_or(0);
            let tab = pane["tab"].as_u64().unwrap_or(0);
            let mut line = format!("{marker} {id}  tab {tab}");
            let title = pane["title"].as_str().unwrap_or_default().trim();
            if !title.is_empty() {
                line.push_str("  ");
                line.push_str(title);
            }
            let cwd = pane["cwd"].as_str().unwrap_or_default().trim();
            if !cwd.is_empty() {
                line.push_str("  ");
                line.push_str(cwd);
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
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

fn is_context_overflow(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    const NEEDLES: &[&str] = &[
        "context_length_exceeded",
        "maximum context length",
        "context length exceeded",
        "context window exceeded",
        "exceeds the context window",
        "exceeds context window",
        "exceed context limit",
        "exceeds context limit",
        "context limit exceeded",
        "prompt is too long",
        "input is too long",
        "reduce the length of the messages",
    ];
    NEEDLES.iter().any(|needle| lower.contains(needle))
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

fn estimate_stream_output(text: &str, calls: &[ToolCall]) -> u64 {
    let bytes = text.len()
        + calls
            .iter()
            .map(|call| call.name.len() + call.arguments.len())
            .sum::<usize>();
    estimate_bytes(bytes)
}

fn estimate_message(message: &Message) -> u64 {
    estimate_tokens(&message.content)
        + message
            .tool_calls
            .iter()
            .map(|call| estimate_tokens(&call.name) + estimate_tokens(&call.arguments))
            .sum::<u64>()
}

enum SummaryOutcome {
    Summary(String),
    Cancelled,
    Failed,
}

#[derive(Debug, PartialEq, Eq)]
enum Compaction {
    Compacted,
    Skipped,
    Cancelled,
}

pub fn should_notify(elapsed: Duration, bridge_notify: bool) -> bool {
    bridge_notify && elapsed >= NOTIFY_AFTER
}

/// Body of the completion notification for how the turn actually ended.
fn turn_notification(outcome: &Result<TurnOutcome, String>) -> String {
    match outcome {
        Ok(TurnOutcome::Finished) => "Turn finished".to_owned(),
        Ok(TurnOutcome::Cancelled) => "Turn cancelled".to_owned(),
        Ok(TurnOutcome::StepLimit(limit)) => format!("Paused after {limit} steps"),
        Err(err) => {
            let line = err.replace(['\r', '\n'], " ");
            let mut text: String = line.chars().take(NOTIFY_ERROR_CHARS).collect();
            if line.chars().count() > NOTIFY_ERROR_CHARS {
                text.push('…');
            }
            format!("Turn failed: {text}")
        }
    }
}

#[derive(Debug)]
struct TaskArgs {
    prompt: String,
    category: Option<String>,
    provider: Option<String>,
    profile: Option<String>,
    max_steps: Option<usize>,
    background: bool,
    isolate: bool,
    merge: bool,
}

fn task_args(args: &Value) -> Result<TaskArgs, String> {
    let prompt = args
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if prompt.trim().is_empty() {
        return Err("missing `prompt` argument".to_owned());
    }
    let category = match args.get("category") {
        None | Some(Value::Null) => None,
        Some(Value::String(name)) => {
            let name = name.trim();
            (!name.is_empty()).then(|| name.to_owned())
        }
        Some(_) => return Err("`category` must be a string".to_owned()),
    };
    let provider = match args.get("provider") {
        None | Some(Value::Null) => None,
        Some(Value::String(name)) => {
            let name = name.trim();
            (!name.is_empty()).then(|| name.to_owned())
        }
        Some(_) => return Err("`provider` must be a string".to_owned()),
    };
    let profile = match args.get("profile") {
        None | Some(Value::Null) => None,
        Some(Value::String(name)) => {
            let name = name.trim();
            (!name.is_empty()).then(|| name.to_owned())
        }
        Some(_) => return Err("`profile` must be a string".to_owned()),
    };
    if provider.is_some() && profile.is_some() {
        return Err("`profile` cannot be combined with `provider`".to_owned());
    }
    let max_steps = match args.get("max_steps") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_u64()
                .filter(|steps| *steps > 0)
                .ok_or_else(|| "`max_steps` must be a positive integer".to_owned())?
                .min(subagent::MAX_STEPS as u64) as usize,
        ),
    };
    let background = match args.get("background") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => return Err("`background` must be a boolean".to_owned()),
    };
    let isolate = match args.get("isolate") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => return Err("`isolate` must be a boolean".to_owned()),
    };
    let merge = match args.get("merge") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => return Err("`merge` must be a boolean".to_owned()),
    };
    if merge && !isolate {
        return Err("`merge` requires `isolate: true`".to_owned());
    }
    Ok(TaskArgs {
        prompt,
        category,
        provider,
        profile,
        max_steps,
        background,
        isolate,
        merge,
    })
}

const HOOK_OUTPUT_LIMIT: usize = 2_000;
const HOOK_FEED_LINE_LIMIT: usize = 160;

struct HookRun {
    exit_code: Option<i32>,
    output: String,
    error: Option<String>,
}

fn hook_payload(event: &str, call: &ToolCall, outcome: Option<&ToolOutcome>) -> String {
    let arguments: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
    let mut payload = json!({
        "hook": event,
        "tool": call.name,
        "arguments": arguments,
    });
    if let Some(outcome) = outcome {
        payload["result"] = json!({
            "ok": !outcome.is_error,
            "is_error": outcome.is_error,
            "output": truncate_chars(&outcome.content, HOOK_OUTPUT_LIMIT),
        });
    }
    serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_owned())
}

fn run_hook(
    root: &Path,
    hook: &HookConfig,
    event: &str,
    call: &ToolCall,
    outcome: Option<&ToolOutcome>,
) -> HookRun {
    use std::os::windows::process::CommandExt;
    let payload = hook_payload(event, call, outcome);
    let mut command = Command::new("cmd");
    command
        .arg("/S")
        .arg("/C")
        .raw_arg(format!("\"chcp 65001>nul & {}\"", hook.command))
        .current_dir(root)
        .creation_flags(0x0800_0000)
        .env("TKING_AGENT_HOOK_EVENT", event)
        .env("TKING_AGENT_TOOL", &call.name)
        .env("TKING_AGENT_TOOL_ARGS", &call.arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(outcome) = outcome {
        command.env(
            "TKING_AGENT_TOOL_OK",
            if outcome.is_error { "false" } else { "true" },
        );
        command.env(
            "TKING_AGENT_TOOL_OUTPUT",
            truncate_chars(&outcome.content.replace('\0', " "), HOOK_OUTPUT_LIMIT),
        );
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) => {
            return HookRun {
                exit_code: None,
                output: String::new(),
                error: Some(format!("cannot start hook: {err}")),
            };
        }
    };
    if let Some(mut stdin) = child.stdin.take() {
        thread::spawn(move || {
            use std::io::Write;
            let _ = stdin.write_all(payload.as_bytes());
            let _ = stdin.flush();
        });
    }
    let (tx, rx) = mpsc::channel::<(u8, Vec<u8>)>();
    if let Some(mut pipe) = child.stdout.take() {
        let tx = tx.clone();
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            let _ = tx.send((0, bytes));
        });
    }
    if let Some(mut pipe) = child.stderr.take() {
        let tx = tx.clone();
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            let _ = tx.send((1, bytes));
        });
    }
    drop(tx);
    let timeout_ms = hook.timeout_ms.max(1);
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let mut timed_out = false;
    let mut wait_error = None;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(err) => {
                wait_error = Some(format!("cannot wait for hook: {err}"));
                break None;
            }
        }
        if Instant::now() >= deadline {
            timed_out = true;
            break None;
        }
        thread::sleep(Duration::from_millis(10));
    };
    if timed_out || wait_error.is_some() {
        tools::kill_tree(&mut child);
    }
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let drain_deadline = deadline.max(Instant::now() + Duration::from_millis(200));
    let mut received = 0;
    while received < 2 {
        let remaining = drain_deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match rx.recv_timeout(remaining) {
            Ok((0, bytes)) => {
                stdout = bytes;
                received += 1;
            }
            Ok((_, bytes)) => {
                stderr = bytes;
                received += 1;
            }
            Err(_) => break,
        }
    }
    let mut output = tools::decode_output(&stdout);
    let stderr = tools::decode_output(&stderr);
    if !stderr.trim().is_empty() {
        if !output.trim().is_empty() {
            output.push('\n');
        }
        output.push_str(&stderr);
    }
    let output = truncate_chars(output.trim(), HOOK_OUTPUT_LIMIT);
    HookRun {
        exit_code: status.and_then(|status| status.code()),
        output,
        error: wait_error.or_else(|| timed_out.then(|| format!("timed out after {timeout_ms} ms"))),
    }
}

fn hook_preview(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    truncate_chars(line, HOOK_FEED_LINE_LIMIT)
}

fn hook_detail(output: &str) -> String {
    if output.trim().is_empty() {
        String::new()
    } else {
        format!(" · {}", hook_preview(output))
    }
}

fn render_outcome(tui: &mut Tui, call: &ToolCall, outcome: &ToolOutcome, elapsed: Duration) {
    let color = if outcome.is_error {
        tui.theme.error
    } else {
        tui.theme.dim
    };
    let (icon, header, preview) = render::tool_result_lines(&call.name, outcome, elapsed);
    tui.print_styled(&format!("  {icon} {header}"), color);
    let diff = if outcome.is_error {
        Vec::new()
    } else {
        render::diff_preview(&call.name, &call.arguments, &tui.theme)
    };
    if !diff.is_empty() {
        for line in diff {
            tui.print_styled(&format!("    {line}"), None);
        }
    } else if !preview.is_empty() {
        let indented = preview
            .iter()
            .map(|line| format!("    {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        tui.print_styled(&indented, color);
    }
}

pub fn normalize_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Character ranges of case-insensitive matches of `query` in `text`.
pub fn find_ci_matches(text: &str, query: &str) -> Vec<(usize, usize)> {
    let needle: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    if needle.is_empty() {
        return Vec::new();
    }
    let mut haystack = Vec::new();
    let mut map = Vec::new();
    for (index, ch) in text.chars().enumerate() {
        for lower in ch.to_lowercase() {
            haystack.push(lower);
            map.push(index);
        }
    }
    let mut matches = Vec::new();
    let mut offset = 0usize;
    while offset + needle.len() <= haystack.len() {
        if haystack[offset..offset + needle.len()] == needle[..] {
            let start = map[offset];
            let end = map[offset + needle.len() - 1] + 1;
            matches.push((start, end));
            offset += needle.len();
        } else {
            offset += 1;
        }
    }
    matches
}

pub fn truncate_chars(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(limit).collect();
    out.push('…');
    out
}

fn session_picker_items(list: &[SessionInfo]) -> Vec<PickerItem> {
    list.iter()
        .map(|info| {
            let label = session_option(info, 60);
            PickerItem {
                filter: label.clone(),
                label,
            }
        })
        .collect()
}

/// Sessions in display order: pinned first, then most recently updated.
pub fn display_sessions(root: &Path) -> Vec<SessionInfo> {
    let mut list = Session::list(root);
    list.sort_by_key(|info| std::cmp::Reverse(info.pinned));
    list
}

fn session_option(info: &SessionInfo, title_chars: usize) -> String {
    let pin = if info.pinned { "★ " } else { "" };
    let title = info.display_title();
    let explicit = info
        .title
        .as_deref()
        .map(str::trim)
        .is_some_and(|title| !title.is_empty());
    let preview = info.preview.trim();
    let extra = if explicit && !preview.is_empty() && preview != title {
        format!(" · {}", truncate_chars(preview, 40))
    } else {
        String::new()
    };
    format!(
        "{pin}{} · {} · {} messages · {}{extra}",
        info.id,
        session::format_time(info.updated),
        info.messages,
        truncate_chars(title, title_chars)
    )
}

pub fn welcome(agent: &Agent) -> String {
    let pane = match &agent.bridge {
        Some(bridge) => format!(
            "{} (bridge on)",
            bridge
                .linked
                .map(|pane| pane.to_string())
                .unwrap_or_else(|| "focused".to_owned())
        ),
        None => "off (standalone)".to_owned(),
    };
    format!(
        "Agent {} · {}/{}\nroot: {}\npane: {}\nmode: {}\nEnter send · Shift+Enter newline · Esc cancel · Ctrl+C quit · /help commands",
        env!("CARGO_PKG_VERSION"),
        agent.provider_name,
        agent.provider.model(),
        agent.root.display(),
        pane,
        if agent.plan_mode { "plan" } else { "exec" },
    )
}

pub fn input_action_name(action: &InputAction) -> &'static str {
    match action {
        InputAction::None => "none",
        InputAction::Submit(_) => "submit",
        InputAction::ConfirmPaste { .. } => "confirm_paste",
        InputAction::Cancel => "cancel",
        InputAction::Exit => "exit",
        InputAction::Browse { .. } => "browse",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Mutex;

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
    fn resume_exact_id_loads_and_missing_query_leaves_the_session() {
        let root = std::env::temp_dir().join(format!("tking-agent-resume-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(config::sessions_dir(&root));
        std::fs::create_dir_all(&root).unwrap();
        let first = Session::new(&root).unwrap();
        first.append(&Message::user("alpha session")).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let second = Session::new(&root).unwrap();
        second.append(&Message::user("beta session")).unwrap();
        let mut config = Config::default();
        config.providers.push(config::ProviderConfig {
            name: "local".to_owned(),
            kind: config::ProviderKind::Openai,
            base_url: "http://127.0.0.1:1".to_owned(),
            model: "local-model".to_owned(),
            context_window: None,
        });
        config.default_provider = "local".to_owned();
        let config_path = root.join("config.json");
        let provider = provider::create(&config, "local").unwrap();
        let session = Session::open(&root, first.id()).unwrap();
        let messages = session.load().unwrap();
        let mut agent = Agent {
            config: config.clone(),
            config_path: config_path.clone(),
            config_stamp: config::stamp(&config_path),
            provider_name: "local".to_owned(),
            provider,
            root: root.clone(),
            session,
            messages,
            bridge: None,
            permissions: PermissionEngine::new(config),
            mcp: McpManager::new(Vec::new()),
            lsp: LspManager::new(Vec::new()),
            todos: Vec::new(),
            background: BackgroundTasks::default(),
            shell: PersistentShell::new(root.clone()),
            usage: Usage::default(),
            plan_mode: false,
            context: Value::Null,
            selection: None,
            quit_requested: false,
            session_allow: HashSet::new(),
        };
        let mut tui = Tui::new();
        assert!(agent.handle_slash(&format!("/resume {}", second.id()), &mut tui));
        assert_eq!(agent.session.id(), second.id());
        assert_eq!(agent.messages, vec![Message::user("beta session")]);

        assert!(agent.handle_slash("/resume no-such-query", &mut tui));
        assert_eq!(agent.session.id(), second.id());
        assert_eq!(agent.messages, vec![Message::user("beta session")]);
        let _ = std::fs::remove_dir_all(config::sessions_dir(&root));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rename_pin_and_delete_slash_commands_manage_session_metadata() {
        let root = std::env::temp_dir().join(format!("tking-agent-meta-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(config::sessions_dir(&root));
        std::fs::create_dir_all(&root).unwrap();
        let first = Session::new(&root).unwrap();
        first.append(&Message::user("alpha session")).unwrap();
        let first_before = std::fs::read(first.path()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let second = Session::new(&root).unwrap();
        second.append(&Message::user("beta session")).unwrap();
        let mut config = Config::default();
        config.providers.push(config::ProviderConfig {
            name: "local".to_owned(),
            kind: config::ProviderKind::Openai,
            base_url: "http://127.0.0.1:1".to_owned(),
            model: "local-model".to_owned(),
            context_window: None,
        });
        config.default_provider = "local".to_owned();
        let config_path = root.join("config.json");
        let provider = provider::create(&config, "local").unwrap();
        let session = Session::open(&root, first.id()).unwrap();
        let messages = session.load().unwrap();
        let mut agent = Agent {
            config: config.clone(),
            config_path: config_path.clone(),
            config_stamp: config::stamp(&config_path),
            provider_name: "local".to_owned(),
            provider,
            root: root.clone(),
            session,
            messages,
            bridge: None,
            permissions: PermissionEngine::new(config),
            mcp: McpManager::new(Vec::new()),
            lsp: LspManager::new(Vec::new()),
            todos: Vec::new(),
            background: BackgroundTasks::default(),
            shell: PersistentShell::new(root.clone()),
            usage: Usage::default(),
            plan_mode: false,
            context: Value::Null,
            selection: None,
            quit_requested: false,
            session_allow: HashSet::new(),
        };
        let mut tui = Tui::new();

        assert!(agent.handle_slash("/rename Auth cleanup", &mut tui));
        assert_eq!(
            Session::meta(&root, first.id()).title.as_deref(),
            Some("Auth cleanup")
        );
        assert_eq!(std::fs::read(first.path()).unwrap(), first_before);
        assert!(
            tui.sessions
                .iter()
                .any(|(id, detail)| id == first.id() && detail.contains("Auth cleanup"))
        );

        assert!(agent.handle_slash("/rename", &mut tui));
        assert_eq!(
            Session::meta(&root, first.id()).title.as_deref(),
            Some("Auth cleanup")
        );

        assert!(agent.handle_slash("/pin", &mut tui));
        assert!(Session::meta(&root, first.id()).pinned);
        assert_eq!(tui.sessions[0].0, first.id());
        assert!(tui.sessions[0].1.starts_with("★ "));
        assert!(agent.handle_slash("/pin", &mut tui));
        assert!(!Session::meta(&root, first.id()).pinned);
        assert!(agent.handle_slash(&format!("/pin {}", second.id()), &mut tui));
        assert!(Session::meta(&root, second.id()).pinned);
        assert_eq!(tui.sessions[0].0, second.id());
        assert!(agent.handle_slash("/pin missing", &mut tui));
        assert!(
            !config::sessions_dir(&root)
                .join("missing.meta.json")
                .exists()
        );

        assert!(agent.handle_slash(&format!("/delete {}", second.id()), &mut tui));
        assert!(Session::exists(&root, second.id()));
        assert!(agent.handle_slash(&format!("/delete {} --yes", second.id()), &mut tui));
        assert!(!Session::exists(&root, second.id()));
        assert_eq!(agent.session.id(), first.id());
        assert!(agent.handle_slash("/delete missing --yes", &mut tui));
        assert_eq!(agent.session.id(), first.id());

        assert!(agent.handle_slash(&format!("/delete {} --yes", first.id()), &mut tui));
        assert!(!Session::exists(&root, first.id()));
        assert_ne!(agent.session.id(), first.id());
        assert!(agent.messages.is_empty());
        let _ = std::fs::remove_dir_all(config::sessions_dir(&root));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn session_picker_items_filter_by_id_title_and_preview() {
        let root = std::env::temp_dir().join(format!("tking-agent-picker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(config::sessions_dir(&root));
        std::fs::create_dir_all(&root).unwrap();
        let first = Session::new(&root).unwrap();
        first.append(&Message::user("alpha session")).unwrap();
        Session::rename(&root, first.id(), "Auth cleanup").unwrap();
        Session::set_pinned(&root, first.id(), true).unwrap();
        let second = Session::new(&root).unwrap();
        second.append(&Message::user("beta session")).unwrap();

        let list = display_sessions(&root);
        assert_eq!(list[0].id, first.id());
        let items = session_picker_items(&list);
        assert_eq!(items.len(), 2);
        assert!(items[0].label.starts_with("★ "), "{}", items[0].label);
        assert!(items[0].label.contains("Auth cleanup"));
        assert!(
            items[0].label.contains("alpha session"),
            "renamed sessions still show their preview: {}",
            items[0].label
        );
        assert!(items[0].filter.contains("Auth cleanup"));
        assert_eq!(tui::filter_picker(&items, "BETA"), vec![1]);
        assert_eq!(tui::filter_picker(&items, "auth"), vec![0]);
        assert_eq!(tui::filter_picker(&items, "alpha"), vec![0]);
        assert_eq!(tui::filter_picker(&items, second.id()), vec![1]);
        assert!(tui::filter_picker(&items, "no such session").is_empty());
        let _ = std::fs::remove_dir_all(config::sessions_dir(&root));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn fork_command_branches_current_or_named_session() {
        let root = std::env::temp_dir().join(format!("tking-agent-fork-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(config::sessions_dir(&root));
        std::fs::create_dir_all(&root).unwrap();
        let source = Session::new(&root).unwrap();
        source.append(&Message::user("alpha session")).unwrap();
        source.append(&Message::assistant("alpha reply")).unwrap();
        let source_before = std::fs::read(source.path()).unwrap();
        let other = Session::new(&root).unwrap();
        other.append(&Message::user("other session")).unwrap();
        let mut config = Config::default();
        config.providers.push(config::ProviderConfig {
            name: "local".to_owned(),
            kind: config::ProviderKind::Openai,
            base_url: "http://127.0.0.1:1".to_owned(),
            model: "local-model".to_owned(),
            context_window: None,
        });
        config.default_provider = "local".to_owned();
        let config_path = root.join("config.json");
        let provider = provider::create(&config, "local").unwrap();
        let session = Session::open(&root, source.id()).unwrap();
        let messages = session.load().unwrap();
        let mut agent = Agent {
            config: config.clone(),
            config_path: config_path.clone(),
            config_stamp: config::stamp(&config_path),
            provider_name: "local".to_owned(),
            provider,
            root: root.clone(),
            session,
            messages,
            bridge: None,
            permissions: PermissionEngine::new(config),
            mcp: McpManager::new(Vec::new()),
            lsp: LspManager::new(Vec::new()),
            todos: Vec::new(),
            background: BackgroundTasks::default(),
            shell: PersistentShell::new(root.clone()),
            usage: Usage::default(),
            plan_mode: false,
            context: Value::Null,
            selection: None,
            quit_requested: false,
            session_allow: HashSet::new(),
        };
        let mut tui = Tui::new();

        assert!(agent.handle_slash("/fork", &mut tui));
        let fork_id = agent.session.id().to_owned();
        assert_ne!(fork_id, source.id());
        assert_eq!(
            agent.messages,
            vec![
                Message::user("alpha session"),
                Message::assistant("alpha reply")
            ]
        );
        assert_eq!(std::fs::read(source.path()).unwrap(), source_before);
        assert_eq!(
            Session::open(&root, &fork_id).unwrap().load().unwrap(),
            agent.messages
        );

        assert!(agent.handle_slash(&format!("/fork {}", other.id()), &mut tui));
        assert_ne!(agent.session.id(), fork_id);
        assert_eq!(agent.messages, vec![Message::user("other session")]);

        let current = agent.session.id().to_owned();
        assert!(agent.handle_slash("/fork missing", &mut tui));
        assert_eq!(agent.session.id(), current);
        assert_eq!(agent.messages, vec![Message::user("other session")]);
        assert!(agent.handle_slash("/fork ../outside", &mut tui));
        assert_eq!(agent.session.id(), current);

        assert!(agent.handle_slash("/clear", &mut tui));
        let cleared = agent.session.id().to_owned();
        assert!(agent.handle_slash("/fork", &mut tui));
        assert_ne!(agent.session.id(), cleared);
        assert!(agent.messages.is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    fn test_agent(root: &Path, bridge: Option<Bridge>) -> Agent {
        let mut config = Config::default();
        config.providers.push(config::ProviderConfig {
            name: "local".to_owned(),
            kind: config::ProviderKind::Openai,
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
            config_stamp: config::stamp(&config_path),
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
            session_allow: HashSet::new(),
        }
    }

    fn mcp_fixture_config() -> config::McpServerConfig {
        let script = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("mcp_server.ps1");
        config::McpServerConfig {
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

    fn lsp_fixture_config() -> config::LspServerConfig {
        let script = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("lsp_server.ps1");
        config::LspServerConfig {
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
    fn hot_reload_refreshes_mcp_tools_and_resource_tools_are_dispatched() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-mcp-reload-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut agent = test_agent(&root, None);
        assert!(agent.mcp.list_tools().is_empty());
        let mut reloaded = Config {
            providers: agent.config.providers.clone(),
            default_provider: "local".to_owned(),
            ..Config::default()
        };
        reloaded.mcp_servers.push(mcp_fixture_config());
        std::fs::write(
            root.join("config.json"),
            serde_json::to_string(&reloaded).unwrap(),
        )
        .unwrap();
        let mut tui = Tui::new();
        assert!(agent.reload_if_changed(&mut tui));
        let names: Vec<String> = agent
            .mcp
            .list_tools()
            .into_iter()
            .map(|tool| tool.name)
            .collect();
        assert!(
            names.contains(&"mcp__fixture__echo".to_owned()),
            "{names:?}"
        );

        let listed = agent.execute_call(
            &ToolCall {
                id: "1".to_owned(),
                name: "mcp_list_resources".to_owned(),
                arguments: r#"{"server":"fixture"}"#.to_owned(),
            },
            &mut tui,
        );
        assert!(!listed.is_error, "{}", listed.content);
        assert!(
            listed.content.contains("fixture://note"),
            "{}",
            listed.content
        );

        let read = agent.execute_call(
            &ToolCall {
                id: "2".to_owned(),
                name: "mcp_read_resource".to_owned(),
                arguments: r#"{"server":"fixture","uri":"fixture://note"}"#.to_owned(),
            },
            &mut tui,
        );
        assert!(!read.is_error, "{}", read.content);
        assert_eq!(read.content, "hello from fixture");

        let templates = agent.execute_call(
            &ToolCall {
                id: "4".to_owned(),
                name: "mcp_list_resource_templates".to_owned(),
                arguments: r#"{"server":"fixture"}"#.to_owned(),
            },
            &mut tui,
        );
        assert!(!templates.is_error, "{}", templates.content);
        assert!(
            templates.content.contains("fixture://item/{id}"),
            "{}",
            templates.content
        );

        let prompts = agent.execute_call(
            &ToolCall {
                id: "5".to_owned(),
                name: "mcp_list_prompts".to_owned(),
                arguments: r#"{"server":"fixture"}"#.to_owned(),
            },
            &mut tui,
        );
        assert!(!prompts.is_error, "{}", prompts.content);
        assert!(
            prompts.content.contains("greet — Greeting prompt"),
            "{}",
            prompts.content
        );

        let prompt = agent.execute_call(
            &ToolCall {
                id: "6".to_owned(),
                name: "mcp_get_prompt".to_owned(),
                arguments: r#"{"server":"fixture","name":"greet","arguments":{"who":"tking"}}"#
                    .to_owned(),
            },
            &mut tui,
        );
        assert!(!prompt.is_error, "{}", prompt.content);
        assert_eq!(prompt.content, "user: Hello, tking!");

        let missing_name = agent.execute_call(
            &ToolCall {
                id: "7".to_owned(),
                name: "mcp_get_prompt".to_owned(),
                arguments: r#"{"server":"fixture"}"#.to_owned(),
            },
            &mut tui,
        );
        assert!(missing_name.is_error);
        assert!(
            missing_name.content.contains("missing `name` argument"),
            "{}",
            missing_name.content
        );

        let missing = agent.execute_call(
            &ToolCall {
                id: "8".to_owned(),
                name: "mcp_read_resource".to_owned(),
                arguments: r#"{"server":"fixture"}"#.to_owned(),
            },
            &mut tui,
        );
        assert!(missing.is_error);
        assert!(
            missing.content.contains("missing `uri` argument"),
            "{}",
            missing.content
        );

        agent.mcp.stop_all();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn lsp_symbol_tools_are_dispatched_and_validate_positions() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-lsp-tools-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("main.rs"), "fn main() {}\nfn other() {}\n").unwrap();
        let mut agent = test_agent(&root, None);
        agent.config.lsp_servers.push(lsp_fixture_config());
        agent.lsp = LspManager::new(agent.config.lsp_servers.clone());
        let mut tui = Tui::new();

        let definition = agent.execute_call(
            &ToolCall {
                id: "1".to_owned(),
                name: "lsp_definition".to_owned(),
                arguments: r#"{"path":"main.rs","line":1,"character":5}"#.to_owned(),
            },
            &mut tui,
        );
        assert!(!definition.is_error, "{}", definition.content);
        assert_eq!(definition.content, "main.rs:1:5: fn main() {}");

        let references = agent.execute_call(
            &ToolCall {
                id: "2".to_owned(),
                name: "lsp_references".to_owned(),
                arguments: r#"{"path":"main.rs","line":1,"character":5}"#.to_owned(),
            },
            &mut tui,
        );
        assert!(!references.is_error, "{}", references.content);
        assert_eq!(
            references.content,
            "main.rs:1:1: fn main() {}\nmain.rs:2:1: fn other() {}"
        );

        let hover = agent.execute_call(
            &ToolCall {
                id: "3".to_owned(),
                name: "lsp_hover".to_owned(),
                arguments: r#"{"path":"main.rs","line":1,"character":5}"#.to_owned(),
            },
            &mut tui,
        );
        assert!(!hover.is_error, "{}", hover.content);
        assert_eq!(hover.content, "fn main() -> ()");

        let missing = agent.execute_call(
            &ToolCall {
                id: "4".to_owned(),
                name: "lsp_definition".to_owned(),
                arguments: r#"{"path":"main.rs","character":5}"#.to_owned(),
            },
            &mut tui,
        );
        assert!(missing.is_error);
        assert!(
            missing.content.contains("missing `line` argument"),
            "{}",
            missing.content
        );

        let zero = agent.execute_call(
            &ToolCall {
                id: "5".to_owned(),
                name: "lsp_hover".to_owned(),
                arguments: r#"{"path":"main.rs","line":0,"character":5}"#.to_owned(),
            },
            &mut tui,
        );
        assert!(zero.is_error);
        assert!(zero.content.contains("1-based"), "{}", zero.content);

        let symbols = agent.execute_call(
            &ToolCall {
                id: "6".to_owned(),
                name: "lsp_document_symbols".to_owned(),
                arguments: r#"{"path":"main.rs"}"#.to_owned(),
            },
            &mut tui,
        );
        assert!(!symbols.is_error, "{}", symbols.content);
        assert!(
            symbols.content.contains("main.rs:1:4: function main"),
            "{}",
            symbols.content
        );

        let renamed = agent.execute_call(
            &ToolCall {
                id: "7".to_owned(),
                name: "lsp_rename".to_owned(),
                arguments: r#"{"path":"main.rs","line":1,"character":4,"new_name":"run"}"#
                    .to_owned(),
            },
            &mut tui,
        );
        assert!(!renamed.is_error, "{}", renamed.content);
        assert_eq!(
            renamed.content,
            "renamed to `run`: 2 edits in 1 file(s)\nmain.rs: 2 edits"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("main.rs")).unwrap(),
            "fn run() {}\nfn run() {}\n"
        );

        let missing_name = agent.execute_call(
            &ToolCall {
                id: "8".to_owned(),
                name: "lsp_rename".to_owned(),
                arguments: r#"{"path":"main.rs","line":1,"character":4}"#.to_owned(),
            },
            &mut tui,
        );
        assert!(missing_name.is_error);
        assert!(
            missing_name.content.contains("missing `new_name` argument"),
            "{}",
            missing_name.content
        );

        agent.lsp.stop_all();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn format_panes_lists_focused_and_other_panes() {
        let value = json!({
            "focused": 3,
            "panes": [
                {"pane": 3, "tab": 0, "focused": true, "title": "pwsh", "cwd": "C:\\Work"},
                {"pane": 4, "tab": 1, "focused": false, "title": null, "cwd": null}
            ]
        });
        assert_eq!(
            format_panes(&value),
            "* 3  tab 0  pwsh  C:\\Work\n  4  tab 1"
        );
        assert_eq!(format_panes(&json!({"panes": []})), "no panes");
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
                "workspace.open" => json!({"pane": 9}),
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

    #[test]
    fn open_command_resolves_paths_relative_to_root() {
        let root = workspace_root("workspace-open");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut agent = test_agent(&root, Some(recording_bridge(calls.clone())));
        let mut tui = Tui::new();
        let src = root.join("src").to_string_lossy().into_owned();
        let folder = root.join("my folder").to_string_lossy().into_owned();

        assert!(agent.handle_slash("/open src", &mut tui));
        assert_eq!(
            calls.lock().unwrap()[0],
            ("workspace.open".to_owned(), json!({"cwd": src}))
        );

        assert!(agent.handle_slash("/open src/main.rs", &mut tui));
        assert_eq!(
            calls.lock().unwrap()[1],
            ("workspace.open".to_owned(), json!({"cwd": src}))
        );

        assert!(agent.handle_slash("/open \"my folder\"", &mut tui));
        assert_eq!(
            calls.lock().unwrap()[2],
            ("workspace.open".to_owned(), json!({"cwd": folder}))
        );

        assert!(agent.handle_slash(&format!("/open {folder}"), &mut tui));
        assert_eq!(
            calls.lock().unwrap()[3],
            ("workspace.open".to_owned(), json!({"cwd": folder}))
        );

        let count = calls.lock().unwrap().len();
        assert!(agent.handle_slash("/open missing", &mut tui));
        assert!(agent.handle_slash("/open", &mut tui));
        assert_eq!(calls.lock().unwrap().len(), count);

        assert_eq!(
            agent.open_in_tking(Some("src/main.rs")).unwrap(),
            format!(
                "opened pane 9 at {src} for {}",
                root.join("src/main.rs").display()
            )
        );
        assert_eq!(
            agent.open_in_tking(Some("src")).unwrap(),
            format!("opened pane 9 at {src}")
        );
        let _ = std::fs::remove_dir_all(config::sessions_dir(&root));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn panes_and_focus_commands_call_the_bridge() {
        let root = workspace_root("workspace-panes");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut agent = test_agent(&root, Some(recording_bridge(calls.clone())));
        let mut tui = Tui::new();

        assert!(agent.handle_slash("/panes", &mut tui));
        assert_eq!(
            calls.lock().unwrap()[0],
            ("workspace.list".to_owned(), json!({}))
        );
        assert_eq!(
            agent.list_tking_panes().unwrap(),
            "* 3  tab 0  pwsh  C:\\Work\n  4  tab 0  C:\\Other"
        );
        assert_eq!(
            calls.lock().unwrap()[1],
            ("workspace.list".to_owned(), json!({}))
        );

        assert!(agent.handle_slash("/focus 4", &mut tui));
        assert_eq!(
            calls.lock().unwrap()[2],
            ("workspace.focus".to_owned(), json!({"pane": 4}))
        );

        let count = calls.lock().unwrap().len();
        assert!(agent.handle_slash("/focus nope", &mut tui));
        assert!(agent.handle_slash("/focus", &mut tui));
        assert_eq!(calls.lock().unwrap().len(), count);

        assert_eq!(agent.focus_tking_pane(Some("4")).unwrap(), "focused pane 4");
        let _ = std::fs::remove_dir_all(config::sessions_dir(&root));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn type_command_types_into_the_linked_pane() {
        let root = workspace_root("workspace-type");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut agent = test_agent(&root, Some(recording_bridge(calls.clone())));
        let mut tui = Tui::new();

        assert!(agent.handle_slash("/type echo hello world", &mut tui));
        assert_eq!(
            calls.lock().unwrap()[0],
            (
                "pane.type".to_owned(),
                json!({"text": "echo hello world", "pane": 3})
            )
        );
        assert_eq!(
            agent.type_in_tking_pane(Some("hi")).unwrap(),
            "typed into pane 3"
        );
        assert_eq!(
            agent.type_in_tking_pane(None).unwrap_err(),
            "usage: /type <text>"
        );
        let _ = std::fs::remove_dir_all(config::sessions_dir(&root));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn tking_commands_report_a_missing_bridge() {
        let root = workspace_root("nobridge");
        let mut agent = test_agent(&root, None);
        let mut tui = Tui::new();
        assert!(agent.handle_slash("/panes", &mut tui));
        assert!(
            agent
                .list_tking_panes()
                .unwrap_err()
                .contains("no tking bridge")
        );
        assert!(
            agent
                .open_in_tking(Some("src"))
                .unwrap_err()
                .contains("no tking bridge")
        );
        assert!(
            agent
                .open_in_tking(Some("missing"))
                .unwrap_err()
                .contains("no such path")
        );
        assert_eq!(
            agent.open_in_tking(None).unwrap_err(),
            "usage: /open <path>"
        );
        assert!(
            agent
                .focus_tking_pane(Some("3"))
                .unwrap_err()
                .contains("no tking bridge")
        );
        assert_eq!(
            agent.focus_tking_pane(Some("abc")).unwrap_err(),
            "invalid pane id `abc`"
        );
        assert_eq!(
            agent.focus_tking_pane(None).unwrap_err(),
            "usage: /focus <pane id>"
        );
        assert!(
            agent
                .type_in_tking_pane(Some("x"))
                .unwrap_err()
                .contains("no tking bridge")
        );
        assert_eq!(
            agent.type_in_tking_pane(None).unwrap_err(),
            "usage: /type <text>"
        );
        let _ = std::fs::remove_dir_all(config::sessions_dir(&root));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn plan_choice_accepts_edits_and_cancels() {
        assert_eq!(PLAN_OPTIONS, ["Accept plan", "Edit plan", "Cancel"]);
        let mut plan_mode = true;
        assert_eq!(
            apply_plan_choice(&mut plan_mode, Some(0)),
            PlanChoice::Accept
        );
        assert!(!plan_mode);

        let mut plan_mode = true;
        assert_eq!(apply_plan_choice(&mut plan_mode, Some(1)), PlanChoice::Edit);
        assert!(plan_mode);

        let mut plan_mode = true;
        assert_eq!(
            apply_plan_choice(&mut plan_mode, Some(2)),
            PlanChoice::Cancel
        );
        assert!(plan_mode);

        let mut plan_mode = true;
        assert_eq!(apply_plan_choice(&mut plan_mode, None), PlanChoice::Cancel);
        assert!(plan_mode);
    }

    #[test]
    fn read_only_tools_are_identified() {
        assert!(is_read_only("read"));
        assert!(is_read_only("glob"));
        assert!(is_read_only("ask_user"));
        assert!(is_read_only("webfetch"));
        assert!(is_read_only("mcp_list_resources"));
        assert!(is_read_only("mcp_read_resource"));
        assert!(is_read_only("lsp_diagnostics"));
        assert!(is_read_only("lsp_definition"));
        assert!(is_read_only("lsp_references"));
        assert!(is_read_only("lsp_hover"));
        assert!(is_read_only("lsp_document_symbols"));
        assert!(is_read_only("mcp_list_resource_templates"));
        assert!(is_read_only("mcp_list_prompts"));
        assert!(is_read_only("mcp_get_prompt"));
        assert!(!is_read_only("write"));
        assert!(!is_read_only("shell"));
        assert!(!is_read_only("lsp_rename"));
        assert!(!is_read_only("mcp__x__y"));
    }

    #[test]
    fn notify_only_after_a_long_turn_with_permission() {
        assert!(should_notify(Duration::from_secs(16), true));
        assert!(!should_notify(Duration::from_secs(16), false));
        assert!(!should_notify(Duration::from_secs(5), true));
    }

    #[test]
    fn turn_notification_reports_the_actual_outcome() {
        assert_eq!(
            turn_notification(&Ok(TurnOutcome::Finished)),
            "Turn finished"
        );
        assert_eq!(
            turn_notification(&Ok(TurnOutcome::Cancelled)),
            "Turn cancelled"
        );
        assert_eq!(
            turn_notification(&Ok(TurnOutcome::StepLimit(24))),
            "Paused after 24 steps"
        );
        assert_eq!(
            turn_notification(&Err("HTTP 500:\nupstream busy".to_owned())),
            "Turn failed: HTTP 500: upstream busy"
        );
        let long = turn_notification(&Err("x".repeat(500)));
        assert!(long.ends_with('…'), "{long}");
        assert_eq!(
            long.chars().count(),
            "Turn failed: ".len() + NOTIFY_ERROR_CHARS + 1
        );
    }

    #[test]
    fn notify_turn_finished_sends_the_outcome_body_through_the_bridge() {
        let root = workspace_root("notify-outcome");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut bridge = recording_bridge(calls.clone());
        bridge.permissions.push("notify".to_owned());
        let mut agent = test_agent(&root, Some(bridge));
        agent.notify_turn_finished(Duration::from_secs(16), "Paused after 3 steps");
        assert_eq!(
            calls.lock().unwrap()[0],
            (
                "notify".to_owned(),
                json!({"title": "tking-agent", "body": "Paused after 3 steps"})
            )
        );
        let _ = std::fs::remove_dir_all(&root);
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

    #[test]
    fn turns_are_not_capped_at_twenty_four_steps() {
        let root = workspace_root("unbounded-turn");
        let mut agent = test_agent(&root, None);
        let provider = tool_step_provider(30, "all done");
        agent.provider = provider.clone();
        let mut tui = Tui::new();
        let outcome = agent.run_turn_inner("work", &mut tui).unwrap();
        assert_eq!(outcome, TurnOutcome::Finished);
        assert_eq!(provider.requests.lock().unwrap().len(), 31);
        assert_eq!(agent.messages.last().unwrap().content, "all done");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn configured_max_turn_steps_stops_the_turn_and_reports_the_limit() {
        let root = workspace_root("limited-turn");
        let mut agent = test_agent(&root, None);
        agent.config.max_turn_steps = Some(2);
        let provider = tool_step_provider(5, "never reached");
        agent.provider = provider.clone();
        let mut tui = Tui::new();
        let outcome = agent.run_turn_inner("work", &mut tui).unwrap();
        assert_eq!(outcome, TurnOutcome::StepLimit(2));
        assert_eq!(provider.requests.lock().unwrap().len(), 2);
        assert!(
            agent
                .messages
                .iter()
                .all(|message| message.content != "never reached")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn message_tokens_count_content_and_tool_calls() {
        let mut message = Message::user("hello");
        let plain = estimate_message(&message);
        message.tool_calls.push(ToolCall {
            id: "c1".to_owned(),
            name: "read".to_owned(),
            arguments: "{\"path\":\"src/lib.rs\"}".to_owned(),
        });
        assert!(estimate_message(&message) > plain);
    }

    #[test]
    fn background_task_start_and_finish_refresh_the_status() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-bg-status-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut config = Config::default();
        config.providers.push(config::ProviderConfig {
            name: "local".to_owned(),
            kind: config::ProviderKind::Openai,
            base_url: "http://127.0.0.1:1".to_owned(),
            model: "local-model".to_owned(),
            context_window: None,
        });
        config.default_provider = "local".to_owned();
        config.permissions.insert("shell".to_owned(), Policy::Allow);
        let config_path = root.join("config.json");
        let provider = provider::create(&config, "local").unwrap();
        let session = Session::new(&root).unwrap();
        let mut agent = Agent {
            config: config.clone(),
            config_path: config_path.clone(),
            config_stamp: config::stamp(&config_path),
            provider_name: "local".to_owned(),
            provider,
            root: root.clone(),
            session,
            messages: Vec::new(),
            bridge: None,
            permissions: PermissionEngine::new(config),
            mcp: McpManager::new(Vec::new()),
            lsp: LspManager::new(Vec::new()),
            todos: Vec::new(),
            background: BackgroundTasks::default(),
            shell: PersistentShell::new(root.clone()),
            usage: Usage::default(),
            plan_mode: false,
            context: Value::Null,
            selection: None,
            quit_requested: false,
            session_allow: HashSet::new(),
        };
        let mut tui = Tui::new();
        agent.update_status(&mut tui);
        assert!(!tui.status_right.iter().any(|part| part == "bg 1"));

        let call = ToolCall {
            id: "c1".to_owned(),
            name: "shell".to_owned(),
            arguments: json!({"command": "echo bg-status", "background": true}).to_string(),
        };
        let outcomes = agent.run_calls(&[call], &mut tui);
        assert!(!outcomes[0].0.is_error, "{}", outcomes[0].0.content);
        assert!(
            tui.status_right.iter().any(|part| part == "bg 1"),
            "{:?}",
            tui.status_right
        );

        let deadline = Instant::now() + Duration::from_secs(10);
        while tui.status_right.iter().any(|part| part == "bg 1") {
            agent.drain_background_events(&mut tui).unwrap();
            assert!(
                Instant::now() < deadline,
                "background task did not finish: {:?}",
                tui.status_right
            );
            thread::sleep(Duration::from_millis(50));
        }
        let _ = std::fs::remove_dir_all(&root);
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

    #[test]
    fn todo_badge_shows_current_phase_and_unfinished_item() {
        let mut todos = vec![
            TodoItem {
                text: "read code".to_owned(),
                status: TodoStatus::Done,
                phase: Some("Plan".to_owned()),
            },
            TodoItem {
                text: "design".to_owned(),
                status: TodoStatus::InProgress,
                phase: Some("Plan".to_owned()),
            },
            TodoItem {
                text: "write tests".to_owned(),
                status: TodoStatus::Pending,
                phase: Some("Build".to_owned()),
            },
        ];
        assert_eq!(
            todo_badge(&todos).as_deref(),
            Some("todo 1/3: Plan · design")
        );

        todos[1].status = TodoStatus::Done;
        assert_eq!(
            todo_badge(&todos).as_deref(),
            Some("todo 2/3: Build · write tests")
        );

        todos.push(TodoItem {
            text: "flat item".to_owned(),
            status: TodoStatus::Pending,
            phase: None,
        });
        todos[2].status = TodoStatus::Done;
        assert_eq!(todo_badge(&todos).as_deref(), Some("todo 3/4: flat item"));
        assert_eq!(todo_badge(&[]), None);
    }

    #[test]
    fn task_args_parse_optional_provider_and_max_steps() {
        let task = task_args(&json!({"prompt": "do it"})).unwrap();
        assert_eq!(task.prompt, "do it");
        assert_eq!(task.category, None);
        assert_eq!(task.provider, None);
        assert_eq!(task.profile, None);
        assert_eq!(task.max_steps, None);
        assert!(!task.background);
        assert!(!task.isolate);
        assert!(!task.merge);
        let task = task_args(
            &json!({"prompt": "do it", "provider": " other ", "max_steps": 3, "background": true}),
        )
        .unwrap();
        assert_eq!(task.provider.as_deref(), Some("other"));
        assert_eq!(task.max_steps, Some(3));
        assert!(task.background);
        let task = task_args(&json!({"prompt": "do it", "profile": " smol "})).unwrap();
        assert_eq!(task.profile.as_deref(), Some("smol"));
        assert_eq!(task.provider, None);
        let task = task_args(&json!({"prompt": "do it", "category": " quick "})).unwrap();
        assert_eq!(task.category.as_deref(), Some("quick"));
        let task = task_args(&json!({"prompt": "do it", "category": "  "})).unwrap();
        assert_eq!(task.category, None);
        assert!(
            task_args(&json!({"prompt": "x", "category": 3}))
                .unwrap_err()
                .contains("`category` must be a string")
        );
        assert!(
            task_args(&json!({"prompt": "x", "provider": "a", "profile": "b"}))
                .unwrap_err()
                .contains("`profile` cannot be combined with `provider`")
        );
        assert!(
            task_args(&json!({"prompt": "x", "profile": 3}))
                .unwrap_err()
                .contains("`profile` must be a string")
        );
        let task = task_args(&json!({"prompt": "do it", "isolate": true})).unwrap();
        assert!(task.isolate);
        assert!(!task.background);
        assert!(!task.merge);
        let task = task_args(&json!({"prompt": "do it", "isolate": true, "merge": true})).unwrap();
        assert!(task.isolate);
        assert!(task.merge);
        let task =
            task_args(&json!({"prompt": "do it", "provider": "  ", "max_steps": 100})).unwrap();
        assert_eq!(task.provider, None);
        assert_eq!(task.max_steps, Some(32));
        assert!(
            task_args(&json!({"prompt": "  "}))
                .unwrap_err()
                .contains("missing `prompt`")
        );
        assert!(
            task_args(&json!({"prompt": "x", "max_steps": "many"}))
                .unwrap_err()
                .contains("`max_steps` must be a positive integer")
        );
        assert!(
            task_args(&json!({"prompt": "x", "max_steps": 0}))
                .unwrap_err()
                .contains("`max_steps` must be a positive integer")
        );
        assert!(
            task_args(&json!({"prompt": "x", "provider": 3}))
                .unwrap_err()
                .contains("`provider` must be a string")
        );
        assert!(
            task_args(&json!({"prompt": "x", "background": "yes"}))
                .unwrap_err()
                .contains("`background` must be a boolean")
        );
        assert!(
            task_args(&json!({"prompt": "x", "isolate": "yes"}))
                .unwrap_err()
                .contains("`isolate` must be a boolean")
        );
        assert!(
            task_args(&json!({"prompt": "x", "merge": "yes"}))
                .unwrap_err()
                .contains("`merge` must be a boolean")
        );
        assert!(
            task_args(&json!({"prompt": "x", "merge": true}))
                .unwrap_err()
                .contains("`merge` requires `isolate: true`")
        );
    }

    #[test]
    fn task_category_resolves_provider_steps_and_skills() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-task-category-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let skills_dir = root.join("skills");
        std::fs::create_dir_all(skills_dir.join("review")).unwrap();
        std::fs::write(
            skills_dir.join("review").join("SKILL.md"),
            "---\nname: review\ndescription: Review code\n---\n\nCheck every diff.\n",
        )
        .unwrap();
        let mut agent = test_agent(&root, None);
        agent.config.providers.push(config::ProviderConfig {
            name: "other".to_owned(),
            kind: config::ProviderKind::Openai,
            base_url: "http://127.0.0.1:1".to_owned(),
            model: "other-model".to_owned(),
            context_window: None,
        });
        agent.config.profiles.insert(
            "smol".to_owned(),
            config::ProfileConfig {
                provider: "other".to_owned(),
                model: Some("smol-model".to_owned()),
                context_window: None,
            },
        );
        agent.config.categories.insert(
            "reviewer".to_owned(),
            config::CategoryConfig {
                description: "Reviews changes".to_owned(),
                provider: Some("other".to_owned()),
                profile: None,
                max_steps: Some(4),
                skills: vec!["review".to_owned()],
            },
        );
        let task = task_args(&json!({"prompt": "review it", "category": " reviewer "})).unwrap();
        let plan = agent.task_plan_in(&task, &skills_dir).unwrap();
        assert_eq!(plan.provider.name(), "other");
        assert_eq!(plan.provider.model(), "other-model");
        assert_eq!(plan.max_steps, 4);
        assert!(
            plan.preloaded
                .contains("Preloaded skills for category `reviewer`")
        );
        assert!(plan.preloaded.contains("Check every diff."));

        let task = task_args(&json!({
            "prompt": "review it",
            "category": "reviewer",
            "profile": "smol",
            "max_steps": 2
        }))
        .unwrap();
        let plan = agent.task_plan_in(&task, &skills_dir).unwrap();
        assert_eq!(plan.provider.name(), "other");
        assert_eq!(plan.provider.model(), "smol-model");
        assert_eq!(plan.max_steps, 2);

        let task = task_args(&json!({
            "prompt": "review it",
            "category": "reviewer",
            "provider": "local"
        }))
        .unwrap();
        let plan = agent.task_plan_in(&task, &skills_dir).unwrap();
        assert_eq!(plan.provider.name(), "local");
        assert_eq!(plan.provider.model(), "local-model");

        let task = task_args(&json!({"prompt": "do it"})).unwrap();
        let plan = agent.task_plan_in(&task, &skills_dir).unwrap();
        assert_eq!(plan.provider.name(), "local");
        assert_eq!(plan.max_steps, 8);
        assert!(plan.preloaded.is_empty());

        let task = task_args(&json!({"prompt": "x", "category": "nope"})).unwrap();
        assert_eq!(
            agent.task_plan_in(&task, &skills_dir).err().unwrap(),
            "unknown category `nope`"
        );
        agent.config.categories.insert(
            "broken".to_owned(),
            config::CategoryConfig {
                provider: Some("other".to_owned()),
                profile: Some("smol".to_owned()),
                ..Default::default()
            },
        );
        let task = task_args(&json!({"prompt": "x", "category": "broken"})).unwrap();
        assert!(
            agent
                .task_plan_in(&task, &skills_dir)
                .err()
                .unwrap()
                .contains("cannot set both `provider` and `profile`")
        );
        agent.config.categories.insert(
            "zero".to_owned(),
            config::CategoryConfig {
                max_steps: Some(0),
                ..Default::default()
            },
        );
        let task = task_args(&json!({"prompt": "x", "category": "zero"})).unwrap();
        assert!(
            agent
                .task_plan_in(&task, &skills_dir)
                .err()
                .unwrap()
                .contains("`max_steps` must be a positive integer")
        );
        agent.config.categories.insert(
            "missing-skill".to_owned(),
            config::CategoryConfig {
                skills: vec!["ghost".to_owned()],
                ..Default::default()
            },
        );
        let task = task_args(&json!({"prompt": "x", "category": "missing-skill"})).unwrap();
        assert_eq!(
            agent.task_plan_in(&task, &skills_dir).err().unwrap(),
            "category `missing-skill` refers to unknown skill `ghost`"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn system_prompt_lists_configured_categories() {
        let root = std::env::temp_dir().join(format!(
            "tking-agent-task-category-prompt-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut agent = test_agent(&root, None);
        assert!(!agent.system_prompt().contains("Available task categories"));
        agent.config.categories.insert(
            "slow".to_owned(),
            config::CategoryConfig {
                description: "Deep analysis".to_owned(),
                ..Default::default()
            },
        );
        agent
            .config
            .categories
            .insert("quick".to_owned(), config::CategoryConfig::default());
        let prompt = agent.system_prompt();
        let quick = prompt.find("- quick\n").unwrap();
        let slow = prompt.find("- slow: Deep analysis\n").unwrap();
        assert!(quick < slow);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn task_call_applies_category_provider_and_model() {
        let root = std::env::temp_dir().join(format!(
            "tking-agent-task-category-call-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let server = crate::provider::tests::serve_once(
            "data: {\"choices\":[{\"delta\":{\"content\":\"from category\"}}]}\n\ndata: [DONE]\n\n",
        );
        let mut agent = test_agent(&root, None);
        agent.config.providers.push(config::ProviderConfig {
            name: "other".to_owned(),
            kind: config::ProviderKind::Openai,
            base_url: format!("http://127.0.0.1:{}", server.port),
            model: "other-model".to_owned(),
            context_window: None,
        });
        agent.config.categories.insert(
            "quick".to_owned(),
            config::CategoryConfig {
                provider: Some("other".to_owned()),
                max_steps: Some(2),
                ..Default::default()
            },
        );
        agent
            .config
            .permissions
            .insert("task".to_owned(), Policy::Allow);
        agent.permissions = PermissionEngine::new(agent.config.clone());
        let mut tui = Tui::new();
        let call = ToolCall {
            id: "t1".to_owned(),
            name: "task".to_owned(),
            arguments: json!({"prompt": "say hi", "category": "quick"}).to_string(),
        };
        let outcomes = agent.run_calls(&[call], &mut tui);
        assert!(!outcomes[0].0.is_error, "{}", outcomes[0].0.content);
        assert_eq!(outcomes[0].0.content, "from category");
        let captured = server.captured.lock().unwrap().clone();
        assert!(captured.contains("\"model\":\"other-model\""), "{captured}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn task_provider_resolves_config_name_or_falls_back_to_current() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-task-provider-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut agent = test_agent(&root, None);
        agent.config.providers.push(config::ProviderConfig {
            name: "other".to_owned(),
            kind: config::ProviderKind::Openai,
            base_url: "http://127.0.0.1:1".to_owned(),
            model: "other-model".to_owned(),
            context_window: None,
        });
        assert!(Arc::ptr_eq(
            &agent.task_provider(None, None).unwrap(),
            &agent.provider
        ));
        assert!(Arc::ptr_eq(
            &agent.task_provider(Some("local"), None).unwrap(),
            &agent.provider
        ));
        let other = agent.task_provider(Some("other"), None).unwrap();
        assert_eq!(other.name(), "other");
        assert_eq!(other.model(), "other-model");
        let err = agent.task_provider(Some("nope"), None).err().unwrap();
        assert!(err.contains("unknown provider or profile `nope`"), "{err}");
        agent.config.profiles.insert(
            "smol".to_owned(),
            config::ProfileConfig {
                provider: "other".to_owned(),
                model: Some("small-model".to_owned()),
                context_window: None,
            },
        );
        let smol = agent.task_provider(None, Some("smol")).unwrap();
        assert_eq!(smol.name(), "other");
        assert_eq!(smol.model(), "small-model");
        let err = agent.task_provider(None, Some("nope")).err().unwrap();
        assert!(err.contains("unknown profile `nope`"), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn task_call_uses_requested_provider_and_reports_bad_args() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-task-call-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let server = crate::provider::tests::serve_once(
            "data: {\"choices\":[{\"delta\":{\"content\":\"from other\"}}]}\n\ndata: [DONE]\n\n",
        );
        let mut agent = test_agent(&root, None);
        agent.config.providers.push(config::ProviderConfig {
            name: "other".to_owned(),
            kind: config::ProviderKind::Openai,
            base_url: format!("http://127.0.0.1:{}", server.port),
            model: "other-model".to_owned(),
            context_window: None,
        });
        agent
            .config
            .permissions
            .insert("task".to_owned(), Policy::Allow);
        agent.permissions = PermissionEngine::new(agent.config.clone());
        let mut tui = Tui::new();
        let call = ToolCall {
            id: "t1".to_owned(),
            name: "task".to_owned(),
            arguments: json!({"prompt": "say hi", "provider": "other", "max_steps": 2}).to_string(),
        };
        let outcomes = agent.run_calls(&[call], &mut tui);
        assert!(!outcomes[0].0.is_error, "{}", outcomes[0].0.content);
        assert_eq!(outcomes[0].0.content, "from other");
        let captured = server.captured.lock().unwrap().clone();
        assert!(captured.contains("\"model\":\"other-model\""), "{captured}");

        let unknown = ToolCall {
            id: "t2".to_owned(),
            name: "task".to_owned(),
            arguments: json!({"prompt": "say hi", "provider": "nope"}).to_string(),
        };
        let outcomes = agent.run_calls(&[unknown], &mut tui);
        assert!(outcomes[0].0.is_error);
        assert!(
            outcomes[0]
                .0
                .content
                .contains("unknown provider or profile `nope`"),
            "{}",
            outcomes[0].0.content
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn task_call_uses_a_profile_and_rejects_combined_provider() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-task-profile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let server = crate::provider::tests::serve_once(
            "data: {\"choices\":[{\"delta\":{\"content\":\"from smol\"}}]}\n\ndata: [DONE]\n\n",
        );
        let mut agent = test_agent(&root, None);
        agent.config.providers.push(config::ProviderConfig {
            name: "other".to_owned(),
            kind: config::ProviderKind::Openai,
            base_url: format!("http://127.0.0.1:{}", server.port),
            model: "other-model".to_owned(),
            context_window: None,
        });
        agent.config.profiles.insert(
            "smol".to_owned(),
            config::ProfileConfig {
                provider: "other".to_owned(),
                model: Some("smol-model".to_owned()),
                context_window: None,
            },
        );
        agent
            .config
            .permissions
            .insert("task".to_owned(), Policy::Allow);
        agent.permissions = PermissionEngine::new(agent.config.clone());
        let mut tui = Tui::new();
        let call = ToolCall {
            id: "t1".to_owned(),
            name: "task".to_owned(),
            arguments: json!({"prompt": "say hi", "profile": "smol", "max_steps": 2}).to_string(),
        };
        let outcomes = agent.run_calls(&[call], &mut tui);
        assert!(!outcomes[0].0.is_error, "{}", outcomes[0].0.content);
        assert_eq!(outcomes[0].0.content, "from smol");
        let captured = server.captured.lock().unwrap().clone();
        assert!(captured.contains("\"model\":\"smol-model\""), "{captured}");

        let unknown = ToolCall {
            id: "t2".to_owned(),
            name: "task".to_owned(),
            arguments: json!({"prompt": "say hi", "profile": "nope"}).to_string(),
        };
        let outcomes = agent.run_calls(&[unknown], &mut tui);
        assert!(outcomes[0].0.is_error);
        assert!(
            outcomes[0].0.content.contains("unknown profile `nope`"),
            "{}",
            outcomes[0].0.content
        );

        let combined = ToolCall {
            id: "t3".to_owned(),
            name: "task".to_owned(),
            arguments: json!({"prompt": "say hi", "provider": "local", "profile": "smol"})
                .to_string(),
        };
        let outcomes = agent.run_calls(&[combined], &mut tui);
        assert!(outcomes[0].0.is_error);
        assert!(
            outcomes[0]
                .0
                .content
                .contains("`profile` cannot be combined with `provider`"),
            "{}",
            outcomes[0].0.content
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn model_command_switches_to_profile_and_saves_the_default() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-model-profile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut agent = test_agent(&root, None);
        agent.config.profiles.insert(
            "smol".to_owned(),
            config::ProfileConfig {
                provider: "local".to_owned(),
                model: Some("small-model".to_owned()),
                context_window: Some(8000),
            },
        );
        let config_path = root.join("config.json");
        std::fs::write(
            &config_path,
            r#"{ "default_provider": "local", "custom": 1 }"#,
        )
        .unwrap();
        agent.config_stamp = config::stamp(&config_path);
        let mut tui = Tui::new();
        assert!(agent.handle_slash("/model smol", &mut tui));
        assert_eq!(agent.provider_name, "smol");
        assert_eq!(agent.provider.model(), "small-model");
        assert_eq!(agent.config.default_provider, "smol");
        let saved: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
        assert_eq!(saved["default_provider"], "smol");
        assert_eq!(saved["custom"], 1);
        assert!(!agent.reload_if_changed(&mut tui));

        assert!(agent.handle_slash("/model local", &mut tui));
        assert_eq!(agent.provider_name, "local");
        assert_eq!(agent.provider.model(), "local-model");
        assert_eq!(
            Config::load(&config_path).unwrap().default_provider,
            "local"
        );

        assert!(agent.handle_slash("/model nope", &mut tui));
        assert_eq!(agent.provider_name, "local");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn model_choices_list_profiles_and_providers_with_the_active_marker() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-model-choices-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut agent = test_agent(&root, None);
        agent.config.profiles.insert(
            "smol".to_owned(),
            config::ProfileConfig {
                provider: "local".to_owned(),
                model: Some("small-model".to_owned()),
                context_window: None,
            },
        );
        agent.config.profiles.insert(
            "default".to_owned(),
            config::ProfileConfig {
                provider: "local".to_owned(),
                model: None,
                context_window: None,
            },
        );
        agent.provider_name = "smol".to_owned();
        let entries = agent.model_choices();
        let labels: Vec<&str> = entries.iter().map(|(_, label)| label.as_str()).collect();
        assert_eq!(labels[0], "  default → local/local-model");
        assert_eq!(labels[1], "* smol → local/small-model");
        assert!(
            labels
                .iter()
                .any(|label| label.starts_with("  local (openai) local-model ·")),
            "{labels:?}"
        );
        assert_eq!(entries[0].0, "default");
        assert_eq!(entries[1].0, "smol");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn compaction_uses_the_configured_or_smol_profile() {
        let root = std::env::temp_dir().join(format!(
            "tking-agent-compact-profile-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut agent = test_agent(&root, None);
        assert_eq!(agent.compact_provider().model(), "local-model");
        agent.config.profiles.insert(
            "smol".to_owned(),
            config::ProfileConfig {
                provider: "local".to_owned(),
                model: Some("small-model".to_owned()),
                context_window: None,
            },
        );
        assert_eq!(agent.compact_provider().model(), "small-model");
        agent.config.profiles.insert(
            "slow".to_owned(),
            config::ProfileConfig {
                provider: "local".to_owned(),
                model: Some("slow-model".to_owned()),
                context_window: None,
            },
        );
        agent.config.compact_profile = Some("slow".to_owned());
        assert_eq!(agent.compact_provider().model(), "slow-model");
        agent.config.compact_profile = Some("missing".to_owned());
        assert_eq!(agent.compact_provider().model(), "small-model");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn is_context_overflow_recognizes_provider_messages() {
        assert!(is_context_overflow(
            "HTTP 400: {\"error\":{\"code\":\"context_length_exceeded\"}}"
        ));
        assert!(is_context_overflow(
            "provider error: prompt is too long: 210000 tokens > 200000 maximum"
        ));
        assert!(is_context_overflow(
            "This model's maximum context length is 8192 tokens"
        ));
        assert!(!is_context_overflow("HTTP 500: upstream busy"));
        assert!(!is_context_overflow(
            "stream stalled: no data from the provider for 30s"
        ));
        assert!(!is_context_overflow(
            "HTTP 429: too many tokens per minute, retry later"
        ));
        assert!(!is_context_overflow(
            "failed to configure context window for the provider"
        ));
    }

    #[test]
    fn context_overflow_compacts_once_and_retries_the_turn() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-overflow-retry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut agent = test_agent(&root, None);
        agent.messages.push(Message::user("old question"));
        agent.messages.push(Message::assistant("old answer"));
        let provider = Arc::new(ScriptedErrorProvider {
            turns: Mutex::new(vec![
                Err(
                    "HTTP 400: {\"error\":{\"code\":\"context_length_exceeded\",\"message\":\"This model's maximum context length is 8192 tokens\"}}"
                        .to_owned(),
                ),
                Ok(vec![
                    StreamEvent::Text("short summary".to_owned()),
                    StreamEvent::Done,
                ]),
                Ok(vec![
                    StreamEvent::Text("final answer".to_owned()),
                    StreamEvent::Done,
                ]),
            ]),
            requests: Mutex::new(Vec::new()),
        });
        agent.provider = provider.clone();
        let mut tui = Tui::new();
        agent.run_turn("new question", &mut tui).unwrap();

        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests.len(), 3, "overflow, summarization, retry");
        assert!(
            requests[0]
                .messages
                .iter()
                .any(|message| message.content == "old question")
        );
        assert!(requests[1].tools.is_empty(), "summarization sends no tools");
        assert!(
            requests[1]
                .messages
                .iter()
                .any(|message| message.content == "old answer"),
            "summarization sees the old history"
        );
        let retried: Vec<&str> = requests[2]
            .messages
            .iter()
            .map(|message| message.content.as_str())
            .collect();
        assert!(
            retried
                .iter()
                .any(|content| content.contains("short summary")),
            "{retried:?}"
        );
        assert!(retried.contains(&"new question"), "{retried:?}");
        assert!(!retried.contains(&"old question"), "{retried:?}");
        assert_eq!(agent.messages.last().unwrap().content, "final answer");
        let persisted = agent.session.load().unwrap();
        assert_eq!(persisted.len(), 3);
        assert_eq!(persisted[0].role, "system");
        assert!(persisted[0].content.contains("short summary"));
        assert_eq!(persisted[1].content, "new question");
        assert_eq!(persisted[2].content, "final answer");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn second_context_overflow_is_returned_after_one_compaction() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-overflow-twice-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut agent = test_agent(&root, None);
        agent.messages.push(Message::user("old question"));
        agent.messages.push(Message::assistant("old answer"));
        let overflow = || {
            Err(
                "HTTP 400: {\"error\":{\"code\":\"context_length_exceeded\",\"message\":\"maximum context length is 8192 tokens\"}}"
                    .to_owned(),
            )
        };
        let provider = Arc::new(ScriptedErrorProvider {
            turns: Mutex::new(vec![
                overflow(),
                Ok(vec![
                    StreamEvent::Text("short summary".to_owned()),
                    StreamEvent::Done,
                ]),
                overflow(),
            ]),
            requests: Mutex::new(Vec::new()),
        });
        agent.provider = provider.clone();
        let mut tui = Tui::new();
        let err = agent
            .run_turn("new question", &mut tui)
            .expect_err("a second overflow must fail");
        assert!(err.contains("context_length_exceeded"), "{err}");
        assert_eq!(provider.requests.lock().unwrap().len(), 3);
        assert_eq!(agent.messages.len(), 2);
        assert_eq!(agent.messages[0].role, "system");
        assert!(agent.messages[0].content.contains("short summary"));
        assert_eq!(agent.messages[1].content, "new question");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn non_overflow_stream_error_is_not_compacted() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-overflow-other-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut agent = test_agent(&root, None);
        agent.messages.push(Message::user("old question"));
        agent.messages.push(Message::assistant("old answer"));
        let provider = Arc::new(ScriptedErrorProvider {
            turns: Mutex::new(vec![Err("HTTP 500: upstream busy".to_owned())]),
            requests: Mutex::new(Vec::new()),
        });
        agent.provider = provider.clone();
        let mut tui = Tui::new();
        let err = agent
            .run_turn("new question", &mut tui)
            .expect_err("a server error must fail");
        assert!(err.contains("upstream busy"), "{err}");
        assert_eq!(provider.requests.lock().unwrap().len(), 1);
        assert!(
            agent
                .messages
                .iter()
                .any(|message| message.content == "old question")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn forced_compaction_keeps_the_only_user_prompt_and_summarizes_tool_steps() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-overflow-tools-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut agent = test_agent(&root, None);
        let provider = Arc::new(ScriptedErrorProvider {
            turns: Mutex::new(vec![Ok(vec![
                StreamEvent::Text("short summary".to_owned()),
                StreamEvent::Done,
            ])]),
            requests: Mutex::new(Vec::new()),
        });
        agent.provider = provider.clone();
        let mut assistant = Message::assistant("");
        assistant.tool_calls.push(ToolCall {
            id: "c1".to_owned(),
            name: "read".to_owned(),
            arguments: "{\"path\":\"a.txt\"}".to_owned(),
        });
        agent.messages = vec![
            Message::user("do it"),
            assistant,
            Message::tool("c1", "huge tool output"),
        ];
        let mut tui = Tui::new();
        assert_eq!(agent.compact(&mut tui, true), Compaction::Compacted);
        assert_eq!(agent.messages.len(), 2);
        assert_eq!(agent.messages[0].role, "system");
        assert!(agent.messages[0].content.contains("short summary"));
        assert_eq!(agent.messages[1].content, "do it");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn forced_compaction_drops_an_oversized_current_turn_after_a_prior_summary() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-overflow-turn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut agent = test_agent(&root, None);
        let provider = Arc::new(ScriptedErrorProvider {
            turns: Mutex::new(vec![Ok(vec![
                StreamEvent::Text("short summary".to_owned()),
                StreamEvent::Done,
            ])]),
            requests: Mutex::new(Vec::new()),
        });
        agent.provider = provider.clone();
        let mut assistant = Message::assistant("");
        assistant.tool_calls.push(ToolCall {
            id: "c1".to_owned(),
            name: "read".to_owned(),
            arguments: "{\"path\":\"a.txt\"}".to_owned(),
        });
        agent.messages = vec![
            Message::system("Summary of earlier conversation: old"),
            Message::user("old question"),
            Message::assistant("old answer"),
            Message::user("current question"),
            assistant,
            Message::tool("c1", "x".repeat(40_000)),
        ];
        let mut tui = Tui::new();
        assert_eq!(agent.compact(&mut tui, true), Compaction::Compacted);
        assert_eq!(agent.messages.len(), 2);
        assert_eq!(agent.messages[0].role, "system");
        assert!(agent.messages[0].content.contains("short summary"));
        assert_eq!(agent.messages[1].content, "current question");
        let persisted = agent.session.load().unwrap();
        assert_eq!(persisted.len(), 2);
        assert_eq!(persisted[1].content, "current question");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn forced_compaction_after_a_prior_summary_without_old_turns_shrinks_the_current_turn() {
        let root = std::env::temp_dir().join(format!(
            "tking-agent-overflow-summary-only-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut agent = test_agent(&root, None);
        let provider = Arc::new(ScriptedErrorProvider {
            turns: Mutex::new(vec![Ok(vec![
                StreamEvent::Text("short summary".to_owned()),
                StreamEvent::Done,
            ])]),
            requests: Mutex::new(Vec::new()),
        });
        agent.provider = provider.clone();
        let mut assistant = Message::assistant("");
        assistant.tool_calls.push(ToolCall {
            id: "c1".to_owned(),
            name: "read".to_owned(),
            arguments: "{\"path\":\"a.txt\"}".to_owned(),
        });
        agent.messages = vec![
            Message::system("Summary of earlier conversation: old"),
            Message::user("current question"),
            assistant,
            Message::tool("c1", "tool output"),
        ];
        let mut tui = Tui::new();
        assert_eq!(agent.compact(&mut tui, true), Compaction::Compacted);
        assert_eq!(agent.messages.len(), 2);
        assert_eq!(agent.messages[0].role, "system");
        assert!(agent.messages[0].content.contains("short summary"));
        assert_eq!(agent.messages[1].content, "current question");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn maybe_compact_skips_small_histories() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-compact-small-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut agent = test_agent(&root, None);
        let provider = Arc::new(ScriptedErrorProvider {
            turns: Mutex::new(Vec::new()),
            requests: Mutex::new(Vec::new()),
        });
        agent.provider = provider.clone();
        for i in 0..6 {
            agent.messages.push(Message::user(format!("question {i}")));
            agent
                .messages
                .push(Message::assistant(format!("answer {i}")));
        }
        let mut tui = Tui::new();
        agent.maybe_compact(&mut tui);
        assert_eq!(agent.messages.len(), 12);
        assert!(provider.requests.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn manual_compact_summarizes_older_turns_below_the_auto_threshold() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-manual-compact-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut agent = test_agent(&root, None);
        agent.config.cost.insert(
            "scripted-model".to_owned(),
            config::CostEntry {
                input: 2.0,
                output: 8.0,
            },
        );
        let provider = Arc::new(ScriptedErrorProvider {
            turns: Mutex::new(vec![Ok(vec![
                StreamEvent::Text("short summary".to_owned()),
                StreamEvent::Usage {
                    input: 1000,
                    output: 500,
                },
                StreamEvent::Done,
            ])]),
            requests: Mutex::new(Vec::new()),
        });
        agent.provider = provider.clone();
        agent.messages = vec![
            Message::user("first question"),
            Message::assistant("first answer"),
            Message::user("second question"),
            Message::assistant("second answer"),
            Message::user("third question"),
            Message::assistant("third answer"),
        ];
        let mut tui = Tui::new();
        agent.maybe_compact(&mut tui);
        assert_eq!(agent.messages.len(), 6);
        assert!(provider.requests.lock().unwrap().is_empty());

        assert!(agent.handle_slash("/compact", &mut tui));
        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].tools.is_empty(), "summarization sends no tools");
        let summarized: Vec<&str> = requests[0]
            .messages
            .iter()
            .map(|message| message.content.as_str())
            .collect();
        assert!(summarized.contains(&"first answer"), "{summarized:?}");
        assert!(summarized.contains(&"second answer"), "{summarized:?}");
        assert!(!summarized.contains(&"third question"), "{summarized:?}");
        drop(requests);

        assert_eq!(agent.messages.len(), 3);
        assert_eq!(agent.messages[0].role, "system");
        assert!(agent.messages[0].content.contains("short summary"));
        assert_eq!(agent.messages[1].content, "third question");
        assert_eq!(agent.messages[2].content, "third answer");
        let persisted = agent.session.load().unwrap();
        assert_eq!(persisted.len(), 3);
        assert!(persisted[0].content.contains("short summary"));
        assert_eq!(persisted[1].content, "third question");

        let summary = &agent.usage.models["scripted-model"];
        assert_eq!((summary.input_tokens, summary.output_tokens), (1000, 500));
        assert!((summary.cost - 0.006).abs() < 1e-9);
        assert!((agent.usage.cost - 0.006).abs() < 1e-9);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn manual_compact_reports_nothing_without_older_history() {
        let root = std::env::temp_dir().join(format!(
            "tking-agent-manual-compact-empty-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut agent = test_agent(&root, None);
        let provider = Arc::new(ScriptedErrorProvider {
            turns: Mutex::new(Vec::new()),
            requests: Mutex::new(Vec::new()),
        });
        agent.provider = provider.clone();
        let mut tui = Tui::new();

        assert!(agent.handle_slash("/compact", &mut tui));
        assert!(agent.messages.is_empty());

        agent.messages = vec![
            Message::user("only question"),
            Message::assistant("only answer"),
        ];
        assert!(agent.handle_slash("/compact", &mut tui));
        assert_eq!(agent.messages.len(), 2);
        assert_eq!(agent.messages[0].content, "only question");
        assert_eq!(agent.messages[1].content, "only answer");
        assert!(provider.requests.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn status_right_merges_live_stream_estimate_with_committed_usage() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-live-status-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut agent = test_agent(&root, None);
        agent.config.cost.insert(
            "local-model".to_owned(),
            config::CostEntry {
                input: 2.0,
                output: 8.0,
            },
        );
        agent
            .usage
            .add_for("local-model", 1_000_000, 0, &agent.config);
        let parts = agent.build_status_right();
        assert_eq!(parts[0], "tokens 1000000/0");
        assert_eq!(parts[1], "$2.0000");

        agent.usage.set_live(500_000, 250_000);
        let parts = agent.build_status_right();
        assert_eq!(parts[0], "tokens 1500000/250000");
        assert_eq!(parts[1], "$5.0000");

        agent.usage.clear_live();
        let parts = agent.build_status_right();
        assert_eq!(parts[0], "tokens 1000000/0");
        assert_eq!(parts[1], "$2.0000");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn turn_usage_is_priced_per_model_and_updates_the_status() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-turn-usage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut agent = test_agent(&root, None);
        agent.config.cost.insert(
            "scripted-model".to_owned(),
            config::CostEntry {
                input: 2.0,
                output: 8.0,
            },
        );
        agent.provider = Arc::new(ScriptedErrorProvider {
            turns: Mutex::new(vec![Ok(vec![
                StreamEvent::Text("hello".to_owned()),
                StreamEvent::Usage {
                    input: 1_000_000,
                    output: 500_000,
                },
                StreamEvent::Done,
            ])]),
            requests: Mutex::new(Vec::new()),
        });
        let mut tui = Tui::new();
        agent.run_turn("hi", &mut tui).unwrap();

        assert_eq!(agent.usage.input_tokens, 1_000_000);
        assert_eq!(agent.usage.output_tokens, 500_000);
        assert!((agent.usage.cost - 6.0).abs() < 1e-9);
        assert_eq!(agent.usage.live, None);
        let model = &agent.usage.models["scripted-model"];
        assert_eq!(
            (model.input_tokens, model.output_tokens),
            (1_000_000, 500_000)
        );
        assert!((model.cost - 6.0).abs() < 1e-9);
        assert!(
            tui.status_right
                .iter()
                .any(|part| part == "tokens 1000000/500000"),
            "{:?}",
            tui.status_right
        );
        assert!(
            tui.status_right.iter().any(|part| part == "$6.0000"),
            "{:?}",
            tui.status_right
        );
        let summary = agent.usage.summary();
        assert!(
            summary.contains("\n  scripted-model: in 1000000 / out 500000 tokens, $6.0000"),
            "{summary}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn stream_estimate_fallback_prices_estimated_usage() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-usage-fallback-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut agent = test_agent(&root, None);
        agent.config.cost.insert(
            "scripted-model".to_owned(),
            config::CostEntry {
                input: 2.0,
                output: 8.0,
            },
        );
        agent.provider = Arc::new(ScriptedErrorProvider {
            turns: Mutex::new(vec![Ok(vec![
                StreamEvent::Text("hello world".to_owned()),
                StreamEvent::Done,
            ])]),
            requests: Mutex::new(Vec::new()),
        });
        let mut tui = Tui::new();
        agent.run_turn("hi", &mut tui).unwrap();

        let model = &agent.usage.models["scripted-model"];
        assert!(model.input_tokens > 0);
        assert_eq!(model.output_tokens, estimate_tokens("hello world"));
        let expected = model.input_tokens as f64 * 2.0 / 1_000_000.0
            + model.output_tokens as f64 * 8.0 / 1_000_000.0;
        assert!((model.cost - expected).abs() < 1e-12);
        assert!((agent.usage.cost - expected).abs() < 1e-12);
        assert_eq!(agent.usage.live, None);
        let parts = agent.build_status_right();
        assert_eq!(
            parts[0],
            format!(
                "tokens {}/{}",
                agent.usage.input_tokens, agent.usage.output_tokens
            )
        );
        assert_eq!(parts[1], format!("${expected:.4}"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn stream_error_clears_the_live_estimate() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-live-error-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut agent = test_agent(&root, None);
        agent.config.cost.insert(
            "scripted-model".to_owned(),
            config::CostEntry {
                input: 2.0,
                output: 8.0,
            },
        );
        agent.provider = Arc::new(ScriptedErrorProvider {
            turns: Mutex::new(vec![Err("HTTP 500: upstream busy".to_owned())]),
            requests: Mutex::new(Vec::new()),
        });
        let mut tui = Tui::new();
        let err = agent.run_turn("hi", &mut tui).unwrap_err();
        assert!(err.contains("HTTP 500"), "{err}");
        assert_eq!(agent.usage.live, None);
        assert_eq!(agent.usage.input_tokens, 0);
        assert_eq!(agent.usage.output_tokens, 0);
        let parts = agent.build_status_right();
        assert_eq!(parts[0], "tokens 0/0");
        assert_eq!(parts[1], "$0.0000");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn turn_usage_accumulates_across_tool_steps() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-usage-steps-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.txt"), "file body").unwrap();
        let mut agent = test_agent(&root, None);
        agent.config.cost.insert(
            "scripted-model".to_owned(),
            config::CostEntry {
                input: 2.0,
                output: 8.0,
            },
        );
        let provider = Arc::new(ScriptedErrorProvider {
            turns: Mutex::new(vec![
                Ok(vec![
                    StreamEvent::Text("checking".to_owned()),
                    StreamEvent::ToolCall(ToolCall {
                        id: "c1".to_owned(),
                        name: "read".to_owned(),
                        arguments: json!({"path": "a.txt"}).to_string(),
                    }),
                    StreamEvent::Usage {
                        input: 100,
                        output: 50,
                    },
                    StreamEvent::Done,
                ]),
                Ok(vec![
                    StreamEvent::Text("done".to_owned()),
                    StreamEvent::Usage {
                        input: 200,
                        output: 25,
                    },
                    StreamEvent::Done,
                ]),
            ]),
            requests: Mutex::new(Vec::new()),
        });
        agent.provider = provider.clone();
        let mut tui = Tui::new();
        agent.run_turn("inspect a.txt", &mut tui).unwrap();

        assert_eq!(agent.usage.input_tokens, 300);
        assert_eq!(agent.usage.output_tokens, 75);
        let model = &agent.usage.models["scripted-model"];
        assert_eq!((model.input_tokens, model.output_tokens), (300, 75));
        let expected = 300.0 * 2.0 / 1_000_000.0 + 75.0 * 8.0 / 1_000_000.0;
        assert!((agent.usage.cost - expected).abs() < 1e-12);
        assert_eq!(agent.usage.live, None);
        let parts = agent.build_status_right();
        assert_eq!(parts[0], "tokens 300/75");
        assert_eq!(parts[1], "$0.0012");
        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(
            requests[1]
                .messages
                .iter()
                .any(|message| message.role == "tool" && message.content.contains("file body")),
            "tool result missing from the second step"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn compact_bills_a_distinct_compact_model() {
        let root = std::env::temp_dir().join(format!(
            "tking-agent-compact-billing-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let server = crate::provider::tests::serve_once(
            "data: {\"choices\":[{\"delta\":{\"content\":\"compact summary\"}}]}\n\ndata: {\"choices\":[],\"usage\":{\"prompt_tokens\":1000,\"completion_tokens\":500}}\n\ndata: [DONE]\n\n",
        );
        let mut agent = test_agent(&root, None);
        agent.config.providers.push(config::ProviderConfig {
            name: "compact".to_owned(),
            kind: config::ProviderKind::Openai,
            base_url: format!("http://127.0.0.1:{}", server.port),
            model: "compact-model".to_owned(),
            context_window: None,
        });
        agent.config.profiles.insert(
            "smol".to_owned(),
            config::ProfileConfig {
                provider: "compact".to_owned(),
                model: Some("compact-model".to_owned()),
                context_window: None,
            },
        );
        agent.config.cost.insert(
            "compact-model".to_owned(),
            config::CostEntry {
                input: 1.0,
                output: 2.0,
            },
        );
        agent.config.cost.insert(
            "local-model".to_owned(),
            config::CostEntry {
                input: 2.0,
                output: 8.0,
            },
        );
        agent.messages = vec![
            Message::user("first question"),
            Message::assistant("first answer"),
            Message::user("second question"),
            Message::assistant("second answer"),
        ];
        let mut tui = Tui::new();
        assert!(agent.handle_slash("/compact", &mut tui));

        assert_eq!(agent.messages.len(), 3);
        assert!(agent.messages[0].content.contains("compact summary"));
        let captured = server.captured.lock().unwrap().clone();
        assert!(
            captured.contains("\"model\":\"compact-model\""),
            "{captured}"
        );
        let model = &agent.usage.models["compact-model"];
        assert_eq!((model.input_tokens, model.output_tokens), (1000, 500));
        assert!((model.cost - 0.002).abs() < 1e-9);
        assert!((agent.usage.cost - 0.002).abs() < 1e-9);
        assert!(!agent.usage.models.contains_key("local-model"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn switching_model_keeps_earlier_model_costs() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-switch-cost-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut agent = test_agent(&root, None);
        agent.config.providers.push(config::ProviderConfig {
            name: "other".to_owned(),
            kind: config::ProviderKind::Openai,
            base_url: "http://127.0.0.1:1".to_owned(),
            model: "other-model".to_owned(),
            context_window: None,
        });
        agent.config.cost.insert(
            "local-model".to_owned(),
            config::CostEntry {
                input: 2.0,
                output: 8.0,
            },
        );
        agent.config.cost.insert(
            "other-model".to_owned(),
            config::CostEntry {
                input: 0.5,
                output: 1.0,
            },
        );
        agent
            .usage
            .add_for("local-model", 1_000_000, 500_000, &agent.config);
        assert!((agent.usage.cost - 6.0).abs() < 1e-9);

        agent.switch_provider("other").unwrap();
        assert_eq!(agent.provider.model(), "other-model");
        assert!((agent.usage.cost - 6.0).abs() < 1e-9);
        assert!((agent.usage.models["local-model"].cost - 6.0).abs() < 1e-9);
        assert!(!agent.usage.models.contains_key("other-model"));
        let parts = agent.build_status_right();
        assert_eq!(parts[1], "$6.0000");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn config_reload_reprices_recorded_usage() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-reload-reprice-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut file_config = Config::default();
        file_config.providers.push(config::ProviderConfig {
            name: "local".to_owned(),
            kind: config::ProviderKind::Openai,
            base_url: "http://127.0.0.1:1".to_owned(),
            model: "local-model".to_owned(),
            context_window: None,
        });
        file_config.default_provider = "local".to_owned();
        file_config.cost.insert(
            "local-model".to_owned(),
            config::CostEntry {
                input: 2.0,
                output: 8.0,
            },
        );
        let config_path = root.join("config.json");
        std::fs::write(&config_path, serde_json::to_string(&file_config).unwrap()).unwrap();
        let mut agent = test_agent(&root, None);
        agent.config.cost.insert(
            "local-model".to_owned(),
            config::CostEntry {
                input: 2.0,
                output: 8.0,
            },
        );
        agent
            .usage
            .add_for("local-model", 1_000_000, 0, &agent.config);
        assert!((agent.usage.cost - 2.0).abs() < 1e-9);

        file_config.cost.get_mut("local-model").unwrap().input = 4.0;
        std::thread::sleep(Duration::from_millis(2));
        std::fs::write(&config_path, serde_json::to_string(&file_config).unwrap()).unwrap();
        let mut tui = Tui::new();
        assert!(agent.reload_if_changed(&mut tui));
        assert!((agent.usage.cost - 4.0).abs() < 1e-9);
        assert!((agent.usage.models["local-model"].cost - 4.0).abs() < 1e-9);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn reload_recreates_the_provider_when_the_active_profile_changes() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-profile-reload-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut config = Config::default();
        config.providers.push(config::ProviderConfig {
            name: "local".to_owned(),
            kind: config::ProviderKind::Openai,
            base_url: "http://127.0.0.1:1".to_owned(),
            model: "local-model".to_owned(),
            context_window: None,
        });
        config.profiles.insert(
            "smol".to_owned(),
            config::ProfileConfig {
                provider: "local".to_owned(),
                model: Some("small-model".to_owned()),
                context_window: Some(8000),
            },
        );
        config.default_provider = "smol".to_owned();
        let config_path = root.join("config.json");
        std::fs::write(&config_path, serde_json::to_string(&config).unwrap()).unwrap();
        let provider = provider::create(&config, "smol").unwrap();
        let session = Session::new(&root).unwrap();
        let mut agent = Agent {
            config: config.clone(),
            config_path: config_path.clone(),
            config_stamp: config::stamp(&config_path),
            provider_name: "smol".to_owned(),
            provider,
            root: root.clone(),
            session,
            messages: Vec::new(),
            bridge: None,
            permissions: PermissionEngine::new(config.clone()),
            mcp: McpManager::new(Vec::new()),
            lsp: LspManager::new(Vec::new()),
            todos: Vec::new(),
            background: BackgroundTasks::default(),
            shell: PersistentShell::new(root.clone()),
            usage: Usage::default(),
            plan_mode: false,
            context: Value::Null,
            selection: None,
            quit_requested: false,
            session_allow: HashSet::new(),
        };
        assert_eq!(agent.provider.model(), "small-model");
        assert_eq!(agent.context_window(), 8000);
        config.profiles.get_mut("smol").unwrap().model = Some("next-model".to_owned());
        std::thread::sleep(Duration::from_millis(2));
        std::fs::write(&config_path, serde_json::to_string(&config).unwrap()).unwrap();
        let mut tui = Tui::new();
        assert!(agent.reload_if_changed(&mut tui));
        assert_eq!(agent.provider.model(), "next-model");
        assert_eq!(agent.context_window(), 8000);
        let _ = std::fs::remove_dir_all(&root);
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

    #[test]
    fn background_task_spawns_agent_badge_and_drains_events() {
        let root = std::env::temp_dir().join(format!("tking-agent-bg-task-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut agent = test_agent(&root, None);
        agent.provider = Arc::new(ScriptedProvider {
            turns: Mutex::new(vec![
                vec![StreamEvent::Text("bg answer".to_owned()), StreamEvent::Done],
                vec![
                    StreamEvent::Text("after send".to_owned()),
                    StreamEvent::Done,
                ],
            ]),
            delay: Duration::from_millis(300),
            requests: Mutex::new(Vec::new()),
        });
        for tool in ["task", "task_send", "task_cancel"] {
            agent
                .config
                .permissions
                .insert(tool.to_owned(), Policy::Allow);
        }
        agent.permissions = PermissionEngine::new(agent.config.clone());
        let mut tui = Tui::new();

        let started = agent.run_calls(
            &[task_call(
                "t1",
                "task",
                json!({"prompt": "bg job", "background": true}),
            )],
            &mut tui,
        );
        assert!(!started[0].0.is_error, "{}", started[0].0.content);
        assert_eq!(started[0].0.content, "started background subagent 1");
        assert!(
            tui.status_right.iter().any(|part| part == "agents 1"),
            "{:?}",
            tui.status_right
        );

        let deadline = Instant::now() + Duration::from_secs(10);
        while finished_events(&agent) == 0 {
            agent.drain_background_events(&mut tui).unwrap();
            assert!(
                Instant::now() < deadline,
                "no finished event: {:?}",
                agent.messages
            );
            thread::sleep(Duration::from_millis(20));
        }
        let event = agent.messages.last().unwrap().content.clone();
        assert!(
            event.contains("[background subagent 1 finished: done]"),
            "{event}"
        );
        assert!(event.contains("bg answer"), "{event}");
        assert!(!tui.status_right.iter().any(|part| part == "agents 1"));

        let output = agent.run_calls(
            &[task_call("t2", "task_output", json!({"task_id": 1}))],
            &mut tui,
        );
        assert!(!output[0].0.is_error, "{}", output[0].0.content);
        assert!(
            output[0].0.content.contains("status: done"),
            "{}",
            output[0].0.content
        );
        assert!(
            output[0].0.content.contains("bg answer"),
            "{}",
            output[0].0.content
        );

        let sent = agent.run_calls(
            &[task_call(
                "t3",
                "task_send",
                json!({"task_id": 1, "message": "follow up"}),
            )],
            &mut tui,
        );
        assert_eq!(sent[0].0.content, "sent message to subagent 1");
        let deadline = Instant::now() + Duration::from_secs(10);
        while finished_events(&agent) < 2 {
            agent.drain_background_events(&mut tui).unwrap();
            assert!(
                Instant::now() < deadline,
                "no second finished event: {:?}",
                agent.messages
            );
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            agent
                .messages
                .last()
                .unwrap()
                .content
                .contains("after send")
        );

        let cancelled = agent.run_calls(
            &[task_call("t4", "task_cancel", json!({"task_id": 1}))],
            &mut tui,
        );
        assert_eq!(cancelled[0].0.content, "cancelled subagent 1");
        let _ = std::fs::remove_dir_all(&root);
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

    #[test]
    fn task_isolate_requires_a_git_repository() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-task-nogit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut agent = test_agent(&root, None);
        agent
            .config
            .permissions
            .insert("task".to_owned(), Policy::Allow);
        agent.permissions = PermissionEngine::new(agent.config.clone());
        let mut tui = Tui::new();
        let outcomes = agent.run_calls(
            &[task_call(
                "t1",
                "task",
                json!({"prompt": "edit", "isolate": true}),
            )],
            &mut tui,
        );
        assert!(outcomes[0].0.is_error);
        assert!(
            outcomes[0].0.content.contains("requires a git repository"),
            "{}",
            outcomes[0].0.content
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn task_isolate_runs_in_worktree_and_keeps_branch() {
        let root = git_repo("foreground");
        std::fs::write(root.join("a.txt"), "dirty main tree\n").unwrap();
        let mut agent = test_agent(&root, None);
        let provider = Arc::new(ScriptedProvider {
            turns: Mutex::new(vec![
                vec![
                    StreamEvent::ToolCall(ToolCall {
                        id: "c1".to_owned(),
                        name: "read".to_owned(),
                        arguments: json!({"path": "a.txt"}).to_string(),
                    }),
                    StreamEvent::Done,
                ],
                vec![
                    StreamEvent::ToolCall(ToolCall {
                        id: "c2".to_owned(),
                        name: "write".to_owned(),
                        arguments: json!({"path": "b.txt", "content": "subagent\n"}).to_string(),
                    }),
                    StreamEvent::Done,
                ],
                vec![
                    StreamEvent::Text("done in worktree".to_owned()),
                    StreamEvent::Done,
                ],
            ]),
            delay: Duration::from_millis(1),
            requests: Mutex::new(Vec::new()),
        });
        agent.provider = provider.clone();
        for tool in ["task", "write"] {
            agent
                .config
                .permissions
                .insert(tool.to_owned(), Policy::Allow);
        }
        agent.permissions = PermissionEngine::new(agent.config.clone());
        let mut tui = Tui::new();
        let outcomes = agent.run_calls(
            &[task_call(
                "t1",
                "task",
                json!({"prompt": "edit b", "isolate": true}),
            )],
            &mut tui,
        );
        let outcome = &outcomes[0].0;
        assert!(!outcome.is_error, "{}", outcome.content);
        assert!(
            outcome.content.contains("done in worktree"),
            "{}",
            outcome.content
        );
        assert!(
            outcome.content.contains("branch tking-agent/"),
            "{}",
            outcome.content
        );
        assert!(outcome.content.contains("b.txt"), "{}", outcome.content);
        let requests = provider.requests.lock().unwrap();
        let tool_message = requests[1]
            .messages
            .iter()
            .find(|message| message.role == "tool")
            .unwrap();
        assert!(
            tool_message.content.contains("committed"),
            "{}",
            tool_message.content
        );
        assert!(
            !tool_message.content.contains("dirty main tree"),
            "{}",
            tool_message.content
        );
        drop(requests);
        assert!(!root.join("b.txt").exists(), "main tree stays untouched");
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "dirty main tree\n"
        );
        let branch = outcome
            .content
            .split_whitespace()
            .find(|word| word.starts_with("tking-agent/"))
            .unwrap()
            .to_owned();
        let exists = std::process::Command::new("git")
            .args(["rev-parse", "--verify", &format!("refs/heads/{branch}")])
            .current_dir(&root)
            .output()
            .unwrap();
        assert!(exists.status.success(), "branch {branch} must exist");
        let worktrees = git_run(&root, &["worktree", "list", "--porcelain"]);
        assert_eq!(
            worktrees
                .lines()
                .filter(|line| line.starts_with("worktree "))
                .count(),
            1,
            "{worktrees}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn task_isolate_error_removes_worktree_and_branch() {
        let root = git_repo("error");
        let mut agent = test_agent(&root, None);
        agent.provider = Arc::new(ScriptedProvider {
            turns: Mutex::new(Vec::new()),
            delay: Duration::from_millis(1),
            requests: Mutex::new(Vec::new()),
        });
        agent
            .config
            .permissions
            .insert("task".to_owned(), Policy::Allow);
        agent.permissions = PermissionEngine::new(agent.config.clone());
        let mut tui = Tui::new();
        let outcomes = agent.run_calls(
            &[task_call(
                "t1",
                "task",
                json!({"prompt": "edit", "isolate": true}),
            )],
            &mut tui,
        );
        assert!(outcomes[0].0.is_error, "{}", outcomes[0].0.content);
        assert!(
            outcomes[0].0.content.contains("no scripted turns left"),
            "{}",
            outcomes[0].0.content
        );
        let worktrees = git_run(&root, &["worktree", "list", "--porcelain"]);
        assert_eq!(
            worktrees
                .lines()
                .filter(|line| line.starts_with("worktree "))
                .count(),
            1,
            "{worktrees}"
        );
        let branches = git_run(&root, &["branch", "--list", "tking-agent/*"]);
        assert!(branches.is_empty(), "{branches}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn background_isolated_task_reports_branch_and_keeps_main_tree() {
        let root = git_repo("bg-agent");
        let mut agent = test_agent(&root, None);
        agent.provider = Arc::new(ScriptedProvider {
            turns: Mutex::new(vec![
                vec![
                    StreamEvent::ToolCall(ToolCall {
                        id: "c1".to_owned(),
                        name: "write".to_owned(),
                        arguments: json!({"path": "b.txt", "content": "bg\n"}).to_string(),
                    }),
                    StreamEvent::Done,
                ],
                vec![StreamEvent::Text("bg done".to_owned()), StreamEvent::Done],
            ]),
            delay: Duration::from_millis(1),
            requests: Mutex::new(Vec::new()),
        });
        for tool in ["task", "task_cancel", "write"] {
            agent
                .config
                .permissions
                .insert(tool.to_owned(), Policy::Allow);
        }
        agent.permissions = PermissionEngine::new(agent.config.clone());
        let mut tui = Tui::new();
        let started = agent.run_calls(
            &[task_call(
                "t1",
                "task",
                json!({"prompt": "bg edit", "background": true, "isolate": true}),
            )],
            &mut tui,
        );
        assert_eq!(started[0].0.content, "started background subagent 1");
        let deadline = Instant::now() + Duration::from_secs(10);
        while finished_events(&agent) == 0 {
            agent.drain_background_events(&mut tui).unwrap();
            assert!(
                Instant::now() < deadline,
                "no finished event: {:?}",
                agent.messages
            );
            thread::sleep(Duration::from_millis(20));
        }
        let event = agent.messages.last().unwrap().content.clone();
        assert!(
            event.contains("[background subagent 1 finished: done]"),
            "{event}"
        );
        assert!(event.contains("branch tking-agent/"), "{event}");
        assert!(event.contains("b.txt"), "{event}");
        assert!(!root.join("b.txt").exists(), "main tree untouched");
        let branch = event
            .split_whitespace()
            .find(|word| word.starts_with("tking-agent/"))
            .unwrap()
            .to_owned();
        let exists = std::process::Command::new("git")
            .args(["rev-parse", "--verify", &format!("refs/heads/{branch}")])
            .current_dir(&root)
            .output()
            .unwrap();
        assert!(exists.status.success(), "branch {branch} must exist");
        let worktrees = git_run(&root, &["worktree", "list", "--porcelain"]);
        assert_eq!(
            worktrees
                .lines()
                .filter(|line| line.starts_with("worktree "))
                .count(),
            1,
            "{worktrees}"
        );
        let cancelled = agent.run_calls(
            &[task_call("t2", "task_cancel", json!({"task_id": 1}))],
            &mut tui,
        );
        assert_eq!(cancelled[0].0.content, "cancelled subagent 1");
        let _ = std::fs::remove_dir_all(&root);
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

    #[test]
    fn task_isolate_merge_merges_branch_into_clean_main_tree() {
        let root = git_repo("merge-ok");
        let mut agent = test_agent(&root, None);
        agent.provider = scripted_write_provider("merged\n", "done in worktree");
        for tool in ["task", "write"] {
            agent
                .config
                .permissions
                .insert(tool.to_owned(), Policy::Allow);
        }
        agent.permissions = PermissionEngine::new(agent.config.clone());
        let mut tui = Tui::new();
        let outcomes = agent.run_calls(
            &[task_call(
                "t1",
                "task",
                json!({"prompt": "edit b", "isolate": true, "merge": true}),
            )],
            &mut tui,
        );
        let outcome = &outcomes[0].0;
        assert!(!outcome.is_error, "{}", outcome.content);
        assert!(
            outcome.content.contains("auto-merged"),
            "{}",
            outcome.content
        );
        assert!(
            outcome.content.contains("merged into"),
            "{}",
            outcome.content
        );
        assert_eq!(
            std::fs::read_to_string(root.join("b.txt")).unwrap().trim(),
            "merged"
        );
        let branches = git_run(&root, &["branch", "--list", "tking-agent/*"]);
        assert!(branches.is_empty(), "{branches}");
        let worktrees = git_run(&root, &["worktree", "list", "--porcelain"]);
        assert_eq!(
            worktrees
                .lines()
                .filter(|line| line.starts_with("worktree "))
                .count(),
            1,
            "{worktrees}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn task_isolate_merge_requires_clean_main_tree() {
        let root = git_repo("merge-dirty-start");
        std::fs::write(root.join("a.txt"), "dirty\n").unwrap();
        let mut agent = test_agent(&root, None);
        let provider = scripted_write_provider("never\n", "never");
        agent.provider = provider.clone();
        for tool in ["task", "write"] {
            agent
                .config
                .permissions
                .insert(tool.to_owned(), Policy::Allow);
        }
        agent.permissions = PermissionEngine::new(agent.config.clone());
        let mut tui = Tui::new();
        let outcomes = agent.run_calls(
            &[task_call(
                "t1",
                "task",
                json!({"prompt": "edit b", "isolate": true, "merge": true}),
            )],
            &mut tui,
        );
        assert!(outcomes[0].0.is_error);
        assert!(
            outcomes[0].0.content.contains("clean working tree"),
            "{}",
            outcomes[0].0.content
        );
        assert!(provider.requests.lock().unwrap().is_empty());
        let branches = git_run(&root, &["branch", "--list", "tking-agent/*"]);
        assert!(branches.is_empty(), "{branches}");
        let _ = std::fs::remove_dir_all(&root);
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

    #[test]
    fn task_isolate_merge_failure_keeps_branch_and_reports_stat() {
        let root = git_repo("merge-fail");
        let mut agent = test_agent(&root, None);
        agent.provider = Arc::new(DirtyingProvider {
            root: root.clone(),
            turns: Mutex::new(vec![
                vec![
                    StreamEvent::ToolCall(ToolCall {
                        id: "c1".to_owned(),
                        name: "write".to_owned(),
                        arguments: json!({"path": "b.txt", "content": "race\n"}).to_string(),
                    }),
                    StreamEvent::Done,
                ],
                vec![
                    StreamEvent::Text("done in worktree".to_owned()),
                    StreamEvent::Done,
                ],
            ]),
        });
        for tool in ["task", "write"] {
            agent
                .config
                .permissions
                .insert(tool.to_owned(), Policy::Allow);
        }
        agent.permissions = PermissionEngine::new(agent.config.clone());
        let mut tui = Tui::new();
        let outcomes = agent.run_calls(
            &[task_call(
                "t1",
                "task",
                json!({"prompt": "edit b", "isolate": true, "merge": true}),
            )],
            &mut tui,
        );
        let outcome = &outcomes[0].0;
        assert!(!outcome.is_error, "{}", outcome.content);
        assert!(
            outcome.content.contains("merge failed"),
            "{}",
            outcome.content
        );
        assert!(
            outcome.content.contains("clean working tree"),
            "{}",
            outcome.content
        );
        assert!(outcome.content.contains("b.txt"), "{}", outcome.content);
        let branch = outcome
            .content
            .split_whitespace()
            .find(|word| word.starts_with("tking-agent/"))
            .unwrap()
            .to_owned();
        let exists = std::process::Command::new("git")
            .args(["rev-parse", "--verify", &format!("refs/heads/{branch}")])
            .current_dir(&root)
            .output()
            .unwrap();
        assert!(exists.status.success(), "branch {branch} must be kept");
        assert!(!root.join("b.txt").exists());
        let worktrees = git_run(&root, &["worktree", "list", "--porcelain"]);
        assert_eq!(
            worktrees
                .lines()
                .filter(|line| line.starts_with("worktree "))
                .count(),
            1,
            "{worktrees}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn background_isolated_merge_merges_into_main_tree() {
        let root = git_repo("bg-merge");
        let mut agent = test_agent(&root, None);
        agent.provider = scripted_write_provider("bg merged\n", "bg done");
        for tool in ["task", "task_cancel", "write"] {
            agent
                .config
                .permissions
                .insert(tool.to_owned(), Policy::Allow);
        }
        agent.permissions = PermissionEngine::new(agent.config.clone());
        let mut tui = Tui::new();
        let started = agent.run_calls(
            &[task_call(
                "t1",
                "task",
                json!({
                    "prompt": "bg edit",
                    "background": true,
                    "isolate": true,
                    "merge": true
                }),
            )],
            &mut tui,
        );
        assert_eq!(started[0].0.content, "started background subagent 1");
        let deadline = Instant::now() + Duration::from_secs(10);
        while finished_events(&agent) == 0 {
            agent.drain_background_events(&mut tui).unwrap();
            assert!(
                Instant::now() < deadline,
                "no finished event: {:?}",
                agent.messages
            );
            thread::sleep(Duration::from_millis(20));
        }
        let event = agent.messages.last().unwrap().content.clone();
        assert!(
            event.contains("[background subagent 1 finished: done]"),
            "{event}"
        );
        assert!(event.contains("auto-merged"), "{event}");
        assert_eq!(
            std::fs::read_to_string(root.join("b.txt")).unwrap().trim(),
            "bg merged"
        );
        let branches = git_run(&root, &["branch", "--list", "tking-agent/*"]);
        assert!(branches.is_empty(), "{branches}");
        let worktrees = git_run(&root, &["worktree", "list", "--porcelain"]);
        assert_eq!(
            worktrees
                .lines()
                .filter(|line| line.starts_with("worktree "))
                .count(),
            1,
            "{worktrees}"
        );
        let cancelled = agent.run_calls(
            &[task_call("t2", "task_cancel", json!({"task_id": 1}))],
            &mut tui,
        );
        assert_eq!(cancelled[0].0.content, "cancelled subagent 1");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn pre_tool_hook_blocks_the_call_with_its_output_as_reason() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-hook-pre-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut agent = test_agent(&root, None);
        agent
            .config
            .permissions
            .insert("shell".to_owned(), Policy::Allow);
        agent.config.hooks.pre_tool.push(HookConfig {
            matcher: "shell".to_owned(),
            command: "echo blocked by policy & exit /b 3".to_owned(),
            timeout_ms: 5_000,
        });
        agent.permissions = PermissionEngine::new(agent.config.clone());
        let mut tui = Tui::new();
        let outcomes = agent.run_calls(
            &[task_call("h1", "shell", json!({"command": "echo ran"}))],
            &mut tui,
        );
        let outcome = &outcomes[0].0;
        assert!(outcome.is_error, "{}", outcome.content);
        assert!(
            outcome
                .content
                .contains("blocked by pre_tool hook (exit 3)"),
            "{}",
            outcome.content
        );
        assert!(
            outcome.content.contains("blocked by policy"),
            "{}",
            outcome.content
        );
        assert!(!outcome.content.contains("ran"), "{}", outcome.content);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn pre_tool_hook_keeps_quoted_arguments_and_non_ascii_output() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-hook-quote-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut agent = test_agent(&root, None);
        agent
            .config
            .permissions
            .insert("shell".to_owned(), Policy::Allow);
        agent.config.hooks.pre_tool.push(HookConfig {
            matcher: "shell".to_owned(),
            command: "echo \"quoted ok\" & powershell -NoProfile -Command \"[Console]::OpenStandardOutput().Write([byte[]](0x8f,0xe0,0xa8,0xa2,0xa5,0xe2),0,6)\" & exit /b 1".to_owned(),
            timeout_ms: 5_000,
        });
        agent.permissions = PermissionEngine::new(agent.config.clone());
        let mut tui = Tui::new();
        let outcomes = agent.run_calls(
            &[task_call("h4", "shell", json!({"command": "echo ran"}))],
            &mut tui,
        );
        let content = &outcomes[0].0.content;
        assert!(outcomes[0].0.is_error, "{content}");
        assert!(content.contains("\"quoted ok\""), "{content}");
        assert!(!content.contains("\\\"quoted ok\\\""), "{content}");
        assert!(content.contains("Привет"), "{content}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn pre_tool_hook_timeout_kills_the_process_tree() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-hook-timeout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let pid = std::process::id();
        let marker = format!("started-{pid}.txt");
        let mut agent = test_agent(&root, None);
        agent
            .config
            .permissions
            .insert("shell".to_owned(), Policy::Allow);
        agent.config.hooks.pre_tool.push(HookConfig {
            matcher: "shell".to_owned(),
            command: format!("cmd /C \"echo started > {marker} & ping -n 30 127.0.0.99 >nul\""),
            timeout_ms: 2_000,
        });
        agent.permissions = PermissionEngine::new(agent.config.clone());
        let mut tui = Tui::new();
        let started = Instant::now();
        let outcomes = agent.run_calls(
            &[task_call("h2", "shell", json!({"command": "echo ran"}))],
            &mut tui,
        );
        let outcome = &outcomes[0].0;
        assert!(outcome.is_error, "{}", outcome.content);
        assert!(
            outcome
                .content
                .contains("blocked by pre_tool hook: timed out after 2000 ms"),
            "{}",
            outcome.content
        );
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(
            root.join(&marker).exists(),
            "the grandchild did not start before the timeout"
        );
        let script = format!(
            "$left = @(Get-CimInstance Win32_Process | Where-Object {{ $_.CommandLine -like ('*started-' + '{pid}' + '.txt*') -and $_.ProcessId -ne $PID }} | ForEach-Object {{ $_.ProcessId.ToString() + ' ' + $_.Name }}); Write-Output ($left -join ';')"
        );
        let probe = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &script])
            .output()
            .unwrap();
        let remaining = String::from_utf8_lossy(&probe.stdout).trim().to_owned();
        assert!(
            remaining.is_empty(),
            "processes survived the hook timeout: {remaining}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn post_tool_hook_receives_the_tool_result() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-hook-post-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut agent = test_agent(&root, None);
        agent
            .config
            .permissions
            .insert("shell".to_owned(), Policy::Allow);
        agent.config.hooks.post_tool.push(HookConfig {
            matcher: "shell".to_owned(),
            command: "findstr post_tool > hook.json".to_owned(),
            timeout_ms: 5_000,
        });
        agent.permissions = PermissionEngine::new(agent.config.clone());
        let mut tui = Tui::new();
        let outcomes = agent.run_calls(
            &[task_call(
                "h3",
                "shell",
                json!({"command": "echo hello-from-tool"}),
            )],
            &mut tui,
        );
        assert!(!outcomes[0].0.is_error, "{}", outcomes[0].0.content);
        let payload = std::fs::read_to_string(root.join("hook.json")).unwrap();
        assert!(payload.contains("\"hook\":\"post_tool\""), "{payload}");
        assert!(payload.contains("\"tool\":\"shell\""), "{payload}");
        assert!(payload.contains("\"ok\":true"), "{payload}");
        assert!(payload.contains("hello-from-tool"), "{payload}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn custom_command_expands_arguments_and_runs_a_turn() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-custom-cmd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut agent = test_agent(&root, None);
        let provider = Arc::new(ScriptedProvider {
            turns: Mutex::new(vec![vec![
                StreamEvent::Text("reviewed".to_owned()),
                StreamEvent::Done,
            ]]),
            delay: Duration::from_millis(1),
            requests: Mutex::new(Vec::new()),
        });
        agent.provider = provider.clone();
        let mut tui = Tui::new();
        tui.custom_commands = vec![slash::CustomCommand {
            name: "review".to_owned(),
            description: "Review changes".to_owned(),
            template: "Look at $ARGUMENTS and report.".to_owned(),
        }];
        assert!(agent.handle_slash("/Review src/lib.rs", &mut tui));
        assert!(
            agent
                .messages
                .iter()
                .any(|message| message.content == "Look at src/lib.rs and report."),
            "{:?}",
            agent.messages
        );
        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(
            requests[0]
                .messages
                .iter()
                .any(|message| message.content == "Look at src/lib.rs and report.")
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
