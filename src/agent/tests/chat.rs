use crate::agent::chat::{
    PLAN_OPTIONS, PlanChoice, apply_plan_choice, format_context, format_panes, quote_selection,
    todo_badge,
};

use super::*;

#[test]
fn context_formats_cwd_last_command_and_viewport_tail() {
    let mut lines: Vec<Value> = (0..40).map(|i| json!(format!("line {i}"))).collect();
    lines.push(json!(""));
    let context = json!({
        "pane": 3,
        "cwd": "C:\\Work",
        "title": "pwsh",
        "cols": 120,
        "rows": 30,
        "last_command": {"command": "cargo test", "exit": 0, "duration_ms": 1200},
        "selection": "picked",
        "viewport": lines
    });
    let text = format_context(&context, Some(2));
    assert!(text.contains("Linked pane (id 3)"));
    assert!(text.contains("cwd: C:\\Work"));
    assert!(text.contains("last_command: cargo test (exit 0, 1200 ms)"));
    assert!(text.contains("selection:\npicked"));
    assert!(text.contains("line 39"));
    assert!(!text.contains("line 9\n"));
    assert_eq!(format_context(&Value::Null, None), "Linked pane: none");
}

#[test]
fn selection_is_quoted_into_the_prompt() {
    assert_eq!(quote_selection("explain", None), "explain");
    let quoted = quote_selection("explain", Some("a\nb"));
    assert_eq!(quoted, "Selected text from the pane:\n> a\n> b\n\nexplain");
}

#[test]
fn format_panes_lists_focused_and_other_panes() {
    let value = json!({
        "focused": 3,
        "panes": [
            {"pane": 3, "tab": 0, "focused": true, "title": "pwsh", "cwd": "C:\\Work"},
            {"pane": 4, "tab": 1, "focused": false, "title": null, "cwd": null}
        ]
    });
    assert_eq!(
        format_panes(&value),
        "* 3  tab 0  pwsh  C:\\Work\n  4  tab 1"
    );
    assert_eq!(format_panes(&json!({"panes": []})), "no panes");
}

#[test]
fn open_command_resolves_paths_relative_to_root() {
    let root = workspace_root("workspace-open");
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut agent = test_agent(&root, Some(recording_bridge(calls.clone())));
    let mut tui = Tui::new();
    let src = root.join("src").to_string_lossy().into_owned();
    let folder = root.join("my folder").to_string_lossy().into_owned();

    assert!(agent.handle_slash("/open src", &mut tui));
    assert_eq!(
        calls.lock().unwrap()[0],
        ("workspace.open".to_owned(), json!({"cwd": src}))
    );

    assert!(agent.handle_slash("/open src/main.rs", &mut tui));
    assert_eq!(
        calls.lock().unwrap()[1],
        ("workspace.open".to_owned(), json!({"cwd": src}))
    );

    assert!(agent.handle_slash("/open \"my folder\"", &mut tui));
    assert_eq!(
        calls.lock().unwrap()[2],
        ("workspace.open".to_owned(), json!({"cwd": folder}))
    );

    assert!(agent.handle_slash(&format!("/open {folder}"), &mut tui));
    assert_eq!(
        calls.lock().unwrap()[3],
        ("workspace.open".to_owned(), json!({"cwd": folder}))
    );

    let count = calls.lock().unwrap().len();
    assert!(agent.handle_slash("/open missing", &mut tui));
    assert!(agent.handle_slash("/open", &mut tui));
    assert_eq!(calls.lock().unwrap().len(), count);

    assert_eq!(
        agent.open_in_tking(Some("src/main.rs")).unwrap(),
        format!(
            "opened pane 9 at {src} for {}",
            root.join("src/main.rs").display()
        )
    );
    assert_eq!(
        agent.open_in_tking(Some("src")).unwrap(),
        format!("opened pane 9 at {src}")
    );
    let _ = std::fs::remove_dir_all(crate::config::sessions_dir(&root));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn fullscreen_command_zooms_the_attached_pane_or_opens_one() {
    let root = workspace_root("workspace-fullscreen");
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut bridge = recording_bridge(calls.clone());
    bridge.pane = 12;
    let mut agent = test_agent(&root, Some(bridge));
    let mut tui = Tui::new();

    assert!(agent.handle_slash("/fullscreen", &mut tui));
    assert_eq!(
        calls.lock().unwrap().last().unwrap(),
        &("workspace.zoom".to_owned(), json!({"on": true}))
    );
    assert!(!agent.request_fullscreen().unwrap());

    // No pane attached (e.g. a one-shot run outside a pane): opens a new
    // fullscreen pane at the targeted shell's cwd.
    agent.bridge.as_mut().unwrap().pane = 0;
    assert!(agent.request_fullscreen().unwrap());
    assert_eq!(
        calls.lock().unwrap().last().unwrap(),
        &(
            "workspace.open".to_owned(),
            json!({"cwd": "C:\\Work", "fullscreen": true})
        )
    );

    // Without a bridge the command prints an error instead of panicking.
    agent.bridge = None;
    assert!(agent.handle_slash("/fullscreen", &mut tui));
    assert!(
        agent
            .request_fullscreen()
            .unwrap_err()
            .contains("no tking bridge")
    );
    let _ = std::fs::remove_dir_all(crate::config::sessions_dir(&root));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn panes_and_focus_commands_call_the_bridge() {
    let root = workspace_root("workspace-panes");
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut agent = test_agent(&root, Some(recording_bridge(calls.clone())));
    let mut tui = Tui::new();

    assert!(agent.handle_slash("/panes", &mut tui));
    assert_eq!(
        calls.lock().unwrap()[0],
        ("workspace.list".to_owned(), json!({}))
    );
    assert_eq!(
        agent.list_tking_panes().unwrap(),
        "* 3  tab 0  pwsh  C:\\Work\n  4  tab 0  C:\\Other"
    );
    assert_eq!(
        calls.lock().unwrap()[1],
        ("workspace.list".to_owned(), json!({}))
    );

    assert!(agent.handle_slash("/focus 4", &mut tui));
    assert_eq!(
        calls.lock().unwrap()[2],
        ("workspace.focus".to_owned(), json!({"pane": 4}))
    );

    let count = calls.lock().unwrap().len();
    assert!(agent.handle_slash("/focus nope", &mut tui));
    assert!(agent.handle_slash("/focus", &mut tui));
    assert_eq!(calls.lock().unwrap().len(), count);

    assert_eq!(agent.focus_tking_pane(Some("4")).unwrap(), "focused pane 4");
    let _ = std::fs::remove_dir_all(crate::config::sessions_dir(&root));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn type_command_types_into_the_linked_pane() {
    let root = workspace_root("workspace-type");
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut agent = test_agent(&root, Some(recording_bridge(calls.clone())));
    let mut tui = Tui::new();

    assert!(agent.handle_slash("/type echo hello world", &mut tui));
    assert_eq!(
        calls.lock().unwrap()[0],
        (
            "pane.type".to_owned(),
            json!({"text": "echo hello world", "pane": 3})
        )
    );
    assert_eq!(
        agent.type_in_tking_pane(Some("hi")).unwrap(),
        "typed into pane 3"
    );
    assert_eq!(
        agent.type_in_tking_pane(None).unwrap_err(),
        "usage: /type <text>"
    );
    let _ = std::fs::remove_dir_all(crate::config::sessions_dir(&root));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn tking_commands_report_a_missing_bridge() {
    let root = workspace_root("nobridge");
    let mut agent = test_agent(&root, None);
    let mut tui = Tui::new();
    assert!(agent.handle_slash("/panes", &mut tui));
    assert!(
        agent
            .list_tking_panes()
            .unwrap_err()
            .contains("no tking bridge")
    );
    assert!(
        agent
            .open_in_tking(Some("src"))
            .unwrap_err()
            .contains("no tking bridge")
    );
    assert!(
        agent
            .open_in_tking(Some("missing"))
            .unwrap_err()
            .contains("no such path")
    );
    assert_eq!(
        agent.open_in_tking(None).unwrap_err(),
        "usage: /open <path>"
    );
    assert!(
        agent
            .focus_tking_pane(Some("3"))
            .unwrap_err()
            .contains("no tking bridge")
    );
    assert_eq!(
        agent.focus_tking_pane(Some("abc")).unwrap_err(),
        "invalid pane id `abc`"
    );
    assert_eq!(
        agent.focus_tking_pane(None).unwrap_err(),
        "usage: /focus <pane id>"
    );
    assert!(
        agent
            .type_in_tking_pane(Some("x"))
            .unwrap_err()
            .contains("no tking bridge")
    );
    assert_eq!(
        agent.type_in_tking_pane(None).unwrap_err(),
        "usage: /type <text>"
    );
    let _ = std::fs::remove_dir_all(crate::config::sessions_dir(&root));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn plan_choice_accepts_edits_and_cancels() {
    assert_eq!(PLAN_OPTIONS, ["Accept plan", "Edit plan", "Cancel"]);
    let mut plan_mode = true;
    assert_eq!(
        apply_plan_choice(&mut plan_mode, Some(0)),
        PlanChoice::Accept
    );
    assert!(!plan_mode);

    let mut plan_mode = true;
    assert_eq!(apply_plan_choice(&mut plan_mode, Some(1)), PlanChoice::Edit);
    assert!(plan_mode);

    let mut plan_mode = true;
    assert_eq!(
        apply_plan_choice(&mut plan_mode, Some(2)),
        PlanChoice::Cancel
    );
    assert!(plan_mode);

    let mut plan_mode = true;
    assert_eq!(apply_plan_choice(&mut plan_mode, None), PlanChoice::Cancel);
    assert!(plan_mode);
}

#[test]
fn todo_badge_shows_current_phase_and_unfinished_item() {
    let mut todos = vec![
        TodoItem {
            text: "read code".to_owned(),
            status: TodoStatus::Done,
            phase: Some("Plan".to_owned()),
        },
        TodoItem {
            text: "design".to_owned(),
            status: TodoStatus::InProgress,
            phase: Some("Plan".to_owned()),
        },
        TodoItem {
            text: "write tests".to_owned(),
            status: TodoStatus::Pending,
            phase: Some("Build".to_owned()),
        },
    ];
    assert_eq!(
        todo_badge(&todos).as_deref(),
        Some("todo 1/3: Plan · design")
    );

    todos[1].status = TodoStatus::Done;
    assert_eq!(
        todo_badge(&todos).as_deref(),
        Some("todo 2/3: Build · write tests")
    );

    todos.push(TodoItem {
        text: "flat item".to_owned(),
        status: TodoStatus::Pending,
        phase: None,
    });
    todos[2].status = TodoStatus::Done;
    assert_eq!(todo_badge(&todos).as_deref(), Some("todo 3/4: flat item"));
    assert_eq!(todo_badge(&[]), None);
}
