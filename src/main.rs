use std::collections::VecDeque;
use std::io::BufRead;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use agent::config;
use agent::frontend::{BridgeFrontend, Input, StdFrontend};
use agent::tui::{InputAction, KeyInput, Tui};
use agent::{Agent, Options, slash};
use crossterm::event::{KeyEvent, KeyEventKind};

const HELP: &str = "\
Usage: agent [options]

Options:
  -c, --continue          resume the latest session for this project
      --resume <id|query> resume a session by id or search query
      --new               start a new session (default)
      --list              list this project's sessions and exit
      --plan              start in plan mode (read-only tools until accepted)
      --fullscreen        ask tking to zoom the agent pane at startup
      --agent-mode        run inside a tking pane (frames/input over the bridge)
      --config <path>     use a config file instead of %APPDATA%\\tking-agent\\config.json
      --set-key <name>    read an API key from stdin and store it in Windows Credential Manager
      --delete-key <name> remove a stored API key
      --once <prompt>     run one turn without the interactive UI and exit
  -h, --help              show this help
  -V, --version           print the version
";

#[derive(Debug)]
struct ParsedArgs {
    config_path: PathBuf,
    continue_session: bool,
    resume: Option<String>,
    new_session: bool,
    plan_mode: bool,
    fullscreen: bool,
    agent_mode: bool,
    list_sessions: bool,
    once: Option<String>,
    set_key: Option<String>,
    delete_key: Option<String>,
    show_help: bool,
    show_version: bool,
}

impl ParsedArgs {
    fn options(&self) -> Options {
        Options {
            config_path: self.config_path.clone(),
            continue_session: self.continue_session,
            resume: self.resume.clone(),
            plan_mode: self.plan_mode,
            fullscreen: self.fullscreen,
        }
    }
}

fn parse_args<I: Iterator<Item = String>>(
    mut args: I,
    config_path: PathBuf,
) -> Result<ParsedArgs, String> {
    let mut parsed = ParsedArgs {
        config_path,
        continue_session: false,
        resume: None,
        new_session: false,
        plan_mode: false,
        fullscreen: fullscreen_from_env(),
        agent_mode: agent::agent_mode_from_env(),
        list_sessions: false,
        once: None,
        set_key: None,
        delete_key: None,
        show_help: false,
        show_version: false,
    };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => parsed.show_help = true,
            "-V" | "--version" => parsed.show_version = true,
            "-c" | "--continue" => parsed.continue_session = true,
            "--resume" => {
                let query = args
                    .next()
                    .ok_or_else(|| "--resume needs a session id or query".to_owned())?;
                if query.trim().is_empty() {
                    return Err("--resume needs a non-empty session id or query".to_owned());
                }
                parsed.resume = Some(query);
            }
            "--new" => parsed.new_session = true,
            "--list" => parsed.list_sessions = true,
            "--plan" => parsed.plan_mode = true,
            "--fullscreen" => parsed.fullscreen = true,
            "--agent-mode" => parsed.agent_mode = true,
            "--config" => {
                let path = args
                    .next()
                    .ok_or_else(|| "--config needs a path".to_owned())?;
                parsed.config_path = PathBuf::from(path);
            }
            "--set-key" => {
                parsed.set_key = Some(
                    args.next()
                        .ok_or_else(|| "--set-key needs a provider name".to_owned())?,
                );
            }
            "--delete-key" => {
                parsed.delete_key = Some(
                    args.next()
                        .ok_or_else(|| "--delete-key needs a provider name".to_owned())?,
                );
            }
            "--once" | "--prompt" => {
                parsed.once = Some(
                    args.next()
                        .ok_or_else(|| "--once needs a prompt".to_owned())?,
                );
            }
            other => return Err(format!("unknown argument `{other}`; try --help")),
        }
    }
    Ok(parsed)
}

/// `TKING_FULLSCREEN=1` (or `true`/`yes`/`on`) starts in fullscreen like `--fullscreen`.
fn fullscreen_from_env() -> bool {
    std::env::var("TKING_FULLSCREEN").is_ok_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

fn validate_args(parsed: &ParsedArgs) -> Result<(), String> {
    if parsed.new_session && (parsed.continue_session || parsed.resume.is_some()) {
        return Err("--new cannot be combined with --continue or --resume".to_owned());
    }
    if parsed.resume.is_some() && parsed.continue_session {
        return Err("--resume cannot be combined with --continue".to_owned());
    }
    if parsed.list_sessions
        && (parsed.continue_session || parsed.resume.is_some() || parsed.new_session)
    {
        return Err("--list cannot be combined with --continue, --resume or --new".to_owned());
    }
    Ok(())
}

fn main() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        agent::debug_log(&format!("panic: {info}"));
        default_hook(info);
    }));
    if let Err(err) = run() {
        agent::debug_log(&format!("error: {err}"));
        eprintln!("agent: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let parsed = parse_args(std::env::args().skip(1), config::config_path())?;
    if parsed.show_help {
        print!("{HELP}");
        return Ok(());
    }
    if parsed.show_version {
        println!("agent {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    validate_args(&parsed)?;
    if parsed.list_sessions {
        let mut bridge = agent::bridge::Bridge::connect_from_env()?;
        let root = agent::resolve_root(bridge.as_mut());
        let sessions = agent::display_sessions(&root);
        print!("{}", agent::session::format_table(&sessions));
        return Ok(());
    }
    if let Some(provider) = &parsed.set_key {
        let mut line = String::new();
        std::io::stdin()
            .lock()
            .read_line(&mut line)
            .map_err(|err| err.to_string())?;
        let secret = line.trim().to_owned();
        if secret.is_empty() {
            return Err("empty key; nothing stored".to_owned());
        }
        config::set_key(provider, &secret)?;
        println!("key saved for `{provider}` in Windows Credential Manager");
        return Ok(());
    }
    if let Some(provider) = &parsed.delete_key {
        config::delete_key(provider)?;
        println!("key removed for `{provider}`");
        return Ok(());
    }
    let options = parsed.options();
    let mut agent = Agent::new(&options)?;
    agent::debug_log("agent constructed");
    if let Some(prompt) = parsed.once {
        let mut tui = Tui::new();
        report_fullscreen(&mut agent, &mut tui);
        agent.attach_context();
        agent.update_status(&mut tui);
        agent.refresh_sessions(&mut tui);
        if !agent.handle_slash(&prompt, &mut tui) {
            agent.run_turn(&prompt, &mut tui)?;
        }
        agent.shutdown();
        return Ok(());
    }
    if parsed.agent_mode {
        return run_agent_mode(agent);
    }
    run_terminal(agent)
}

/// `--agent-mode`: tking's pane owns the screen. Frames go out as
/// `agent.frame`, keys/paste/resize come in as `agent.input`; no raw mode,
/// no crossterm input, stdout is unused.
fn run_agent_mode(mut agent: Agent) -> Result<(), String> {
    let (link, inbox) = {
        let Some(bridge) = agent.bridge.as_ref() else {
            return Err("--agent-mode needs a tking bridge (TKING_BRIDGE)".to_owned());
        };
        (bridge.link(), bridge.inbox())
    };
    // Installed before the first bridge request: `request` polls the cancel
    // latch, which would otherwise fall back to crossterm on a terminal-less
    // process.
    agent::cancel::set_source(agent::frontend::cancel_source(
        Arc::clone(&inbox),
        link.clone(),
    ));
    let frontend = BridgeFrontend::new(link, inbox)?;
    agent::debug_log("agent-mode bridge frontend");
    let mut tui = Tui::with_frontend(Box::new(frontend));
    let accent = tui.theme.accent;
    tui.enter()?;
    tui.print_styled(&agent::welcome(&agent), accent);
    report_fullscreen(&mut agent, &mut tui);
    agent.update_status(&mut tui);
    agent.refresh_sessions(&mut tui);
    tui.draw_live();
    let mut exit = false;
    while !exit {
        // tking closed the pane (or the bridge died): nothing left to draw
        // or read, leave.
        if tui.frontend.is_closed() {
            break;
        }
        tui.tick();
        let changed = agent.process_bridge_events(&mut tui);
        let background = agent.drain_background_events(&mut tui).unwrap_or(false);
        if changed || background {
            agent.update_status(&mut tui);
            tui.draw_live();
        }
        let Some(input) = tui.poll_input(Duration::from_millis(50)) else {
            continue;
        };
        let mut submit: Option<String> = None;
        match input {
            Input::Paste(text) => {
                tui.paste(&text);
                agent.update_status(&mut tui);
                tui.draw_live();
            }
            Input::Resize(_, _) => tui.resize(),
            Input::Key(key) if key.kind != KeyEventKind::Release => {
                match apply_key(key, &mut tui, &mut agent) {
                    InputAction::Submit(text) => submit = Some(text),
                    InputAction::Exit => exit = true,
                    _ => {}
                }
            }
            Input::Key(_) => {}
        }
        if let Some(text) = submit {
            run_submit(&mut agent, &mut tui, &text);
        }
        if agent.quit_requested {
            exit = true;
        }
        agent.update_status(&mut tui);
        tui.draw_live();
    }
    tui.leave();
    agent.shutdown();
    Ok(())
}

fn run_terminal(mut agent: Agent) -> Result<(), String> {
    let mut tui = Tui::with_frontend(Box::new(StdFrontend));
    let accent = tui.theme.accent;
    tui.enter()?;
    agent::debug_log("tui entered");
    tui.print_styled(&agent::welcome(&agent), accent);
    agent::debug_log("welcome printed");
    report_fullscreen(&mut agent, &mut tui);
    agent.update_status(&mut tui);
    agent.refresh_sessions(&mut tui);
    tui.draw_live();
    let mut pending: VecDeque<Input> = VecDeque::new();
    let mut exit = false;
    while !exit {
        tui.tick();
        let changed = agent.process_bridge_events(&mut tui);
        let background = agent.drain_background_events(&mut tui).unwrap_or(false);
        if changed || background {
            agent.update_status(&mut tui);
            tui.draw_live();
        }
        let input = if let Some(input) = pending.pop_front() {
            Some(input)
        } else {
            tui.poll_input(Duration::from_millis(50))
        };
        let Some(input) = input else { continue };
        let mut submit: Option<String> = None;
        match input {
            Input::Paste(text) => {
                tui.paste(&text);
                agent.update_status(&mut tui);
                tui.draw_live();
            }
            Input::Resize(_, _) => tui.resize(),
            Input::Key(key) if key.kind != KeyEventKind::Release => {
                let mut keys = vec![key];
                while let Some(Input::Key(next)) = tui.poll_input(Duration::from_millis(25)) {
                    if next.kind != KeyEventKind::Release {
                        keys.push(next);
                    }
                }
                let inputs = agent::tui::batch_inputs(keys);
                let mut inputs = inputs.into_iter().peekable();
                while let Some(input) = inputs.next() {
                    match input {
                        KeyInput::Paste(mut text) => {
                            if inputs.peek().is_none() {
                                let (merged, deferred) = agent::tui::collect_paste(
                                    text,
                                    Duration::from_millis(120),
                                    |wait| match tui.poll_input(wait) {
                                        Some(Input::Key(key)) => {
                                            Some(crossterm::event::Event::Key(key))
                                        }
                                        Some(Input::Resize(cols, rows)) => {
                                            Some(crossterm::event::Event::Resize(
                                                cols as u16,
                                                rows as u16,
                                            ))
                                        }
                                        Some(Input::Paste(text)) => {
                                            Some(crossterm::event::Event::Paste(text))
                                        }
                                        None => None,
                                    },
                                );
                                text = merged;
                                pending.extend(deferred.into_iter().filter_map(
                                    |event| match event {
                                        crossterm::event::Event::Key(key) => Some(Input::Key(key)),
                                        crossterm::event::Event::Resize(cols, rows) => {
                                            Some(Input::Resize(cols as usize, rows as usize))
                                        }
                                        crossterm::event::Event::Paste(text) => {
                                            Some(Input::Paste(text))
                                        }
                                        _ => None,
                                    },
                                ));
                            }
                            tui.paste(&text);
                            agent.update_status(&mut tui);
                            tui.draw_live();
                        }
                        KeyInput::Key(key) => match apply_key(key, &mut tui, &mut agent) {
                            InputAction::Submit(text) => {
                                submit = Some(text);
                                pending.extend(inputs.map(|input| match input {
                                    KeyInput::Key(key) => Input::Key(key),
                                    KeyInput::Paste(text) => Input::Paste(text),
                                }));
                                break;
                            }
                            InputAction::Exit => {
                                exit = true;
                                break;
                            }
                            _ => {}
                        },
                    }
                }
            }
            Input::Key(_) => {}
        }
        if let Some(text) = submit {
            run_submit(&mut agent, &mut tui, &text);
        }
        if agent.quit_requested {
            exit = true;
        }
        agent.update_status(&mut tui);
        tui.draw_live();
    }
    tui.leave();
    agent.shutdown();
    Ok(())
}

fn run_submit(agent: &mut Agent, tui: &mut Tui, text: &str) {
    if text.trim_start().starts_with('/') {
        if !agent.handle_slash(text, tui) {
            tui.print_line(&slash::help());
        }
        return;
    }
    let accent = tui.theme.accent;
    let error_color = tui.theme.error;
    tui.print_styled(&format!("> {text}"), accent);
    tui.begin_turn();
    if let Err(err) = agent.run_turn(text, tui) {
        tui.print_styled(&format!("error: {err}"), error_color);
    }
    tui.end_turn();
}

/// `--fullscreen` / `TKING_FULLSCREEN=1`: the request was already sent at
/// startup by `Agent::new`; show its failure once the UI is up.
fn report_fullscreen(agent: &mut Agent, tui: &mut Tui) {
    let Some(outcome) = agent.startup_fullscreen.take() else {
        return;
    };
    match outcome {
        Ok(true) => debug_note("fullscreen: opened a new pane"),
        Ok(false) => debug_note("fullscreen: zoomed the current pane"),
        Err(err) => {
            let color = tui.theme.error;
            tui.print_styled(&format!("fullscreen: {err}"), color);
        }
    }
}

fn debug_note(message: &str) {
    agent::debug_log(message);
}

fn apply_key(key: KeyEvent, tui: &mut Tui, agent: &mut Agent) -> InputAction {
    match tui.handle_key(key) {
        InputAction::ConfirmPaste { text, summary } => {
            let options = vec!["Send".to_owned(), "Cancel".to_owned()];
            let message = format!("send pasted text ({summary})?");
            if tui.choose("Paste", &message, &options) == Some(0) {
                tui.finish_submit(text)
            } else {
                agent.update_status(tui);
                tui.draw_live();
                InputAction::None
            }
        }
        InputAction::Browse { search, scroll_up } => {
            tui.browse_transcript(search, scroll_up);
            agent.update_status(tui);
            tui.draw_live();
            InputAction::None
        }
        InputAction::Cancel | InputAction::None => {
            agent.update_status(tui);
            tui.draw_live();
            InputAction::None
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<ParsedArgs, String> {
        parse_args(
            args.iter().map(|arg| (*arg).to_owned()),
            PathBuf::from("config.json"),
        )
    }

    #[test]
    fn parses_session_and_mode_flags() {
        let parsed = parse(&["--resume", "auth", "--plan", "--once", "hi"]).unwrap();
        assert_eq!(parsed.resume.as_deref(), Some("auth"));
        assert!(parsed.plan_mode);
        assert_eq!(parsed.once.as_deref(), Some("hi"));
        assert!(validate_args(&parsed).is_ok());

        let parsed = parse(&["--new"]).unwrap();
        assert!(parsed.new_session);
        assert!(validate_args(&parsed).is_ok());

        let parsed = parse(&["--fullscreen"]).unwrap();
        assert!(parsed.fullscreen);
        assert!(parsed.options().fullscreen);
        assert!(validate_args(&parsed).is_ok());

        let parsed = parse(&["--list"]).unwrap();
        assert!(parsed.list_sessions);
        assert!(validate_args(&parsed).is_ok());

        let parsed = parse(&["--config", "alt.json", "--delete-key", "openai"]).unwrap();
        assert_eq!(parsed.config_path, PathBuf::from("alt.json"));
        assert_eq!(parsed.delete_key.as_deref(), Some("openai"));
    }

    #[test]
    fn rejects_missing_values_unknown_flags_and_conflicts() {
        assert!(parse(&["--resume"]).is_err());
        assert!(
            parse(&["--resume", "  "])
                .unwrap_err()
                .contains("non-empty")
        );
        assert!(parse(&["--config"]).is_err());
        assert!(parse(&["--once"]).is_err());
        assert!(parse(&["--set-key"]).is_err());
        assert!(parse(&["--delete-key"]).is_err());
        assert!(
            parse(&["--bogus"])
                .unwrap_err()
                .contains("unknown argument")
        );

        let conflict = parse(&["--new", "--continue"]).unwrap();
        assert!(validate_args(&conflict).unwrap_err().contains("--new"));
        let conflict = parse(&["--resume", "1", "--continue"]).unwrap();
        assert!(validate_args(&conflict).unwrap_err().contains("--resume"));
        let conflict = parse(&["--list", "--resume", "1"]).unwrap();
        assert!(validate_args(&conflict).unwrap_err().contains("--list"));
        let conflict = parse(&["--list", "--new"]).unwrap();
        assert!(validate_args(&conflict).is_err());
        let conflict = parse(&["--list", "--continue"]).unwrap();
        assert!(validate_args(&conflict).is_err());
    }
}
