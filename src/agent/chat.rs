use std::path::Path;

use serde_json::Value;

use crate::memory;
use crate::session::{self, Session, SessionInfo};
use crate::slash::{self, SlashCommand};
use crate::tools::{self, TodoItem, TodoStatus};
use crate::tui::{self, InputAction, PickerItem, Tui};

use super::Agent;

impl Agent {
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

    pub(super) fn open_in_tking(&mut self, path: Option<&str>) -> Result<String, String> {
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

    pub(super) fn list_tking_panes(&mut self) -> Result<String, String> {
        let Some(bridge) = self.bridge.as_mut() else {
            return Err("no tking bridge (run the agent inside tking)".to_owned());
        };
        let value = bridge.workspace_list()?;
        Ok(format_panes(&value))
    }

    pub(super) fn focus_tking_pane(&mut self, id: Option<&str>) -> Result<String, String> {
        let id = id.ok_or_else(|| "usage: /focus <pane id>".to_owned())?;
        let pane: u64 = id.parse().map_err(|_| format!("invalid pane id `{id}`"))?;
        let Some(bridge) = self.bridge.as_mut() else {
            return Err("no tking bridge (run the agent inside tking)".to_owned());
        };
        let pane = bridge.workspace_focus(pane)?;
        Ok(format!("focused pane {pane}"))
    }

    pub(super) fn type_in_tking_pane(&mut self, text: Option<&str>) -> Result<String, String> {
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
            SlashCommand::Fullscreen => match self.request_fullscreen() {
                Ok(true) => tui.print_line("opened a fullscreen pane"),
                Ok(false) => tui.print_line("zoomed the agent pane (fullscreen)"),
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
            SlashCommand::Exit => {
                self.quit_requested = true;
            }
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

pub(super) const PLAN_OPTIONS: [&str; 3] = ["Accept plan", "Edit plan", "Cancel"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PlanChoice {
    Accept,
    Edit,
    Cancel,
}

pub(super) fn apply_plan_choice(plan_mode: &mut bool, index: Option<usize>) -> PlanChoice {
    match index {
        Some(0) => {
            *plan_mode = false;
            PlanChoice::Accept
        }
        Some(1) => PlanChoice::Edit,
        _ => PlanChoice::Cancel,
    }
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

pub(super) fn session_picker_items(list: &[SessionInfo]) -> Vec<PickerItem> {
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
