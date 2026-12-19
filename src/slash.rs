use std::fs;
use std::path::{Path, PathBuf};

use crate::config;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomCommand {
    pub name: String,
    pub description: String,
    pub template: String,
}

impl CustomCommand {
    pub fn expand(&self, arguments: &str) -> String {
        self.template.replace("$ARGUMENTS", arguments)
    }
}

pub fn commands_dir() -> PathBuf {
    config::home().join("commands")
}

/// Loads `*.md` files from `dir` as user slash commands: the lowercased file
/// stem is the name (built-in names win), the first `# heading` line is the
/// description and the whole file is the prompt template with `$ARGUMENTS`
/// replaced by the text typed after the command name.
pub fn load_custom_from(dir: &Path) -> Vec<CustomCommand> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut commands = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let is_markdown = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md"));
        if !is_markdown {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        let name = stem.trim().to_lowercase();
        let invokable = !name.is_empty()
            && name
                .chars()
                .all(|ch| ch.is_alphanumeric() || ch == '-' || ch == '_');
        if !invokable || COMMANDS.iter().any(|command| command.name == name) {
            continue;
        }
        let Ok(template) = fs::read_to_string(&path) else {
            continue;
        };
        let template = template.trim().to_owned();
        if template.is_empty() {
            continue;
        }
        let description = template
            .lines()
            .find_map(|line| line.strip_prefix("# "))
            .map(|line| line.trim().to_owned())
            .unwrap_or_else(|| "custom command".to_owned());
        commands.push(CustomCommand {
            name,
            description,
            template,
        });
    }
    commands.sort_by(|a, b| a.name.cmp(&b.name));
    commands.dedup_by(|a, b| a.name == b.name);
    commands
}

pub fn load_custom() -> Vec<CustomCommand> {
    load_custom_from(&commands_dir())
}

/// The text typed after the command name, trimmed.
pub fn arguments(line: &str) -> &str {
    let line = line.trim();
    let rest = line.strip_prefix('/').unwrap_or(line);
    match rest.split_once(char::is_whitespace) {
        Some((_, argument)) => argument.trim(),
        None => "",
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlashCommand {
    Model(Option<String>),
    Clear,
    Compact,
    Resume(Option<String>),
    Sessions(Option<String>),
    Fork(Option<String>),
    Rename(Option<String>),
    Delete(Option<String>),
    Pin(Option<String>),
    Attach,
    Open(Option<String>),
    Panes,
    Focus(Option<String>),
    Type(Option<String>),
    Fullscreen,
    Plan,
    Remember(String),
    Todos,
    Usage,
    Help,
    Exit,
    Unknown(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandInfo {
    pub name: &'static str,
    pub args: &'static str,
    pub description: &'static str,
    pub group: &'static str,
}

pub const COMMANDS: &[CommandInfo] = &[
    CommandInfo {
        name: "model",
        args: "[name]",
        description: "list or switch provider or profile",
        group: "Session",
    },
    CommandInfo {
        name: "clear",
        args: "",
        description: "start a new session",
        group: "Session",
    },
    CommandInfo {
        name: "compact",
        args: "",
        description: "summarize older messages now",
        group: "Session",
    },
    CommandInfo {
        name: "resume",
        args: "[query]",
        description: "list, search or load a session",
        group: "Session",
    },
    CommandInfo {
        name: "sessions",
        args: "[query]",
        description: "browse sessions with a live filter",
        group: "Session",
    },
    CommandInfo {
        name: "fork",
        args: "[id]",
        description: "branch a session into a new one",
        group: "Session",
    },
    CommandInfo {
        name: "rename",
        args: "<title>",
        description: "title the current session",
        group: "Session",
    },
    CommandInfo {
        name: "delete",
        args: "<id> [--yes]",
        description: "delete a session",
        group: "Session",
    },
    CommandInfo {
        name: "pin",
        args: "[id]",
        description: "pin or unpin a session",
        group: "Session",
    },
    CommandInfo {
        name: "attach",
        args: "",
        description: "re-read the linked pane context",
        group: "Workspace",
    },
    CommandInfo {
        name: "open",
        args: "<path>",
        description: "open a path in a new tking pane",
        group: "Workspace",
    },
    CommandInfo {
        name: "panes",
        args: "",
        description: "list tking panes",
        group: "Workspace",
    },
    CommandInfo {
        name: "focus",
        args: "<id>",
        description: "focus a tking pane",
        group: "Workspace",
    },
    CommandInfo {
        name: "type",
        args: "<text>",
        description: "type text into the linked pane",
        group: "Workspace",
    },
    CommandInfo {
        name: "fullscreen",
        args: "",
        description: "zoom the agent pane (fullscreen)",
        group: "Workspace",
    },
    CommandInfo {
        name: "plan",
        args: "",
        description: "toggle plan mode",
        group: "Workspace",
    },
    CommandInfo {
        name: "remember",
        args: "text",
        description: "save a project memory note",
        group: "Workspace",
    },
    CommandInfo {
        name: "todos",
        args: "",
        description: "show the session todo list",
        group: "Info",
    },
    CommandInfo {
        name: "usage",
        args: "",
        description: "show tokens and cost",
        group: "Info",
    },
    CommandInfo {
        name: "help",
        args: "",
        description: "this help",
        group: "Info",
    },
    CommandInfo {
        name: "exit",
        args: "",
        description: "leave the agent",
        group: "Info",
    },
];

pub fn parse(line: &str) -> Option<SlashCommand> {
    let line = line.trim();
    let rest = line.strip_prefix('/')?;
    let (name, argument) = match rest.split_once(char::is_whitespace) {
        Some((name, argument)) => (name, argument.trim()),
        None => (rest, ""),
    };
    let argument = if argument.is_empty() {
        None
    } else {
        Some(argument.to_owned())
    };
    Some(match name {
        "model" => SlashCommand::Model(argument),
        "clear" => SlashCommand::Clear,
        "compact" => SlashCommand::Compact,
        "resume" => SlashCommand::Resume(argument),
        "sessions" => SlashCommand::Sessions(argument),
        "fork" => SlashCommand::Fork(argument),
        "rename" => SlashCommand::Rename(argument),
        "delete" => SlashCommand::Delete(argument),
        "pin" => SlashCommand::Pin(argument),
        "attach" => SlashCommand::Attach,
        "open" => SlashCommand::Open(argument),
        "panes" => SlashCommand::Panes,
        "focus" => SlashCommand::Focus(argument),
        "type" => SlashCommand::Type(argument),
        "fullscreen" => SlashCommand::Fullscreen,
        "plan" => SlashCommand::Plan,
        "remember" => SlashCommand::Remember(argument.unwrap_or_default()),
        "todos" => SlashCommand::Todos,
        "usage" => SlashCommand::Usage,
        "help" => SlashCommand::Help,
        "exit" | "quit" => SlashCommand::Exit,
        other => SlashCommand::Unknown(other.to_owned()),
    })
}

pub fn help() -> String {
    let mut out = String::new();
    let mut group = "";
    for command in COMMANDS {
        if command.group != group {
            if !group.is_empty() {
                out.push('\n');
            }
            group = command.group;
            out.push_str(group);
            out.push('\n');
        }
        let usage = if command.args.is_empty() {
            format!("/{}", command.name)
        } else {
            format!("/{} {}", command.name, command.args)
        };
        out.push_str(&format!("  {usage:<14} {}\n", command.description));
    }
    out
}

/// Built-in help plus a `Custom` group when user commands exist.
pub fn help_with(custom: &[CustomCommand]) -> String {
    let mut out = help();
    if custom.is_empty() {
        return out;
    }
    out.push_str("\nCustom\n");
    for command in custom {
        let usage = if command.template.contains("$ARGUMENTS") {
            format!("/{} [args]", command.name)
        } else {
            format!("/{}", command.name)
        };
        out.push_str(&format!("  {usage:<14} {}\n", command.description));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_known_slash_commands() {
        assert_eq!(parse("/model"), Some(SlashCommand::Model(None)));
        assert_eq!(
            parse("/model anthropic"),
            Some(SlashCommand::Model(Some("anthropic".to_owned())))
        );
        assert_eq!(parse("/clear"), Some(SlashCommand::Clear));
        assert_eq!(parse("/compact"), Some(SlashCommand::Compact));
        assert_eq!(
            parse("/resume abc"),
            Some(SlashCommand::Resume(Some("abc".to_owned())))
        );
        assert_eq!(parse("/fork"), Some(SlashCommand::Fork(None)));
        assert_eq!(parse("/sessions"), Some(SlashCommand::Sessions(None)));
        assert_eq!(
            parse("/sessions auth"),
            Some(SlashCommand::Sessions(Some("auth".to_owned())))
        );
        assert_eq!(
            parse("/fork 123"),
            Some(SlashCommand::Fork(Some("123".to_owned())))
        );
        assert_eq!(
            parse("/rename auth cleanup"),
            Some(SlashCommand::Rename(Some("auth cleanup".to_owned())))
        );
        assert_eq!(
            parse("/delete 123 --yes"),
            Some(SlashCommand::Delete(Some("123 --yes".to_owned())))
        );
        assert_eq!(parse("/pin"), Some(SlashCommand::Pin(None)));
        assert_eq!(
            parse("/pin 123"),
            Some(SlashCommand::Pin(Some("123".to_owned())))
        );
        assert_eq!(
            parse("/remember hello world"),
            Some(SlashCommand::Remember("hello world".to_owned()))
        );
        assert_eq!(parse("/todos"), Some(SlashCommand::Todos));
        assert_eq!(
            parse("/open src/lib.rs"),
            Some(SlashCommand::Open(Some("src/lib.rs".to_owned())))
        );
        assert_eq!(parse("/panes"), Some(SlashCommand::Panes));
        assert_eq!(
            parse("/focus 3"),
            Some(SlashCommand::Focus(Some("3".to_owned())))
        );
        assert_eq!(
            parse("/type echo hello world"),
            Some(SlashCommand::Type(Some("echo hello world".to_owned())))
        );
        assert_eq!(parse("/fullscreen"), Some(SlashCommand::Fullscreen));
        assert_eq!(parse("plain text"), None);
        assert_eq!(
            parse("/what"),
            Some(SlashCommand::Unknown("what".to_owned()))
        );
        assert_eq!(parse("/exit"), Some(SlashCommand::Exit));
        assert_eq!(parse("/quit"), Some(SlashCommand::Exit));
    }

    #[test]
    fn help_is_grouped_and_aligned() {
        let text = help();
        assert!(text.contains("Session\n"));
        assert!(text.contains("  /model [name]"));
        assert!(text.contains("  /clear "));
        assert!(text.contains("  /compact "));
        assert!(text.contains("Workspace\n"));
        assert!(text.contains("Info\n"));
        for command in COMMANDS {
            assert!(text.contains(&format!("/{}", command.name)));
        }
    }

    #[test]
    fn custom_commands_load_from_markdown_and_expand_arguments() {
        let dir = std::env::temp_dir().join(format!("tking-agent-commands-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("review.md"),
            "# Review changes\nLook at $ARGUMENTS and report.\n",
        )
        .unwrap();
        fs::write(dir.join("notes.md"), "Summarize the open notes.\n").unwrap();
        fs::write(dir.join("model.md"), "Shadows a built-in.\n").unwrap();
        fs::write(dir.join("empty.md"), "  \n").unwrap();
        fs::write(dir.join("My Review.md"), "Has a space.\n").unwrap();
        fs::write(dir.join("Dup.md"), "Duplicate name.\n").unwrap();
        fs::write(dir.join("dup.md"), "Duplicate name.\n").unwrap();
        fs::write(dir.join("skip.txt"), "Not markdown.\n").unwrap();

        let commands = load_custom_from(&dir);
        let names: Vec<&str> = commands
            .iter()
            .map(|command| command.name.as_str())
            .collect();
        assert_eq!(names, vec!["dup", "notes", "review"]);
        assert_eq!(commands[0].description, "custom command");
        assert_eq!(commands[1].description, "custom command");
        assert_eq!(commands[2].description, "Review changes");
        assert_eq!(
            commands[2].expand("src/lib.rs"),
            "# Review changes\nLook at src/lib.rs and report."
        );
        assert_eq!(commands[1].expand("ignored"), "Summarize the open notes.");

        let text = help_with(&commands);
        assert!(text.contains("Custom\n"));
        assert!(text.contains("  /review [args] Review changes"));
        assert!(text.contains("  /notes "));
        assert_eq!(help_with(&[]), help());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn arguments_returns_text_after_the_command_name() {
        assert_eq!(arguments("/review src/lib.rs"), "src/lib.rs");
        assert_eq!(arguments("/review"), "");
        assert_eq!(arguments("/review   two words  "), "two words");
    }
}
