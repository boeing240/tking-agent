use serde_json::json;

use crate::provider::ToolSpec;

pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "read".to_owned(),
            description: "Read a text file with line numbers; offset and limit are optional.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "offset": {"type": "number"},
                    "limit": {"type": "number"}
                },
                "required": ["path"]
            }),
        },
        ToolSpec {
            name: "write".to_owned(),
            description: "Create or overwrite a file with the given content.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "content": {"type": "string"}
                },
                "required": ["path", "content"]
            }),
        },
        ToolSpec {
            name: "edit".to_owned(),
            description: "Replace an exact text block in a file; fails when the block is missing or ambiguous.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "old": {"type": "string"},
                    "new": {"type": "string"},
                    "replace_all": {"type": "boolean"}
                },
                "required": ["path", "old", "new"]
            }),
        },
        ToolSpec {
            name: "glob".to_owned(),
            description: "Find project files matching a glob pattern such as **/*.rs.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {"pattern": {"type": "string"}},
                "required": ["pattern"]
            }),
        },
        ToolSpec {
            name: "grep".to_owned(),
            description: "Search project files for a literal text pattern.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string"},
                    "path": {"type": "string"},
                    "case_insensitive": {"type": "boolean"}
                },
                "required": ["pattern"]
            }),
        },
        ToolSpec {
            name: "shell".to_owned(),
            description: "Run a shell command. visible=true types it into the linked tking pane; background=true returns a task id.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": {"type": "string"},
                    "visible": {"type": "boolean"},
                    "background": {"type": "boolean"},
                    "timeout_ms": {"type": "number"}
                },
                "required": ["command"]
            }),
        },
        ToolSpec {
            name: "shell_input".to_owned(),
            description: "Send input to an interactive command in the persistent shell and return its new output; empty text only polls output. Status is idle when the shell is back at the prompt, running while the command is still alive.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "text": {"type": "string"},
                    "enter": {"type": "boolean"},
                    "wait_ms": {"type": "number"}
                }
            }),
        },
        ToolSpec {
            name: "shell_signal".to_owned(),
            description: "Signal the persistent shell: interrupt kills the child processes of the running command (the shell keeps its cwd and environment when the prompt returns within 500 ms, otherwise the shell tree is killed), kill terminates the shell and its children; a killed shell restarts on the next call.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "signal": {"type": "string", "enum": ["interrupt", "kill"]}
                },
                "required": ["signal"]
            }),
        },
        ToolSpec {
            name: "todo".to_owned(),
            description: "Maintain the session todo list: `phases: [{name, items}]` or `items` replaces the list; `updates: [{text, status}]` changes item statuses in place (pending, in_progress, done).".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "phases": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "name": {"type": "string"},
                                "items": {
                                    "type": "array",
                                    "items": {
                                        "type": "object",
                                        "properties": {
                                            "text": {"type": "string"},
                                            "status": {"type": "string", "enum": ["pending", "in_progress", "done"]},
                                            "done": {"type": "boolean"}
                                        },
                                        "required": ["text"]
                                    }
                                }
                            },
                            "required": ["name", "items"]
                        }
                    },
                    "items": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "text": {"type": "string"},
                                "status": {"type": "string", "enum": ["pending", "in_progress", "done"]},
                                "done": {"type": "boolean"},
                                "phase": {"type": "string"}
                            },
                            "required": ["text"]
                        }
                    },
                    "updates": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "text": {"type": "string"},
                                "status": {"type": "string", "enum": ["pending", "in_progress", "done"]}
                            },
                            "required": ["text", "status"]
                        }
                    }
                }
            }),
        },
        ToolSpec {
            name: "task".to_owned(),
            description: "Delegate a self-contained task to a subagent with its own context and tools; returns its final answer. Optional category picks a configured preset (default provider/profile, max_steps and preloaded skills), provider picks a configured provider, profile picks a configured model profile, and max_steps limits tool steps (default 8, max 32; review categories default to 32, code review subagents should get max_steps: 32, and a subagent that runs out of steps returns a partial report instead of an empty answer); explicit arguments override the category. background=true returns a task id instead of waiting; isolate=true runs in a temporary git worktree on branch tking-agent/<id>; merge=true (with isolate) merges that branch into the main working tree after a successful run when the main tree is still clean and HEAD has not moved.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "prompt": {"type": "string"},
                    "description": {"type": "string"},
                    "category": {"type": "string", "description": "Category preset from config categories; supplies default provider/profile, max_steps and preloaded skills."},
                    "provider": {"type": "string", "description": "Provider name from config; defaults to the current provider."},
                    "profile": {"type": "string", "description": "Model profile name from config profiles; cannot be combined with provider."},
                    "max_steps": {"type": "integer", "minimum": 1, "maximum": 32, "description": "Maximum tool steps for the subagent (default 8, max 32; use 32 for code reviews)."},
                    "background": {"type": "boolean", "description": "Run the subagent in the background; returns a task id."},
                    "isolate": {"type": "boolean", "description": "Run the subagent in a temporary git worktree on branch tking-agent/<id>; requires a git repository."},
                    "merge": {"type": "boolean", "description": "With isolate=true, merge the subagent branch into the main working tree after a successful run if the main tree is still clean and HEAD has not moved; on conflict or error the merge is aborted and the branch is kept."}
                },
                "required": ["prompt"]
            }),
        },
        ToolSpec {
            name: "task_output".to_owned(),
            description: "Read the current output and status of a background subagent.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {"task_id": {"type": "number"}},
                "required": ["task_id"]
            }),
        },
        ToolSpec {
            name: "task_send".to_owned(),
            description: "Send a follow-up message to a background subagent and continue it.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "task_id": {"type": "number"},
                    "message": {"type": "string"}
                },
                "required": ["task_id", "message"]
            }),
        },
        ToolSpec {
            name: "task_cancel".to_owned(),
            description: "Stop a background subagent.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {"task_id": {"type": "number"}},
                "required": ["task_id"]
            }),
        },
        ToolSpec {
            name: "skill".to_owned(),
            description: "List installed skills or load one skill's instructions by name.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {"name": {"type": "string"}}
            }),
        },
        ToolSpec {
            name: "memory".to_owned(),
            description: "List, read or write durable memory notes; scope is project (default) or global.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["list", "read", "write"]},
                    "name": {"type": "string"},
                    "content": {"type": "string"},
                    "scope": {"type": "string", "enum": ["project", "global"]}
                },
                "required": ["action"]
            }),
        },
        ToolSpec {
            name: "ask_user".to_owned(),
            description: "Ask the user a question; optionally offer choices and allow a free-text answer.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "question": {"type": "string"},
                    "options": {"type": "array", "items": {"type": "string"}},
                    "allow_free_text": {"type": "boolean"}
                },
                "required": ["question"]
            }),
        },
        ToolSpec {
            name: "bash_output".to_owned(),
            description: "Read the current output and status of a background shell task.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {"task_id": {"type": "number"}},
                "required": ["task_id"]
            }),
        },
        ToolSpec {
            name: "bash_kill".to_owned(),
            description: "Stop a background shell task.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {"task_id": {"type": "number"}},
                "required": ["task_id"]
            }),
        },
        ToolSpec {
            name: "lsp_diagnostics".to_owned(),
            description: "Ask the configured language server for diagnostics of a project file.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {"path": {"type": "string"}},
                "required": ["path"]
            }),
        },
        ToolSpec {
            name: "lsp_definition".to_owned(),
            description: "Find the definition of the symbol at a 1-based line and character in a project file.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "line": {"type": "number"},
                    "character": {"type": "number"}
                },
                "required": ["path", "line", "character"]
            }),
        },
        ToolSpec {
            name: "lsp_references".to_owned(),
            description: "Find all references to the symbol at a 1-based line and character in a project file.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "line": {"type": "number"},
                    "character": {"type": "number"}
                },
                "required": ["path", "line", "character"]
            }),
        },
        ToolSpec {
            name: "lsp_hover".to_owned(),
            description: "Get hover information (type, docs) for the symbol at a 1-based line and character in a project file.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "line": {"type": "number"},
                    "character": {"type": "number"}
                },
                "required": ["path", "line", "character"]
            }),
        },
        ToolSpec {
            name: "lsp_document_symbols".to_owned(),
            description: "List the symbols (functions, types, fields) defined in a project file.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {"path": {"type": "string"}},
                "required": ["path"]
            }),
        },
        ToolSpec {
            name: "lsp_rename".to_owned(),
            description: "Rename the symbol at a 1-based line and character in a project file, applying the language server's edits to the affected files.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "line": {"type": "number"},
                    "character": {"type": "number"},
                    "new_name": {"type": "string"}
                },
                "required": ["path", "line", "character", "new_name"]
            }),
        },
        ToolSpec {
            name: "mcp_list_resources".to_owned(),
            description: "List the resources exposed by a configured MCP server.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {"server": {"type": "string"}},
                "required": ["server"]
            }),
        },
        ToolSpec {
            name: "mcp_read_resource".to_owned(),
            description: "Read one resource (by URI) from a configured MCP server.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "server": {"type": "string"},
                    "uri": {"type": "string"}
                },
                "required": ["server", "uri"]
            }),
        },
        ToolSpec {
            name: "mcp_list_resource_templates".to_owned(),
            description: "List the resource templates exposed by a configured MCP server.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {"server": {"type": "string"}},
                "required": ["server"]
            }),
        },
        ToolSpec {
            name: "mcp_list_prompts".to_owned(),
            description: "List the prompt templates exposed by a configured MCP server.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {"server": {"type": "string"}},
                "required": ["server"]
            }),
        },
        ToolSpec {
            name: "mcp_get_prompt".to_owned(),
            description: "Render one prompt template (by name) from a configured MCP server; `arguments` is an object of string values.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "server": {"type": "string"},
                    "name": {"type": "string"},
                    "arguments": {"type": "object"}
                },
                "required": ["server", "name"]
            }),
        },
        ToolSpec {
            name: "webfetch".to_owned(),
            description: "Fetch an http or https URL and return its content; HTML is converted to markdown-lite (default) or plain text (`format`: markdown | text). Local addresses are refused unless allow_local is enabled in config.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "url": {"type": "string"},
                    "format": {"type": "string", "enum": ["markdown", "text"]}
                },
                "required": ["url"]
            }),
        },
    ]
}
