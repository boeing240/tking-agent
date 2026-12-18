# tking-agent: что дальше — пробелы 0.7.0 и план 0.8.0

Date: 2026-12-17. Status: done — R1, R2, S1, S2, S3, U1, U2, U3, T1
и UI pinned-input (`docs/plans/pinned-input.md`) сделаны и выпущены в 0.7.3/0.8.0
(`v0.8.0`, `tking-agent 68d79b4`); T2 `task {category}` (`tking-agent 3579b12`)
и T3 MCP templates/prompts, LSP symbols/rename (`tking-agent f0cb789`)
выпущены в 0.9.0 (`v0.9.0`, `tking-agent aa1f56a`); план закрыт.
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
18. **`lib.rs` 232 KB, `tui.rs` 177 KB, `tools.rs` 111 KB** — модули
    разрослись; при следующей крупной фиче вынести `agent/turn.rs`
    (цикл хода), `agent/chat.rs` (chooser/ввод) — но только как
    отдельный рефакторинг-пункт, не смешивая с фичей. `tui.rs` вырос ещё
    на pinned-input (review M6, ~4.5k строк) — разбить на модули
    (`tui/panel.rs`, `tui/transcript.rs`, `tui/modal.rs`) отдельной
    задачей, заодно убрать дублирование переноса (L8).

## Предлагаемый порядок (0.8.0)

Атомарные пункты (каждый — отдельная сессия по правилу `AGENTS.md`):

- `R1` Ретраи/бэкофф HTTP + `Retry-After` + отмена (P0-1). Тесты
  фикстурой. — **сделано** (`e54eee8`, выпущено в 0.7.2): ретрай только
  до первого delta/ответа, backoff, `Retry-After`, отмена по Esc.
- `R2` Авто-компакция на `context_length_exceeded` + watchdog стрима
  (P0-2, P0-3). — **сделано**: watchdog вошёл в 0.7.2; авто-компакция с
  одним повтором хода, принудительный резервный срез и ошибки внутри SSE
  — в 0.8.0 (выпущено в `v0.8.0`).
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
- `U2` Bracketed paste и безопасная многострочная вставка (P1-8). — **сделано**:
  `Event::Paste` и вставка санитизируются: CRLF/CR → LF, ANSI/OSC/DCS/APC
  (payload'ы до BEL/ST; незавершённая escape-последовательность не
  съедает перевод строки) и control-символы снимаются до разбиения на
  строки, табы раскрываются. Мелкий однострочный текст вставляется инлайн
  у курсора; многострочный или > 500 символов — атомарный маркер-блок
  `[paste #N: L lines, C chars]` (private-use символ в `input`, текст в
  `PasteBlock`; Backspace/Delete/Ctrl+W удаляют блок целиком, маркер
  выбирается вне input/текста/черновика/истории; осиротевшие блоки
  чистятся). Enter при блоке открывает chooser `Send`/`Cancel` (Cancel
  сохраняет ввод); Esc очищает ввод и блоки; в истории хранится
  развёрнутый текст. На Windows crossterm/ConPTY не отдают `Event::Paste`
  (маркеры 200~ проглатываются, перевод строки приходит как
  `Enter + CONTROL`), поэтому `tui::key_input` режет бурст на сегменты:
  серии ≥2 текстовых клавиш (пауза < 25 мс) — вставка, одиночный
  `Enter + CONTROL` — вставленный перевод строки (не submit), прочие
  клавиши воспроизводятся по одной в исходном порядке; `Enter + CONTROL`
  в `handle_key` — no-op. `tui::collect_paste` (окно 120 мс) домерживает
  продолжение вставки в один текст до правила inline/блок, так что
  разбитая на куски вставка остаётся одним блоком; не-клавиатурные
  события откладываются в очередь. Chooser'ы игнорируют вставленные
  бурсты, Ctrl/Alt-клавиши и Enter в первые 120 мс после открытия,
  поэтому вставка не может подтвердить chooser или выбрать пункт.
- `U3` `/compact`, живой `$cost` в статусе (P1-9, P1-10). — **сделано**:
  `/compact` вручную сжимает историю до последнего пользовательского хода
  (последний ход сохраняется, если влезает в keep-бюджет; иначе остаётся
  только последний промпт — тот же фолбэк, что при переполнении контекста),
  даже если порог `compact_at` не достигнут; Esc отменяет, без старой
  истории печатается `[nothing to compact]`. Usage учитывается по моделям
  (`Usage.models`, `add_for`/`reprice`): стоимость шага считается по
  ставке модели из `cost`, смена модели не переоценивает прошлые ходы,
  `/usage` печатает разбивку по моделям, а суммаризация компакции
  тарифицируется по модели профиля сжатия (`compact_profile`, иначе
  `smol`, иначе текущая модель). Во время стрима статус показывает живой
  прогноз (оценка входа `estimate_message` + потокового текста и
  аргументов вызовов по ставке текущей модели), после шага заменяет его
  реальным usage провайдера (или той же оценкой, если провайдер usage не
  прислал) и обновляет футер; отмена/ошибка снимает прогноз.
- `T1` `shell_input`/`shell_signal` для persistent shell (P2-11). —
  **сделано**: `shell_input { text?, enter?, wait_ms? }` пишет строку в stdin
  persistent `cmd /K` (пустой `text` — только опрос), ждёт до `wait_ms`
  (по умолчанию 2000, 100–30000) уникального промпт-токена
  `__TK_P_<pid>_<seq>__` (каждая команда из промпта ставит свой токен через
  `prompt <token>& ...`) или 250 мс тишины после вывода и возвращает
  `status: idle` (shell на промпте) / `status: running` (команда жива) /
  `status: exited (N)` (если `cmd` завершился) + новый вывод; `enter: false`
  пишет неполную строку. `reconcile()` перед вводом/сигналом снимает
  завершившуюся между вызовами команду по её токену, поэтому нет ложного
  `idle`, потери вывода и записи в idle-shell; `run()` подмешивает вывод
  завершившейся между вызовами команды. Команда, сменившая `prompt`,
  восстанавливается повторной установкой токена (`consume_prompt_after_marker`).
  `shell_signal { signal }`
  (обязательный): `interrupt` убивает дочерние процессы `cmd` (shell
  сохраняет cwd/env, если промпт вернулся за 500 мс; иначе kill-tree и
  рестарт при следующем вызове), `kill` — сразу kill-tree; в stdin ничего не
  пишется (0x03 cmd на pipe игнорирует и теряет следующую строку). Пока
  интерактивная команда жива, `shell` возвращает ошибку busy; буфер вывода
  хранит хвост последних 4 МБ, чтобы промпт не терялся. Права `ask` (как
  `shell`), не read-only, доступны субагентам.
- `UI` Pinned bottom input + model row (`docs/plans/pinned-input.md`)
  (P1-7/P1-9 UI-часть) — **сделано, выпущено в 0.8.0** (`tking-agent
  1617f01`, release `68d79b4`, tag `v0.8.0`): нижняя панель в DECSTBM
  (`ESC[1;{h-B}r`): overlay + ввод (до 8 строк) или phase row + строка
  модели; один синхронизированный кадр (`ESC[?2026h…l`) с diff по строкам
  и `ESC[2K` перед строкой, без `ESC[J`; resize перерисовывает хвост из
  `transcript_styled` (в `main.rs`, циклах хода, ожидании инструментов,
  chooser'ах и пейджере); модалки/chooser'ы разворачивают блок со
  скроллом транскрипта вверх; пейджер восстанавливает панель. Ревью:
  раунд 1 BLOCK → раунд 2 BLOCK (H5 stale region) → раунд 3
  APPROVE/WATCH. 284 lib + 2 bin тестов, живой ConPTY QA, CI
  `50259474973`/`50259915186`, release `50259928651`. Долги (не блокеры):
  разбить `tui.rs` (M6), свести три переноса в один (L8), L9–L12.
- `T2` `task {category}` (P2-13). — **сделано** (`tking-agent 3579b12`,
  не выпущен): `CategoryConfig { description, provider?, profile?,
  max_steps?, skills? }` и `Config.categories` (все поля опциональны,
  старые конфиги валидны, hot reload подхватывает). `task` принимает
  `category`: категория даёт провайдер/профиль по умолчанию
  (взаимоисключимы, ошибка `category ... cannot set both`), `max_steps`
  (0 — ошибка, >32 зажимается) и скиллы, чьи `SKILL.md` подгружаются в
  системный промпт субагента (`skills::preload_prompt`, ошибки
  `unknown category` / `unknown skill` / `invalid skill name` до старта
  субагента и создания worktree). Явные `provider`/`profile`/`max_steps`
  перекрывают категорию. `preloaded` доходит до foreground и background
  субагентов и сохраняется в `WorkerState::set_root` при переезде в
  worktree. Главный системный промпт перечисляет категории
  (`Available task categories`) по имени с описанием (переводы строк
  описания схлопываются в пробел). README обновлён. Тесты: парсинг и
  round-trip конфига, `task_args` (`category`, `max_steps: Option`),
  `skills::preload_prompt` (trim, unknown, invalid), `task_plan_in`
  (приоритеты, ошибки), `system_prompt` список категорий, сквозной `task`
  через `FixtureServer` с моделью категории, preloaded в `run`,
  `spawn_background` и после `set_root`; 291 lib + 2 bin, fmt/clippy
  clean; ревью APPROVE/WATCH (M1 — параметры `subagent::run`/
  `spawn_background` сгруппировать в тип; M2 — размеры модулей P3-18;
  L1–L5 исправлены: `valid_name` и точные ошибки скиллов, trim скиллов,
  одна строка описания, тест фонового preloaded, убрана привязка к
  формулировке базового промпта; evidence
  `.omo/evidence/t2-task-category-code-review.md`).
- `T3` MCP templates/prompts, LSP symbols/rename (P2-14). — **сделано**
  (`tking-agent f0cb789`, не выпущен): MCP-листинги (`mcp_list_resources`,
  `mcp_list_resource_templates`, `mcp_list_prompts`) идут по `nextCursor`
  до 20 страниц (пустой курсор — конец); новые инструменты
  `mcp_list_resource_templates` (`resources/templates/list`, строка
  `uriTemplate — name (mime): description`), `mcp_list_prompts`
  (`prompts/list`, аргументы с `(required)`), `mcp_get_prompt`
  (`prompts/get`; `arguments` — только объект строковых значений, иначе
  ошибка; блоки `role: text`, image/audio и встроенные ресурсы — сводкой,
  неизвестный тип — JSON; пустой/отсутствующий `messages` — ошибка или
  `no prompt messages`; вывод до 16k). LSP: `lsp_document_symbols`
  (`textDocument/documentSymbol`; вложенные дети с отступом, плоские
  `SymbolInformation`, виды 1–26, до 100 строк с `… N more`, пусто —
  `no symbols`) и `lsp_rename` (`textDocument/rename`; пустое имя —
  ошибка; `documentChanges`/`changes`, ресурсные операции и битые правки
  отклоняются; пути канонизируются и сливаются по каноническому пути до
  применения, выход за корень проекта запрещён; UTF-16 позиции и CRLF,
  пересечения/инверсии — ошибка; запись с откатом уже записанных файлов
  при сбое; после записи открытые документы пересинхронизируются
  (`didChange`/`didOpen` + версия); `null` — `no rename edits`).
  Инструменты прописаны в спецификациях, диспетчере, `is_read_only`
  (`lsp_rename` — мутация), политиках (`mcp`/`lsp`, read-only по умолчанию
  allow, `lsp_rename` — ask), отрисовке вызовов и скрыты от субагентов.
  README обновлён. Тесты: пагинация фикстуры, шаблоны/промпты и ошибки
  аргументов, символы/rename через фикстуру (версия документа после
  записи), слияние разных написаний URI, атомарность при файле вне
  проекта, откат при сбое записи, диспетчер и позиции, политики,
  отрисовка, скрытие от субагентов; 297 lib + 2 bin, fmt/clippy clean.
  Ревью: раунд 1 BLOCK (H1 состояние документа LSP после rename, H2 откат
  записи, M1 строковые аргументы промпта, M2 слияние до канонизации, M3
  тест пагинации) → раунд 2 APPROVE/WATCH; evidence
  `.omo/evidence/t3-mcp-prompts-lsp-symbols-rename-code-review.md` и
  `…-round2.md`. Долг: размеры модулей (P3-18). Выпущено в 0.9.0
  (`REL-0.9.0`).
- `REL-0.9.0` — **сделано**: `tking-agent aa1f56a` (`chore: release
  0.9.0`, `Cargo.toml`/`Cargo.lock`/`manifest.json` 0.9.0), тег `v0.9.0`;
  CI `50287735673` и release `50287736085` success; `agent-0.9.0.zip`
  sha256
  `be97d8165a79b8570d3b3fd58dcb962610f3ee219380994fcce45145df713664`
  совпадает с `SHA256SUMS`, `agent.exe --version` — `agent 0.9.0`,
  `manifest.json` 0.9.0; `extensions/index.json` в tking указывает на 0.9.0.

Порядок: сначала P0 (R1→R2), затем сессии (S1→S2→S3, ответ на
исходную задачу), потом TUI (U1→U2→U3, UI pinned-input), потом
инструменты (T1→T2→T3).

## Открытые вопросы (закрыты)

- `S2` — сделан отдельный picker-экран с живым фильтром (`/sessions`),
  переиспользует `chooser_lines`; неинтерактивный режим печатает список.
- `title` сессии — решено в S1: авто из первого сообщения, `/rename`
  переопределяет; `created` в sidecar.
- `U1` прокрутка — решено: буфер строк в памяти (ANSI снят), pager на
  alternate screen; после `--resume` буфер начинается с текущего экрана.
- `P0-1` ретрай — решено: только до первого полученного delta/ответа
  (R1, сделано).
