use crate::agent::Agent;
use crate::agent::chat::{display_sessions, session_picker_items};

use super::*;

#[test]
fn resume_exact_id_loads_and_missing_query_leaves_the_session() {
    let root = std::env::temp_dir().join(format!("tking-agent-resume-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(crate::config::sessions_dir(&root));
    std::fs::create_dir_all(&root).unwrap();
    let first = Session::new(&root).unwrap();
    first.append(&Message::user("alpha session")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(2));
    let second = Session::new(&root).unwrap();
    second.append(&Message::user("beta session")).unwrap();
    let mut config = Config::default();
    config.providers.push(crate::config::ProviderConfig {
        name: "local".to_owned(),
        kind: crate::config::ProviderKind::Openai,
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
        config_stamp: crate::config::stamp(&config_path),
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
        startup_fullscreen: None,
        session_allow: HashSet::new(),
    };
    let mut tui = Tui::new();
    assert!(agent.handle_slash(&format!("/resume {}", second.id()), &mut tui));
    assert_eq!(agent.session.id(), second.id());
    assert_eq!(agent.messages, vec![Message::user("beta session")]);

    assert!(agent.handle_slash("/resume no-such-query", &mut tui));
    assert_eq!(agent.session.id(), second.id());
    assert_eq!(agent.messages, vec![Message::user("beta session")]);
    let _ = std::fs::remove_dir_all(crate::config::sessions_dir(&root));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn rename_pin_and_delete_slash_commands_manage_session_metadata() {
    let root = std::env::temp_dir().join(format!("tking-agent-meta-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(crate::config::sessions_dir(&root));
    std::fs::create_dir_all(&root).unwrap();
    let first = Session::new(&root).unwrap();
    first.append(&Message::user("alpha session")).unwrap();
    let first_before = std::fs::read(first.path()).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(2));
    let second = Session::new(&root).unwrap();
    second.append(&Message::user("beta session")).unwrap();
    let mut config = Config::default();
    config.providers.push(crate::config::ProviderConfig {
        name: "local".to_owned(),
        kind: crate::config::ProviderKind::Openai,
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
        config_stamp: crate::config::stamp(&config_path),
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
        startup_fullscreen: None,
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
        !crate::config::sessions_dir(&root)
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
    let _ = std::fs::remove_dir_all(crate::config::sessions_dir(&root));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn session_picker_items_filter_by_id_title_and_preview() {
    let root = std::env::temp_dir().join(format!("tking-agent-picker-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(crate::config::sessions_dir(&root));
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
    let _ = std::fs::remove_dir_all(crate::config::sessions_dir(&root));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn fork_command_branches_current_or_named_session() {
    let root = std::env::temp_dir().join(format!("tking-agent-fork-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(crate::config::sessions_dir(&root));
    std::fs::create_dir_all(&root).unwrap();
    let source = Session::new(&root).unwrap();
    source.append(&Message::user("alpha session")).unwrap();
    source.append(&Message::assistant("alpha reply")).unwrap();
    let source_before = std::fs::read(source.path()).unwrap();
    let other = Session::new(&root).unwrap();
    other.append(&Message::user("other session")).unwrap();
    let mut config = Config::default();
    config.providers.push(crate::config::ProviderConfig {
        name: "local".to_owned(),
        kind: crate::config::ProviderKind::Openai,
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
        config_stamp: crate::config::stamp(&config_path),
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
        startup_fullscreen: None,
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

#[test]
fn custom_command_expands_arguments_and_runs_a_turn() {
    let root = std::env::temp_dir().join(format!("tking-agent-custom-cmd-{}", std::process::id()));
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
