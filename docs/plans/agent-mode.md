# tking-agent: companion к плану `tking/docs/plans/agent-mode.md`

Date: 2026-12-19. Status: **done** (A1 выпущен 0.10.0; A2 выпущен 0.11.0, `v0.11.0`; 2.9 выпущен 0.11.1, `v0.11.1`).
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
- Новый `src/frontend.rs`: trait `Frontend { is_raw, enter, leave,
  write, size, poll(wait), read_line, take_events, sync, is_closed }`;
  `StdFrontend` — crossterm/stdout; `BridgeFrontend` — кадр в
  `agent.frame {ansi}`, ввод из `agent.input`, размер из `context.pane`.
- `Tui::write_out`/`terminal_size` идут через фронтенд.
- Вход: `--agent-mode` или `TKING_AGENT_MODE=1` — без raw mode и
  crossterm-enter.
- Выход: `/exit`, `/quit`, Ctrl+C, Esc-дважды → `agent.exit` + `flush(1s)`;
  закрытый pipe → выход из цикла и `cancel::set()`.
- `hello` даёт `pane`, `linked`, `permissions`, `theme`.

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

### Протокол agent-mode (tking ↔ agent, JSON-строки в named pipe)

Транспорт: `\\.\pipe\tking-ext-<pid>-<n>`, по одной JSON-строке в
каждом направлении (UTF-8, `\n`). Агента запускает tking: аргумент
`--agent-mode` (или `TKING_AGENT_MODE=1`), env `TKING_BRIDGE` (имя pipe),
`TKING_BRIDGE_TOKEN` (токен), `TKING_PANE`; stdout/stderr — null, без PTY.

Запросы агента → tking: `{"id":N,"method":"...","params":{...}}` →
`{"id":N,"result":...}` или `{"id":N,"error":"..."}`. Первый запрос —
`hello {token, api: 2}` (api ровно 2); ответ — `pane`, `linked`,
`permissions`, `theme`. Дальше агент пользуется обычными методами bridge:
`context.pane {pane?}` → `{cols, rows, cwd, ...}`, `workspace.zoom {on}`,
`workspace.open {fullscreen}`, `workspace.list/focus/close`,
`dialog.choose/confirm/input`, `notify`, `events.subscribe`,
`pane.type/run/keys`.

Команды (push, без `id`):

| command | направление | params | смысл |
|---|---|---|---|
| `agent.input` | tking → агент | `{kind:"key", key:{key,mods,text,action,unshifted}}` / `{kind:"paste",text}` / `{kind:"resize",cols,rows}` | ввод пользователя в панели (`scroll` не шлётся: скролл VT-нативный в tking) |
| `agent.frame` | агент → tking | `{ansi}` | ANSI-кадр в VT панели (агент рисует ровно как `draw_live`) |
| `agent.exit` | агент → tking | `{code?}` | выйти из режима, вернуть шелл |

Схема `agent.input`:
- `key.key` — числовой `GhosttyKey` (порядок W3C `KeyboardEvent.code`,
  0..=175); `key.mods` — биты Ghostty: shift 1, ctrl 2, alt 4, super 8;
  `key.text` — текст раскладки (может быть пустым); `key.action` — 0 release,
  1 press, 2 repeat; `key.unshifted` — символ без Shift (для Ctrl+буква и
  не-ASCII раскладок; может быть null).
- В tking-agent `frontend::decode_key`/`WireKey` дают `KeyEvent` crossterm
  (`wire_code`: буквы 20..=45 и цифры 6..=15 — по `text`/`unshifted`,
  иначе по физической клавише; 120 Esc, 58/97 Enter, 53 Backspace,
  64 Tab, 63 Space, 76/77/78/75 стрелки, 71/69 Home/End, 74/73 PageUp/
  PageDown, 68 Delete, 72 Insert, 121..=144 F1..F24).
- `paste` — вставленный текст; `resize` — новый размер сетки панели.

Закрытие pipe: tking закрыл панель → агент выходит (`is_closed()` в
`BridgeFrontend::poll` → выход из цикла `run_agent_mode`, `cancel::set()`);
агент умер/закрыл pipe → tking снимает bridge и выходит из agent-mode
(`leave_agent_mode`: шелл возвращается на экран).

## Порядок

A1 — после `tking` 1.1–1.3; A2 — после `tking` 2.1–2.4.
Релизы: `v0.10.0` (A1), `v0.11.0` (A2: `agent-0.11.0.zip` sha256
`d6757465c9b24f845ecb56d3d52accd73f29805f2fc69be07b2008d025c1172b`),
индекс `extensions/index.json` в tking (agent 0.11.0, api 2, min_tking 0.14.0).

## 2.9 (tking plan, agent 0.11.1) — сабагент и `max_steps`

Сделано (2026-12-19):
- `src/subagent.rs::partial_report`: при исчерпании `max_steps` модель
  получает запрос без инструментов на частичный отчёт (ответ стримится с
  префиксом `[subagent reached the N-step limit; partial report]`); при
  ошибке/пустом ответе — fallback на последнюю непустую заметку прогресса
  или последние вызовы инструментов (до 8); отмена — `Err("cancelled")` до,
  во время и после запроса; фоновый агент стримит отчёт через `progress`.
- `src/agent/task.rs::is_review_category`: категория с частью
  `review`/`reviewer` в имени (`review`, `code-review`, `code-reviewer`,
  `reviewer`) без явного `max_steps` получает дефолт 32; явный аргумент
  `task` или `max_steps` категории главнее; прочие — 8.
- `src/agent/prompt.rs`, `src/tools/specs.rs`, README: `max_steps: 32` для
  code review, частичный отчёт при исчерпании шагов; пример `reviewer` — 32.
- Тесты: `cargo test --workspace` 325 + 2 (partial report на max_steps 10,
  fallback по last_text и по tool calls, отмена в partial-запросе, фон,
  дефолт ревью-категории, end-to-end `task` без `max_steps` через локальный
  SSE-сервер), fmt/clippy зелёные; ревью `omo-native-code-reviewer` —
  APPROVE, findings нет.
- Релиз `v0.11.1` (коммит `d7ad19c`, CI фикс-коммита `b73fc53` success):
  `agent-0.11.1.zip` (843948 байт, sha256
  `4cec0c61851c68ecbd65edb270d0ed70adead8ec1d09138276726d637dfdfe40`);
  каталог `tking/extensions/index.json` → 0.11.1.

## Вне рамок

- Вывод `shell`-инструмента в VT той же панели в agent-mode: остаётся как
  сейчас (видимая панель — та же; агент пишет кадры поверх). Решается
  протоколом `agent.frame` (агент сам рисует транскрипт, включая вывод
  shell).
