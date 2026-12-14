#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlashCommand {
    Model(Option<String>),
    Clear,
    Resume(Option<String>),
    Attach,
    Plan,
    Remember(String),
    Usage,
    Help,
    Unknown(String),
}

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
        "attach" => SlashCommand::Attach,
        "plan" => SlashCommand::Plan,
        "remember" => SlashCommand::Remember(argument.unwrap_or_default()),
        "usage" => SlashCommand::Usage,
        "help" => SlashCommand::Help,
        other => SlashCommand::Unknown(other.to_owned()),
    })
}

pub fn help() -> &'static str {
    "/model [name]  list or switch provider\n/clear         start a new session\n/resume [id]   list or load a session\n/attach        re-read the linked pane context\n/plan          toggle plan mode\n/remember text save a memory note\n/usage         show tokens and cost\n/help          this help"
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
        assert_eq!(
            parse("/remember hello world"),
            Some(SlashCommand::Remember("hello world".to_owned()))
        );
        assert_eq!(parse("plain text"), None);
        assert_eq!(
            parse("/what"),
            Some(SlashCommand::Unknown("what".to_owned()))
        );
    }
}
