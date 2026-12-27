# Architecture

`agent.exe` is the AI-agent extension for the tking terminal: one binary that
runs as a standalone TUI (`agent`), as a one-shot CLI (`--once`), and as
`--agent-mode` inside a tking pane. tking loads it from the extension catalog;
the bridge protocol and the `agent.input` key schema are documented in
`tking/docs/plans/agent-mode.md`.

## Modules

- `main.rs` — CLI parsing (`--continue`, `--resume`, `--new`, `--list`,
  `--plan`, `--fullscreen`, `--agent-mode`, `--config`, `--set-key`,
  `--delete-key`, `--once`, `--version`), the event loop, and the choice of
  TUI or agent-mode frontend.
- `lib.rs` — module tree and re-exports.
- `agent/` — the turn engine: `chat.rs` (chat state), `turn.rs` (one model
  step loop, tool dispatch, cancellation), `compact.rs` (model compaction,
  `compact_at`, overflow recovery), `prompt.rs` (system prompt), `hooks.rs`
  (`pre_tool`/`post_tool`), `task.rs` (subagent tasks).
- `tools/` — tool implementations and specs: `fs.rs` (read/write/edit/glob/
  grep), `process.rs` (persistent shell, `shell_input`, `shell_signal`),
  `todo.rs`, `misc.rs` (memory, skill, ask_user, webfetch), `specs.rs`
  (JSON schemas).
- `provider.rs` — OpenAI-compatible and Anthropic HTTP/SSE providers,
  retries with backoff, stream parsing, token usage.
- `config.rs` — `%APPDATA%\tking-agent\config.json`: providers, profiles,
  categories, permissions, hooks, MCP/LSP servers, cost; hot reload per
  turn; credentials in Windows Credential Manager (`tking-agent:<provider>`)
  or `TKING_AGENT_KEY_<PROVIDER>`.
- `permission.rs` — allow/ask/deny policies per tool or permission key; an
  inline chooser or the tking `dialog.choose` dialog.
- `session.rs` — JSONL sessions per project hash, metadata sidecars
  (title/created/pinned), search, fork, rewrite.
- `instructions.rs`, `memory.rs`, `skills.rs` — `AGENTS.md`/`CLAUDE.md`
  discovery, project/global notes, `SKILL.md` skills.
- `subagent.rs`, `worktree.rs` — parallel and background subagents,
  categories, git worktree isolation and opt-in merge,
  `task_output`/`task_send`/`task_cancel`.
- `slash.rs` — built-in and custom `%APPDATA%\tking-agent\commands\<name>.md`
  commands.
- `mcp.rs`, `lsp.rs`, `web.rs` — MCP stdio client (tools, resources,
  prompts), LSP client (diagnostics, definition, references, hover, symbols,
  rename), WinHTTP `webfetch` with HTML-to-markdown-lite.
- `bridge.rs` — tking extension bridge: per-surface named pipe, `hello`,
  request/response, `dialog.*`, `workspace.*`, `pane.type`, `notify`, push
  commands (`agent.frame`/`agent.input`/`agent.exit`).
- `frontend.rs` — `StdFrontend` and `BridgeFrontend`: where frames and input
  go (the TUI stream or the bridge).
- `tui/` — pinned-panel TUI: `panel.rs` (pinned input and model row,
  DECSTBM region, synchronized diff frames), `transcript.rs` (markdown-lite,
  highlight, diffs, collapse, transcript pager view), `input.rs` (editing,
  completion, paste blocks, input history), `keys.rs` (key mapping,
  burst/paste detection, chooser/picker actions, pager browsing),
  `modal.rs` (modal dialogs, choosers, pickers), `text.rs` (`CellLayout`
  wrapping), `theme.rs`.
- `render.rs` — markdown-lite, syntax highlighting, diff blocks.
- `usage.rs` — token/cost accounting; `cancel.rs` — Esc/Ctrl+C latch;
  `input.rs` — crossterm key normalization.

## Turn flow

1. `Agent` builds the system prompt (`instructions`, `memory`, `skills`,
   configured categories) and sends the transcript to `provider`.
2. The provider streams text and tool calls; `turn.rs` executes each tool
   after checking `permission` and `hooks`, and appends the results.
3. When usage crosses `compact_at` (or the provider reports context
   overflow), `compact.rs` summarizes older messages with `compact_profile`;
   a failed summarization falls back to local truncation.
4. Subagents run through `task` in parallel or background, optionally
   isolated in a git worktree; hitting the step limit returns a partial
   report.
5. Frames are drawn by `tui` (or sent as `agent.frame` in agent mode); input
   arrives from crossterm (or as `agent.input`).

## Data and config

- Config: `%APPDATA%\tking-agent\config.json`; API keys in Windows
  Credential Manager or `TKING_AGENT_KEY_<PROVIDER>`; sessions in
  `%APPDATA%\tking-agent\sessions\<project-hash>\`; memory in
  `%APPDATA%\tking-agent\memory\`; skills in
  `%APPDATA%\tking-agent\skills\<name>\SKILL.md`; commands in
  `%APPDATA%\tking-agent\commands\<name>.md`; input history in
  `%APPDATA%\tking-agent\history`; worktrees in
  `%LOCALAPPDATA%\tking-agent\worktrees\<id>`.
- Permissions: read-only tools default `allow`; mutating tools default `ask`;
  `webfetch` uses the `web` key; MCP and LSP use `mcp`/`lsp`; exact tool
  names override.
- Bridge: `TKING_BRIDGE` + `TKING_BRIDGE_TOKEN` + `TKING_PANE`; api 2;
  agent-mode wire protocol in `tking/docs/plans/agent-mode.md`.

## Build and tests

`cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D
warnings`, `cargo test --workspace`, `cargo build --release`; see README
`Build and test`.
