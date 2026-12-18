use super::process::{decode_codepage, strip_prompt_tokens};

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;

use crate::config::Config;
use crate::memory;

use super::*;

fn temp_root(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tking-agent-tools-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn context<'a>(
    root: &Path,
    config: &'a Config,
    todos: &'a mut Vec<TodoItem>,
    background: &'a mut BackgroundTasks,
    shell: &'a mut PersistentShell,
) -> ToolContext<'a> {
    ToolContext {
        root: root.to_path_buf(),
        config,
        bridge: None,
        todos,
        background,
        shell,
        cancel: None,
        tick: None,
        interactive: false,
    }
}

#[test]
fn output_decodes_utf8_and_oem_codepage() {
    assert_eq!(decode_output("привет".as_bytes()), "привет");
    assert_eq!(
        decode_codepage(&[0x8f, 0xe0, 0xa8, 0xa2, 0xa5, 0xe2], 866),
        "Привет"
    );
}

#[test]
fn shell_output_has_no_replacement_characters() {
    let root = temp_root("codepage");
    let mut shell = PersistentShell::new(root.clone());
    let result = shell
        .run(
            "echo привет",
            Duration::from_secs(10),
            &|| false,
            &mut || {},
        )
        .unwrap();
    assert!(result.contains("привет"), "{result}");
    let result = shell
        .run(
            "nonexistent_cmd_xyz",
            Duration::from_secs(10),
            &|| false,
            &mut || {},
        )
        .unwrap();
    assert!(!result.contains('\u{fffd}'), "{result}");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn persistent_shell_keeps_cd_and_reports_exit_code() {
    let root = temp_root("persist");
    fs::create_dir_all(root.join("sub")).unwrap();
    let mut shell = PersistentShell::new(root.clone());
    let first = shell
        .run("cd sub", Duration::from_secs(10), &|| false, &mut || {})
        .unwrap();
    assert!(first.contains("exit: 0"), "{first}");
    let second = shell
        .run("cd", Duration::from_secs(10), &|| false, &mut || {})
        .unwrap();
    assert!(second.contains("sub"), "{second}");
    let failed = shell
        .run("exit /b 7", Duration::from_secs(10), &|| false, &mut || {})
        .unwrap();
    assert!(failed.contains("exit: 7"), "{failed}");
    let alive = shell
        .run(
            "echo still-here",
            Duration::from_secs(10),
            &|| false,
            &mut || {},
        )
        .unwrap();
    assert!(alive.contains("still-here"), "{alive}");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn persistent_shell_timeout_recreates_the_shell() {
    let root = temp_root("timeout");
    fs::create_dir_all(root.join("sub")).unwrap();
    let mut shell = PersistentShell::new(root.clone());
    let before = shell
        .run("cd sub", Duration::from_secs(10), &|| false, &mut || {})
        .unwrap();
    assert!(before.contains("exit: 0"));
    let timed_out = shell
        .run(
            "ping -n 20 127.0.0.1 >nul",
            Duration::from_millis(500),
            &|| false,
            &mut || {},
        )
        .unwrap_err();
    assert!(timed_out.contains("timed out"), "{timed_out}");
    assert!(timed_out.contains("exit: -1"), "{timed_out}");
    let after = shell
        .run("cd", Duration::from_secs(10), &|| false, &mut || {})
        .unwrap();
    assert!(
        !after.contains("sub"),
        "a new shell starts in the project root: {after}"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn persistent_shell_cancel_returns_error_and_resets() {
    let root = temp_root("cancel");
    let mut shell = PersistentShell::new(root.clone());
    let result = shell.run(
        "ping -n 20 127.0.0.1 >nul",
        Duration::from_secs(30),
        &|| true,
        &mut || {},
    );
    assert_eq!(result.unwrap_err(), "cancelled");
    assert!(shell.inner.is_none());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn persistent_shell_input_drives_an_interactive_command() {
    let root = temp_root("shell-input");
    let mut shell = PersistentShell::new(root.clone());
    let prompt = shell
        .input(
            "set /p name=Name: ",
            true,
            Duration::from_millis(600),
            &|| false,
            &mut || {},
        )
        .unwrap();
    assert!(prompt.contains("status: running"), "{prompt}");
    assert!(prompt.contains("Name: "), "{prompt}");
    let done = shell
        .input("bob", true, Duration::from_secs(5), &|| false, &mut || {})
        .unwrap();
    assert!(done.contains("status: idle"), "{done}");
    let echoed = shell
        .input(
            "echo [%name%]",
            true,
            Duration::from_secs(5),
            &|| false,
            &mut || {},
        )
        .unwrap();
    assert!(echoed.contains("status: idle"), "{echoed}");
    assert!(echoed.contains("[bob]"), "{echoed}");
    let regular = shell
        .run(
            "echo regular",
            Duration::from_secs(10),
            &|| false,
            &mut || {},
        )
        .unwrap();
    assert!(regular.contains("regular"), "{regular}");
    let again = shell
        .input(
            "set /p other=Other: ",
            true,
            Duration::from_millis(600),
            &|| false,
            &mut || {},
        )
        .unwrap();
    assert!(again.contains("status: running"), "{again}");
    assert!(again.contains("Other: "), "{again}");
    let answered = shell
        .input("done", true, Duration::from_secs(5), &|| false, &mut || {})
        .unwrap();
    assert!(answered.contains("status: idle"), "{answered}");
    let polled = shell
        .input("", true, Duration::from_millis(200), &|| false, &mut || {})
        .unwrap();
    assert!(polled.starts_with("status: idle"), "{polled}");
    let partial = shell
        .input(
            "echo par",
            false,
            Duration::from_millis(200),
            &|| false,
            &mut || {},
        )
        .unwrap();
    assert!(partial.contains("status: running"), "{partial}");
    let completed = shell
        .input(
            "tial-line",
            true,
            Duration::from_secs(5),
            &|| false,
            &mut || {},
        )
        .unwrap();
    assert!(completed.contains("status: idle"), "{completed}");
    assert!(completed.contains("partial-line"), "{completed}");
    let literal = shell
        .input(
            "echo __TK_PROMPT__",
            true,
            Duration::from_secs(5),
            &|| false,
            &mut || {},
        )
        .unwrap();
    assert!(literal.contains("status: idle"), "{literal}");
    assert!(literal.contains("__TK_PROMPT__"), "{literal}");
    let exited = shell
        .input("exit", true, Duration::from_secs(5), &|| false, &mut || {})
        .unwrap();
    assert!(exited.contains("status: exited"), "{exited}");
    let restarted = shell
        .run(
            "echo restarted",
            Duration::from_secs(10),
            &|| false,
            &mut || {},
        )
        .unwrap();
    assert!(restarted.contains("restarted"), "{restarted}");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn persistent_shell_signal_interrupts_and_kills_a_busy_shell() {
    let root = temp_root("shell-signal");
    let mut shell = PersistentShell::new(root.clone());
    assert!(
        shell
            .signal(
                "interrupt",
                Duration::from_millis(200),
                &|| false,
                &mut || {}
            )
            .unwrap_err()
            .contains("not running")
    );
    let started = shell
        .input(
            "ping -n 20 127.0.0.1 >nul",
            true,
            Duration::from_millis(300),
            &|| false,
            &mut || {},
        )
        .unwrap();
    assert!(started.contains("status: running"), "{started}");
    let busy = shell
        .run("echo x", Duration::from_secs(5), &|| false, &mut || {})
        .unwrap_err();
    assert!(busy.contains("busy"), "{busy}");
    let polled = shell
        .input("", true, Duration::from_millis(200), &|| false, &mut || {})
        .unwrap();
    assert!(polled.contains("status: running"), "{polled}");
    let interrupted = shell
        .signal(
            "interrupt",
            Duration::from_millis(500),
            &|| false,
            &mut || {},
        )
        .unwrap();
    assert!(interrupted.contains("at the prompt"), "{interrupted}");
    let after = shell
        .input(
            "echo after-signal",
            true,
            Duration::from_secs(5),
            &|| false,
            &mut || {},
        )
        .unwrap();
    assert!(after.contains("status: idle"), "{after}");
    assert!(after.contains("after-signal"), "{after}");
    assert_eq!(
        shell
            .signal(
                "interrupt",
                Duration::from_millis(200),
                &|| false,
                &mut || {}
            )
            .unwrap(),
        "shell is idle"
    );
    let builtin = shell
        .input(
            "set /p waiting=Wait: ",
            true,
            Duration::from_millis(600),
            &|| false,
            &mut || {},
        )
        .unwrap();
    assert!(builtin.contains("status: running"), "{builtin}");
    let fallback = shell
        .signal(
            "interrupt",
            Duration::from_millis(200),
            &|| false,
            &mut || {},
        )
        .unwrap();
    assert!(fallback.contains("killed the shell"), "{fallback}");
    let revived = shell
        .input(
            "echo revived",
            true,
            Duration::from_secs(5),
            &|| false,
            &mut || {},
        )
        .unwrap();
    assert!(revived.contains("revived"), "{revived}");
    let killed = shell
        .signal("kill", Duration::from_millis(200), &|| false, &mut || {})
        .unwrap();
    assert!(killed.contains("killed the shell"), "{killed}");
    assert!(
        shell
            .signal("bogus", Duration::from_millis(200), &|| false, &mut || {})
            .is_err()
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn prompt_tokens_are_stripped_from_output() {
    assert_eq!(
        strip_prompt_tokens("hello\r\n\r\n__TK_P_1234_7__ "),
        "hello\r\n\r\n"
    );
    assert_eq!(
        strip_prompt_tokens("__TK_PROMPT__ stays"),
        "__TK_PROMPT__ stays"
    );
    assert_eq!(strip_prompt_tokens("a __TK_P_x__ b"), "a __TK_P_x__ b");
}

#[test]
fn persistent_shell_reconciles_a_command_that_finished_between_calls() {
    let root = temp_root("shell-stale");
    let mut shell = PersistentShell::new(root.clone());
    let started = shell
        .input(
            "ping -n 2 127.0.0.1 >nul",
            true,
            Duration::from_millis(100),
            &|| false,
            &mut || {},
        )
        .unwrap();
    assert!(started.contains("status: running"), "{started}");
    thread::sleep(Duration::from_millis(1800));
    let next = shell
        .input(
            "echo after-stale",
            true,
            Duration::from_secs(5),
            &|| false,
            &mut || {},
        )
        .unwrap();
    assert!(next.contains("status: idle"), "{next}");
    assert!(next.contains("after-stale"), "{next}");
    let started = shell
        .input(
            "ping -n 2 127.0.0.1 >nul",
            true,
            Duration::from_millis(100),
            &|| false,
            &mut || {},
        )
        .unwrap();
    assert!(started.contains("status: running"), "{started}");
    thread::sleep(Duration::from_millis(1800));
    let interrupted = shell
        .signal(
            "interrupt",
            Duration::from_millis(200),
            &|| false,
            &mut || {},
        )
        .unwrap();
    assert!(interrupted.contains("shell is idle"), "{interrupted}");
    let after = shell
        .input(
            "echo still-works",
            true,
            Duration::from_secs(5),
            &|| false,
            &mut || {},
        )
        .unwrap();
    assert!(after.contains("status: idle"), "{after}");
    assert!(after.contains("still-works"), "{after}");
    let started = shell
        .input(
            "ping -n 2 127.0.0.1 >nul & echo late-output",
            true,
            Duration::from_millis(100),
            &|| false,
            &mut || {},
        )
        .unwrap();
    assert!(started.contains("status: running"), "{started}");
    thread::sleep(Duration::from_millis(1800));
    let via_run = shell
        .run(
            "echo via-run",
            Duration::from_secs(10),
            &|| false,
            &mut || {},
        )
        .unwrap();
    assert!(via_run.contains("late-output"), "{via_run}");
    assert!(via_run.contains("via-run"), "{via_run}");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn persistent_shell_recovers_when_a_command_changes_the_prompt() {
    let root = temp_root("shell-prompt-change");
    fs::create_dir_all(root.join("sub")).unwrap();
    let mut shell = PersistentShell::new(root.clone());
    let cd = shell
        .run("cd sub", Duration::from_secs(10), &|| false, &mut || {})
        .unwrap();
    assert!(cd.contains("exit: 0"), "{cd}");
    let changed = shell
        .run("prompt $G", Duration::from_secs(10), &|| false, &mut || {})
        .unwrap();
    assert!(changed.contains("exit: 0"), "{changed}");
    let cwd = shell
        .run("cd", Duration::from_secs(10), &|| false, &mut || {})
        .unwrap();
    assert!(cwd.contains("sub"), "{cwd}");
    let after = shell
        .run(
            "echo after-prompt-change",
            Duration::from_secs(10),
            &|| false,
            &mut || {},
        )
        .unwrap();
    assert!(after.contains("after-prompt-change"), "{after}");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn shell_input_and_signal_tools_round_trip() {
    let root = temp_root("shell-input-tool");
    let config = Config::default();
    let mut todos = Vec::new();
    let mut background = BackgroundTasks::default();
    let mut shell = PersistentShell::new(root.clone());
    let mut ctx = context(&root, &config, &mut todos, &mut background, &mut shell);
    let out = execute(
        "shell_input",
        &json!({"text": "set /p answer=Ask: ", "wait_ms": 600}),
        &mut ctx,
    );
    assert!(!out.is_error, "{}", out.content);
    assert!(out.content.contains("status: running"), "{}", out.content);
    let done = execute("shell_input", &json!({"text": "42"}), &mut ctx);
    assert!(!done.is_error, "{}", done.content);
    assert!(done.content.contains("status: idle"), "{}", done.content);
    let echoed = execute("shell_input", &json!({"text": "echo %answer%"}), &mut ctx);
    assert!(!echoed.is_error, "{}", echoed.content);
    assert!(echoed.content.contains("42"), "{}", echoed.content);
    let kill = execute("shell_signal", &json!({"signal": "kill"}), &mut ctx);
    assert!(!kill.is_error, "{}", kill.content);
    assert!(
        kill.content.contains("killed the shell"),
        "{}",
        kill.content
    );
    let missing = execute("shell_signal", &json!({}), &mut ctx);
    assert!(missing.is_error, "{}", missing.content);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn glob_matching_supports_double_star_and_questions() {
    assert!(glob_match("**/*.rs", "src/main.rs"));
    assert!(glob_match("src/*.rs", "src/main.rs"));
    assert!(!glob_match("src/*.rs", "src/deep/main.rs"));
    assert!(glob_match("a?c.txt", "abc.txt"));
    assert!(!glob_match("a?c.txt", "ac.txt"));
}

#[test]
fn read_write_edit_glob_grep_round_trip() {
    let root = temp_root("files");
    let config = Config::default();
    let mut todos = Vec::new();
    let mut background = BackgroundTasks::default();
    let mut shell = PersistentShell::new(root.clone());
    let mut ctx = context(&root, &config, &mut todos, &mut background, &mut shell);
    assert!(
        !execute(
            "write",
            &json!({"path": "notes/a.txt", "content": "one\ntwo\nthree\n"}),
            &mut ctx
        )
        .is_error
    );
    let read = execute(
        "read",
        &json!({"path": "notes/a.txt", "offset": 2, "limit": 1}),
        &mut ctx,
    );
    assert_eq!(read.content, "   2: two\n… (truncated at line 3)\n");
    let edit = execute(
        "edit",
        &json!({"path": "notes/a.txt", "old": "two", "new": "TWO"}),
        &mut ctx,
    );
    assert!(!edit.is_error);
    let glob = execute("glob", &json!({"pattern": "**/*.txt"}), &mut ctx);
    assert_eq!(glob.content, "notes/a.txt");
    let grep = execute("grep", &json!({"pattern": "TWO"}), &mut ctx);
    assert_eq!(grep.content, "notes/a.txt:2: TWO");
    let outside = execute("read", &json!({"path": "../outside.txt"}), &mut ctx);
    assert!(outside.is_error);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn edit_reports_ambiguous_matches() {
    let root = temp_root("edit");
    let config = Config::default();
    let mut todos = Vec::new();
    let mut background = BackgroundTasks::default();
    let mut shell = PersistentShell::new(root.clone());
    let mut ctx = context(&root, &config, &mut todos, &mut background, &mut shell);
    execute(
        "write",
        &json!({"path": "a.txt", "content": "x x"}),
        &mut ctx,
    );
    let result = execute(
        "edit",
        &json!({"path": "a.txt", "old": "x", "new": "y"}),
        &mut ctx,
    );
    assert!(result.is_error);
    assert!(result.content.contains("2 times"));
    let result = execute(
        "edit",
        &json!({"path": "a.txt", "old": "x", "new": "y", "replace_all": true}),
        &mut ctx,
    );
    assert!(!result.is_error);
    let read = execute("read", &json!({"path": "a.txt"}), &mut ctx);
    assert!(read.content.contains("y y"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn todo_skill_and_memory_tools_work() {
    let root = temp_root("todo");
    let config = Config::default();
    let mut todos = Vec::new();
    let mut background = BackgroundTasks::default();
    let mut shell = PersistentShell::new(root.clone());
    let mut ctx = context(&root, &config, &mut todos, &mut background, &mut shell);
    let result = execute(
        "todo",
        &json!({"items": [{"text": "first"}, {"text": "second", "done": true}]}),
        &mut ctx,
    );
    assert_eq!(result.content, "[ ] first\n[x] second");
    let written = execute(
        "memory",
        &json!({"action": "write", "name": "note1", "content": "project fact"}),
        &mut ctx,
    );
    assert!(!written.is_error, "{}", written.content);
    assert!(written.content.contains("project"));
    let read = execute(
        "memory",
        &json!({"action": "read", "name": "note1"}),
        &mut ctx,
    );
    assert_eq!(read.content, "project fact");
    let listed = execute("memory", &json!({"action": "list"}), &mut ctx);
    assert!(
        listed.content.contains("project/note1"),
        "{}",
        listed.content
    );
    assert_eq!(todos.len(), 2);
    let _ = fs::remove_dir_all(memory::dir_for(&root, memory::Scope::Project));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn todo_phases_group_and_updates_patch_statuses() {
    let root = temp_root("todo-phases");
    let config = Config::default();
    let mut todos = Vec::new();
    let mut background = BackgroundTasks::default();
    let mut shell = PersistentShell::new(root.clone());
    let mut ctx = context(&root, &config, &mut todos, &mut background, &mut shell);
    let listed = execute(
        "todo",
        &json!({
            "phases": [
                {"name": "Plan", "items": ["read code", {"text": "design", "status": "done"}]},
                {"name": "Build", "items": [{"text": "write", "status": "in_progress"}, {"text": "test"}]}
            ]
        }),
        &mut ctx,
    );
    assert!(!listed.is_error, "{}", listed.content);
    assert_eq!(
        listed.content,
        "## Plan\n  [ ] read code\n  [x] design\n## Build\n  [~] write\n  [ ] test"
    );
    assert_eq!(ctx.todos.len(), 4);
    assert_eq!(ctx.todos[0].phase.as_deref(), Some("Plan"));
    assert_eq!(ctx.todos[2].status, TodoStatus::InProgress);

    let updated = execute(
        "todo",
        &json!({"updates": [
            {"text": "read code", "status": "done"},
            {"text": "test", "status": "in_progress"}
        ]}),
        &mut ctx,
    );
    assert!(!updated.is_error, "{}", updated.content);
    assert_eq!(ctx.todos.len(), 4);
    assert_eq!(ctx.todos[0].status, TodoStatus::Done);
    assert_eq!(ctx.todos[3].status, TodoStatus::InProgress);
    assert!(
        updated
            .content
            .contains("## Build\n  [~] write\n  [~] test")
    );

    let missing = execute(
        "todo",
        &json!({"updates": [{"text": "nope", "status": "done"}]}),
        &mut ctx,
    );
    assert!(missing.is_error);
    assert!(missing.content.contains("unknown todo item: nope"));
    assert_eq!(ctx.todos[2].status, TodoStatus::InProgress);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn todo_items_read_the_legacy_done_format() {
    let old: TodoItem = serde_json::from_str(r#"{"text":"legacy","done":true}"#).unwrap();
    assert_eq!(old.status, TodoStatus::Done);
    assert_eq!(old.phase, None);
    let open: TodoItem = serde_json::from_str(r#"{"text":"open","done":false}"#).unwrap();
    assert_eq!(open.status, TodoStatus::Pending);
    let phased: TodoItem =
        serde_json::from_str(r#"{"text":"ship","status":"in_progress","phase":"0.4.0"}"#).unwrap();
    assert_eq!(phased.status, TodoStatus::InProgress);
    assert_eq!(phased.phase.as_deref(), Some("0.4.0"));
    let json = serde_json::to_string(&phased).unwrap();
    assert!(json.contains("\"status\":\"in_progress\""), "{json}");
    assert!(!json.contains("\"done\""), "{json}");
}

#[test]
fn shell_runs_and_captures_exit_code() {
    let root = temp_root("shell");
    let config = Config::default();
    let mut todos = Vec::new();
    let mut background = BackgroundTasks::default();
    let mut shell = PersistentShell::new(root.clone());
    let mut ctx = context(&root, &config, &mut todos, &mut background, &mut shell);
    let result = execute("shell", &json!({"command": "echo hello-shell"}), &mut ctx);
    assert!(!result.is_error, "{}", result.content);
    assert!(result.content.contains("exit: 0"));
    assert!(result.content.contains("hello-shell"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn background_shell_reports_output_and_can_be_killed() {
    let root = temp_root("background");
    let config = Config::default();
    let mut todos = Vec::new();
    let mut background = BackgroundTasks::default();
    let mut shell = PersistentShell::new(root.clone());
    let mut ctx = context(&root, &config, &mut todos, &mut background, &mut shell);
    let started = execute(
        "shell",
        &json!({"command": "echo bg-line && ping -n 3 127.0.0.1 >nul", "background": true}),
        &mut ctx,
    );
    assert!(!started.is_error);
    let id: u64 = started
        .content
        .split_whitespace()
        .last()
        .unwrap()
        .parse()
        .unwrap();
    thread::sleep(Duration::from_millis(600));
    let output = execute("bash_output", &json!({"task_id": id}), &mut ctx);
    assert!(output.content.contains("bg-line"), "{}", output.content);
    let killed = execute("bash_kill", &json!({"task_id": id}), &mut ctx);
    assert!(killed.content.contains("killed"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn task_tools_report_missing_subagents_and_empty_messages() {
    let root = temp_root("tasktools");
    let config = Config::default();
    let mut todos = Vec::new();
    let mut background = BackgroundTasks::default();
    let mut shell = PersistentShell::new(root.clone());
    let mut ctx = context(&root, &config, &mut todos, &mut background, &mut shell);
    let missing = execute("task_output", &json!({"task_id": 99}), &mut ctx);
    assert!(missing.is_error);
    assert!(missing.content.contains("no background subagent 99"));
    let empty = execute(
        "task_send",
        &json!({"task_id": 99, "message": "  "}),
        &mut ctx,
    );
    assert!(empty.is_error);
    assert!(empty.content.contains("empty `message`"));
    let cancel = execute("task_cancel", &json!({"task_id": 99}), &mut ctx);
    assert!(cancel.is_error);
    assert!(cancel.content.contains("no background subagent 99"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn shell_honours_the_context_cancel_callback() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let root = temp_root("shellctxcancel");
    let config = Config::default();
    let mut todos = Vec::new();
    let mut background = BackgroundTasks::default();
    let mut shell = PersistentShell::new(root.clone());
    let flag = Arc::new(AtomicBool::new(false));
    let flag_clone = Arc::clone(&flag);
    let cancel = move || flag_clone.load(Ordering::SeqCst);
    let setter = thread::spawn(move || {
        thread::sleep(Duration::from_millis(200));
        flag.store(true, Ordering::SeqCst);
    });
    let started = Instant::now();
    let outcome = {
        let mut ctx = ToolContext {
            root: root.clone(),
            config: &config,
            bridge: None,
            todos: &mut todos,
            background: &mut background,
            shell: &mut shell,
            cancel: Some(&cancel),
            tick: None,
            interactive: true,
        };
        execute(
            "shell",
            &json!({"command": "ping -n 30 127.0.0.1 >nul"}),
            &mut ctx,
        )
    };
    setter.join().unwrap();
    assert!(outcome.is_error, "{}", outcome.content);
    assert!(outcome.content.contains("cancelled"), "{}", outcome.content);
    assert!(started.elapsed() < Duration::from_secs(5));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn background_tasks_report_finished_events_once() {
    let root = temp_root("bgevent");
    let mut background = BackgroundTasks::default();
    let id = background.spawn(&root, "echo bg-done").unwrap();
    assert_eq!(background.running_count(), 1);
    let mut events = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while events.is_empty() && Instant::now() < deadline {
        events = background.drain_finished();
        if events.is_empty() {
            thread::sleep(Duration::from_millis(50));
        }
    }
    assert_eq!(events.len(), 1, "one finished event");
    assert_eq!(events[0].id, id);
    assert_eq!(events[0].status, "exited 0");
    assert!(!events[0].agent);
    assert!(events[0].tail.contains("bg-done"), "{}", events[0].tail);
    assert!(background.drain_finished().is_empty());
    assert_eq!(background.running_count(), 0);
    let _ = fs::remove_dir_all(&root);
}

fn serve_once(status: &'static str, content_type: &'static str, body: &'static str) -> u16 {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buffer = [0u8; 2048];
            let mut request = Vec::new();
            loop {
                match stream.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => {
                        request.extend_from_slice(&buffer[..read]);
                        if request.windows(4).any(|window| window == b"\r\n\r\n") {
                            break;
                        }
                    }
                }
            }
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
    port
}

#[test]
fn webfetch_converts_html_and_guards_local_urls_and_errors() {
    let root = temp_root("webfetch");
    let mut config = Config::default();
    let mut todos = Vec::new();
    let mut background = BackgroundTasks::default();
    let mut shell = PersistentShell::new(root.clone());
    {
        let mut ctx = context(&root, &config, &mut todos, &mut background, &mut shell);
        let bad_scheme = execute("webfetch", &json!({"url": "file:///C:/x"}), &mut ctx);
        assert!(bad_scheme.is_error);
        assert!(
            bad_scheme.content.contains("http"),
            "{}",
            bad_scheme.content
        );
        let blocked = execute("webfetch", &json!({"url": "http://127.0.0.1:1/"}), &mut ctx);
        assert!(blocked.is_error);
        assert!(blocked.content.contains("local"), "{}", blocked.content);
        let bad_format = execute(
            "webfetch",
            &json!({"url": "http://127.0.0.1:1/", "format": "pdf"}),
            &mut ctx,
        );
        assert!(bad_format.is_error);
        assert!(
            bad_format.content.contains("format"),
            "{}",
            bad_format.content
        );
    }
    config.allow_local = true;
    let mut ctx = context(&root, &config, &mut todos, &mut background, &mut shell);
    let port = serve_once(
        "200 OK",
        "text/html; charset=utf-8",
        "<h1>Hello &amp; bye</h1><p>Body <b>text</b></p><script>x()</script>",
    );
    let md = execute(
        "webfetch",
        &json!({"url": format!("http://127.0.0.1:{port}/")}),
        &mut ctx,
    );
    assert!(!md.is_error, "{}", md.content);
    assert!(md.content.contains("# Hello & bye"), "{}", md.content);
    assert!(md.content.contains("**text**"), "{}", md.content);
    assert!(!md.content.contains("<script"), "{}", md.content);
    let port = serve_once("200 OK", "text/html", "<h1>Hello</h1><p>Body</p>");
    let text = execute(
        "webfetch",
        &json!({"url": format!("http://127.0.0.1:{port}/"), "format": "text"}),
        &mut ctx,
    );
    assert!(!text.is_error, "{}", text.content);
    assert!(text.content.contains("Hello"), "{}", text.content);
    assert!(!text.content.contains('<'), "{}", text.content);
    let port = serve_once("404 Not Found", "text/plain", "missing page");
    let missing = execute(
        "webfetch",
        &json!({"url": format!("http://127.0.0.1:{port}/")}),
        &mut ctx,
    );
    assert!(missing.is_error);
    assert!(missing.content.contains("HTTP 404"), "{}", missing.content);
    assert!(
        missing.content.contains("missing page"),
        "{}",
        missing.content
    );
    let _ = fs::remove_dir_all(&root);
}
