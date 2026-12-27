# Agent 0.2 — context, persistent shell, interactive TUI

Date: 2026-12-16. Status: done — agent 0.2.0–0.3.0 и интеграция в tking
0.12.0 выпущены, план закрыт (`docs/plans/agent-next.md`).
Repo: `boeing240/tking-agent`; Phase 2 также затронула `tking` (`crates/core`, `crates/app`).

## Goal

1. tking-agent перестаёт быть «чат с инструментами»: он знает правила
   проекта (`AGENTS.md`), помнит проект, нормально сжимает контекст,
   держит состояние shell между командами, замечает завершение фоновых
   задач и подхватывает правки конфига без перезапуска.
2. Взаимодействие становится понятным и интерактивным: у сообщений и
   инструментов есть внятная визуальная структура, в статусе видны режим,
   фаза и время, ввод поддерживает историю/редактирование/подсказки,
   подтверждения и вопросы задаются выбором вариантов, сессии и модели
   выбираются списком, todo виден, о долгом ходе приходит уведомление.

## Current state (tking-agent 0.1.5)

- Inline TUI без alternate screen: `tui.rs` рисует live-регион (строка
  статуса + ввод) и отдельный footer на время хода; `stream_col`,
  `live_layout`, `advance_stream` уже учитывают перенос и широкие символы.
- `lib.rs::run_turn` синхронный: `stream_step` крутит `event::poll(20ms)`,
  инструменты идут последовательно (кроме `task`), `shell` — `cmd /C`,
  фон только опрашивается через `bash_output`.
- Системный промпт: cwd + подсказка про инструменты + имена скиллов/заметок
  + контекст панели. `AGENTS.md` не читается.
- Компакция: при оценке > 24k токенов старые сообщения обрезаются до 4000
  символов локально, без модели.
- Память: `%APPDATA%\tking-agent\memory\*.md`, только имена в промпте.
- Конфиг читается один раз в `Agent::new`.
- Мост tking: `context.pane`, `pane.type/run/keys`, `workspace.*`,
  `dialog.confirm/message`, `notify`, `events.subscribe`; у агента
  задействованы только `context.pane`, `pane.run`, `dialog.confirm`.

## Decisions

1. **Persistent shell — собственный `cmd.exe` в агенте, без ConPTY.**
   Один долгоживущий `cmd /Q /D /K` с pipe stdin/stdout; команда
   завершается уникальным маркером с `%ERRORLEVEL%`, `cd`/переменные
   сохраняются, вывод режется и декодируется как сейчас. Таймаут/отмена
   убивают дерево и сбрасывают shell (следующая команда поднимает новый).
   Интерактивные/TUI-программы по-прежнему идут через `shell visible:true`
   в панель tking (там настоящий PTY). Вариант «PTY через мост» отклонён:
   требует новой permission и релиза tking ради того, что уже есть у
   `visible`.
2. **Компакция — вызовом модели.** Порог считается от `context_window`
   провайдера (новое опциональное поле, по умолчанию 32000 токенов) и
   `compact_at` (доля, по умолчанию 0.75). Суммаризуется всё старше
   последних сообщений в пределах ~25% окна (минимум 4 сообщения); запрос
   без tools, ответ — одна system-запись `Summary of earlier
   conversation: ...`. Она хранится в JSONL как обычное `role:"system"`
   (оба провайдера уже склеивают system-сообщения) и ставится в начало
   `messages`. Если вызов модели не удался — прежняя локальная обрезка как
   fallback.
3. **Память делится на глобальную и проектную.** Глобальная —
   `memory/*.md` (как сейчас). Проектная — `memory/projects/<project-hash>/*.md`
   (тот же hash, что у сессий). `memory` tool получает необязательный
   `scope` (`project` по умолчанию, `global` явно); `read` ищет в проекте,
   затем в глобальной; `list` помечает заметки. `/remember` пишет в
   `project/notes`. В системный промпт: полные тексты `notes.md` (проект +
   глобальная) в пределах 6 КБ, остальные заметки — строками «имя —
   первая строка».
4. **Инструкции проекта читаются на каждый ход.** Новый модуль
   `instructions.rs`: от `root` вверх до домашней папки (не выше), в каждом
   каталоге `AGENTS.md`, затем `CLAUDE.md`; порядок — от общего к
   частному. Лимит 16 КБ на файл и 32 КБ суммарно (обрезка с маркером).
   Ошибки чтения игнорируются.
5. **Hot reload конфига по mtime.** В начале каждого хода (и перед
   повторным чтением провайдера при смене) сверяется mtime+len
   `config.json`; при изменении конфиг парсится, при ошибке печатается
   предупреждение и остаётся старый. Успешный reload меняет permissions,
   cost, max_tokens, providers; при смене списка MCP/LSP серверы
   перезапускаются; текущий провайдер пересоздаётся, если изменился его
   блок.
6. **UI остаётся inline (без alternate screen).** Новый чистый модуль
   `render.rs` отвечает за markdown-lite, строки инструментов и спиннер;
   `tui.rs` — за состояние live-региона (фаза, подсказки, chooser,
   completion). Никаких новых crate-зависимостей.
7. **Выбор вариантов — сначала inline, потом нативный диалог tking.**
   В 0.2.0 `tui.choose` рисует список над вводом; в Phase 2 мост tking
   получает `dialog.choose` поверх `ListDialog`, и агент использует его,
   когда доступен (иначе inline fallback). Поэтому `min_tking` агента
   остаётся `0.11.0`.
8. **Версии.** Phase 1 — `tking-agent 0.2.0` (фича → minor), тег
   `v0.2.0`, релиз, обновление `extensions/index.json` в tking. Phase 2 —
   `tking 0.12.0` (новая фича моста → minor), тег `v0.12.0`, затем
   `tking-agent 0.3.0`.

## Changes

### Phase 1 — tking-agent 0.2.0

**A1. Инструкции проекта** — `src/instructions.rs` (новый), `src/lib.rs`.
`load(root) -> Vec<InstructionFile { path, text }>`; в `system_prompt`
секция `# Project instructions` после базовых правил. Тесты: порядок
каталогов, `AGENTS.md` раньше `CLAUDE.md`, лимиты, отсутствие файлов.

**A2. Проектная память** — `src/memory.rs`, `src/config.rs`, `src/tools.rs`,
`src/lib.rs`. `memory_dir(root)` и `global_memory_dir()`, `NoteRef { scope,
name }`, `list_for(root)`, `read_for(root, scope, name)`,
`write_for(root, scope, name, content)`, `prompt_section(root)`;
`memory` tool: `scope` в схеме; `/remember` → project notes. Тесты:
изоляция проектов, fallback read, отказ от traversal, бюджет промпта.

**A3. Компакция моделью** — `src/config.rs`, `src/lib.rs`, `src/provider.rs`
(без изменений API), `src/session.rs`. `ProviderConfig.context_window:
Option<u32>`, `Config.compact_at: Option<f64>`; `Agent::maybe_compact(tui)`
считает токены по `context_window`, вызывает `provider.stream` без tools
(отдельный поток, отмена по Esc, спиннер `compacting…`), пишет
`Message::system("Summary of earlier conversation: ...")`, сохраняет в
сессию; при ошибке — старая локальная обрезка. Тесты: порог, сохранение
хвоста на границе user-сообщения, fallback, сериализация summary.

**A4. Persistent shell и фоновые события** — `src/tools.rs`, `src/lib.rs`,
`src/config.rs`. `PersistentShell` в `ToolContext`/`Agent`: ленивый старт,
`run(command, timeout, cancel, tick) -> Result<String>`, маркер
`__TK_END_<pid>_<n>__`, сброс при таймауте/отмене/смерти процесса;
`Config.shell_timeout_ms` (по умолчанию 30000). `BackgroundTasks` получает
`drain_finished() -> Vec<BgEvent { id, status, tail }>`; `run_turn`
вставляет событие как `Message::user("[background task N finished: ...]")`
между шагами и во время ожидания потока, статус показывает `bg N`.
Тесты: `cd` сохраняется между вызовами, exit code, таймаут пересоздаёт
shell, событие о завершении фоновой задачи.

**A5. Hot reload конфига** — `src/config.rs`, `src/lib.rs`, `src/main.rs`.
`Config::load_stamped(path) -> (Config, Stamp)`; `Agent::reload_if_changed`
в начале `run_turn`; предупреждения в TUI. Тесты: изменение файла
подхватывается, битый JSON не ломает сессию, смена permissions применяется.

**B1. Рендер** — `src/render.rs` (новый), `src/tui.rs`. Чистые функции:
`MarkdownLite` (построчный стриминг: заголовки, `**bold**`, `` `code` ``,
блоки ``` ```, списки `- ` → `• `, ширина по `char_width`),
`tool_call_line(name, args) -> (label, detail)` (человекочитаемо:
`shell · cargo test`, `edit · src/tui.rs`, `task · описание`),
`tool_result_lines(name, outcome, elapsed) -> (icon, header, preview)` со
статусом `✓`/`✗`, временем и `… N more lines`; для `edit`/`write` —
`+N -M`; `spinner_frame(tick)`, `format_elapsed`. Тесты на все функции.

**B2. Статус, фаза, приветствие** — `src/tui.rs`, `src/lib.rs`,
`src/main.rs`. `Tui.phase: Option<Phase { label, started }>` и `tick()`:
во время хода footer показывает `⠋ thinking… 1.2s` / `streaming…` /
`running shell…` / `waiting for approval…`; `run_turn`, `stream_step`,
`run_calls`, `execute_call` и блокирующий shell получают `&mut Tui` и
обновляют фазу. Статус-строка — две стороны: слева
`agent 0.2.0 · provider/model · PLAN|exec` (PLAN цветом accent), справа
`tokens · $cost · pane · cwd · todo done/total · bg N`; на узкой ширине
правая часть сжимается. Приветствие — компактная карточка с моделью,
root, панелью, режимом и подсказкой клавиш. `/help` — выровненная
таблица по группам. Тесты: ширина статуса, фазы, отсутствие паники на
узком терминале.

**B3. Ввод** — `src/tui.rs`, `src/config.rs`. История сохраняется в
`home()/history` (по строке на ввод, последние 200, загрузка при старте,
запись при submit). Редактирование: `Ctrl+W`, `Ctrl+U`, `Ctrl+K`,
`Ctrl+←/→` (переход по словам), `Alt+←/→`; `↑/↓` в многострочном вводе
сначала двигают курсор по строкам, на границе — история. `Esc` при
активном ходе — отмена, иначе очистка ввода. В пустом вводе — тусклая
подсказка `Enter send · Shift+Enter newline · / commands`. Тесты:
редактирование, сохранение/загрузка истории, многострочный курсор.

**B4. Подсказки ввода** — `src/tui.rs`, `src/slash.rs`, `src/lib.rs`.
`CompletionState { items, selected, span }`; открывается, когда ввод
начинается с `/` без пробела (фильтр по префиксу, описание из
`slash::COMMANDS`), после `/model ` — провайдеры, после `/resume ` —
сессии (id + превью). `↑/↓` — выбор, `Tab`/`Enter` — подстановка,
`Esc` — закрыть. Список рисуется над строкой статуса (до 6 строк),
`live_layout` учитывает `overlay_rows`. Тесты: фильтр, подстановка,
layout с overlay.

**B5. Выбор вариантов и подтверждения** — `src/tui.rs`, `src/lib.rs`,
`src/tools.rs`, `src/config.rs`. `Tui::choose(title, message, options) ->
Option<usize>` (inline, `↑/↓/Enter/Esc`, цифры 1–9). Подтверждение
инструмента: человекочитаемая сводка (не JSON), варианты `Allow once` /
`Allow for session` / `Deny`; «session» добавляет имя инструмента в
`Agent.session_allow` (проверяется после `Deny`, до `Ask`, только на
сессию). Приём плана — `Execute plan` / `Keep planning`. Новый tool
`ask_user { question, options?, allow_free_text? }`: обрабатывается в
`Agent::execute_call` (рядом с `lsp_diagnostics`), read-only, возвращает
выбранный текст или свободный ответ. Тесты: выбор клавишами, session
allow не перекрывает deny, ask_user возвращает выбор.

**B6. Сессии, todo, уведомления** — `src/lib.rs`, `src/session.rs`,
`src/slash.rs`, `src/bridge.rs`. `/resume` без аргумента открывает
`choose` со списком сессий (дата, превью, число сообщений); `/model` без
аргумента — выбор провайдера; `/todos` печатает чек-лист, статус
показывает текущий незавершённый пункт. В конце хода длиннее 15 с при
наличии моста и permission `notify` — `bridge.notify("tking-agent",
"Turn finished")` (ошибки игнорируются). Тесты: форматирование списка
сессий, выбор, уведомление не вызывается без permission.

**Документация и релиз Phase 1.** README (новые возможности, клавиши,
конфиг), `extensions/index.json` в tking (`version 0.2.0`, новый
`sha256`, `min_tking 0.11.0`), `docs/state.md`, `docs/history.md` в
tking. CI зелёный → тег `v0.2.0` → релиз → ассеты сверены по
`SHA256SUMS`.

### Phase 2 — tking 0.12.0 + tking-agent 0.3.0

**C1. Метод моста `dialog.choose`** — `crates/core/src/extension.rs`
(`known_method`, тест), `crates/app/src/bridge.rs`: params
`{title, message, options: [string]}` → `ListDialog` (кнопок нет,
`Esc` = отмена), ответ `{"index": N}` или `{"index": null}`; permission
`dialogs`; тест кадра и авторизации.

**C2. Клиент в агенте** — `src/bridge.rs`: `dialog_choose(title, message,
options) -> Option<usize>`; используется для подтверждений инструментов,
приёма плана, `ask_user`, `/model`, `/resume`, когда мост отвечает;
любая ошибка/`unknown method` → inline `tui.choose`.

**C3. Релизы** — tking `0.12.0` (тег `v0.12.0`, feature → minor),
затем tking-agent `0.3.0` (тег `v0.3.0`), обновление каталога.

## Contracts

- `config.json`: аддитивные поля `providers[].context_window`,
  `compact_at`, `shell_timeout_ms`; старые конфиги валидны.
- Инструменты: `memory` получает необязательный `scope`; новый `ask_user`;
  схемы `read/write/edit/glob/grep/shell/todo/task/...` не меняются.
- Сессии JSONL: прежний формат; summary — обычная запись
  `role:"system"`; старые сессии читаются.
- Мост tking: `dialog.choose` — аддитивный метод api 1, permission
  `dialogs`; агент 0.2.0 работает со старым мостом (inline fallback).
- Файлы состояния: `history` в `home()`; `memory/projects/<hash>/`.
- Версии: agent `0.2.0` / `0.3.0`, tking `0.12.0`; теги на релизных
  коммитах.

## Risks and alternatives

- **Persistent cmd-маркер**: команда может напечатать маркер сама или
  зависнуть без вывода — маркер уникален на процесс, таймаут убивает
  дерево; если shell умер, он пересоздаётся. Альтернатива ConPTY
  отклонена (объём и дублирование `crates/pty`), `visible` остаётся для
  интерактива.
- **Компакция моделью**: лишний расход токенов и задержка — порог 75% и
  fallback; суммаризация идёт без tools и отменяется Esc.
- **Markdown-lite при стриминге**: незавершённые строки буферизуются до
  `\n`/конца потока; таблицы и вложенные списки не поддерживаются.
- **Inline chooser поверх live-региона**: перерисовка только live-области;
  при ресайзе пересчёт layout, тесты на узкую ширину.
- **Hot reload**: битый JSON или удалённый провайдер не должны ронять ход —
  предупреждение и старый конфиг.
- **Рост объёма**: Phase 1 — ~10 модулей; порядок A1→A5 затем B1→B6,
  каждый шаг с тестами и зелёным `cargo test`, чтобы можно было остановиться
  после любой группы.

## Verification

- `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D
  warnings`, `cargo test --workspace` в tking-agent (и в tking для Phase 2).
- Новые unit-тесты по каждому шагу (A1–A5, B1–B6, C1–C2), включая
  SSE-fixture провайдер для компакции и scripted-провайдер для `ask_user`.
- Реальное окно tking + фикстурный провайдер: AGENTS.md в промпте,
  `/remember` в проект, компакция на маленьком `context_window`, `cd`
  между shell-вызовами, фоновая задача будит ход, правка конфига на лету;
  визуально: спиннер и фазы, markdown, статус с PLAN, completion по `/`,
  chooser подтверждения (Allow once/session/Deny), выбор сессии/модели,
  `ask_user`, todo в статусе, уведомление о долгом ходе.
- Phase 2: `dialog.choose` в реальном окне tking (`ListDialog`), fallback
  на старом мосту.
- Релизы: CI success, тег, release, `SHA256SUMS`, `agent.exe --version`,
  `extensions/index.json` указывает на новый ассет; tking `0.12.0` по
  правилу тегов.

## Out of scope

- Изоляция субагентов в git worktree, фоновые субагенты и `task_send`
  (P1-8).
- Web-инструменты, расширение MCP/LSP, профили моделей, хуки и
  пользовательские команды (P2).
- Code-mode/eval-ядро, computer use, image gen, relay, DAG-воркфлоу.
- PTY через мост tking и новая permission `terminal.pty`.
- Alternate screen и полноэкранный TUI: сохраняем inline-ленту tking.
