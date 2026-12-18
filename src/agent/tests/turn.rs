use crate::agent::turn::{
    NOTIFY_ERROR_CHARS, TurnOutcome, estimate_message, should_notify, turn_notification,
};

use super::*;

#[test]
fn lsp_symbol_tools_are_dispatched_and_validate_positions() {
    let root = std::env::temp_dir().join(format!("tking-agent-lsp-tools-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("main.rs"), "fn main() {}\nfn other() {}\n").unwrap();
    let mut agent = test_agent(&root, None);
    agent.config.lsp_servers.push(lsp_fixture_config());
    agent.lsp = LspManager::new(agent.config.lsp_servers.clone());
    let mut tui = Tui::new();

    let definition = agent.execute_call(
        &ToolCall {
            id: "1".to_owned(),
            name: "lsp_definition".to_owned(),
            arguments: r#"{"path":"main.rs","line":1,"character":5}"#.to_owned(),
        },
        &mut tui,
    );
    assert!(!definition.is_error, "{}", definition.content);
    assert_eq!(definition.content, "main.rs:1:5: fn main() {}");

    let references = agent.execute_call(
        &ToolCall {
            id: "2".to_owned(),
            name: "lsp_references".to_owned(),
            arguments: r#"{"path":"main.rs","line":1,"character":5}"#.to_owned(),
        },
        &mut tui,
    );
    assert!(!references.is_error, "{}", references.content);
    assert_eq!(
        references.content,
        "main.rs:1:1: fn main() {}\nmain.rs:2:1: fn other() {}"
    );

    let hover = agent.execute_call(
        &ToolCall {
            id: "3".to_owned(),
            name: "lsp_hover".to_owned(),
            arguments: r#"{"path":"main.rs","line":1,"character":5}"#.to_owned(),
        },
        &mut tui,
    );
    assert!(!hover.is_error, "{}", hover.content);
    assert_eq!(hover.content, "fn main() -> ()");

    let missing = agent.execute_call(
        &ToolCall {
            id: "4".to_owned(),
            name: "lsp_definition".to_owned(),
            arguments: r#"{"path":"main.rs","character":5}"#.to_owned(),
        },
        &mut tui,
    );
    assert!(missing.is_error);
    assert!(
        missing.content.contains("missing `line` argument"),
        "{}",
        missing.content
    );

    let zero = agent.execute_call(
        &ToolCall {
            id: "5".to_owned(),
            name: "lsp_hover".to_owned(),
            arguments: r#"{"path":"main.rs","line":0,"character":5}"#.to_owned(),
        },
        &mut tui,
    );
    assert!(zero.is_error);
    assert!(zero.content.contains("1-based"), "{}", zero.content);

    let symbols = agent.execute_call(
        &ToolCall {
            id: "6".to_owned(),
            name: "lsp_document_symbols".to_owned(),
            arguments: r#"{"path":"main.rs"}"#.to_owned(),
        },
        &mut tui,
    );
    assert!(!symbols.is_error, "{}", symbols.content);
    assert!(
        symbols.content.contains("main.rs:1:4: function main"),
        "{}",
        symbols.content
    );

    let renamed = agent.execute_call(
        &ToolCall {
            id: "7".to_owned(),
            name: "lsp_rename".to_owned(),
            arguments: r#"{"path":"main.rs","line":1,"character":4,"new_name":"run"}"#.to_owned(),
        },
        &mut tui,
    );
    assert!(!renamed.is_error, "{}", renamed.content);
    assert_eq!(
        renamed.content,
        "renamed to `run`: 2 edits in 1 file(s)\nmain.rs: 2 edits"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("main.rs")).unwrap(),
        "fn run() {}\nfn run() {}\n"
    );

    let missing_name = agent.execute_call(
        &ToolCall {
            id: "8".to_owned(),
            name: "lsp_rename".to_owned(),
            arguments: r#"{"path":"main.rs","line":1,"character":4}"#.to_owned(),
        },
        &mut tui,
    );
    assert!(missing_name.is_error);
    assert!(
        missing_name.content.contains("missing `new_name` argument"),
        "{}",
        missing_name.content
    );

    agent.lsp.stop_all();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn notify_only_after_a_long_turn_with_permission() {
    assert!(should_notify(Duration::from_secs(16), true));
    assert!(!should_notify(Duration::from_secs(16), false));
    assert!(!should_notify(Duration::from_secs(5), true));
}

#[test]
fn turn_notification_reports_the_actual_outcome() {
    assert_eq!(
        turn_notification(&Ok(TurnOutcome::Finished)),
        "Turn finished"
    );
    assert_eq!(
        turn_notification(&Ok(TurnOutcome::Cancelled)),
        "Turn cancelled"
    );
    assert_eq!(
        turn_notification(&Ok(TurnOutcome::StepLimit(24))),
        "Paused after 24 steps"
    );
    assert_eq!(
        turn_notification(&Err("HTTP 500:\nupstream busy".to_owned())),
        "Turn failed: HTTP 500: upstream busy"
    );
    let long = turn_notification(&Err("x".repeat(500)));
    assert!(long.ends_with('…'), "{long}");
    assert_eq!(
        long.chars().count(),
        "Turn failed: ".len() + NOTIFY_ERROR_CHARS + 1
    );
}

#[test]
fn notify_turn_finished_sends_the_outcome_body_through_the_bridge() {
    let root = workspace_root("notify-outcome");
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut bridge = recording_bridge(calls.clone());
    bridge.permissions.push("notify".to_owned());
    let mut agent = test_agent(&root, Some(bridge));
    agent.notify_turn_finished(Duration::from_secs(16), "Paused after 3 steps");
    assert_eq!(
        calls.lock().unwrap()[0],
        (
            "notify".to_owned(),
            json!({"title": "tking-agent", "body": "Paused after 3 steps"})
        )
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn turns_are_not_capped_at_twenty_four_steps() {
    let root = workspace_root("unbounded-turn");
    let mut agent = test_agent(&root, None);
    let provider = tool_step_provider(30, "all done");
    agent.provider = provider.clone();
    let mut tui = Tui::new();
    let outcome = agent.run_turn_inner("work", &mut tui).unwrap();
    assert_eq!(outcome, TurnOutcome::Finished);
    assert_eq!(provider.requests.lock().unwrap().len(), 31);
    assert_eq!(agent.messages.last().unwrap().content, "all done");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn configured_max_turn_steps_stops_the_turn_and_reports_the_limit() {
    let root = workspace_root("limited-turn");
    let mut agent = test_agent(&root, None);
    agent.config.max_turn_steps = Some(2);
    let provider = tool_step_provider(5, "never reached");
    agent.provider = provider.clone();
    let mut tui = Tui::new();
    let outcome = agent.run_turn_inner("work", &mut tui).unwrap();
    assert_eq!(outcome, TurnOutcome::StepLimit(2));
    assert_eq!(provider.requests.lock().unwrap().len(), 2);
    assert!(
        agent
            .messages
            .iter()
            .all(|message| message.content != "never reached")
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn message_tokens_count_content_and_tool_calls() {
    let mut message = Message::user("hello");
    let plain = estimate_message(&message);
    message.tool_calls.push(ToolCall {
        id: "c1".to_owned(),
        name: "read".to_owned(),
        arguments: "{\"path\":\"src/lib.rs\"}".to_owned(),
    });
    assert!(estimate_message(&message) > plain);
}

#[test]
fn status_right_merges_live_stream_estimate_with_committed_usage() {
    let root = std::env::temp_dir().join(format!("tking-agent-live-status-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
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
    let parts = agent.build_status_right();
    assert_eq!(parts[0], "tokens 1000000/0");
    assert_eq!(parts[1], "$2.0000");

    agent.usage.set_live(500_000, 250_000);
    let parts = agent.build_status_right();
    assert_eq!(parts[0], "tokens 1500000/250000");
    assert_eq!(parts[1], "$5.0000");

    agent.usage.clear_live();
    let parts = agent.build_status_right();
    assert_eq!(parts[0], "tokens 1000000/0");
    assert_eq!(parts[1], "$2.0000");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn turn_usage_is_priced_per_model_and_updates_the_status() {
    let root = std::env::temp_dir().join(format!("tking-agent-turn-usage-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let mut agent = test_agent(&root, None);
    agent.config.cost.insert(
        "scripted-model".to_owned(),
        crate::config::CostEntry {
            input: 2.0,
            output: 8.0,
        },
    );
    agent.provider = Arc::new(ScriptedErrorProvider {
        turns: Mutex::new(vec![Ok(vec![
            StreamEvent::Text("hello".to_owned()),
            StreamEvent::Usage {
                input: 1_000_000,
                output: 500_000,
            },
            StreamEvent::Done,
        ])]),
        requests: Mutex::new(Vec::new()),
    });
    let mut tui = Tui::new();
    agent.run_turn("hi", &mut tui).unwrap();

    assert_eq!(agent.usage.input_tokens, 1_000_000);
    assert_eq!(agent.usage.output_tokens, 500_000);
    assert!((agent.usage.cost - 6.0).abs() < 1e-9);
    assert_eq!(agent.usage.live, None);
    let model = &agent.usage.models["scripted-model"];
    assert_eq!(
        (model.input_tokens, model.output_tokens),
        (1_000_000, 500_000)
    );
    assert!((model.cost - 6.0).abs() < 1e-9);
    assert!(
        tui.status_right
            .iter()
            .any(|part| part == "tokens 1000000/500000"),
        "{:?}",
        tui.status_right
    );
    assert!(
        tui.status_right.iter().any(|part| part == "$6.0000"),
        "{:?}",
        tui.status_right
    );
    let summary = agent.usage.summary();
    assert!(
        summary.contains("\n  scripted-model: in 1000000 / out 500000 tokens, $6.0000"),
        "{summary}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn stream_estimate_fallback_prices_estimated_usage() {
    let root =
        std::env::temp_dir().join(format!("tking-agent-usage-fallback-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let mut agent = test_agent(&root, None);
    agent.config.cost.insert(
        "scripted-model".to_owned(),
        crate::config::CostEntry {
            input: 2.0,
            output: 8.0,
        },
    );
    agent.provider = Arc::new(ScriptedErrorProvider {
        turns: Mutex::new(vec![Ok(vec![
            StreamEvent::Text("hello world".to_owned()),
            StreamEvent::Done,
        ])]),
        requests: Mutex::new(Vec::new()),
    });
    let mut tui = Tui::new();
    agent.run_turn("hi", &mut tui).unwrap();

    let model = &agent.usage.models["scripted-model"];
    assert!(model.input_tokens > 0);
    assert_eq!(model.output_tokens, estimate_tokens("hello world"));
    let expected = model.input_tokens as f64 * 2.0 / 1_000_000.0
        + model.output_tokens as f64 * 8.0 / 1_000_000.0;
    assert!((model.cost - expected).abs() < 1e-12);
    assert!((agent.usage.cost - expected).abs() < 1e-12);
    assert_eq!(agent.usage.live, None);
    let parts = agent.build_status_right();
    assert_eq!(
        parts[0],
        format!(
            "tokens {}/{}",
            agent.usage.input_tokens, agent.usage.output_tokens
        )
    );
    assert_eq!(parts[1], format!("${expected:.4}"));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn stream_error_clears_the_live_estimate() {
    let root = std::env::temp_dir().join(format!("tking-agent-live-error-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let mut agent = test_agent(&root, None);
    agent.config.cost.insert(
        "scripted-model".to_owned(),
        crate::config::CostEntry {
            input: 2.0,
            output: 8.0,
        },
    );
    agent.provider = Arc::new(ScriptedErrorProvider {
        turns: Mutex::new(vec![Err("HTTP 500: upstream busy".to_owned())]),
        requests: Mutex::new(Vec::new()),
    });
    let mut tui = Tui::new();
    let err = agent.run_turn("hi", &mut tui).unwrap_err();
    assert!(err.contains("HTTP 500"), "{err}");
    assert_eq!(agent.usage.live, None);
    assert_eq!(agent.usage.input_tokens, 0);
    assert_eq!(agent.usage.output_tokens, 0);
    let parts = agent.build_status_right();
    assert_eq!(parts[0], "tokens 0/0");
    assert_eq!(parts[1], "$0.0000");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn turn_usage_accumulates_across_tool_steps() {
    let root = std::env::temp_dir().join(format!("tking-agent-usage-steps-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("a.txt"), "file body").unwrap();
    let mut agent = test_agent(&root, None);
    agent.config.cost.insert(
        "scripted-model".to_owned(),
        crate::config::CostEntry {
            input: 2.0,
            output: 8.0,
        },
    );
    let provider = Arc::new(ScriptedErrorProvider {
        turns: Mutex::new(vec![
            Ok(vec![
                StreamEvent::Text("checking".to_owned()),
                StreamEvent::ToolCall(ToolCall {
                    id: "c1".to_owned(),
                    name: "read".to_owned(),
                    arguments: json!({"path": "a.txt"}).to_string(),
                }),
                StreamEvent::Usage {
                    input: 100,
                    output: 50,
                },
                StreamEvent::Done,
            ]),
            Ok(vec![
                StreamEvent::Text("done".to_owned()),
                StreamEvent::Usage {
                    input: 200,
                    output: 25,
                },
                StreamEvent::Done,
            ]),
        ]),
        requests: Mutex::new(Vec::new()),
    });
    agent.provider = provider.clone();
    let mut tui = Tui::new();
    agent.run_turn("inspect a.txt", &mut tui).unwrap();

    assert_eq!(agent.usage.input_tokens, 300);
    assert_eq!(agent.usage.output_tokens, 75);
    let model = &agent.usage.models["scripted-model"];
    assert_eq!((model.input_tokens, model.output_tokens), (300, 75));
    let expected = 300.0 * 2.0 / 1_000_000.0 + 75.0 * 8.0 / 1_000_000.0;
    assert!((agent.usage.cost - expected).abs() < 1e-12);
    assert_eq!(agent.usage.live, None);
    let parts = agent.build_status_right();
    assert_eq!(parts[0], "tokens 300/75");
    assert_eq!(parts[1], "$0.0012");
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(
        requests[1]
            .messages
            .iter()
            .any(|message| message.role == "tool" && message.content.contains("file body")),
        "tool result missing from the second step"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn switching_model_keeps_earlier_model_costs() {
    let root = std::env::temp_dir().join(format!("tking-agent-switch-cost-{}", std::process::id()));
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
    agent.config.cost.insert(
        "local-model".to_owned(),
        crate::config::CostEntry {
            input: 2.0,
            output: 8.0,
        },
    );
    agent.config.cost.insert(
        "other-model".to_owned(),
        crate::config::CostEntry {
            input: 0.5,
            output: 1.0,
        },
    );
    agent
        .usage
        .add_for("local-model", 1_000_000, 500_000, &agent.config);
    assert!((agent.usage.cost - 6.0).abs() < 1e-9);

    agent.switch_provider("other").unwrap();
    assert_eq!(agent.provider.model(), "other-model");
    assert!((agent.usage.cost - 6.0).abs() < 1e-9);
    assert!((agent.usage.models["local-model"].cost - 6.0).abs() < 1e-9);
    assert!(!agent.usage.models.contains_key("other-model"));
    let parts = agent.build_status_right();
    assert_eq!(parts[1], "$6.0000");
    let _ = std::fs::remove_dir_all(&root);
}
