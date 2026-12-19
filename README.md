# tking-agent

AI agent extension for the [tking](https://github.com/boeing240/tking) terminal. One `agent.exe`, a pinned-panel TUI, bridge tools and permissions.

## Install

Install from the tking extensions manager (`ctrl+shift+x`) or the CLI:

```
tking extension install agent --yes
```

Then press `ctrl+shift+a` inside tking to open the agent in a linked split pane. The agent reads the linked pane's cwd, viewport, selection and last command through the tking extension bridge.

`ctrl+shift+a` in a plain shell pane instead toggles **agent mode** on that same pane: tking keeps the shell on the alternate screen and starts `agent.exe --agent-mode` with the pane's bridge (`TKING_BRIDGE`, `TKING_BRIDGE_TOKEN`, `TKING_PANE`). The agent draws its TUI as `agent.frame {ansi}` commands that tking feeds into the pane's VT, receives keys, paste and resizes as `agent.input {kind}` commands, and sends `agent.exit {code}` when it leaves (`/exit`, `/quit`, Ctrl+C, Esc twice or a closed pipe); pressing `ctrl+shift+a` again kills the agent and restores the shell. The wire protocol and the `agent.input` key schema are in `docs/plans/agent-mode.md`.

## Keys and CLI

| Key | Action |
| --- | --- |
| Enter | send |
| Shift+Enter | newline |
| Tab | accept completion |
| Up / Down | completion list, then multiline cursor, then history |
| Esc | dismiss completion, cancel a turn, or clear the input |
| PageUp / PageDown | open the transcript pager scrolled up / at the end |
| Ctrl+F | open the transcript pager with search (or `/` inside it; `n`/`N` next/prev, Esc closes) |
| Paste | small single-line text inserts inline; multiline or >500 chars becomes a `[paste #N: …]` block that asks `Send`/`Cancel` on Enter |
| Ctrl+W / Ctrl+U / Ctrl+K | delete word / to line start / to line end |
| Ctrl+← / →, Alt+← / → | move by word |
| Ctrl+C | quit |

```
agent                     # interactive UI
agent --continue          # resume the latest session for this project
agent --resume <id|query> # resume an exact session id or the most recent match
agent --new               # start a new session (default; conflicts with --continue/--resume)
agent --list              # print this project's sessions and exit
agent --plan              # start in plan mode (read-only tools until accepted)
agent --fullscreen        # ask tking to zoom the agent pane (TKING_FULLSCREEN=1 also works)
agent --agent-mode        # run inside a tking pane: frames/input over the bridge (TKING_AGENT_MODE=1 also works)
agent --config <path>     # alternate config file
agent --set-key openai    # read an API key from stdin into Windows Credential Manager
agent --delete-key openai # remove a stored key
agent --once "prompt"     # one turn without the UI
agent --version
```

## Config

`%APPDATA%\tking-agent\config.json` (all fields optional):

```json
{
  "default_provider": "openai",
  "providers": [
    { "name": "openai", "kind": "openai", "base_url": "https://api.openai.com/v1", "model": "gpt-4o-mini", "context_window": 32000 },
    { "name": "anthropic", "kind": "anthropic", "base_url": "https://api.anthropic.com", "model": "claude-3-5-sonnet-latest" }
  ],
  "profiles": {
    "smol": { "provider": "openai", "model": "gpt-4o-mini" },
    "default": { "provider": "anthropic", "model": "claude-3-5-sonnet-latest" },
    "slow": { "provider": "anthropic", "model": "claude-opus-4", "context_window": 200000 }
  },
  "compact_profile": "smol",
  "categories": {
    "quick": { "description": "Small, fast edits", "profile": "smol", "max_steps": 4 },
    "reviewer": { "description": "Reviews a diff", "provider": "anthropic", "max_steps": 32, "skills": ["review"] }
  },
  "hooks": {
    "pre_tool": [{ "matcher": "shell", "command": "powershell -File check.ps1", "timeout_ms": 5000 }],
    "post_tool": [{ "matcher": "*", "command": "echo done" }]
  },
  "permissions": { "shell": "ask", "write": "allow", "mcp__srv__tool": "deny" },
  "mcp_servers": [],
  "lsp_servers": [],
  "cost": { "gpt-4o-mini": { "input": 0.15, "output": 0.6 } },
  "max_tokens": 1024,
  "compact_at": 0.75,
  "shell_timeout_ms": 30000,
  "allow_local": false
}
```

- `providers[].context_window` — token window used for compaction (default `32000`).
- `profiles` — named model profiles `{ provider, model?, context_window? }`: the provider supplies the endpoint and key, `model` overrides the provider's model and `context_window` overrides its window. `default_provider` may name a profile or a provider (a profile wins when names collide), so `/model <profile>` keeps working across restarts. `task` takes `profile` to run a subagent with one.
- `compact_profile` — profile used to summarize old messages during compaction; defaults to the `smol` profile when it exists, otherwise the current model.
- `categories` — named presets for `task { category }`: `{ description?, provider?, profile?, max_steps?, skills? }`. A category supplies the default provider or profile (mutually exclusive; explicit `provider`/`profile`/`max_steps` arguments override it), the default `max_steps`, and skills whose `SKILL.md` is preloaded into the subagent's system prompt (`skills/<name>/SKILL.md`). Configured categories are listed in the agent's system prompt so the model can pick one; an unknown category or skill fails the call before the subagent starts. A review category (a name with a `review`/`reviewer` part, e.g. `review` or `code-review`) defaults `max_steps` to 32. When a subagent runs out of steps it makes one last no-tools request for a partial report of what it read, and falls back to its last progress note or tool calls when that request fails.
- `compact_at` — fraction of the window that triggers model compaction (default `0.75`). Older messages are summarized by the model into a `Summary of earlier conversation: ...` system entry; a failed summarization falls back to local truncation.
- `max_turn_steps` — maximum model steps in one turn (default: no limit; `0` also disables the cap). When the cap is hit the turn stops with `stopped after N steps` and the completion notification says `Paused after N steps`.
- `shell_timeout_ms` — timeout for one persistent shell command (default `30000`).
- `allow_local` — allow `webfetch` to reach localhost and private network addresses (default `false`).
- `hooks` — `pre_tool` and `post_tool` shell commands (`cmd /S /C`, cwd = project root, default timeout `5000` ms). `matcher` is an exact tool name, `*` (or empty) for every tool, or a trailing `*` prefix (`mcp__*`). Each hook receives the call as JSON on stdin (`{ hook, tool, arguments }`, plus `result: { ok, is_error, output }` for `post_tool`) and as separate environment variables: `TKING_AGENT_HOOK_EVENT`, `TKING_AGENT_TOOL`, `TKING_AGENT_TOOL_ARGS` (raw arguments JSON); `post_tool` also gets `TKING_AGENT_TOOL_OK` and `TKING_AGENT_TOOL_OUTPUT`. A non-zero exit or a timeout in `pre_tool` blocks the call with the hook output as the reason; a failing `post_tool` only prints a warning.

The config is reloaded at the start of every turn when the file changes: permissions, costs, `max_tokens`, `max_turn_steps`, providers, profiles, categories, hooks and MCP/LSP server lists are applied without restarting. A broken JSON prints a warning and keeps the previous config.

API keys live in Windows Credential Manager (`tking-agent:<provider>`). `TKING_AGENT_KEY_<PROVIDER>` works as an environment override. Local endpoints (`127.0.0.1`, `localhost`) work without a key. `TKING_AGENT_DEBUG=<path>` appends startup diagnostics to a file.

Permission policies: `allow`, `ask` (default for mutating tools: an inline chooser with `Allow once` / `Allow for session` / `Deny`, or the tking `dialog.choose` dialog when the bridge provides it), `deny`. Read-only tools default to `allow`; `webfetch` is read-only in plan mode but uses the `web` permission key (default `ask`; `"webfetch"` in `permissions` overrides it for that tool only).

## Context and memory

- Project instructions: on every turn the agent reads `AGENTS.md` and `CLAUDE.md` from the project root up to your home directory (never above), general to specific, 16 KB per file and 32 KB total, and adds them to the system prompt as `# Project instructions`.
- Project memory: notes live in `%APPDATA%\tking-agent\memory\projects\<project-hash>\*.md`, global notes in `%APPDATA%\tking-agent\memory\*.md`. The `memory` tool takes `scope: "project" | "global"` (default `project`); `read` falls back from project to global. `/remember text` appends to the project `notes` note. Project and global `notes` are included in the system prompt within a 6 KB budget, other notes are listed by name and first line.
- The persistent `shell` keeps `cd` and environment between calls; a timeout or cancel kills the process tree and restarts the shell. `shell_input` drives an interactive command in that shell (a REPL, `input()` or `set /p`): it writes `text` (plus Enter unless `enter: false`), waits up to `wait_ms` (default 2000) for the shell prompt or 250 ms of quiet output, and returns `status: idle` when the shell is back at its prompt, `status: running` while the command is still alive, or `status: exited (N)` if `cmd` itself exited, followed by the new output; an empty `text` only polls output, and `enter: false` sends a partial line (finish it with more text and `enter: true`, or interrupt/kill). While an interactive command runs, plain `shell` returns a busy error. `shell_signal { signal }` requires `signal`: `interrupt` kills the child processes of the running command (the shell keeps its cwd and environment when the prompt returns within 500 ms; otherwise the shell tree is killed and the shell restarts on the next call), and `kill` kills the shell tree (it restarts on the next call). Each command launched from the prompt sets a unique prompt token, so a command that finished between two calls is reconciled before the next input or signal — no false `idle`, no lost output, and no bytes written to an idle shell. A command that changes the shell prompt (`prompt ...`) is recovered by re-arming a fresh token.
- Background tasks (`shell background:true`, `task background:true`) report completion back into the turn; running shells show as `bg N` and background subagents as `agents N` in the status.

## UI

- Pinned bottom panel: the input stays at the bottom of the window with the model/status row right under it, even when the transcript is short; output scrolls in the region above them and never moves the panel. Typing repaints only the changed panel rows in one synchronized frame, so nothing flickers. A pane resize recomputes the region, clears and repaints the visible transcript from the stored lines, and redraws the panel; the completion list and choosers expand the bottom block, scrolling the transcript up to make room, and shrink it back on close; the pager runs on the alternate screen and restores the panel on exit.
- Status line: left `agent <version> · provider/model · PLAN|exec`, right `tokens in/out · $cost · pane · cwd · todo done/total: phase · current · bg N · agents N`; the right side shrinks on narrow terminals. `$cost` is priced per model from the `cost` table and updates during the turn: while a step streams, the status adds a live estimate (prompt tokens plus streamed text and tool-call arguments) at the current model's rate; when the step ends it is replaced by the provider-reported usage (or the same estimate if the provider reports none), and an error or cancel drops it.
- During a turn the input row is replaced by a spinner with the current phase and elapsed time: `thinking…`, `streaming…`, `running shell…`, `waiting for approval…`, `compacting…` (`Esc to cancel`); the model row stays below it.
- `/usage` prints total tokens and cost plus a per-model breakdown (`model: in/out tokens, $cost`); each step's usage is charged to the model that produced it, so switching models does not reprice earlier turns, and a config reload reprices from the updated table.
- `/compact` summarizes everything before the last user turn on demand, even when `compact_at` was not reached; the last turn stays intact when it fits the keep budget, otherwise only the last user prompt is kept (the same fallback as context-overflow recovery). Esc cancels, and `[nothing to compact]` is printed when there is no older history.
- Tool calls and results are human readable (`● edit · src/lib.rs`, `✓ +3 -1 · 0.1s`, `✗ error · ...`); streamed markdown supports headings, bold, inline code, code fences and bullet lists. Fenced code with a language tag (`rust`, `js`/`ts`, `python`, `sh`/`bash`, `c`/`cpp`/`java`/`go` and friends) is syntax-highlighted with the theme colors (keywords, strings, comments, numbers); untagged or unknown fences stay dim. `edit` and `write` results show a diff block after the `+N -M` header: removed lines in red (`- `) and added lines in green (`+ `), up to 6 lines. Long tool output previews collapse to 6 lines and end with `… N more lines (see tool output)`; the full output stays in the tool result sent to the model.
- The transcript pager: `PageUp` opens the printed output of the current session scrolled up one page, `PageDown` opens it at the end, `Ctrl+F` opens it with the search prompt. Inside: Up/Down/PageUp/PageDown scroll, Home/End jump to the start/end, `/` starts a new search, `n`/`N` or Enter cycle through matches, `q`/Esc/Ctrl+C close. In search mode typing filters, Backspace edits, Enter keeps the query and highlights, and Esc clears the query and leaves search mode (Esc again closes the pager). The pager runs on the alternate screen, so the prompt and scrollback come back unchanged.
- Paste is sanitized: CRLF/CR become LF, ANSI/OSC/DCS/APC sequences (payloads up to BEL/ST; an unterminated escape never swallows a line break) and control characters are stripped, tabs expand to spaces. Small single-line text inserts inline at the cursor; multiline text or text over 500 characters becomes an atomic collapsed block (`[paste #N: L lines, C chars]`) whose text is expanded on submit; Backspace/Delete/Ctrl+W remove the whole block. Pressing Enter with a paste block opens a `Send` / `Cancel` chooser instead of sending immediately; `Cancel` keeps the input and block for editing. On Windows bracketed paste is not available through ConPTY, so a burst of two or more queued text key events (within a 25 ms idle gap) is treated as one paste, a lone `Enter+CONTROL` is a pasted newline (never a submit), and text keys arriving within 120 ms of a paste are merged into it before the inline/block rule, so a split paste is still one block; a burst containing any other key (arrows, Backspace, Esc, Ctrl/Alt combinations) is replayed as individual keys in order; a typed Enter still submits directly. Choosers ignore pasted bursts, Ctrl/Alt-modified keys and an Enter within 120 ms of opening, so a paste can neither confirm a chooser nor pick an option.
- `/model` and `/resume` without an argument open a chooser; the `/model` chooser lists profiles first, then providers, and switching writes the chosen name to `default_provider` in the config file (other keys are preserved). `/resume <query>` searches session ids, titles and message text and highlights the match in the chooser; `/sessions [query]` opens a session list screen with a live filter (typing narrows by id, title and preview; Up/Down and PageUp/PageDown move, Enter loads the session, Esc cancels; a non-interactive run prints the matching list); `/fork [id]` branches the current (or named) session into a new one and switches to it; `/rename <title>` titles the current session (without one the title is the first user message), `/pin [id]` pins or unpins a session so it sorts first in the `/resume` chooser and completion, and `/delete <id> [--yes]` removes a session (with a confirmation chooser unless `--yes`; deleting the current session starts a new one); `/open <path>` opens a folder (or a file's folder) in a new tking pane, `/panes` lists tking panes, `/focus <id>` focuses one, and `/type <text>` types into the linked pane; `/help` prints a grouped table; the input has history (`%APPDATA%\tking-agent\history`, last 200 entries), word/line editing, and `/`-completion for commands, profiles, providers and sessions.
- Plan mode ends with an `Accept plan` / `Edit plan` / `Cancel` chooser.
- A turn longer than 15 seconds sends a notification when the bridge grants `notify`, with the actual outcome: `Turn finished`, `Turn cancelled`, `Turn failed: <error>` or `Paused after N steps` (when `max_turn_steps` stops the turn).

## Tools

`read`, `write`, `edit`, `glob`, `grep`, `shell` (persistent captured shell, visible in the linked pane, or background), `shell_input`, `shell_signal`, `todo`, `task` (parallel or background subagents), `task_output`, `task_send`, `task_cancel`, `skill`, `memory`, `ask_user`, `bash_output`, `bash_kill`, `lsp_diagnostics`, `lsp_definition`, `lsp_references`, `lsp_hover`, `lsp_document_symbols`, `lsp_rename`, `webfetch`, `mcp_list_resources`, `mcp_read_resource`, `mcp_list_resource_templates`, `mcp_list_prompts`, `mcp_get_prompt`, plus `mcp__<server>__<tool>` for configured MCP servers.

`shell_input { text?, enter?, wait_ms? }` sends input to an interactive command in the persistent shell (a REPL, `input()` or `set /p` started with `shell_input`) and returns `status: idle` when the shell is back at its prompt, `status: running` while the command is still alive, or `status: exited (N)` if `cmd` exited, followed by the new output; empty `text` only polls output, `enter` defaults to true and appends CRLF, and `wait_ms` defaults to 2000 (100–30000). `shell_signal { signal }` requires `signal`: `interrupt` kills the child processes of the running command and keeps the shell when the prompt returns within 500 ms, otherwise kills the shell tree; `kill` kills the shell tree; a killed shell restarts on the next call. While an interactive command is alive, `shell` returns a busy error.

`task { prompt, description?, category?, provider?, profile?, max_steps?, background?, isolate?, merge? }` runs subagents in parallel with their own context; `category` selects a configured preset that supplies the default `provider`/`profile`, `max_steps` and preloaded skills (explicit arguments override it), `provider` selects a configured provider, `profile` selects a configured model profile (mutually exclusive with `provider`; default: the current model), `max_steps` limits tool steps (default 8, max 32; review categories default to 32; running out of steps returns a partial report instead of an empty answer), and `background: true` returns a task id instead of waiting. `isolate: true` runs the subagent in a temporary git worktree under `%LOCALAPPDATA%\tking-agent\worktrees\<id>` on branch `tking-agent/<id>` (requires a git repository; the subagent works from the repository root even if the agent started in a subdirectory): on success the changes are committed to that branch, the worktree is removed, and the result includes `git diff --stat` and the branch name for a manual `git merge`; on error or cancel the worktree and the branch are removed. `merge: true` (requires `isolate: true`) also merges that branch into the main working tree after a successful run, but only if the main tree was clean at start and is still clean with the same `HEAD`; on conflict or error the merge is aborted, the branch is kept and the result reports it with `git diff --stat`; after a successful merge the branch is deleted. A background isolated subagent re-attaches its branch on `task_send` and keeps the branch once a turn succeeded; with `merge: true` a successful merge deletes the branch and the next `task_send` starts a fresh worktree from the new `HEAD`. Background subagents report completion back into the turn and accept follow-ups: `task_output { task_id }` shows status (`running`/`done`/`failed: ...`/`cancelled`) and output tail, `task_send { task_id, message }` continues a finished, failed or running subagent, `task_cancel { task_id }` stops it. A finished subagent stays parked for follow-ups until `task_cancel` or shutdown.

`ask_user { question, options?, allow_free_text? }` asks the user: with `options` it opens a chooser (plus `Other…` when free text is allowed), without options it reads a line of text.

`todo` takes `phases: [{ name, items }]` or the older `items` array to replace the list, or `updates: [{ text, status }]` to change statuses in place without rewriting the list. Items are `{ text, status }` with `status` one of `pending`, `in_progress`, `done`; legacy `done: true` is read as done. `/todos` groups items by phase.

`webfetch { url, format? }` fetches an `http`/`https` URL with WinHTTP (manual redirects, max 5 hops, every hop re-checked; 1 MB response cap; output capped at 16 000 characters including the truncation marker) and returns the content; HTML is converted to markdown-lite (`format: "markdown"`, default: headings, links, lists, code blocks, emphasis) or plain text (`format: "text"`). Other schemes, local/private addresses and hostnames resolving to them are refused unless `allow_local: true` is set in the config. The `web` permission controls it (default `ask`).

`lsp_definition { path, line, character }`, `lsp_references { path, line, character }` and `lsp_hover { path, line, character }` ask the configured language server for the symbol at a 1-based position (`textDocument/definition`, `textDocument/references` with declarations, `textDocument/hover`). Locations are printed as `path:line:col: <source line>` (or `no definition found` / `no references found` / `no hover information`). `lsp_document_symbols { path }` lists the symbols of a file (`textDocument/documentSymbol`) as `path:line:col: kind name`, indenting children of nested symbols (up to 100 lines, then `… N more`; `no symbols` when empty). `lsp_rename { path, line, character, new_name }` requests `textDocument/rename` and applies the returned workspace edit to the files inside the project (positions are UTF-16, edits are applied in reverse order; edits that touch files outside the project or resource operations are refused); it prints `renamed to \`<name>\`: N edits in M file(s)` and a `path: N edits` line per file, or `no rename edits`. `lsp_rename` modifies files, so it is not read-only and asks for permission by default; the other LSP tools are read-only and allowed by default. The `lsp` permission key (or the exact tool name) overrides that, and they are hidden from subagents.

`mcp_list_resources { server }` and `mcp_read_resource { server, uri }` list and read resources exposed by a configured MCP server (`resources/list` and `resources/read`; binary contents are reported as a base64 size). `mcp_list_resource_templates { server }` lists resource templates (`resources/templates/list`) as `uriTemplate — name (mime): description`; `mcp_list_prompts { server }` lists prompt templates (`prompts/list`) with their arguments (`name (required)` for required ones); `mcp_get_prompt { server, name, arguments? }` renders a prompt (`prompts/get`; `arguments` must be an object of string values) as `role: text` blocks (images and embedded resources are summarized). The listing calls follow `nextCursor` up to 20 pages and output is capped at 16 000 characters. They are read-only and allowed by default; the `mcp` permission key (or the exact tool name) overrides that, and they are hidden from subagents. If an MCP server's stdio process exits, it is restarted once, `tools/list` is fetched again, and the call is retried; changing `mcp_servers` in the config re-lists the tools on hot reload.

## Slash commands

`/model [provider|profile]`, `/clear`, `/compact`, `/resume [query]`, `/sessions [query]`, `/fork [id]`, `/rename <title>`, `/delete <id> [--yes]`, `/pin [id]`, `/attach`, `/open <path>`, `/panes`, `/focus <id>`, `/type <text>`, `/fullscreen`, `/plan`, `/remember text`, `/todos`, `/usage`, `/help`.

Custom commands: `%APPDATA%\tking-agent\commands\<name>.md` is available as `/name [args]` (names are lowercased and may contain letters, digits, `-` and `_`); the whole file body is sent to the model as the prompt with `$ARGUMENTS` replaced by the text typed after the name, and a first `# heading` line is also used as the completion and `/help` description. Custom commands appear in `/`-completion and `/help`; a file whose name matches a built-in command is ignored.

Sessions are stored as JSONL under `%APPDATA%\tking-agent\sessions\<project-hash>\`; optional metadata (`title`, `created`, `pinned`) lives in a sidecar `<id>.meta.json` next to `<id>.jsonl` and the JSONL format is unchanged. Memory notes and skills live in `%APPDATA%\tking-agent\memory\` and `%APPDATA%\tking-agent\skills\<name>\SKILL.md`.

## Build and test

```
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release
```
