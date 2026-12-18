use crate::agent::Agent;

use super::*;

#[test]
fn hot_reload_refreshes_mcp_tools_and_resource_tools_are_dispatched() {
    let root = std::env::temp_dir().join(format!("tking-agent-mcp-reload-{}", std::process::id()));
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
fn model_command_switches_to_profile_and_saves_the_default() {
    let root =
        std::env::temp_dir().join(format!("tking-agent-model-profile-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let mut agent = test_agent(&root, None);
    agent.config.profiles.insert(
        "smol".to_owned(),
        crate::config::ProfileConfig {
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
    agent.config_stamp = crate::config::stamp(&config_path);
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
        crate::config::ProfileConfig {
            provider: "local".to_owned(),
            model: Some("small-model".to_owned()),
            context_window: None,
        },
    );
    agent.config.profiles.insert(
        "default".to_owned(),
        crate::config::ProfileConfig {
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
fn config_reload_reprices_recorded_usage() {
    let root =
        std::env::temp_dir().join(format!("tking-agent-reload-reprice-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let mut file_config = Config::default();
    file_config.providers.push(crate::config::ProviderConfig {
        name: "local".to_owned(),
        kind: crate::config::ProviderKind::Openai,
        base_url: "http://127.0.0.1:1".to_owned(),
        model: "local-model".to_owned(),
        context_window: None,
    });
    file_config.default_provider = "local".to_owned();
    file_config.cost.insert(
        "local-model".to_owned(),
        crate::config::CostEntry {
            input: 2.0,
            output: 8.0,
        },
    );
    let config_path = root.join("config.json");
    std::fs::write(&config_path, serde_json::to_string(&file_config).unwrap()).unwrap();
    let mut agent = test_agent(&root, None);
    agent.config.cost.insert(
        "local-model".to_owned(),
        crate::config::CostEntry {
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
    config.providers.push(crate::config::ProviderConfig {
        name: "local".to_owned(),
        kind: crate::config::ProviderKind::Openai,
        base_url: "http://127.0.0.1:1".to_owned(),
        model: "local-model".to_owned(),
        context_window: None,
    });
    config.profiles.insert(
        "smol".to_owned(),
        crate::config::ProfileConfig {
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
        config_stamp: crate::config::stamp(&config_path),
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
        startup_fullscreen: None,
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
