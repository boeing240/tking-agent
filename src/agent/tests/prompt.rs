use crate::agent::prompt::is_read_only;

use super::*;

#[test]
fn read_only_tools_are_identified() {
    assert!(is_read_only("read"));
    assert!(is_read_only("glob"));
    assert!(is_read_only("ask_user"));
    assert!(is_read_only("webfetch"));
    assert!(is_read_only("mcp_list_resources"));
    assert!(is_read_only("mcp_read_resource"));
    assert!(is_read_only("lsp_diagnostics"));
    assert!(is_read_only("lsp_definition"));
    assert!(is_read_only("lsp_references"));
    assert!(is_read_only("lsp_hover"));
    assert!(is_read_only("lsp_document_symbols"));
    assert!(is_read_only("mcp_list_resource_templates"));
    assert!(is_read_only("mcp_list_prompts"));
    assert!(is_read_only("mcp_get_prompt"));
    assert!(!is_read_only("write"));
    assert!(!is_read_only("shell"));
    assert!(!is_read_only("lsp_rename"));
    assert!(!is_read_only("mcp__x__y"));
}

#[test]
fn system_prompt_lists_configured_categories() {
    let root = std::env::temp_dir().join(format!(
        "tking-agent-task-category-prompt-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let mut agent = test_agent(&root, None);
    assert!(!agent.system_prompt().contains("Available task categories"));
    agent.config.categories.insert(
        "slow".to_owned(),
        crate::config::CategoryConfig {
            description: "Deep analysis".to_owned(),
            ..Default::default()
        },
    );
    agent
        .config
        .categories
        .insert("quick".to_owned(), crate::config::CategoryConfig::default());
    let prompt = agent.system_prompt();
    let quick = prompt.find("- quick\n").unwrap();
    let slow = prompt.find("- slow: Deep analysis\n").unwrap();
    assert!(quick < slow);
    let _ = std::fs::remove_dir_all(&root);
}
