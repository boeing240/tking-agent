# History

Evidence behind `docs/state.md`: what each release shipped, how it was
verified, and the pitfalls that were learned the hard way. This file is
append-only and is **not** read at session start — read a section by offset
when a past run, measurement or fix is actually needed.

Decisions live in `docs/decisions/`; the current state lives in
`docs/state.md`; per-release plans live in `docs/plans/`.

## Releases

- [x] **0.1.0–0.1.5** (2026-12-15–16): first extension `agent.exe` — bridge,
  tools, permissions, TUI; fixes: single-threaded bridge I/O, key release
  filter and LSP paths (`c73d471`), `set-key` credential NUL (`1c9aedd`),
  live input region (`7b3aa4e`), status strip and cancel hung work (`7490343`),
  OEM code page output (`e8a471e`).
- [x] **0.2.0** (2026-12-16): instructions, project memory, model compaction,
  persistent shell, interactive TUI (`fc45dc7`; plan `agent-0.2.md`).
- [x] **0.3.0–0.3.3** (2026-12-16): `dialog.choose` client with inline
  fallback (`9d99eb7`); completion/Enter, background badge and shell-timeout
  fixes (`237f371`, `f57080d`, `77324e8`).
- [x] **0.4.0** (2026-12-16): todo phases, plan chooser, `/resume` search,
  `/fork`, tking workspace commands (`5258168`, `30422e5`, `d0d5bd5`,
  `3c0a649`, `e365965`; plan `agent-next.md`).
- [x] **0.5.0** (2026-12-17): subagents v2 — task params, background tasks,
  worktree isolation, opt-in auto-merge (`3e9e9ae`, `3ea85ca`, `f35d40c`,
  `412a677`).
- [x] **0.6.0** (2026-12-17): `webfetch`, MCP resources/reconnect, LSP
  definition/references/hover (`a9b0348`, `7e95b76`, `11e066a`).
- [x] **0.7.0–0.7.3** (2026-12-17–18): profiles, hooks, commands, syntax
  highlighting, diff blocks, long-output collapse (`b0f1b25`, `9d444a4`,
  `925459f`, `ae01799`, `03c2871`, `ee6bb5b`); BOM fix (`a1a05d7`), provider
  retry and overflow auto-compact (`e54eee8`), `shell_input`/`shell_signal`,
  pager, paste blocks, `/compact`+cost, session metadata, CLI flags and turn
  cap removal (`5b2faee` … `9eda99f`; plan `agent-0.8.md`).
- [x] **0.8.0** (2026-12-18): pinned bottom input and model row, flicker-free
  frames (`1617f01`; plan `pinned-input.md`).
- [x] **0.9.0** (2026-12-18): task categories with skills (`3579b12`), MCP
  templates/prompts and LSP symbols/rename (`f0cb789`).
- [x] **0.10.0** (2026-12-18): bridge api 2, `request_fullscreen`,
  `--fullscreen`, `/fullscreen` (`8194c42`; plan `agent-mode.md`).
- [x] **0.11.0–0.11.1** (2026-12-19): `--agent-mode` over the pane bridge
  (`f965302`); partial subagent report at step limit and review categories
  default 32 (`b73fc53`).
- [x] **0.11.2** (2026-12-27): agent-mode records pane resize in the bridge
  frontend (`a7841b7`).

## 2026-12-27 — документация и планы

Документация tking-agent приведена к стандарту tking: добавлены `AGENTS.md`,
`docs/state.md`, `docs/ROADMAP.md`, `docs/architecture.md`, `docs/history.md`,
`docs/decisions/README.md` и индекс `docs/plans/README.md`; шапки всех планов
— `Status: <active|done|superseded>, YYYY-MM-DD.`; планы `agent-capabilities`,
`agent-0.2`, `agent-next` перенесены из tking (коммит `80fa59b`).

### 2026-12-27 — размер панели в agent-mode (tking 0.14.4, фикс 2/3)

`BridgeFrontend::apply` (`src/frontend.rs`) записывает `cols/rows` из
`agent.input {kind:"resize"}` до возврата в очередь, чтобы `size()` и
`Tui::resize()` видели новый размер панели. Тест
`the_frontend_reads_keys_paste_and_resize_from_the_inbox` проверяет
`size() == (120, 40)` после resize. `cargo test --workspace` — 325 passed;
fmt и clippy зелёные. Входит в релиз 0.11.2 (отдельный шаг).

### 2026-12-27 — релиз tking-agent 0.11.2

Коммит `a7841b718c152e4864cff9fefaf32bfcf7eeb1b3` (`chore: release 0.11.2`),
`Cargo.toml`, `Cargo.lock` и `manifest.json` — 0.11.2. С 0.11.1 вошёл фикс
agent-mode: `BridgeFrontend::apply` записывает `cols/rows` из
`Input::Resize`, чтобы `size()` и `Tui::resize()` видели новый размер панели.

Проверки на `a7841b7` (Windows 11 Pro 22631): `cargo fmt --all --check`,
`cargo clippy --workspace --all-targets -- -D warnings`, `cargo test
--workspace` — 325 + 2 passed, 0 failed; `cargo build --release --locked`.
CI `release.yml` run `52135146907` на теге `v0.11.2` — success; релиз
опубликован 2026-12-27T16:10:52Z. Ассет `agent-0.11.2.zip` (825889 байт,
sha256 `2f4941e085574ea3dfa8d57bed09cc42d15b29211ad3e71cc6ad885f15515c22`);
каталог `tking/extensions/index.json` обновлён на 0.11.2.
