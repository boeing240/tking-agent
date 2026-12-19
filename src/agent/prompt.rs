use crate::{config, instructions, memory, skills};

use super::Agent;
use super::chat::format_context;

impl Agent {
    pub(super) fn system_prompt(&self) -> String {
        let mut prompt = format!(
            "You are the Agent extension inside the tking terminal, working in {}.\n\
             Use the available tools to inspect and change the workspace. Prefer read, glob and grep before editing.\n\
             shell: visible=true runs the command in the linked tking pane where the user sees it; background=true starts a long job; default captures output.\n\
             shell_input/shell_signal: drive an interactive command in the persistent shell (empty text polls output) and interrupt it.\n\
             task: delegate to a subagent with its own context; category=<name> applies a configured preset (provider/profile, max_steps, preloaded skills); pass max_steps: 32 for code review subagents (review categories default to 32; a subagent that runs out of steps returns a partial report); background=true starts it in the background and returns a task id (poll with task_output, follow up with task_send, stop with task_cancel).\n\
             todo: keep a phase plan (phases: [{{name, items}}], each item {{text, status: pending|in_progress|done}}); use updates to change statuses without rewriting the list.\n\
             Keep replies concise and actionable.\n",
            self.root.display()
        );
        if self.plan_mode {
            prompt.push_str(
                "Plan mode is ON: only read-only tools are available. Inspect the workspace and reply with a concrete step-by-step plan; do not claim to have changed files.\n",
            );
        }
        let instructions = instructions::prompt_section(&instructions::load(&self.root));
        if !instructions.is_empty() {
            prompt.push('\n');
            prompt.push_str(&instructions);
        }
        let skills = skills::list();
        if !skills.is_empty() {
            prompt.push_str("\nAvailable skills (load one with the skill tool):\n");
            for skill in skills {
                prompt.push_str(&format!("- {}: {}\n", skill.name, skill.description));
            }
        }
        if !self.config.categories.is_empty() {
            prompt.push_str("\nAvailable task categories (task category=\"<name>\"):\n");
            let mut categories: Vec<(&String, &config::CategoryConfig)> =
                self.config.categories.iter().collect();
            categories.sort_by(|a, b| a.0.cmp(b.0));
            for (name, category) in categories {
                let description = category
                    .description
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                if description.is_empty() {
                    prompt.push_str(&format!("- {name}\n"));
                } else {
                    prompt.push_str(&format!("- {name}: {description}\n"));
                }
            }
        }
        let memory = memory::prompt_section(&self.root);
        if !memory.is_empty() {
            prompt.push_str(&memory);
        }
        prompt.push('\n');
        prompt.push_str(&format_context(
            &self.context,
            self.bridge.as_ref().and_then(|bridge| bridge.linked),
        ));
        prompt
    }
}

pub fn is_read_only(name: &str) -> bool {
    matches!(
        name,
        "read"
            | "glob"
            | "grep"
            | "skill"
            | "memory"
            | "todo"
            | "lsp_diagnostics"
            | "lsp_definition"
            | "lsp_references"
            | "lsp_hover"
            | "lsp_document_symbols"
            | "bash_output"
            | "task_output"
            | "ask_user"
            | "mcp_list_resources"
            | "mcp_read_resource"
            | "mcp_list_resource_templates"
            | "mcp_list_prompts"
            | "mcp_get_prompt"
            | "webfetch"
    )
}
