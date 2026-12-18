# tking-agent: companion к плану `tking/docs/plans/agent-mode.md`

Date: 2026-12-18. Status: **in progress** (A1 done, выпущен 0.10.0; A2 next).
План tking-части: `tking/docs/plans/agent-mode.md`.

Решения (утверждены): bridge API = **2**; fullscreen через
`workspace.zoom`; agent-mode — ANSI-кадры агента в VT той же панели tking;
`Ctrl+Shift+A` = `toggle_agent_mode`; при `--agent-mode` шелл панели живёт
под агентом (новая панель не создаётся).

## Атомарные пункты (по плану tking)

**A1 (1B-4, tking-agent 0.10.0) вЂ” done, выпущен `v0.10.0`.**
- `src/bridge.rs::hello`: `"api": 2`.
- `src/agent.rs`/`src/tui`: метод `Agent::request_fullscreen(&mut self)`:
  если `bridge.has_permission("workspace")` -> `workspace.zoom { on: true }`
  (для уже открытой панели) либо `workspace.open { fullscreen: true }`.
- Триггеры: CLI `--fullscreen`, slash `/fullscreen`; при старте в tking,
  если `TKING_FULLSCREEN=1` (env, задаётся tking/манифестом args).
- `manifest.json`/`README` -> `api: 2`, `min_tking: 0.13.0`, версия 0.10.0.
- Тесты: fake Bridge ловит `workspace.zoom`/`workspace.open` с
  `fullscreen: true`; `--fullscreen` без bridge — no-op сообщение.

- Релиз 1.5: `tking-agent a490b09` (`chore: release 0.10.0`, Cargo.toml/lock и
  manifest.json 0.10.0), тег `v0.10.0`; CI `50360157692` и release
  `50360697495` success; `agent-0.10.0.zip` sha256
  `fe46425791ce22bca11cf458488f7e1d71b7659b000d418bf739fd9a0ee96923`;
  `extensions/index.json` в tking указывает на 0.10.0 (tking `v0.13.0`).

**A2 (2A-5, tking-agent 0.11.0).** Режим `--agent-mode`:
- Новый `src/frontend.rs`: trait
  `Frontend { fn read_input(&mut self) -> Option<Input>; fn write_out(&mut self, text: &str); fn size(&self) -> (usize, usize); }`
  `StdFrontend` — текущий crossterm/stdout код; `BridgeFrontend` —
  `write_out` копит буфер, раз в кадр `{"command":"agent.frame","params":{"ansi":...}}`;
  `read_input` — из `agent.input { kind: "key"|"paste"|"resize"|"scroll" }`.
- `Tui::write_out`/`terminal_size` получают фронтенд (сейчас —
  `stdout()`/`crossterm::terminal::size`, `tui/panel.rs:133,214`).
- Вход: env `TKING_AGENT_MODE=1` или `--agent-mode` — не вызывать
  `enable_raw_mode`/`tui.enter` crossterm-часть; размеры из `resize`.
- Выход: `/exit` или Esc-дважды/Ctrl+C -> `{"command":"agent.exit"}`;
  при закрытии pipe (tking закрыл панель) — выйти.
- `hello` уже даёт `pane`, `linked`, `permissions`, `theme`.

### Протокол команд tking <- agent (строки в pipe, без `id`)

| command | params | смысл |
|---|---|---|
| `agent.frame` | `{ansi}` | ANSI-кадр в VT панели (агент рисует ровно как `draw_live`) |
| `agent.input` | `{kind:"key", key:{key,mods,text,action}}` / `{kind:"paste",text}` / `{kind:"resize",cols,rows}` / `{kind:"scroll",lines}` | ввод пользователя |
| `agent.exit` | `{code?}` | выйти из режима, вернуть шелл |

Схема ввода: `KeyInput` из `app/src/input.rs::key_input` сериализуется в
JSON (`key` — ghostty keycode, `mods` — битовая маска, `text`, `action`):
в tking-agent это восстанавливается в `KeyInput` (`tui::key_input` принимает
`KeyEvent`; нужен конструктор `KeyInput::from_wire`).

## Порядок

A1 — после `tking` 1.1–1.3; A2 — после `tking` 2.1–2.4.
Релизы: `v0.10.0` (A1), `v0.11.0` (A2), индекс `extensions/index.json` в tking.

## Вне рамок

- Вывод `shell`-инструмента в VT той же панели в agent-mode: остаётся как
  сейчас (видимая панель — та же; агент пишет кадры поверх). Решается
  протоколом `agent.frame` (агент сам рисует транскрипт, включая вывод
  shell).
