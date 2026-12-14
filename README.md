# tking-agent

AI agent extension for the [tking](https://github.com/boeing240/tking) terminal. One `agent.exe`, inline TUI, bridge tools and permissions.

## Install

Install from the tking extensions manager (`ctrl+shift+x`) or the CLI:

```
tking extension install agent --yes
```

Then press `ctrl+shift+a` inside tking to open the agent in a linked split pane. The agent reads the linked pane's cwd, viewport, selection and last command through the tking extension bridge.

## Keys and CLI

| Key | Action |
| --- | --- |
| Enter | send |
| Shift+Enter | newline |
| Esc | cancel input / generation |
| Up / Down | history |
| Ctrl+C | quit |

```
agent                     # interactive UI
agent --continue          # resume the latest session for this project
agent --plan              # start in plan mode (read-only tools until accepted)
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
    { "name": "openai", "kind": "openai", "base_url": "https://api.openai.com/v1", "model": "gpt-4o-mini" },
    { "name": "anthropic", "kind": "anthropic", "base_url": "https://api.anthropic.com", "model": "claude-3-5-sonnet-latest" }
  ],
  "permissions": { "shell": "ask", "write": "allow", "mcp__srv__tool": "deny" },
  "mcp_servers": [],
  "lsp_servers": [],
  "cost": { "gpt-4o-mini": { "input": 0.15, "output": 0.6 } },
  "max_tokens": 1024
}
```

API keys live in Windows Credential Manager (`tking-agent:<provider>`). `TKING_AGENT_KEY_<PROVIDER>` works as an environment override. Local endpoints (`127.0.0.1`, `localhost`) work without a key. `TKING_AGENT_DEBUG=<path>` appends startup diagnostics to a file.

Permission policies: `allow`, `ask` (default for mutating tools: tking dialog when the bridge grants `dialogs`, otherwise an inline prompt), `deny`. Read-only tools default to `allow`.

## Tools

`read`, `write`, `edit`, `glob`, `grep`, `shell` (visible in the linked pane, background, or captured), `todo`, `task` (parallel subagents), `skill`, `memory`, `bash_output`, `bash_kill`, `lsp_diagnostics`, plus `mcp__<server>__<tool>` for configured MCP servers.

## Slash commands

`/model [provider]`, `/clear`, `/resume [id]`, `/attach`, `/plan`, `/remember text`, `/usage`, `/help`.

Sessions are stored as JSONL under `%APPDATA%\tking-agent\sessions\<project-hash>\`. Memory notes and skills live in `%APPDATA%\tking-agent\memory\` and `%APPDATA%\tking-agent\skills\<name>\SKILL.md`.

## Build and test

```
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release
```
