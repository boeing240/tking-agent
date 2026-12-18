use super::*;

#[test]
fn pre_tool_hook_blocks_the_call_with_its_output_as_reason() {
    let root = std::env::temp_dir().join(format!("tking-agent-hook-pre-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let mut agent = test_agent(&root, None);
    agent
        .config
        .permissions
        .insert("shell".to_owned(), Policy::Allow);
    agent.config.hooks.pre_tool.push(HookConfig {
        matcher: "shell".to_owned(),
        command: "echo blocked by policy & exit /b 3".to_owned(),
        timeout_ms: 5_000,
    });
    agent.permissions = PermissionEngine::new(agent.config.clone());
    let mut tui = Tui::new();
    let outcomes = agent.run_calls(
        &[task_call("h1", "shell", json!({"command": "echo ran"}))],
        &mut tui,
    );
    let outcome = &outcomes[0].0;
    assert!(outcome.is_error, "{}", outcome.content);
    assert!(
        outcome
            .content
            .contains("blocked by pre_tool hook (exit 3)"),
        "{}",
        outcome.content
    );
    assert!(
        outcome.content.contains("blocked by policy"),
        "{}",
        outcome.content
    );
    assert!(!outcome.content.contains("ran"), "{}", outcome.content);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn pre_tool_hook_keeps_quoted_arguments_and_non_ascii_output() {
    let root = std::env::temp_dir().join(format!("tking-agent-hook-quote-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let mut agent = test_agent(&root, None);
    agent
        .config
        .permissions
        .insert("shell".to_owned(), Policy::Allow);
    agent.config.hooks.pre_tool.push(HookConfig {
            matcher: "shell".to_owned(),
            command: "echo \"quoted ok\" & powershell -NoProfile -Command \"[Console]::OpenStandardOutput().Write([byte[]](0x8f,0xe0,0xa8,0xa2,0xa5,0xe2),0,6)\" & exit /b 1".to_owned(),
            timeout_ms: 5_000,
        });
    agent.permissions = PermissionEngine::new(agent.config.clone());
    let mut tui = Tui::new();
    let outcomes = agent.run_calls(
        &[task_call("h4", "shell", json!({"command": "echo ran"}))],
        &mut tui,
    );
    let content = &outcomes[0].0.content;
    assert!(outcomes[0].0.is_error, "{content}");
    assert!(content.contains("\"quoted ok\""), "{content}");
    assert!(!content.contains("\\\"quoted ok\\\""), "{content}");
    assert!(content.contains("Привет"), "{content}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn pre_tool_hook_timeout_kills_the_process_tree() {
    let root =
        std::env::temp_dir().join(format!("tking-agent-hook-timeout-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let pid = std::process::id();
    let marker = format!("started-{pid}.txt");
    let mut agent = test_agent(&root, None);
    agent
        .config
        .permissions
        .insert("shell".to_owned(), Policy::Allow);
    agent.config.hooks.pre_tool.push(HookConfig {
        matcher: "shell".to_owned(),
        command: format!("cmd /C \"echo started > {marker} & ping -n 30 127.0.0.99 >nul\""),
        timeout_ms: 2_000,
    });
    agent.permissions = PermissionEngine::new(agent.config.clone());
    let mut tui = Tui::new();
    let started = Instant::now();
    let outcomes = agent.run_calls(
        &[task_call("h2", "shell", json!({"command": "echo ran"}))],
        &mut tui,
    );
    let outcome = &outcomes[0].0;
    assert!(outcome.is_error, "{}", outcome.content);
    assert!(
        outcome
            .content
            .contains("blocked by pre_tool hook: timed out after 2000 ms"),
        "{}",
        outcome.content
    );
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(
        root.join(&marker).exists(),
        "the grandchild did not start before the timeout"
    );
    let script = format!(
        "$left = @(Get-CimInstance Win32_Process | Where-Object {{ $_.CommandLine -like ('*started-' + '{pid}' + '.txt*') -and $_.ProcessId -ne $PID }} | ForEach-Object {{ $_.ProcessId.ToString() + ' ' + $_.Name }}); Write-Output ($left -join ';')"
    );
    let probe = std::process::Command::new("powershell")
        .args(["-NoProfile", "-Command", &script])
        .output()
        .unwrap();
    let remaining = String::from_utf8_lossy(&probe.stdout).trim().to_owned();
    assert!(
        remaining.is_empty(),
        "processes survived the hook timeout: {remaining}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn post_tool_hook_receives_the_tool_result() {
    let root = std::env::temp_dir().join(format!("tking-agent-hook-post-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let mut agent = test_agent(&root, None);
    agent
        .config
        .permissions
        .insert("shell".to_owned(), Policy::Allow);
    agent.config.hooks.post_tool.push(HookConfig {
        matcher: "shell".to_owned(),
        command: "findstr post_tool > hook.json".to_owned(),
        timeout_ms: 5_000,
    });
    agent.permissions = PermissionEngine::new(agent.config.clone());
    let mut tui = Tui::new();
    let outcomes = agent.run_calls(
        &[task_call(
            "h3",
            "shell",
            json!({"command": "echo hello-from-tool"}),
        )],
        &mut tui,
    );
    assert!(!outcomes[0].0.is_error, "{}", outcomes[0].0.content);
    let payload = std::fs::read_to_string(root.join("hook.json")).unwrap();
    assert!(payload.contains("\"hook\":\"post_tool\""), "{payload}");
    assert!(payload.contains("\"tool\":\"shell\""), "{payload}");
    assert!(payload.contains("\"ok\":true"), "{payload}");
    assert!(payload.contains("hello-from-tool"), "{payload}");
    let _ = std::fs::remove_dir_all(&root);
}
