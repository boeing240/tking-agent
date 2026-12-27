# Roadmap

Ordered releases. Each one must leave the repository in a buildable state.

| Release | Date | Status | Shipped |
|---|---|---|---|
| 0.1.0–0.1.5 | 2026-12-15–16 | done | first extension `agent.exe`: bridge, tools, permissions, TUI; fixes (single I/O thread, key release filter, LSP paths, credential NUL, live input, status strip, OEM output) |
| 0.2.0 | 2026-12-16 | done | project instructions, project memory, model compaction, persistent shell, interactive TUI |
| 0.3.0–0.3.3 | 2026-12-16 | done | `dialog.choose` client with inline fallback; completion/Enter, background badge, shell-timeout fixes |
| 0.4.0 | 2026-12-16 | done | todo phases, plan chooser, `/resume` search, `/fork`, tking workspace commands and bridge wrappers |
| 0.5.0 | 2026-12-17 | done | subagents v2: task params, background tasks, git worktree isolation, opt-in auto-merge |
| 0.6.0 | 2026-12-17 | done | `webfetch`, MCP resources and reconnect, LSP definition/references/hover |
| 0.7.0–0.7.3 | 2026-12-17–18 | done | model profiles, hooks, custom commands, syntax highlighting, diff blocks, long-output collapse; BOM fix, provider retry and overflow auto-compact, `shell_input`/`shell_signal`, pager, safe paste blocks, `/compact`+cost, session metadata, CLI `--resume/--list/--new`, turn cap removed |
| 0.8.0 | 2026-12-18 | done | pinned bottom input and model row, flicker-free frames |
| 0.9.0 | 2026-12-18 | done | task categories with skills, MCP templates/prompts, LSP symbols/rename |
| 0.10.0 | 2026-12-18 | done | bridge api 2, `request_fullscreen`, `--fullscreen`, `/fullscreen` |
| 0.11.0–0.11.1 | 2026-12-19 | done | `--agent-mode` over the pane bridge; partial subagent report at step limit, review categories default 32 |
| 0.11.2 | 2026-12-27 | done | agent-mode records pane resize in `BridgeFrontend` so `size()` and `Tui::resize()` see the new panel dimensions |

The extension catalog (`tking/extensions/index.json`) points at Agent 0.11.2.

Release closures and their evidence are in [docs/history.md](history.md);
the current position is in [docs/state.md](state.md).

## Backlog

- No open plan; the next plan is written in `docs/plans/` when picked.
- Deferred from `agent-capabilities.md` (2026-12-16): code-mode (`eval`
  core), computer use, image generation, relay to other devices, DAG
  workflows, WASM/plugins.
