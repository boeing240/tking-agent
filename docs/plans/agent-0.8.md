# tking-agent: что дальше — пробелы 0.7.0 и план 0.8.0

Date: 2026-12-17. Status: in progress — R1, R2, S1, S2, S3 и U1 сделаны, следующий U2.
Репозиторий: `boeing240/tking-agent` (план живёт здесь, не в `tking`).
Источник: инвентаризация `v0.7.0` (`src/*.rs`, README), бэклог
`agent-capabilities.md` (закрыт 0.4.0–0.7.0) и свежие наблюдения.

## Inventory 0.7.0 (что уже есть)

- **Инструменты (23):** `read`, `write`, `edit`, `glob`, `grep`, `shell`,
  `todo`, `task`, `task_output`, `task_send`, `task_cancel`, `skill`,
  `memory`, `ask_user`, `bash_output`, `bash_kill`, `lsp_diagnostics`,
  `lsp_definition`, `lsp_references`, `lsp_hover`, `mcp_list_resources`,
  `mcp_read_resource`, `webfetch`.
- **Команды:** `/model`, `/clear`, `/resume [query]`, `/fork [id]`,
  `/attach`, `/open`, `/panes`, `/focus`, `/type`, `/plan`, `/remember`,
  `/todos`, `/usage`, `/help` + пользовательские `commands/<name>.md`.
- **Конфиг:** `providers`, `profiles`, `default_provider`,
  `compact_profile`, `permissions`, `mcp_servers`, `lsp_servers`, `cost`,
  `max_tokens`, `compact_at`, `shell_timeout_ms`, `allow_local`,
  `hooks.pre_tool`/`post_tool`. Hot reload по stamp.
- **Сессии:** JSONL на проект (`%APPDATA%\tking-agent\sessions\<hash>\`),
  `SessionInfo { id, updated, preview, messages }`, `list/search/latest`,
  `fork`, `rewrite`. `/resume` без аргумента — chooser (до 20),
  `/resume <query>` — поиск с подсветкой, точный id — сразу.
- **Память/скиллы:** проектные и глобальные `.md`, `notes` в промпте,
  скиллы из `%APPDATA%\tking-agent\skills\<name>\SKILL.md`.
- **Субагенты:** параллельные/фоновые, `provider|profile`, `max_steps`,
  `isolate` (git worktree), `merge` (opt-in), `task_output/send/cancel`.
- **TUI:** streaming с фазами/спиннером, markdown-lite, подсветка кода,
  diff-блоки, сворачивание длинных выводов, completion по `/`,
  chooser/`ask_user` с `dialog.choose` и inline fallback, история ввода,
  тема из `TKING_THEME_*`.
- **Мост tking:** `context.pane`, `pane.type`, `workspace.list/open/focus`,
  `dialog.choose`/`confirm`, `notify`.

## Пробелы и улучшения (по приоритету)

### P0 — надёжность провайдера и хода

1. **Нет ретраев и бэкоффа HTTP.** `provider::post_sse` не повторяет
   запрос: одна 429/5xx/обрыв соединения роняет ход. Нужно: ретрай с
   экспоненциальным backoff на 408/429/5xx и сетевые ошибки, уважать
   `Retry-After`, лимит попыток, не повторять после начала стрима
   (только до первого delta), отменяемость по Esc. Тесты на фикстуре
   (`FixtureServer` уже умеет `serve_once` — добавить сценарий с 429→200).
2. **Нет обработки переполнения контекста от провайдера.** При
   `context_length_exceeded` агент просто печатает ошибку; стоит
   автоматически запускать компакцию и повторять ход (один раз).
3. **Нет таймаута/идентификации «зависшего» стрима.** `WinHttpReadData`
   блокируется; нет watchdog на «нет байт N секунд» → отмена и понятная
   ошибка. Сейчас `Esc`/cancel есть, но молчаливый зависший стрим не
   отличим от долгого.

### P1 — сессии и управление ими

4. **Сессии нельзя переименовать/удалить/пометить.** `SessionInfo` не
   имеет `title`, нет `/rename`, `/delete`, нет авто-заголовка из первого
   пользовательского сообщения. Предложение: хранить sidecar-метаданные
   (`<id>.meta.json`: `title`, `created`, `pinned`) рядом с `.jsonl`, не
   ломая старый формат; `/rename <title>`, `/delete <id> [--yes]`,
   `/sessions` — полноценный список с фильтром/сортировкой, а не только
   первые 20 в chooser.
5. **Единый экран списка сессий + переключение** (изначальный запрос).
   `/resume` уже выбирает, но нет постоянно доступного обзора: число
   сообщений, время, превью, заголовок, поиск в реальном времени,
   клавиши `↑/↓/Enter/Esc`. Реализовать как отдельный chooser-экран с
   живым фильтром (переиспользовать `chooser_lines`), + `/sessions`.
6. **`--continue` только последняя сессия; нет `--resume <id>` из CLI и
   `--list`.** Добавить `--resume <id|query>`, `--list` (таблица
   сессий), `--new`.

### P1 — TUI и UX

7. **Нет прокрутки транскрипта и поиска по нему.** Inline-TUI рисует
   только живой вывод; `PageUp`/`PageDown`/`Ctrl+F` по прошлому в
   текущем экране не работают (проверено: нет `PageUp`, нет `MouseEvent`).
   Минимум — прокрутка буфера вывода в пределах сессии, `Ctrl+F` поиск
   по напечатанному. Требует буфера строк (сейчас `print_line` пишет
   потоком в stdout).
8. **Вставка многострочного/большого текста** (`paste`) не обрабатывается
   как одно событие: `crossterm` bracketed paste не включён; большой
   вставленный текст стоит вставлять как блок с подтверждением (риск
   случайной отправки). Ключевое слово `paste` в `tui.rs` отсутствует.
9. **Нет индикатора стоимости/токенов в реальном времени по ходу** —
   `/usage` есть, но статус не обновляет `$cost` до конца хода.
10. **Нет `/compact` вручную** — компакция только автоматическая по
    `compact_at`. Полезно `/compact` для ручного сжатия и `/usage` с
    разбивкой по моделям.

### P2 — инструменты и расширяемость

11. **`shell` без PTY/интерактивности**, persistent shell — это
    `cmd /K` с парсингом промпта. Нет `shell` с настоящим stdin-фером
    (REPL, пароли) и нет `send_input`/`resize`. Достаточно добавить
    `shell_input`/`shell_signal` к persistent shell.
12. **Нет `monitor`** (watch файла/команды с пробуждением агента
    событием, из `agent-capabilities.md` P0 п.4/«Фон») — сейчас только
    `shell background` + `bash_output` polling.
13. **Субагенты без `category`/маршрутизации и без доступа к памяти по
    умолчанию?** Проверить: скиллы/память субагенту доступны через
    tools, но нет «категорий» из бэклога; добавить `task {category}` с
    предустановленными `provider`/`max_steps`/скиллами.
14. **MCP: нет resources/templates и prompts**; LSP: только
    definition/references/hover + diagnostics, нет `document_symbols`,
    `rename`, `code_actions`. Аддитивно.
15. **Нет `web_search`** (осознанно отложено в `agent-capabilities.md`,
    решение 7) — оставить выключенным до выбора провайдера.

### P3 — инженерное качество

16. **Наблюдаемость:** `TKING_AGENT_DEBUG` пишет старт; нет структурного
    лога ходов/инструментов с длительностью (для отладки ретраев, см. P0).
17. **Нет интеграционных тестов на реальный HTTP-ретрай и на
    компакцию-по-переполнению** — добавить фикстуры.
18. **`lib.rs` 166 KB, `tui.rs` 73 KB, `tools.rs` 80 KB** — модули
    разрослись; при следующей крупной фиче вынести `agent/turn.rs`
    (цикл хода), `agent/chat.rs` (chooser/ввод) — но только как
    отдельный рефакторинг-пункт, не смешивая с фичей.

## Предлагаемый порядок (0.8.0)

Атомарные пункты (каждый — отдельная сессия по правилу `AGENTS.md`):

- `R1` Ретраи/бэкофф HTTP + `Retry-After` + отмена (P0-1). Тесты
  фикстурой. — **первый, наибольший эффект/мало кода.**
- `R2` Авто-компакция на `context_length_exceeded` + watchdog стрима
  (P0-2, P0-3). — **сделано**: watchdog вошёл в 0.7.2; авто-компакция с
  одним повтором хода, принудительный резервный срез и ошибки внутри SSE
  — в 0.8.0 (не зарелижено).
- `S1` Метаданные сессии (`title`/`pinned`), `/rename`, `/delete`
  (P1-4). Аддитивно к JSONL. — **сделано**: sidecar `<id>.meta.json`
  (`title`, `created`, `pinned`), авто-заголовок из первого сообщения,
  `/rename <title>`, `/pin [id]`, `/delete <id> [--yes]` с подтверждением;
  поиск `/resume` ищет и по заголовку, закреплённые сессии идут первыми
  в chooser/completion.
- `S2` Экран списка сессий с живым фильтром и переключением, `/sessions`
  (P1-5) — **сделано**: `/sessions [query]` открывает picker с живым
  фильтром (id/заголовок/превью, подсветка совпадений, окно 10 строк,
  ↑/↓/PgUp/PgDn, Enter — загрузить, Esc — отмена); не-интерактивный режим
  печатает отфильтрованный список.
- `S3` CLI `--resume <id|query>`, `--list`, `--new` (P1-6). — **сделано**:
  `--resume` открывает точный id или самую свежую сессию по запросу
  (`Session::resolve`), `--list` печатает таблицу `PIN ID UPDATED MSGS TITLE`
  без загрузки провайдера, `--new` явно новая сессия (конфликтует с
  `--continue`/`--resume`).
- `U1` Прокрутка транскрипта + `Ctrl+F` (P1-7). — **сделано**: `Tui`
  копит напечатанные/стримленные строки в буфере (`transcript`, ANSI
  снят), `PageUp` открывает pager прокрученным на страницу вверх,
  `PageDown` — в конце, `Ctrl+F` — с поиском; pager рисуется на
  alternate screen (промпт и scrollback не портятся): ↑/↓/PgUp/PgDn,
  Home/End, `/` новый поиск, `n`/`N`/Enter по совпадениям, `q`/Esc/Ctrl+C
  закрыть; поиск по `find_ci_matches` с подсветкой и активной строкой.
  `ctrl_letter` маппит Ctrl+букву с русской раскладки ЙЦУКЕН
  (crossterm отдаёт `Char('а')` для Ctrl+F); Ctrl+F/C/W/U/K и одиночные
  `n`/`q` в pager'е работают на русской раскладке.
- `U2` Bracketed paste и безопасная многострочная вставка (P1-8).
- `U3` `/compact`, живой `$cost` в статусе (P1-9, P1-10).
- `T1` `shell_input`/`shell_signal` для persistent shell (P2-11).
- `T2` `task {category}` (P2-13).
- `T3` MCP templates/prompts, LSP symbols/rename (P2-14).
- `REL-0.8.0` — bump/tag/каталог отдельным шагом.

Порядок: сначала P0 (R1→R2), затем сессии (S1→S2→S3, ответ на
исходную задачу), потом TUI (U1→U2→U3), потом инструменты (T1→T2→T3).

## Открытые вопросы

- Делать ли `S2` отдельным экраном (полноэкранный chooser) или
  расширить существующий `/resume`-chooser живым фильтром?
- `title` сессии — решено в S1: авто из первого сообщения, `/rename`
  переопределяет; `created` в sidecar.
- `U1` прокрутка — решено: буфер строк в памяти (ANSI снят), pager на
  alternate screen; после `--resume` буфер начинается с текущего экрана.
- Нужен ли `P0-1` ретрай на не-idempotent POST (tool call уже мог
  выполниться на сервере)? Предложение: ретраить только до первого
  полученного delta/ответа.
