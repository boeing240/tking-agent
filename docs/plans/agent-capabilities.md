# tking-agent: сравнение с senpi/omo и что добавить

Research, 2026-12-16. Status: closed — P0–P2 реализованы в 0.4.0–0.7.0
(`docs/plans/agent-next.md`). Источник по tking-agent: `boeing240/tking-agent`
`v0.1.5` (`src/lib.rs`, `tools.rs`, `subagent.rs`, `config.rs`, `session.rs`,
`mcp.rs`, `lsp.rs`, `bridge.rs`, `tui.rs`); по tking — ADR 0023,
`crates/core/src/extension.rs`, `crates/dialog`.

## Что уже есть в tking-agent 0.1.5

- **Провайдеры**: OpenAI-compatible `/chat/completions` и Anthropic
  `/v1/messages` через WinHTTP, SSE-стриминг, tool calls, usage/стоимость
  (`/usage`), ключи в Windows Credential Manager (`--set-key`), локальные
  endpoint'ы без ключа.
- **Инструменты**: `read`, `write`, `edit`, `glob`, `grep`, `shell`
  (captured / `visible` в связанной панели / `background`), `todo`, `task`
  (параллельные субагенты), `skill`, `memory`, `bash_output`, `bash_kill`,
  `lsp_diagnostics`, `mcp__<server>__<tool>`.
- **Разрешения**: `allow`/`ask`/`deny` по имени инструмента и префиксу
  (`mcp`); `ask` через `dialog.confirm` моста или inline-подтверждение.
- **Plan mode**: read-only набор инструментов, после ответа — подтверждение
  «Accept plan and execute?».
- **Контекст tking**: при старте и по событиям `focus_changed`,
  `command_finished` читает `context.pane` (cwd, title, размер, last_command,
  selection, хвост viewport); выделение подставляется в каждый промпт;
  `/attach`. Мост умеет ещё `pane.type`, `workspace.*`, `dialog.message`,
  `notify`, но агент их не использует.
- **Сессии**: JSONL под
  `%APPDATA%\tking-agent\sessions\<sha256(cwd)[:8]>\`, `/resume [id]`,
  `/clear`, `--continue`. Сжатие контекста — обрезка старых сообщений до
  4000 символов при оценке > 24k токенов (без вызова модели).
- **Скиллы и память**: `skills\<name>\SKILL.md` (глобально, вручную через
  tool), `memory\*.md` (глобально, list/read/write), `/remember`.
- **MCP**: stdio, tools/list один раз на старте, tools/call. **LSP**:
  только диагностика по требованию и после `edit`/`write`.
- **TUI**: inline, тема из `TKING_THEME_*`, ввод с курсором/историей/
  вставкой, Shift+Enter, Esc-отмена, статус-строка (модель, режим, токены,
  панель, cwd, todo).
- **Прочее**: `--once`, `--plan`, `--config`, `TKING_AGENT_HOME`.

## Что есть в senpi/omo

- **Инструкции проекта**: иерархические `AGENTS.md` подключаются сами;
  скиллы с `SKILL.md`, прогрессивным раскрытием и ссылками на файлы.
- **Планирование**: `plan-before-implementation` (план до кода), `todo` с
  фазами и строгими правилами ведения, `goal` с объективом и аудитом
  завершения, отдельные агенты-ревьюеры/планировщики.
- **Субагенты**: категории с маршрутизацией моделей, свои скиллы, фон,
  `task_send`/`task_output`/`task_cancel`, изоляция в worktree/копии с
  применением патча/ветки, DAG-воркфлоу, team mail.
- **Терминал**: PTY-сессии, живущие между вызовами (`bash_input`,
  `bash_output`, `bash_resize`, `kill_bash`), `monitor` (файл/команда/RPC)
  с пробуждением агента событием, а не опросом.
- **Code-mode**: persistent JS-ядро `eval` с доступом к `tool.*`,
  `parallel()`, `pipeline()`, `agent()`, `workpool()`.
- **Память**: версионируемый репозиторий с frontmatter, проекциями в
  системный промпт, автокоммитом и синхронизацией; `people/`, `notes/`,
  `reference/`; правила дисциплины памяти.
- **Сессии**: JSONL-транскрипты, resume, поиск по прошлым сессиям,
  межсессионные `thread_*` (list/read/send/rename/close), компакция.
- **Разрешения и границы**: allow/ask/deny, boundaries, отложенные
  инструменты (`tool_search`), `ask_user_question` со структурированными
  вариантами и ожиданием ответа.
- **Web**: `web_search`, `webfetch`, браузер, обходные читатели.
- **Расширяемость**: MCP (tools/resources/templates), LSP, хот-релоад
  конфига, профили моделей (`smol`/`default`/`slow`), категории агентов,
  кастомные команды, хуки, плагины.
- **Специальное**: генерация изображений, computer use, ретрансляция на
  другие устройства, просмотр HTML/видео.

## Сравнение по областям

| Область | senpi/omo | tking-agent 0.1.5 | Вывод |
|---|---|---|---|
| Инструкции проекта | `AGENTS.md` автоматически | нет | **дыра №1**: агент не знает правил репозитория |
| Память | версионируемая, проекции, авто-commit, разделы | плоские глобальные `.md` | нужна проектная область и инъекция содержимого |
| Скиллы | авто-триггер, ссылки, проектные | вручную, только глобальные | добавить проектные и вложение файлов |
| Контекст/компакция | управляемая, с моделью | обрезка 4000 символов | заменить на LLM-суммаризацию + бюджет |
| Shell | PTY между вызовами | `cmd /C`, без stdin/PTY | нужен persistent shell/PTY |
| Фон | `bash_output` + `monitor` + уведомления | только polling | добавить `monitor` и wake-события |
| Субагенты | модели, фон, изоляция, продолжение | 8 шагов, та же модель, fire-and-forget | расширить: модель/шаги, фон, `task_send` |
| Сессии | resume, поиск, threads | resume по id в проекте | поиск, выбор из списка, форк |
| План/todo | фазы, goal, ревью | плоский todo, plan mode | todo с фазами/статусами, план-ревью |
| Вопросы | `ask_user_question` | только confirm | `dialog.choose` через ListDialog |
| Web | search/fetch/browser | нет | `webfetch` (WinHTTP) — дёшево |
| MCP/LSP | tools/resources, LSP полнее | только tools, только диагностика | ресурсы MCP, definition/references |
| Конфиг | hot reload, профили, хуки | статичный JSON | hot reload и профили моделей |
| Расширяемость | code-mode, воркфлоу, плагины | фиксированный набор | code-mode — позже, высокий порог |
| Интеграция с tking | — | bridge: context, pane.run, confirm | использовать `workspace.*`, `dialog.message`, `notify`, `dialog.choose` |

## Что предлагаю реализовать (по приоритету)

### P0 — контекст и надёжность (мало кода, большой эффект)

1. **`AGENTS.md` / `CLAUDE.md` в системном промпте**: искать в `root` и
   родителях до домашней, ближайший к файлу приоритетнее; лимит размера,
   обрезка по разделам. В `lib.rs::system_prompt`.
2. **Память по проекту**: `memory\<project-hash>\*.md` + глобальные;
   содержимое маленьких заметок (или индекс с описаниями) — в промпт;
   `/remember` пишет в проект.
3. **Настоящая компакция**: при превышении бюджета вызывать модель для
   summary (system+user, без tools), сохранять summary в JSONL отдельной
   записью; оценку вести по окну модели из конфига, а не константе 24k.
4. **Persistent shell / PTY**: один долгоживущий shell на сессию с
   `stdin`, `cwd`, `env`; `bash_output`/`bash_kill` читают его, `shell`
   может запускать в нём; таймаут и kill дерева сохранить. Плюс
   уведомление агенту о завершении фоновой задачи (событие в цикл
   `run_turn`, а не только `bash_output`).
5. **Hot reload конфига**: перечитывать `config.json` по mtime перед
   ходом; применять провайдеров/политики без перезапуска.

### P1 — планирование, субагенты, UX

6. **Todo с фазами**: `items: [{phase, items:[{text, status}]}]`,
   авто-переход, рендер в статусе; `plan mode` показывает план и просит
   подтверждение через `dialog.choose` (Accept / Edit / Cancel).
7. **`dialog.choose` в мосте tking**: новый метод поверх `ListDialog`
   (permission `dialogs`), агент использует его для вопросов с вариантами
   (`ask_user_question`-аналог) и выбора сессии `/resume`.
8. **Субагенты v2**: выбор модели/провайдера в `task`, лимит шагов
   параметром, фон (`task_id` + `task_output`/`task_send`), изоляция через
   git worktree (опционально), доступ к скиллам и памяти.
9. **Интеграция с tking**: `notify` по завершении длинного хода,
   `workspace.list/open/focus` для открытия файлов/панелей по ссылкам из
   ответа, `pane.type` для вставки команды.
10. **Поиск и выбор сессий**: `/resume` без аргумента — список с превью
    (ListDialog в агентском TUI или `dialog.choose`), поиск по тексту
    сессий, `/fork` от сообщения.

### P2 — инструменты и расширяемость

11. **Web**: `webfetch` (WinHTTP, лимит размера, markdown-конвертация),
    опционально `web_search` по ключу.
12. **MCP/LSP глубже**: MCP resources/read, переподключение серверов,
    LSP `definition`/`references`/`hover` (сейчас только диагностика).
13. **Профили моделей и категории**: `profiles` в конфиге, выбор модели
    для субагента/компакции/дешёвых ходов.
14. **Хуки/кастомные команды**: pre/post tool hooks, пользовательские
    `/команды` из `%APPDATA%\tking-agent\commands`.
15. **Markdown/диффы в TUI**: подсветка кода, diff-блок для `edit`,
    сворачивание длинных выводов инструментов.

### Позже / не копировать

- **Code-mode (`eval`-ядро)**: мощно, но это отдельный рантайм и модель
  угроз; для одного exe на Rust — большой объём.
- **Computer use, image gen, relay на другие устройства, DAG-воркфлоу**:
  вне продукта «агент в терминале».
- **WASM/плагины**: архитектура расширений tking уже есть.

## Открытые вопросы

- Начинаем с P0 целиком или по одному пункту?
- PTY-shell: свой минимальный (ConPTY через `windows` crate) или
  переиспользовать `crates/pty` tking через мост? Второе — новая
  permission `terminal.pty`, зато без дублирования кода.
- Нужна ли изоляция субагентов в worktree (git-зависимость) или
  достаточно фоновых субагентов с общей папкой?
