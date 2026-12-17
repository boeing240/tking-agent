use std::io::BufRead;
use std::path::PathBuf;
use std::time::Duration;

use agent::config;
use agent::tui::{InputAction, Tui};
use agent::{Agent, Options, slash};
use crossterm::event::{self, Event, KeyEventKind};

const HELP: &str = "Usage: agent [options]\n\n\
Options:\n  \
-c, --continue        resume the latest session for this project\n  \
    --resume <id|query> resume a session by id or search query\n  \
    --new             start a new session (default)\n  \
    --list            list this project's sessions and exit\n  \
    --plan            start in plan mode (read-only tools until accepted)\n  \
    --config <path>   use a config file instead of %APPDATA%\\tking-agent\\config.json\n  \
    --set-key <name>  read an API key from stdin and store it in Windows Credential Manager\n  \
    --delete-key <name> remove a stored API key\n  \
    --once <prompt>   run one turn without the interactive UI and exit\n  \
-h, --help            show this help\n  \
-V, --version         print the version\n";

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
    let mut options = Options {
        config_path: config::config_path(),
        continue_session: false,
        resume: None,
        new_session: false,
        plan_mode: false,
    };
    let mut list_sessions = false;
    let mut once: Option<String> = None;
    let mut set_key: Option<String> = None;
    let mut delete_key: Option<String> = None;
    let mut show_help = false;
    let mut show_version = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => show_help = true,
            "-V" | "--version" => show_version = true,
            "-c" | "--continue" => options.continue_session = true,
            "--resume" => {
                let query = args
                    .next()
                    .ok_or_else(|| "--resume needs a session id or query".to_owned())?;
                options.resume = Some(query);
            }
            "--new" => options.new_session = true,
            "--list" => list_sessions = true,
            "--plan" => options.plan_mode = true,
            "--config" => {
                let path = args
                    .next()
                    .ok_or_else(|| "--config needs a path".to_owned())?;
                options.config_path = PathBuf::from(path);
            }
            "--set-key" => {
                set_key = Some(
                    args.next()
                        .ok_or_else(|| "--set-key needs a provider name".to_owned())?,
                );
            }
            "--delete-key" => {
                delete_key = Some(
                    args.next()
                        .ok_or_else(|| "--delete-key needs a provider name".to_owned())?,
                );
            }
            "--once" | "--prompt" => {
                once = Some(
                    args.next()
                        .ok_or_else(|| "--once needs a prompt".to_owned())?,
                );
            }
            other => return Err(format!("unknown argument `{other}`; try --help")),
        }
    }
    if show_help {
        print!("{HELP}");
        return Ok(());
    }
    if show_version {
        println!("agent {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if options.new_session && (options.continue_session || options.resume.is_some()) {
        return Err("--new cannot be combined with --continue or --resume".to_owned());
    }
    if options.resume.is_some() && options.continue_session {
        return Err("--resume cannot be combined with --continue".to_owned());
    }
    if list_sessions {
        let mut bridge = agent::bridge::Bridge::connect_from_env().ok().flatten();
        let root = agent::resolve_root(bridge.as_mut());
        let sessions = agent::display_sessions(&root);
        print!("{}", agent::session::format_table(&sessions));
        return Ok(());
    }
    if let Some(provider) = set_key {
        let mut line = String::new();
        std::io::stdin()
            .lock()
            .read_line(&mut line)
            .map_err(|err| err.to_string())?;
        let secret = line.trim().to_owned();
        if secret.is_empty() {
            return Err("empty key; nothing stored".to_owned());
        }
        config::set_key(&provider, &secret)?;
        println!("key saved for `{provider}` in Windows Credential Manager");
        return Ok(());
    }
    if let Some(provider) = delete_key {
        config::delete_key(&provider)?;
        println!("key removed for `{provider}`");
        return Ok(());
    }
    let mut agent = Agent::new(&options)?;
    agent::debug_log("agent constructed");
    if let Some(prompt) = once {
        let mut tui = Tui::new();
        agent.attach_context();
        agent.update_status(&mut tui);
        agent.refresh_sessions(&mut tui);
        if !agent.handle_slash(&prompt, &mut tui) {
            agent.run_turn(&prompt, &mut tui)?;
        }
        agent.shutdown();
        return Ok(());
    }
    let mut tui = Tui::new();
    let accent = tui.theme.accent;
    let error_color = tui.theme.error;
    tui.enter()?;
    agent::debug_log("tui entered");
    tui.print_styled(&agent::welcome(&agent), accent);
    agent::debug_log("welcome printed");
    agent.update_status(&mut tui);
    agent.refresh_sessions(&mut tui);
    tui.draw_live();
    let mut exit = false;
    while !exit {
        tui.tick();
        let changed = agent.process_bridge_events(&mut tui);
        let background = agent.drain_background_events(&mut tui).unwrap_or(false);
        if changed || background {
            agent.update_status(&mut tui);
            tui.draw_live();
        }
        if event::poll(Duration::from_millis(50)).unwrap_or(false) {
            match event::read() {
                Ok(Event::Key(key)) if key.kind != KeyEventKind::Release => {
                    match tui.handle_key(key) {
                        InputAction::Submit(text) => {
                            tui.clear_live();
                            if text.trim_start().starts_with('/') {
                                if !agent.handle_slash(&text, &mut tui) {
                                    tui.print_line(&slash::help());
                                }
                            } else {
                                let accent = tui.theme.accent;
                                tui.print_styled(&format!("> {text}"), accent);
                                tui.begin_turn();
                                if let Err(err) = agent.run_turn(&text, &mut tui) {
                                    tui.print_styled(&format!("error: {err}"), error_color);
                                }
                                tui.end_turn();
                                if agent.quit_requested {
                                    exit = true;
                                }
                            }
                            agent.update_status(&mut tui);
                            tui.draw_live();
                        }
                        InputAction::Cancel | InputAction::None => {
                            agent.update_status(&mut tui);
                            tui.draw_live();
                        }
                        InputAction::Exit => exit = true,
                    }
                }
                Ok(Event::Paste(text)) => {
                    tui.insert_text(&text);
                    tui.draw_live();
                }
                _ => {}
            }
        }
    }
    tui.leave();
    agent.shutdown();
    Ok(())
}
