#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlashCommand {
    Model(Option<String>),
    Clear,
    Resume(Option<String>),
    Fork(Option<String>),
    Attach,
    Open(Option<String>),
    Panes,
    Focus(Option<String>),
    Type(Option<String>),
    Plan,
    Remember(String),
    Todos,
    Usage,
    Help,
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
        name: "resume",
        args: "[query]",
        description: "list, search or load a session",
        group: "Session",
    },
    CommandInfo {
        name: "fork",
        args: "[id]",
        description: "branch a session into a new one",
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
        "resume" => SlashCommand::Resume(argument),
        "fork" => SlashCommand::Fork(argument),
        "attach" => SlashCommand::Attach,
        "open" => SlashCommand::Open(argument),
        "panes" => SlashCommand::Panes,
        "focus" => SlashCommand::Focus(argument),
        "type" => SlashCommand::Type(argument),
        "plan" => SlashCommand::Plan,
        "remember" => SlashCommand::Remember(argument.unwrap_or_default()),
        "todos" => SlashCommand::Todos,
        "usage" => SlashCommand::Usage,
        "help" => SlashCommand::Help,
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
        assert_eq!(
            parse("/resume abc"),
            Some(SlashCommand::Resume(Some("abc".to_owned())))
        );
        assert_eq!(parse("/fork"), Some(SlashCommand::Fork(None)));
        assert_eq!(
            parse("/fork 123"),
            Some(SlashCommand::Fork(Some("123".to_owned())))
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
        assert_eq!(parse("plain text"), None);
        assert_eq!(
            parse("/what"),
            Some(SlashCommand::Unknown("what".to_owned()))
        );
    }

    #[test]
    fn help_is_grouped_and_aligned() {
        let text = help();
        assert!(text.contains("Session\n"));
        assert!(text.contains("  /model [name]"));
        assert!(text.contains("  /clear "));
        assert!(text.contains("Workspace\n"));
        assert!(text.contains("Info\n"));
        for command in COMMANDS {
            assert!(text.contains(&format!("/{}", command.name)));
        }
    }
}
