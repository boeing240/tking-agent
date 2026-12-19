# tking-agent: companion к плану `tking/docs/plans/agent-mode.md`

Date: 2026-12-19. Status: **in progress** (A1 done, выпущен 0.10.0; A2 done в рабочей копии, релиз 0.11.0 — 2.8).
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

**A2 (2A-5, tking-agent 0.11.0) — done** (в рабочей копии; релиз — 2.8). Режим `--agent-mode`:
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

Сделано (2026-12-19):
- `src/frontend.rs`: trait `Frontend { is_raw, enter, leave, write, size,
  poll(wait), read_line, take_events, sync, is_closed }`; `StdFrontend` —
  crossterm/stdout; `BridgeFrontend` работает через `BridgeLink` + общий
  `Inbox` (bridge остаётся у `Agent`: события и запросы идут как раньше,
  один pipe и один счётчик id); `write` копит буфер кадра, `sync` шлёт
  `agent.frame {ansi}`; `poll` разбирает `agent.input` (`key`/`paste`/
  `resize`, см. `apply_input`), сначала отдаёт уже разобранные входы;
  не-input команды копятся в `Inbox` (`take_events`); закрытый pipe →
  `is_closed()` → выход из цикла `run_agent_mode` (+ `cancel::set()`);
  `leave` шлёт `agent.exit`, затем `Bridge::flush(1s)` (barrier-job в
  `bridge.rs`), чтобы команда ушла до выхода процесса.
- `src/cancel.rs`: `set_source` — источник ввода для `cancel::poll()` в
  agent-mode (`frontend::cancel_source`: читает `agent.input` из `Inbox`,
  Esc/Ctrl+C отменяют заблокированный ход, закрытый pipe — тоже отмена).
  Латч отмены живёт ровно один ход: `run_turn` сбрасывает его после
  `run_turn_inner` (иначе Esc отменённого хода ронял следующий диалог и
  запрос к bridge); модалки/пикер/пейджер (`tui/modal.rs`,
  `tui/transcript.rs`) выходят по `frontend.is_closed()`, а не по
  `cancel::requested()`; `cancel_source` возвращает не-отменяющие входы в
  `Inbox` (`Inbox::push_front_inputs`), чтобы набранное во время
  блокирующего инструмента не терялось; `cancel::is_cancel_input`
  (release-клавиша не отмена); `set_source` ставится до
  `BridgeFrontend::new` — первый `request` не читает crossterm.
- `tui`/`modal`/`transcript`/`turn`/`compact` переведены на `poll_input` +
  `note_input`; `/exit`, `/quit`; `--agent-mode` / `TKING_AGENT_MODE=1` →
  `run_agent_mode` (`main.rs`), без raw mode и crossterm-enter; bridge
  остаётся в `agent.bridge` (контекст, `/panes`, события работают).
- `src/bridge.rs`: `Inbox` (`agent.input` отдельно от прочих команд,
  `Condvar`), `BridgeLink` (jobs, closed, next_id; `request`/
  `send_command`/`flush`/`context_pane`), один I/O-поток на pipe:
  `jobs.try_recv()` → запись, затем `PeekNamedPipe` (2 мс) → `ReadFile`
  только когда есть данные: синхронный Windows-pipe не переносит
  одновременные `WriteFile` и `ReadFile` (иначе `ERROR_PIPE_CLOSING`).
  `flush(timeout)` — barrier-задача, ack после записи предыдущих.
  `Cargo.toml`: windows features `Win32_System_Pipes`,
  `Win32_Storage_FileSystem`, `Win32_System_IO` (тесты на реальном pipe).
- Тесты: `cargo test --workspace` 319 + 2 (Inbox, реальный pipe:
  `the_io_thread_serves_requests_events_commands_and_flushes`,
  `a_closed_pipe_marks_the_bridge_closed_and_fails_pending_requests`,
  `a_closed_pipe_stops_the_agent_mode_frontend`;
  `frontend.rs`: литеральные Ghostty-коды, inbox→вход, очередь без
  ожидания, не-input команды, `cancel_source`,
  `the_cancel_source_leaves_other_inputs_to_the_frontend`); fmt/clippy/release
  зелёные. Живой QA — в tking:
  `app::agent_tests::agent_mode_lifecycle_on_a_real_window` (реальный
  `agent.exe --agent-mode` на bridge панели: кадры в VT, `/exit`+Enter →
  `agent.exit`, шелл вернулся), 3/3 прохода.

### Протокол команд tking <- agent (строки в pipe, без `id`)

| command | params | смысл |
|---|---|---|
| `agent.frame` | `{ansi}` | ANSI-кадр в VT панели (агент рисует ровно как `draw_live`) |
| `agent.input` | `{kind:"key", key:{key,mods,text,action}}` / `{kind:"paste",text}` / `{kind:"resize",cols,rows}` | ввод пользователя (`scroll` не шлётся: скролл VT-нативный в tking, 2.4) |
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
