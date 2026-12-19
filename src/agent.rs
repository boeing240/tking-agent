mod chat;
mod compact;
mod hooks;
mod prompt;
mod task;
mod turn;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

use crate::bridge::Bridge;
use crate::config::{self, Config};
use crate::lsp::LspManager;
use crate::mcp::McpManager;
use crate::permission::PermissionEngine;
use crate::provider::{self, Message, Provider};
use crate::session::Session;
use crate::tools::{BackgroundTasks, PersistentShell, TodoItem};
use crate::tui::Tui;
use crate::usage::Usage;

pub use chat::{
    display_sessions, find_ci_matches, format_context, format_panes, input_action_name,
    normalize_whitespace, quote_selection, todo_badge, truncate_chars, welcome,
};
pub use prompt::is_read_only;
pub use turn::should_notify;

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
    pub fullscreen: bool,
}

/// True when the agent was started by tking in agent-mode: `--agent-mode`
/// or `TKING_AGENT_MODE=1`. The pane owns the screen and sends input.
pub fn agent_mode_from_env() -> bool {
    std::env::var("TKING_AGENT_MODE").is_ok_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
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
    /// Result of the --fullscreen / TKING_FULLSCREEN=1 request made at
    /// startup: Some(Ok(opened)) or the error to show once the UI is up.
    pub startup_fullscreen: Option<Result<bool, String>>,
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
            startup_fullscreen: None,
            session_allow: HashSet::new(),
        };
        agent.mcp.list_tools();
        debug_log("mcp tools listed");
        if options.fullscreen {
            agent.startup_fullscreen = Some(agent.request_fullscreen());
        }
        Ok(agent)
    }

    /// Asks tking for fullscreen: zooms the agent's pane, or opens a
    /// fullscreen pane when the bridge has no pane. Returns whether a new
    /// pane was opened. Fails without a tking bridge.
    pub fn request_fullscreen(&mut self) -> Result<bool, String> {
        let Some(bridge) = self.bridge.as_mut() else {
            return Err("no tking bridge (run the agent inside tking)".to_owned());
        };
        bridge.request_fullscreen().map(|(_, opened)| opened)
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

    pub(super) fn switch_model(&mut self, name: &str, tui: &mut Tui) {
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
        let mut events: Vec<Value> = {
            let Some(bridge) = self.bridge.as_ref() else {
                return false;
            };
            let mut list = Vec::new();
            while let Some(event) = bridge.poll_event() {
                list.push(event);
            }
            list
        };
        events.extend(tui.frontend.take_events());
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

    pub fn shutdown(&mut self) {
        self.background.kill_all();
        self.mcp.stop_all();
        self.lsp.stop_all();
    }

    pub(super) fn model_choices(&self) -> Vec<(String, String)> {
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
}
