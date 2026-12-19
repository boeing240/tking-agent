use crate::agent::Agent;
use crate::agent::task::task_args;

use super::*;

#[test]
fn background_task_start_and_finish_refresh_the_status() {
    let root = std::env::temp_dir().join(format!("tking-agent-bg-status-{}", std::process::id()));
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
    config.default_provider = "local".to_owned();
    config.permissions.insert("shell".to_owned(), Policy::Allow);
    let config_path = root.join("config.json");
    let provider = provider::create(&config, "local").unwrap();
    let session = Session::new(&root).unwrap();
    let mut agent = Agent {
        config: config.clone(),
        config_path: config_path.clone(),
        config_stamp: crate::config::stamp(&config_path),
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
        startup_fullscreen: None,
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
    let task = task_args(&json!({"prompt": "do it", "provider": "  ", "max_steps": 100})).unwrap();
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
    agent.config.providers.push(crate::config::ProviderConfig {
        name: "other".to_owned(),
        kind: crate::config::ProviderKind::Openai,
        base_url: "http://127.0.0.1:1".to_owned(),
        model: "other-model".to_owned(),
        context_window: None,
    });
    agent.config.profiles.insert(
        "smol".to_owned(),
        crate::config::ProfileConfig {
            provider: "other".to_owned(),
            model: Some("smol-model".to_owned()),
            context_window: None,
        },
    );
    agent.config.categories.insert(
        "reviewer".to_owned(),
        crate::config::CategoryConfig {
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
        crate::config::CategoryConfig {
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
        crate::config::CategoryConfig {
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
        crate::config::CategoryConfig {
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
fn review_category_defaults_to_the_full_step_budget() {
    let root = std::env::temp_dir().join(format!(
        "tking-agent-review-category-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let mut agent = test_agent(&root, None);
    let skills_dir = root.join("skills");
    for name in ["review", "code-review", "code-reviewer", "reviewer"] {
        agent
            .config
            .categories
            .insert(name.to_owned(), crate::config::CategoryConfig::default());
        let task = task_args(&json!({"prompt": "review the diff", "category": name})).unwrap();
        let plan = agent.task_plan_in(&task, &skills_dir).unwrap();
        assert_eq!(plan.max_steps, crate::subagent::MAX_STEPS, "{name}");
    }
    for name in ["quick", "preview"] {
        agent
            .config
            .categories
            .insert(name.to_owned(), crate::config::CategoryConfig::default());
        let task = task_args(&json!({"prompt": "do it", "category": name})).unwrap();
        let plan = agent.task_plan_in(&task, &skills_dir).unwrap();
        assert_eq!(plan.max_steps, crate::subagent::DEFAULT_STEPS, "{name}");
    }
    let task =
        task_args(&json!({"prompt": "review", "category": "review", "max_steps": 4})).unwrap();
    let plan = agent.task_plan_in(&task, &skills_dir).unwrap();
    assert_eq!(plan.max_steps, 4);
    agent.config.categories.insert(
        "review".to_owned(),
        crate::config::CategoryConfig {
            max_steps: Some(6),
            ..Default::default()
        },
    );
    let task = task_args(&json!({"prompt": "review", "category": "review"})).unwrap();
    let plan = agent.task_plan_in(&task, &skills_dir).unwrap();
    assert_eq!(plan.max_steps, 6);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn task_review_without_max_steps_returns_a_partial_report() {
    let root = std::env::temp_dir().join(format!(
        "tking-agent-task-review-partial-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("a.txt"), "data\n").unwrap();
    let sse_response = |body: &str| {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    };
    let mut responses = Vec::new();
    for i in 0..crate::subagent::MAX_STEPS {
        let delta = json!({
            "choices": [{
                "delta": {
                    "tool_calls": [{
                        "index": 0,
                        "id": format!("c{i}"),
                        "function": {"name": "read", "arguments": r#"{"path":"a.txt"}"#}
                    }]
                }
            }]
        });
        responses.push(sse_response(&format!("data: {delta}\n\ndata: [DONE]\n\n")));
    }
    let partial = json!({"choices": [{"delta": {"content": "findings: a.txt has data"}}]});
    responses.push(sse_response(&format!(
        "data: {partial}\n\ndata: [DONE]\n\n"
    )));
    let server = crate::provider::tests::serve_sequence(responses);
    let mut agent = test_agent(&root, None);
    agent.config.providers.push(crate::config::ProviderConfig {
        name: "other".to_owned(),
        kind: crate::config::ProviderKind::Openai,
        base_url: format!("http://127.0.0.1:{}", server.port),
        model: "other-model".to_owned(),
        context_window: None,
    });
    agent.config.categories.insert(
        "review".to_owned(),
        crate::config::CategoryConfig {
            description: "Reviews a diff".to_owned(),
            provider: Some("other".to_owned()),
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
        arguments: json!({"prompt": "review a.txt", "category": "review"}).to_string(),
    };
    let outcomes = agent.run_calls(&[call], &mut tui);
    assert!(!outcomes[0].0.is_error, "{}", outcomes[0].0.content);
    let content = &outcomes[0].0.content;
    assert!(
        content.starts_with("[subagent reached the 32-step limit; partial report]\n"),
        "{content}"
    );
    assert!(content.contains("findings: a.txt has data"), "{content}");
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), crate::subagent::MAX_STEPS + 1);
    let wrap_up = &requests[crate::subagent::MAX_STEPS];
    assert!(!wrap_up.contains("\"tools\""), "{wrap_up}");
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
    agent.config.providers.push(crate::config::ProviderConfig {
        name: "other".to_owned(),
        kind: crate::config::ProviderKind::Openai,
        base_url: format!("http://127.0.0.1:{}", server.port),
        model: "other-model".to_owned(),
        context_window: None,
    });
    agent.config.categories.insert(
        "quick".to_owned(),
        crate::config::CategoryConfig {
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
    agent.config.providers.push(crate::config::ProviderConfig {
        name: "other".to_owned(),
        kind: crate::config::ProviderKind::Openai,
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
        crate::config::ProfileConfig {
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
    let root = std::env::temp_dir().join(format!("tking-agent-task-call-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let server = crate::provider::tests::serve_once(
        "data: {\"choices\":[{\"delta\":{\"content\":\"from other\"}}]}\n\ndata: [DONE]\n\n",
    );
    let mut agent = test_agent(&root, None);
    agent.config.providers.push(crate::config::ProviderConfig {
        name: "other".to_owned(),
        kind: crate::config::ProviderKind::Openai,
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
    agent.config.providers.push(crate::config::ProviderConfig {
        name: "other".to_owned(),
        kind: crate::config::ProviderKind::Openai,
        base_url: format!("http://127.0.0.1:{}", server.port),
        model: "other-model".to_owned(),
        context_window: None,
    });
    agent.config.profiles.insert(
        "smol".to_owned(),
        crate::config::ProfileConfig {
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
        arguments: json!({"prompt": "say hi", "provider": "local", "profile": "smol"}).to_string(),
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

#[test]
fn task_isolate_requires_a_git_repository() {
    let root = std::env::temp_dir().join(format!("tking-agent-task-nogit-{}", std::process::id()));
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
