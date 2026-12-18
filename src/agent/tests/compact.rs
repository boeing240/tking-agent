use crate::agent::compact::{Compaction, is_context_overflow, summarize_messages};

use super::*;

#[test]
fn compaction_keeps_recent_user_boundary_and_summarizes_old() {
    let mut messages = Vec::new();
    for i in 0..12 {
        messages.push(Message::user(format!("question {i} {}", "x".repeat(5000))));
        messages.push(Message::assistant(format!(
            "answer {i} {}",
            "y".repeat(5000)
        )));
    }
    let summary = summarize_messages(&messages[..16]);
    assert!(summary.starts_with("Summary of earlier conversation:"));
    assert!(summary.chars().count() <= 4001);
}

#[test]
fn compaction_uses_the_configured_or_smol_profile() {
    let root = std::env::temp_dir().join(format!(
        "tking-agent-compact-profile-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let mut agent = test_agent(&root, None);
    assert_eq!(agent.compact_provider().model(), "local-model");
    agent.config.profiles.insert(
        "smol".to_owned(),
        crate::config::ProfileConfig {
            provider: "local".to_owned(),
            model: Some("small-model".to_owned()),
            context_window: None,
        },
    );
    assert_eq!(agent.compact_provider().model(), "small-model");
    agent.config.profiles.insert(
        "slow".to_owned(),
        crate::config::ProfileConfig {
            provider: "local".to_owned(),
            model: Some("slow-model".to_owned()),
            context_window: None,
        },
    );
    agent.config.compact_profile = Some("slow".to_owned());
    assert_eq!(agent.compact_provider().model(), "slow-model");
    agent.config.compact_profile = Some("missing".to_owned());
    assert_eq!(agent.compact_provider().model(), "small-model");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn is_context_overflow_recognizes_provider_messages() {
    assert!(is_context_overflow(
        "HTTP 400: {\"error\":{\"code\":\"context_length_exceeded\"}}"
    ));
    assert!(is_context_overflow(
        "provider error: prompt is too long: 210000 tokens > 200000 maximum"
    ));
    assert!(is_context_overflow(
        "This model's maximum context length is 8192 tokens"
    ));
    assert!(!is_context_overflow("HTTP 500: upstream busy"));
    assert!(!is_context_overflow(
        "stream stalled: no data from the provider for 30s"
    ));
    assert!(!is_context_overflow(
        "HTTP 429: too many tokens per minute, retry later"
    ));
    assert!(!is_context_overflow(
        "failed to configure context window for the provider"
    ));
}

#[test]
fn context_overflow_compacts_once_and_retries_the_turn() {
    let root =
        std::env::temp_dir().join(format!("tking-agent-overflow-retry-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let mut agent = test_agent(&root, None);
    agent.messages.push(Message::user("old question"));
    agent.messages.push(Message::assistant("old answer"));
    let provider = Arc::new(ScriptedErrorProvider {
            turns: Mutex::new(vec![
                Err(
                    "HTTP 400: {\"error\":{\"code\":\"context_length_exceeded\",\"message\":\"This model's maximum context length is 8192 tokens\"}}"
                        .to_owned(),
                ),
                Ok(vec![
                    StreamEvent::Text("short summary".to_owned()),
                    StreamEvent::Done,
                ]),
                Ok(vec![
                    StreamEvent::Text("final answer".to_owned()),
                    StreamEvent::Done,
                ]),
            ]),
            requests: Mutex::new(Vec::new()),
        });
    agent.provider = provider.clone();
    let mut tui = Tui::new();
    agent.run_turn("new question", &mut tui).unwrap();

    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 3, "overflow, summarization, retry");
    assert!(
        requests[0]
            .messages
            .iter()
            .any(|message| message.content == "old question")
    );
    assert!(requests[1].tools.is_empty(), "summarization sends no tools");
    assert!(
        requests[1]
            .messages
            .iter()
            .any(|message| message.content == "old answer"),
        "summarization sees the old history"
    );
    let retried: Vec<&str> = requests[2]
        .messages
        .iter()
        .map(|message| message.content.as_str())
        .collect();
    assert!(
        retried
            .iter()
            .any(|content| content.contains("short summary")),
        "{retried:?}"
    );
    assert!(retried.contains(&"new question"), "{retried:?}");
    assert!(!retried.contains(&"old question"), "{retried:?}");
    assert_eq!(agent.messages.last().unwrap().content, "final answer");
    let persisted = agent.session.load().unwrap();
    assert_eq!(persisted.len(), 3);
    assert_eq!(persisted[0].role, "system");
    assert!(persisted[0].content.contains("short summary"));
    assert_eq!(persisted[1].content, "new question");
    assert_eq!(persisted[2].content, "final answer");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn second_context_overflow_is_returned_after_one_compaction() {
    let root =
        std::env::temp_dir().join(format!("tking-agent-overflow-twice-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let mut agent = test_agent(&root, None);
    agent.messages.push(Message::user("old question"));
    agent.messages.push(Message::assistant("old answer"));
    let overflow = || {
        Err(
                "HTTP 400: {\"error\":{\"code\":\"context_length_exceeded\",\"message\":\"maximum context length is 8192 tokens\"}}"
                    .to_owned(),
            )
    };
    let provider = Arc::new(ScriptedErrorProvider {
        turns: Mutex::new(vec![
            overflow(),
            Ok(vec![
                StreamEvent::Text("short summary".to_owned()),
                StreamEvent::Done,
            ]),
            overflow(),
        ]),
        requests: Mutex::new(Vec::new()),
    });
    agent.provider = provider.clone();
    let mut tui = Tui::new();
    let err = agent
        .run_turn("new question", &mut tui)
        .expect_err("a second overflow must fail");
    assert!(err.contains("context_length_exceeded"), "{err}");
    assert_eq!(provider.requests.lock().unwrap().len(), 3);
    assert_eq!(agent.messages.len(), 2);
    assert_eq!(agent.messages[0].role, "system");
    assert!(agent.messages[0].content.contains("short summary"));
    assert_eq!(agent.messages[1].content, "new question");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn non_overflow_stream_error_is_not_compacted() {
    let root =
        std::env::temp_dir().join(format!("tking-agent-overflow-other-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let mut agent = test_agent(&root, None);
    agent.messages.push(Message::user("old question"));
    agent.messages.push(Message::assistant("old answer"));
    let provider = Arc::new(ScriptedErrorProvider {
        turns: Mutex::new(vec![Err("HTTP 500: upstream busy".to_owned())]),
        requests: Mutex::new(Vec::new()),
    });
    agent.provider = provider.clone();
    let mut tui = Tui::new();
    let err = agent
        .run_turn("new question", &mut tui)
        .expect_err("a server error must fail");
    assert!(err.contains("upstream busy"), "{err}");
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    assert!(
        agent
            .messages
            .iter()
            .any(|message| message.content == "old question")
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn forced_compaction_keeps_the_only_user_prompt_and_summarizes_tool_steps() {
    let root =
        std::env::temp_dir().join(format!("tking-agent-overflow-tools-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let mut agent = test_agent(&root, None);
    let provider = Arc::new(ScriptedErrorProvider {
        turns: Mutex::new(vec![Ok(vec![
            StreamEvent::Text("short summary".to_owned()),
            StreamEvent::Done,
        ])]),
        requests: Mutex::new(Vec::new()),
    });
    agent.provider = provider.clone();
    let mut assistant = Message::assistant("");
    assistant.tool_calls.push(ToolCall {
        id: "c1".to_owned(),
        name: "read".to_owned(),
        arguments: "{\"path\":\"a.txt\"}".to_owned(),
    });
    agent.messages = vec![
        Message::user("do it"),
        assistant,
        Message::tool("c1", "huge tool output"),
    ];
    let mut tui = Tui::new();
    assert_eq!(agent.compact(&mut tui, true), Compaction::Compacted);
    assert_eq!(agent.messages.len(), 2);
    assert_eq!(agent.messages[0].role, "system");
    assert!(agent.messages[0].content.contains("short summary"));
    assert_eq!(agent.messages[1].content, "do it");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn forced_compaction_drops_an_oversized_current_turn_after_a_prior_summary() {
    let root =
        std::env::temp_dir().join(format!("tking-agent-overflow-turn-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let mut agent = test_agent(&root, None);
    let provider = Arc::new(ScriptedErrorProvider {
        turns: Mutex::new(vec![Ok(vec![
            StreamEvent::Text("short summary".to_owned()),
            StreamEvent::Done,
        ])]),
        requests: Mutex::new(Vec::new()),
    });
    agent.provider = provider.clone();
    let mut assistant = Message::assistant("");
    assistant.tool_calls.push(ToolCall {
        id: "c1".to_owned(),
        name: "read".to_owned(),
        arguments: "{\"path\":\"a.txt\"}".to_owned(),
    });
    agent.messages = vec![
        Message::system("Summary of earlier conversation: old"),
        Message::user("old question"),
        Message::assistant("old answer"),
        Message::user("current question"),
        assistant,
        Message::tool("c1", "x".repeat(40_000)),
    ];
    let mut tui = Tui::new();
    assert_eq!(agent.compact(&mut tui, true), Compaction::Compacted);
    assert_eq!(agent.messages.len(), 2);
    assert_eq!(agent.messages[0].role, "system");
    assert!(agent.messages[0].content.contains("short summary"));
    assert_eq!(agent.messages[1].content, "current question");
    let persisted = agent.session.load().unwrap();
    assert_eq!(persisted.len(), 2);
    assert_eq!(persisted[1].content, "current question");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn forced_compaction_after_a_prior_summary_without_old_turns_shrinks_the_current_turn() {
    let root = std::env::temp_dir().join(format!(
        "tking-agent-overflow-summary-only-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let mut agent = test_agent(&root, None);
    let provider = Arc::new(ScriptedErrorProvider {
        turns: Mutex::new(vec![Ok(vec![
            StreamEvent::Text("short summary".to_owned()),
            StreamEvent::Done,
        ])]),
        requests: Mutex::new(Vec::new()),
    });
    agent.provider = provider.clone();
    let mut assistant = Message::assistant("");
    assistant.tool_calls.push(ToolCall {
        id: "c1".to_owned(),
        name: "read".to_owned(),
        arguments: "{\"path\":\"a.txt\"}".to_owned(),
    });
    agent.messages = vec![
        Message::system("Summary of earlier conversation: old"),
        Message::user("current question"),
        assistant,
        Message::tool("c1", "tool output"),
    ];
    let mut tui = Tui::new();
    assert_eq!(agent.compact(&mut tui, true), Compaction::Compacted);
    assert_eq!(agent.messages.len(), 2);
    assert_eq!(agent.messages[0].role, "system");
    assert!(agent.messages[0].content.contains("short summary"));
    assert_eq!(agent.messages[1].content, "current question");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn maybe_compact_skips_small_histories() {
    let root =
        std::env::temp_dir().join(format!("tking-agent-compact-small-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let mut agent = test_agent(&root, None);
    let provider = Arc::new(ScriptedErrorProvider {
        turns: Mutex::new(Vec::new()),
        requests: Mutex::new(Vec::new()),
    });
    agent.provider = provider.clone();
    for i in 0..6 {
        agent.messages.push(Message::user(format!("question {i}")));
        agent
            .messages
            .push(Message::assistant(format!("answer {i}")));
    }
    let mut tui = Tui::new();
    agent.maybe_compact(&mut tui);
    assert_eq!(agent.messages.len(), 12);
    assert!(provider.requests.lock().unwrap().is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn manual_compact_summarizes_older_turns_below_the_auto_threshold() {
    let root =
        std::env::temp_dir().join(format!("tking-agent-manual-compact-{}", std::process::id()));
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
    let provider = Arc::new(ScriptedErrorProvider {
        turns: Mutex::new(vec![Ok(vec![
            StreamEvent::Text("short summary".to_owned()),
            StreamEvent::Usage {
                input: 1000,
                output: 500,
            },
            StreamEvent::Done,
        ])]),
        requests: Mutex::new(Vec::new()),
    });
    agent.provider = provider.clone();
    agent.messages = vec![
        Message::user("first question"),
        Message::assistant("first answer"),
        Message::user("second question"),
        Message::assistant("second answer"),
        Message::user("third question"),
        Message::assistant("third answer"),
    ];
    let mut tui = Tui::new();
    agent.maybe_compact(&mut tui);
    assert_eq!(agent.messages.len(), 6);
    assert!(provider.requests.lock().unwrap().is_empty());

    assert!(agent.handle_slash("/compact", &mut tui));
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].tools.is_empty(), "summarization sends no tools");
    let summarized: Vec<&str> = requests[0]
        .messages
        .iter()
        .map(|message| message.content.as_str())
        .collect();
    assert!(summarized.contains(&"first answer"), "{summarized:?}");
    assert!(summarized.contains(&"second answer"), "{summarized:?}");
    assert!(!summarized.contains(&"third question"), "{summarized:?}");
    drop(requests);

    assert_eq!(agent.messages.len(), 3);
    assert_eq!(agent.messages[0].role, "system");
    assert!(agent.messages[0].content.contains("short summary"));
    assert_eq!(agent.messages[1].content, "third question");
    assert_eq!(agent.messages[2].content, "third answer");
    let persisted = agent.session.load().unwrap();
    assert_eq!(persisted.len(), 3);
    assert!(persisted[0].content.contains("short summary"));
    assert_eq!(persisted[1].content, "third question");

    let summary = &agent.usage.models["scripted-model"];
    assert_eq!((summary.input_tokens, summary.output_tokens), (1000, 500));
    assert!((summary.cost - 0.006).abs() < 1e-9);
    assert!((agent.usage.cost - 0.006).abs() < 1e-9);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn manual_compact_reports_nothing_without_older_history() {
    let root = std::env::temp_dir().join(format!(
        "tking-agent-manual-compact-empty-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let mut agent = test_agent(&root, None);
    let provider = Arc::new(ScriptedErrorProvider {
        turns: Mutex::new(Vec::new()),
        requests: Mutex::new(Vec::new()),
    });
    agent.provider = provider.clone();
    let mut tui = Tui::new();

    assert!(agent.handle_slash("/compact", &mut tui));
    assert!(agent.messages.is_empty());

    agent.messages = vec![
        Message::user("only question"),
        Message::assistant("only answer"),
    ];
    assert!(agent.handle_slash("/compact", &mut tui));
    assert_eq!(agent.messages.len(), 2);
    assert_eq!(agent.messages[0].content, "only question");
    assert_eq!(agent.messages[1].content, "only answer");
    assert!(provider.requests.lock().unwrap().is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn compact_bills_a_distinct_compact_model() {
    let root = std::env::temp_dir().join(format!(
        "tking-agent-compact-billing-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let server = crate::provider::tests::serve_once(
        "data: {\"choices\":[{\"delta\":{\"content\":\"compact summary\"}}]}\n\ndata: {\"choices\":[],\"usage\":{\"prompt_tokens\":1000,\"completion_tokens\":500}}\n\ndata: [DONE]\n\n",
    );
    let mut agent = test_agent(&root, None);
    agent.config.providers.push(crate::config::ProviderConfig {
        name: "compact".to_owned(),
        kind: crate::config::ProviderKind::Openai,
        base_url: format!("http://127.0.0.1:{}", server.port),
        model: "compact-model".to_owned(),
        context_window: None,
    });
    agent.config.profiles.insert(
        "smol".to_owned(),
        crate::config::ProfileConfig {
            provider: "compact".to_owned(),
            model: Some("compact-model".to_owned()),
            context_window: None,
        },
    );
    agent.config.cost.insert(
        "compact-model".to_owned(),
        crate::config::CostEntry {
            input: 1.0,
            output: 2.0,
        },
    );
    agent.config.cost.insert(
        "local-model".to_owned(),
        crate::config::CostEntry {
            input: 2.0,
            output: 8.0,
        },
    );
    agent.messages = vec![
        Message::user("first question"),
        Message::assistant("first answer"),
        Message::user("second question"),
        Message::assistant("second answer"),
    ];
    let mut tui = Tui::new();
    assert!(agent.handle_slash("/compact", &mut tui));

    assert_eq!(agent.messages.len(), 3);
    assert!(agent.messages[0].content.contains("compact summary"));
    let captured = server.captured.lock().unwrap().clone();
    assert!(
        captured.contains("\"model\":\"compact-model\""),
        "{captured}"
    );
    let model = &agent.usage.models["compact-model"];
    assert_eq!((model.input_tokens, model.output_tokens), (1000, 500));
    assert!((model.cost - 0.002).abs() < 1e-9);
    assert!((agent.usage.cost - 0.002).abs() < 1e-9);
    assert!(!agent.usage.models.contains_key("local-model"));
    let _ = std::fs::remove_dir_all(&root);
}
