# Agent — QA 0.2/0.3 и оставшийся бэклог (P1–P2)

Date: 2026-12-16. Status: approved; Phase 0 QA done 2026-12-16, A-QA1–A-QA3
shipped (`v0.3.1`–`v0.3.3`), P1-6a done (`tking-agent 5258168`), P1-6b done
(`30422e5`), P1-10a done (`d0d5bd5`), P1-10b done (`3c0a649`), P1-9 done
(`e365965`), `REL-0.4.0` shipped (`18fe7d9`, tag `v0.4.0`), `P1-8a` done
(`3e9e9ae`), `P1-8b` done (`tking-agent 3ea85ca`), `P1-8c` done
(`tking-agent f35d40c`), `P1-8d` done (`tking-agent 412a677`), `REL-0.5.0`
shipped (`tking-agent da1a8c5`, tag `v0.5.0`, catalog 0.5.0); `P2-11`
`webfetch` done (`tking-agent a9b0348`); `P2-12a` MCP resources +
reconnect done (`tking-agent 7e95b76`); `P2-12b` LSP done (`tking-agent
11e066a`); `REL-0.6.0` shipped (`tking-agent 3e98e9c`, tag `v0.6.0`,
catalog 0.6.0); `P2-13` model profiles done (`tking-agent b0f1b25`);
`P2-14a` hooks (`9d444a4`), `P2-14b` commands (`925459f`), `P2-15a` code
highlighting (`ae01799`), `P2-15b` diff blocks (`03c2871`), `P2-15c` long
output (`ee6bb5b`) done, `v0.7.0` shipped (`18c68b3`); план закрыт.
Repos: `boeing240/tking-agent` (основной), `boeing240/tking` (интеграция и
каталог). Источник пунктов: `docs/plans/agent-capabilities.md` (P1 №6–10,
P2 №11–15) и незакрытый раздел Verification из `docs/plans/agent-0.2.md`.

## Goal

Довести агента от выпущенного 0.3.0 до полного покрытия бэклога:
сначала проверить 0.2/0.3 в реальном окне tking, затем закрыть P1
(планирование, сессии, интеграция с tking, субагенты v2) и P2 (web,
MCP/LSP глубже, профили моделей, хуки/команды, markdown/диффы в TUI).
Каждый релиз — отдельный minor по правилу тегов; фиксы — patch.

## Workflow — atomic items and handoff

Each atomic item below is independent and is done in its own session:
start from `docs/state.md`, read only the section for that item, implement,
run unit tests and (where applicable) the real-window check, then update
`docs/state.md` + `docs/history.md` and commit/push. The next item starts in
a fresh session; no context carries over except the repository docs.
Release bookkeeping (version bump, tag, release, `extensions/index.json`)
is a separate atomic step after the last item of a release. If an item
turns out to depend on another, record the dependency here instead of
carrying state between sessions.

Subagents are the workers inside one atomic session: `explore` maps the
files before an edit, `general`/category subagents run independent checks,
and a reviewer checks the diff before commit. They do not replace the
one-item-per-session rule and never carry context between sessions.
Each subagent result is folded into that item's evidence.

Atomic items:

- Phase 0: each QA checklist line is checked and recorded (one QA session
  or split per line); every defect becomes its own atomic fix item.
  Done 2026-12-16; fix items: `A-QA1` completion overlay ghost rows
  (`v0.3.1`, done 2026-12-16), `A-QA2` `bg N` hidden by the phase footer
  (`v0.3.2`, done 2026-12-16), `A-QA3` timed-out shell shown as `✓ exit -1`
  (`v0.3.3`, done 2026-12-16).
- 0.4.0: `P1-6a` todo phases (done 2026-12-16, `tking-agent 5258168`);
  `P1-6b` plan chooser (done 2026-12-16, `tking-agent 30422e5`);
  `P1-10a` session search (done 2026-12-16, `tking-agent d0d5bd5`);
  `P1-10b` `/fork` (done 2026-12-16, `tking-agent 3c0a649`); `P1-9`
  tking integration (done 2026-12-16, `tking-agent e365965`); `REL-0.4.0`
  shipped (`18fe7d9`, tag `v0.4.0`).
- 0.5.0: `P1-8a` task params (`provider`/`max_steps`, done 2026-12-16,
  `tking-agent 3e9e9ae`); `P1-8b` background subagents +
  `task_output`/`task_send`/`task_cancel` (done 2026-12-16, `tking-agent
  3ea85ca`); `P1-8c` git worktree isolation (`isolate`, done 2026-12-16,
  `tking-agent f35d40c`); `P1-8d` opt-in auto-merge (`merge`, done
  2026-12-16, `tking-agent 412a677`); `REL-0.5.0` shipped (`tking-agent
  da1a8c5`, tag `v0.5.0`).
- 0.6.0: `P2-11` `webfetch` (done 2026-12-16, `tking-agent a9b0348`);
  `P2-12a` MCP resources + reconnect (done 2026-12-17, `tking-agent
  7e95b76`); `P2-12b` LSP `definition`/`references`/`hover` (done
  2026-12-17, `tking-agent 11e066a`); `REL-0.6.0` shipped (`tking-agent
  3e98e9c`, tag `v0.6.0`).
- 0.7.0: `P2-13` model profiles (done 2026-12-17, `tking-agent b0f1b25`);
  `P2-14a` hooks (done 2026-12-17, `tking-agent 9d444a4`); `P2-14b` custom
  commands (done 2026-12-17, `tking-agent 925459f`); `P2-15a` code
  highlighting (done 2026-12-17, `tking-agent ae01799`); `P2-15b` diff
  blocks (done 2026-12-17, `tking-agent 03c2871`); `P2-15c` long-output
  collapsing (done 2026-12-17, `tking-agent ee6bb5b`).
- Releases: `REL-0.4.0` done (`18fe7d9`, tag `v0.4.0`); `REL-0.5.0` done
  (`tking-agent da1a8c5`, tag `v0.5.0`); `REL-0.6.0` done (`tking-agent
  3e98e9c`, tag `v0.6.0`); `REL-0.7.0` done (2026-12-17, `tking-agent
  f2ef38a`, tag `v0.7.0`).

## Current state (2026-12-16)

- `tking-agent 0.3.0` (`v0.3.0`): план `agent-0.2.md` закрыт кодом —
  A1–A5 (инструкции, проектная память, компакция моделью, persistent
  shell, hot reload), B1–B6 (render, статус/фазы, ввод, completion,
  chooser/`ask_user`, сессии/todo/notify), C2 (`dialog.choose` клиент с
  inline fallback). 75 unit-тестов.
- `tking-agent 0.4.0` (`v0.4.0`, `18fe7d9`): P1-6a/b, P1-10a/b, P1-9
  (98 tests).
- `tking-agent 0.5.0` (`v0.5.0`, `da1a8c5`): P1-8a task params
  (`provider`/`max_steps`), P1-8b background subagents +
  `task_output`/`task_send`/`task_cancel`, P1-8c git worktree isolation,
  P1-8d opt-in auto-merge (134 tests).
- `tking-agent 0.6.0` (`v0.6.0`, `3e98e9c`): P2-11 `webfetch` (`a9b0348`);
  P2-12a MCP resources + reconnect (`7e95b76`); P2-12b LSP
  `definition`/`references`/`hover` (`11e066a`); 160 tests.
- `tking-agent 0.7.0` (`v0.7.0`, `f2ef38a`): P2-13 model profiles
  (`b0f1b25`); P2-14a hooks (`9d444a4`); P2-14b custom commands
  (`925459f`); P2-15a code highlighting (`ae01799`); P2-15b diff blocks
  (`03c2871`); P2-15c long-output collapsing (`ee6bb5b`); 185 tests.
- `tking 0.12.0` (`v0.12.0`): мост `dialog.choose` (ADR 0026), каталог
  указывает на агента 0.7.0.
- Сделано 2026-12-16: реальное оконное QA 0.2/0.3 — все строки Phase 0
  проверены (две оговорки: `unknown method` не воспроизведён — fallback
  проверен запуском без моста; тост не снят), evidence в `docs/history.md`;
  найдены дефекты A-QA1–A-QA3 (каждый — отдельный patch-релиз). A-QA1
  исправлен в 0.3.1, A-QA2 — в 0.3.2, A-QA3 — в 0.3.3 (78 unit-тестов).
- Не сделано: бэклог 0.4.0–0.7.0 закрыт; новых пунктов в плане нет.

## Decisions

1. **QA — отдельная фаза перед кодом.** Сначала прогнать сценарии 0.2/0.3
   в реальном окне; найденные дефекты чинить отдельными patch-релизами и
   фиксировать в `docs/history.md` tking, не смешивая с новыми фичами.
2. **Порядок P1:** 0.4.0 — todo с фазами, plan-выбор `Accept / Edit /
   Cancel`, поиск и `/fork` сессий, интеграция с tking (`workspace.*`,
   `pane.type`); 0.5.0 — субагенты v2 (модель/шаги, фон,
   `task_output`/`task_send`/`task_cancel`, опциональный git worktree).
3. **Порядок P2:** 0.6.0 — `webfetch`, MCP resources/переподключение,
   LSP `definition`/`references`/`hover`; 0.7.0 — профили моделей,
   хуки, пользовательские команды, подсветка кода и diff-блоки в TUI.
4. **Всё аддитивно.** Старые `config.json`, сессии JSONL, схемы
   инструментов и мост tking продолжают работать; новые поля и
   инструменты опциональны. `min_tking` агента остаётся `0.11.0`, пока
   новые методы моста не станут обязательными (они не обязательны:
   везде fallback/сообщение об ошибке).
5. **Без новых crate-зависимостей**, где это возможно: WinHTTP уже есть в
   `provider.rs`, мост и MCP/LSP — свои реализации. Markdown/подсветка —
   в `render.rs`, без внешних парсеров.
6. **Worktree нужен:** в 0.5.0 `task isolate: true` создаёт git worktree;
   по умолчанию субагент работает в общей папке проекта. Авто-merge
   выключен по умолчанию (`merge: false`): субагент может принести
   непроверенные правки, конфликт или задеть незакоммиченное в основной
   папке. Явный `merge: true` (P1-8d) мержит ветку только после успешного
   завершения и при чистом неизменившемся дереве; при конфликте — abort
   и ветка остаётся.
7. **`web_search` не делаем:** в 0.6.0 только `webfetch`; поиск —
   отдельным решением после выбора провайдера и ключа.
8. **Хуки только `pre_tool`/`post_tool`:** хуков на ход
   (`turn_start`/`turn_end`) в 0.7.0 нет.

## Changes

### Phase 0 — реальное окно: QA 0.2/0.3

Без нового кода, если не найдены дефекты. Фикстурный/scripted-провайдер
(или локальный endpoint) + собранный `tking-gui` и установленный агент
0.3.0. Проверить и записать evidence в `docs/history.md` tking:

- `AGENTS.md`/`CLAUDE.md` попадают в системный промпт;
- `/remember` пишет в проектную память, `memory scope` читает/пишет;
- компакция на маленьком `context_window`: summary в JSONL, хвост
  сохранён, Esc отменяет, битый ответ → локальный fallback;
- persistent shell: `cd` и переменная живут между вызовами, таймаут
  пересоздаёт shell;
- фоновая задача (`shell background:true`) будит ход и видна как `bg N`;
- hot reload `config.json` на лету, битый JSON не ломает ход;
- UI: фазы/спиннер/время, markdown-lite, статус с `PLAN`, completion по
  `/`, `/model` и `/resume` списком, chooser подтверждения через
  `dialog.choose` (Allow once/session/Deny), `ask_user`, `/todos`,
  уведомление о ходе > 15 с;
- `dialog.choose` в реальном окне tking и fallback на старом мосту
  (`unknown method` → inline chooser).

Выход: evidence в `docs/history.md`; каждый дефект — либо отдельный
patch-релиз агента, либо строка в Phase 1/2 с причиной.

**Сделано 2026-12-16:** все строки проверены в реальном окне (2 оговорки:
`unknown method` не воспроизведён, тост не снят)
`tking-gui 0.12.0` с установленным агентом 0.3.0 и локальной SSE-фикстурой,
evidence в `docs/history.md` (раздел «Agent 0.2/0.3 real-window QA»).
Найдены три дефекта агента, каждый — отдельный атомарный patch-релиз:

- **A-QA1 (0.3.1, done 2026-12-16).** Completion overlay оставлял
  «призрачные» строки; Enter при открытом completion принимал дополнение.
  `drawn_layout` хранит раскладку нарисованного кадра, `clear_live`
  стирает по ней; Enter отправляет, Tab принимает. Релиз `v0.3.1`,
  evidence в `docs/history.md` tking.
- **A-QA2 (0.3.2, done 2026-12-16).** `bg N` не виден, пока идёт фоновая
  задача: во время хода `footer_line` печатает фазу и усекает правый
  статус по остатку ширины (`thinking… 2.8s · agent 0.3.0 ·
  fixture2/fixture-model-2 · exec`), а `update_status` вызывается только
  после инструмента. Теперь статус обновляется после каждого вызова
  инструмента и при завершении фоновой задачи, а `bg N` в фазе стоит перед
  длинным статусом (`src/tui.rs` `footer_line`/`status_line_with_right`,
  `src/lib.rs` `run_calls`/`drain_background_events`). Релиз `v0.3.2`,
  evidence в `docs/history.md` tking.
- **A-QA3 (0.3.3, done 2026-12-16).** Таймаут shell (`exit: -1`,
  `ToolOutcome::ok`) рисовался как `✓ exit -1 · 4.1s` вместо ошибки. Теперь
  `PersistentShell::run` на таймауте возвращает `Err` с тем же текстом
  (`timed out after N ms` / `exit: -1` / вывод), а `src/render.rs`
  `tool_result_lines` рисует `✗ timed out after N ms · <time>` и убирает
  служебные строки из превью; тесты `persistent_shell_timeout_recreates_the_shell`
  и `tool_result_lines_show_icon_time_diff_and_preview_limit`. Релиз `v0.3.3`,
  evidence в `docs/history.md` tking.
- Мелочь (можно вместе с A-QA1): Enter при открытом completion принимает
  дополнение, а не отправляет (`/model` → `/model ` → `/model fixture`);
  голый `/model` требует Esc перед Enter.

### Phase 1 — 0.4.0: план, сессии, интеграция с tking

**P1-6a. Todo с фазами и статусами** — `src/tools.rs`, `src/tui.rs`,
`src/lib.rs`, `src/slash.rs`. **Сделано 2026-12-16** (`tking-agent
5258168`): `TodoStatus`/`TodoItem.phase`, legacy `done: true` → `Done`,
`phases`/`items` заменяют список, `updates` патчит статусы по тексту,
`render_todos`/`/todos` группируют по фазам, `todo_badge` в статусе
(`todo 1/3: Plan · design`); evidence `docs/history.md`; 81 тест.
`TodoItem` расширяется до `{ text, status: Pending|InProgress|Done }` с
обратной совместимостью (`done: true` из старого JSONL читается как
`Done`); `todo` принимает либо прежний `items`, либо
`phases: [{ name, items: [...] }]`. Статус-строка показывает текущую
фазу и незавершённый пункт; `render_todos` и `/todos` группируют по
фазам; `todo` tool обновляет статусы, не требуя переписывать весь
список (если передан `phases` — заменяет целиком, как раньше).
Тесты: чтение старого формата, группировка, текущий пункт в статусе.

**P1-6b. Plan-выбор** — `src/lib.rs`, `src/tui.rs`. **Сделано 2026-12-16**
(`tking-agent 30422e5`): после ответа в plan mode три варианта — `Accept
plan`, `Edit plan`, `Cancel` (`PLAN_OPTIONS`, `PlanChoice`,
`apply_plan_choice`); Accept выключает plan mode и продолжает, Edit ставит
`Tui::input_hint` (placeholder до отправки) и печатает подсказку, Cancel/Esc
остаются в plan mode. Работает через `dialog.choose` и inline chooser;
тесты `plan_choice_accepts_edits_and_cancels`,
`input_hint_replaces_the_placeholder_until_submit`; evidence `docs/history.md`.

**P1-10a. Поиск сессий** — `src/session.rs`, `src/slash.rs`, `src/lib.rs`,
`src/tui.rs`. **Сделано 2026-12-16** (`tking-agent d0d5bd5`): `/resume
<query>` ищет по тексту сообщений и id (`Session::search`, нормализация
пробелов, Unicode-safe `find_ci_matches`), показывает до 20 совпадений с
id и сниппетом и подсвечивает совпавшие диапазоны в inline chooser; точный
id грузится сразу (`Session::exists`). Тесты: поиск по тексту, Unicode и
пробелы, точный id/нет совпадений, подсветка; старые сессии не меняются;
evidence `docs/history.md`.

**P1-10b. `/fork` сессий** — `src/session.rs`, `src/slash.rs`,
`src/lib.rs`, `src/tui.rs`. **Сделано 2026-12-16** (`tking-agent 3c0a649`):
`Session::fork`/`from_messages` копируют сообщения текущей или указанной
сессии в новую и переключают на неё; исходный файл не меняется.
`Session::new` берёт первый свободный id (`next_free_id`), `Session::open`
валидирует id (`valid_id`, без обхода пути). Пустая текущая сессия даёт
пустой форк; `/fork` без id и `/fork <id>` печатают `forked <src> -> <new>`;
TUI дополняет id сессий и для `/fork`. Тесты: копия/неизменность
источника, пропуск занятых id, отказ `../outside`, форк текущей/именованной/
пустой сессии; ревью CLEAR; evidence `docs/history.md`.

**P1-9. Интеграция с tking** — `src/bridge.rs`, `src/slash.rs`,
`src/lib.rs`. **Сделано 2026-12-16** (`tking-agent e365965`):
`Bridge::workspace_list/open/focus` и `pane_type` проверяют permission
(`workspace` / `terminal.input`) и требуют числовой `pane` в ответе;
`Bridge::fake` — фейковый мост для тестов. `/open <path>` открывает
папку или папку файла (кавычки снимаются, путь относительно `root`),
`/panes` печатает `workspace.list` (`* id tab N title cwd`), `/focus <id>`
переключает панель, `/type <text>` печатает в связанную панель без Enter;
нет моста/ошибки — понятное сообщение. `Session::create` избегает id
источника при форке пустой сессии (фикс флейка), тесты сессий чистят
`sessions_dir`. Тесты: разбор команд, вызовы моста на фейковом bridge,
форматирование `/panes`, ошибки без моста; ревью CLEAR; evidence
`docs/history.md`.

### Phase 1 — 0.5.0: субагенты v2 (P1-8)

`src/subagent.rs`, `src/tools.rs`, `src/lib.rs`, `src/config.rs`,
`src/tui.rs`.

- **Параметры `task` (`P1-8a`, сделано 2026-12-16, `tking-agent 3e9e9ae`):**
  `prompt` (как сейчас), опциональные `provider` (имя из конфига;
  неизвестное имя или нет ключа → ошибка инструмента, пустое/текущее имя →
  текущий провайдер) и `max_steps` (по умолчанию 8, максимум 32; не число →
  ошибка, значения зажимаются в 1..=32). `task_args` + `Agent::task_provider`
  в `src/lib.rs`, `subagent::run(..., max_steps)` в `src/subagent.rs`, схема
  `task` в `src/tools.rs` и README. Тесты:
  `task_args_parse_optional_provider_and_max_steps`,
  `task_provider_resolves_config_name_or_falls_back_to_current`,
  `task_call_uses_requested_provider_and_reports_bad_args`,
  `subagent_stops_after_max_steps`, `subagent_caps_max_steps_at_32`;
  103 теста, fmt/clippy clean, ревью CLEAR.
- **Фон (`P1-8b`, сделано 2026-12-16, `tking-agent 3ea85ca`):** `task
  background: true` создаёт id в общем счётчике `BackgroundTasks`,
  регистрирует `BackgroundAgent` (поток с состоянием `AgentStatus`:
  `running`/`done`/`cancelled`/`failed: …` и каналом сообщений) и сразу
  возвращает `started background subagent N`; завершение приходит
  событием `[background subagent N finished: done|failed: …]` в
  `run_turn` (дренаж также в idle-цикле main), статус показывает
  `agents N` перед длинным статусом. `task_output` отдаёт `status: …` +
  хвост 16k (без двойной обрезки), `task_send` продолжает готовый/упавший/
  занятый субагент (история и todo/shell сохраняются), `task_cancel`
  останавливает (отмена прерывает и shell внутри субагента; pending-событие
  завершённого агента сохраняется). Permissions: `task_output` — allow,
  `task_send`/`task_cancel` — ask. Тесты: `task_args` background,
  `background_subagent_reports_output_and_finished_event`,
  `background_subagent_accepts_follow_up_message`,
  `background_subagent_can_be_cancelled`,
  `background_subagent_output_keeps_status_with_long_output`,
  `cancelling_a_done_agent_keeps_its_pending_event`,
  `task_tools_report_missing_subagents_and_empty_messages`,
  `shell_honours_the_context_cancel_callback`,
  `background_task_spawns_agent_badge_and_drains_events`; 111 тестов,
  fmt/clippy clean, ревью APPROVE/CLEAR после исправления трёх блокеров.
- **Изоляция (`P1-8c`, сделано 2026-12-16, `tking-agent f35d40c`):**
  `task isolate: true` требует git-репозиторий (иначе ошибка
  `isolate requires a git repository`) и создаёт worktree
  `%LOCALAPPDATA%\tking-agent\worktrees\<id>` на ветке
  `tking-agent/<id>` от `HEAD`; субагент работает там. После успешного
  хода изменения коммитятся в ветку (`git add -A` + commit от
  `tking-agent`), печатаются `git diff --stat` и имя ветки, worktree
  удаляется, ветка остаётся для ручного `git merge`; при ошибке/отмене
  удаляются и worktree, и ветка (ветка сохраняется, если ранее в этом же
  фоновом субагенте уже был успешный ход). Фоновый изолированный
  субагент коммитит и отцепляет worktree после каждого `done` (отчёт
  дописывается в вывод и виден в событии/`task_output`), `task_send`
  переподключает ту же ветку; после ошибки без успешного хода следующий
  `task_send` создаёт новый worktree. `src/worktree.rs` (`Worktree::create`,
  `commit`, `detach`, `reattach`), `PendingTask` в `lib.rs`,
  `spawn_background(..., Option<Worktree>)` в `subagent.rs`,
  `PersistentShell::set_root` и `Drop for BackgroundTasks` (гасит
  оставшиеся shell-задачи) в `tools.rs`. Тесты: `create_fails_outside_a_git_repository`,
  `worktree_lifecycle_commits_branch_and_removes_directory`,
  `worktree_detach_without_keep_deletes_branch`,
  `worktree_reattach_restores_committed_files`,
  `task_isolate_requires_a_git_repository`,
  `task_isolate_runs_in_worktree_and_keeps_branch`,
  `background_isolated_subagent_uses_worktree_and_reopens_branch_on_follow_up`,
  `cancelling_an_isolated_subagent_removes_worktree_and_branch`; 123 теста,
  fmt/clippy clean; ревью first BLOCK (проглоченная ошибка commit в фоне,
  commit до остановки shell, detach терял worktree при ошибке удаления,
  хвост события обрезал ветку, гонка отмены в foreground), всё исправлено,
  re-review APPROVE/CLEAR.
- **Opt-in auto-merge (`P1-8d`, сделано 2026-12-16, `tking-agent
  412a677`):** `task isolate: true, merge: true` (без `isolate` — ошибка
  `` `merge` requires `isolate: true` ``; по умолчанию `merge: false` —
  только ветка и отчёт). Перед стартом `Worktree::create_with` проверяет
  чистое рабочее дерево основной папки (`git status --porcelain`) и
  запоминает `HEAD` (`base`). После успешного субагента (foreground и
  background) `Worktree::merge_into_base` под общим мьютексом снова
  проверяет чистоту дерева и `HEAD == base`, затем `git merge --no-edit
  tking-agent/<id>` в основной папке; при успехе ветка удаляется
  (`git branch -d`, ошибка удаления дописывается в отчёт), при ошибке
  выполняется `git merge --abort` (если есть `MERGE_HEAD`), ветка
  остаётся, в ответе/событии её имя и `git diff --stat`. Фоновый
  изолированный субагент после успешного merge сбрасывает worktree
  (`None`) и `keep_branch`, поэтому следующий `task_send` создаёт новый
  worktree от нового `HEAD`; после неудачного merge ветка
  переподключается. `WorkerState::set_root` обновляет путь в системном
  промпте при смене worktree. Тесты: `task_args` merge,
  `worktree_merge_into_base_merges_and_deletes_branch`,
  `worktree_merge_refuses_dirty_main_tree_and_keeps_branch`,
  `worktree_merge_refuses_moved_head_and_keeps_branch`,
  `worktree_merge_git_failure_keeps_branch_and_leaves_main_clean`,
  `worktree_create_with_merge_requires_clean_main_tree`,
  `task_isolate_merge_merges_branch_into_clean_main_tree`,
  `task_isolate_merge_requires_clean_main_tree`,
  `task_isolate_merge_failure_keeps_branch_and_reports_stat`,
  `background_isolated_merge_merges_into_main_tree`,
  `background_isolated_merge_creates_fresh_worktree_on_follow_up`,
  `background_isolated_merge_failure_keeps_branch_and_reports_stat`;
  134 теста, fmt/clippy clean; ревью APPROVE (без блокеров; учтены
  замечания: мьютекс вокруг check+merge, тесты follow-up после merge и
  фонового merge-failure, удаление мёртвого `create_in`, обновление
  системного промпта, README).
- **Память/скиллы**: субагент получает проектные инструкции и `memory`
  tool (read-only чтение), как основной агент.

Тесты: параметры `task` (модель/шаги/фон), событие завершения фонового
субагента, `task_send`/`task_cancel` на scripted-провайдере, отказ
`isolate` вне git-репозитория, жизненный цикл worktree/ветки, успешный
`merge: true` в temp-репозитории, грязное дерево/конфликт → abort и
ветка сохранена.

### Phase 2 — 0.6.0: web и глубже MCP/LSP

**P2-11. `webfetch`** — `src/web.rs` (новый), `src/tools.rs`,
`src/config.rs`, `src/render.rs`, `src/lib.rs`, README. **Сделано
2026-12-16** (`tking-agent a9b0348`): `webfetch { url, format? }` — только
`http`/`https`; WinHTTP с `WINHTTP_OPTION_REDIRECT_POLICY_NEVER` и ручным
циклом редиректов (до 5, каждый хоп заново проверяется `check_url`:
локальные/приватные IPv4/IPv6, `.local`/`.internal`, неканонические
числовые хосты и DNS-резолв в локальный адрес отклоняются, `allow_local:
true` в конфиге снимает запрет); таймауты 10/20 с, общий дедлайн 30 с и
отмена; лимит ответа 1 МБ; HTML → markdown-lite (`format: "markdown"`,
по умолчанию) или текст (`"text"`); вывод до 16 000 символов с маркером
`… (truncated)`; permission `web` (по умолчанию `ask`, точный ключ
`"webfetch"` переопределяет); `webfetch` в `is_read_only` (plan mode).
`web_search` не входит (см. Decisions 7). Тесты: `parse_url_*`,
`local_hosts_are_detected`, `check_url_refuses_non_canonical_numeric_hosts`,
`redirects_are_resolved_and_rechecked_for_local_targets`,
`fetch_follows_redirects_and_reads_headers`, `fetch_caps_redirect_hops`,
`fetch_stops_at_the_size_limit`, `fetch_rechecks_every_redirect_hop`,
`fetch_honours_cancel`, `html_*`, `truncate_output_*`,
`webfetch_converts_html_and_guards_local_urls_and_errors`,
`allow_local_is_opt_in_and_round_trips`; 152 теста, fmt/clippy clean;
живой HTTPS-запрос и редирект проверены; ревью BLOCK → BLOCK →
APPROVE/CLEAR (evidence `.omo/evidence/p2-11-code-review.md`).

**P2-12a. MCP resources и переподключение** — `src/mcp.rs`,
`src/tools.rs`. **Сделано 2026-12-17** (`tking-agent 7e95b76`):
`McpManager` хранит `tools` каждого сервера и пересобирает общий список
(`refresh_tools`); `connect` = spawn + `initialize` +
`notifications/initialized` + `tools/list`; `McpError::{Transport, Remote,
Cancelled}`; `request_with_reconnect` при транспортной ошибке один раз
удаляет и останавливает мёртвый сервер, переподключается, повторяет вызов и
обновляет `tools/list` (remote-ошибки и отмена не повторяются). Новые
`list_resources` (`resources/list`, `nextCursor` до 20 страниц, строки
`uri — name (mime): description`) и `read_resource` (`resources/read`,
склейка `contents[].text`, `blob` → `[binary <mime>: N base64 chars]`,
лимит 16 000 символов). Инструменты `mcp_list_resources { server }` и
`mcp_read_resource { server, uri }` в `tools::specs`, диспетчеризация в
`Agent::execute_call` (ошибки на пропущенные аргументы), подпись в
`render.rs`, read-only для plan mode, по умолчанию `allow` (ключ `mcp` или
точное имя инструмента переопределяет), скрыты из субагентов. Hot reload
по-прежнему пересоздаёт менеджер и перечитывает `tools/list`. Фикстура
`tests/fixtures/mcp_server.ps1`: `resources/list`, `resources/read` (текст,
blob, ошибка), `crash_once` (создаёт `MCP_FIXTURE_CRASH_FILE` и выходит) и
`echo_after_restart`, появляющийся только после рестарта. Тесты:
`lists_and_calls_tools_over_stdio`, `lists_and_reads_resources`,
`restarts_the_server_once_and_relists_tools_after_a_crash`,
`hot_reload_refreshes_mcp_tools_and_resource_tools_are_dispatched`,
`subagent_specs_exclude_agent_only_and_resource_tools`; 156 тестов,
fmt/clippy clean; ревью APPROVE/CLEAR
(`.omo/evidence/p2-12a-code-review.md`).

**P2-12b. LSP глубже** — `src/lsp.rs`, `src/tools.rs`. **Сделано
2026-12-17** (`tking-agent 11e066a`): `LspManager::open_document` —
общий запуск сервера и `didOpen`/`didChange`; `definition`,
`references`, `hover` вызывают `textDocument/definition`,
`textDocument/references` (`includeDeclaration: true`) и
`textDocument/hover`; аргументы `{ path, line, character }` 1-based
(`lsp_position` переводит в 0-based LSP, 0 отклоняется); Location и
LocationLink форматируются как `path:line:col: фрагмент строки` (до 50
строк, фрагмент до 120 символов, URI декодируется из `file:///`),
hover — текст `contents` (строка, MarkupContent, MarkedString[], лимит
16 000); пустые ответы — `no definition found` / `no references found`
/ `no hover information`. Инструменты в `tools::specs`, диспетчеризация
в `Agent::execute_call` (ошибки на пропущенные аргументы и нулевые
позиции), подпись `path:line:character` в `render.rs`, read-only для
plan mode, по умолчанию `allow` (ключ `lsp` или точное имя
переопределяет, в т.ч. для `lsp_diagnostics`), скрыты из субагентов.
Фикстура `tests/fixtures/lsp_server.ps1`: `definition` (null на строке
9), `references` (две локации), `hover` (markdown). Тесты:
`converts_one_based_positions_to_lsp_positions`,
`formats_locations_and_hover_contents`,
`definition_references_and_hover_use_the_fixture_server`,
`lsp_symbol_tools_are_dispatched_and_validate_positions`; 160 тестов,
fmt/clippy clean; ревью APPROVE/CLEAR
(`.omo/evidence/p2-12b-code-review.md`).

### Phase 2 — 0.7.0: профили, хуки, команды, UI

**P2-13. Профили моделей** — `src/config.rs`, `src/provider.rs`,
`src/lib.rs`, `src/subagent.rs`, `src/slash.rs`.
`profiles: { "smol": { provider, model }, "default": ..., "slow": ... }`;
`task`, компакция и субагенты могут ссылаться на профиль; `/model`
показывает профили; выбор провайдера по умолчанию сохраняется.
Аддитивно: старые `providers` работают без `profiles`. **Сделано
2026-12-17** (`tking-agent b0f1b25`): `profiles` (имя → `{ provider,
model?, context_window? }`) и `compact_profile` в `Config`;
`Config::resolve_model` разрешает имя (профиль важнее одноимённого
провайдера, его `model`/`context_window` перекрывают запись
провайдера; ошибки `profile \`x\` refers to unknown provider \`y\`` и
`unknown provider or profile \`x\``). `provider::create` принимает
профиль или провайдера (ключ берётся по имени провайдера),
`provider::create_profile` требует профиль. `default_provider` может
называть профиль или провайдера; `/model <name>` и chooser (сначала
отсортированные профили, затем провайдеры, активный помечен `*`)
переключают и сохраняют выбор: `config::save_default_selection` в
существующем файле меняет только `default_provider` (прочие и
неизвестные ключи сохраняются), отсутствующий файл пишет полным
конфигом, чтобы не потерять провайдеров; completion `/model `
показывает профили (detail `profile`) перед провайдерами. `task`
получил `profile` (взаимоисключим с `provider`), фоновые субагенты
получают разрешённый провайдер. Компакция берёт `compact_profile`,
иначе профиль `smol`, иначе текущую модель (при ошибке создания —
текущий провайдер). Hot reload сравнивает разрешённые конфиги
провайдера и пересоздаёт его при смене модели/окна профиля. README
обновлён. Тесты: `profiles_resolve_provider_model_and_context_window`,
`save_default_selection_keeps_other_keys_and_creates_the_file`,
`profile_uses_the_provider_endpoint_with_the_profile_model`,
`task_call_uses_a_profile_and_rejects_combined_provider`,
`model_command_switches_to_profile_and_saves_the_default`,
`model_choices_list_profiles_and_providers_with_the_active_marker`,
`compaction_uses_the_configured_or_smol_profile`,
`reload_recreates_the_provider_when_the_active_profile_changes`,
`completion_lists_profiles_before_providers_for_model`; 169 тестов,
fmt/clippy clean; сквозной прогон бинарника (`--once "/model smol"` →
`default_provider: "smol"`, следующий запуск стартует с профиля); ревью
APPROVE/CLEAR (`.omo/evidence/p2-13-code-review.md`).

**P2-14a. Хуки** — `src/config.rs`, `src/lib.rs`.
`hooks`: `pre_tool`/`post_tool` — shell-команда с `matcher` (имя
инструмента), получает JSON входа в stdin/переменные, таймаут, ненулевой
код `pre_tool` блокирует вызов с выводом как причиной. Тесты: pre-hook
блокирует, post-hook получает результат.

**P2-14b. Пользовательские команды** — `src/slash.rs`, `src/tui.rs`.
`%APPDATA%\tking-agent\commands\<name>.md` с `$ARGUMENTS`, доступны как
`/name ...`, участвуют в completion и `/help`. Тест: команда подставляет
аргументы.

**P2-15a. Подсветка кода** — `src/render.rs`, `src/tui.rs`.
Подсветка fenced-блоков (ключевые слова/строки/комментарии для
распространённых языков, ANSI-цвета темы). Тесты: чистые функции на
фиксированных входах, ширина с ANSI.

**P2-15b. Diff-блоки** — `src/render.rs`, `src/tui.rs`.
Для `edit`/`write` — diff-блок `+N -M` с зелёными/красными строками.
Тесты: чистые функции на фиксированных входах.

**P2-15c. Длинный вывод** — `src/render.rs`, `src/tui.rs`.
Длинный вывод инструмента сворачивается до N строк с
`… N more lines (see tool output)`. Тест: порог и счётчик строк.

### Релизы и документация

- Каждый minor: README (возможности, клавиши, конфиг), `manifest.json`,
  тег `v0.X.0`, release, `extensions/index.json` в tking (version,
  sha256, `min_tking`), `docs/state.md` + `docs/history.md` в tking.
- Фиксы QA — patch-релизы (0.3.1, …) по правилу тегов.

## Contracts

- `config.json`: аддитивные `profiles`, `hooks`, `subagent`-лимиты;
  старые конфиги валидны.
- Инструменты: `todo` принимает старый и новый формат; `task` получает
  опциональные поля; новые инструменты аддитивны (`webfetch`,
  `task_output/send/cancel`, `mcp_list_resources`,
  `mcp_read_resource`, `lsp_definition/references/hover`).
- Сессии JSONL: старые читаются; todo-статусы и fork-сессии —
  совместимый формат.
- Мост tking: используются уже существующие методы api 1
  (`workspace.list/open/focus`, `pane.type`); `min_tking 0.11.0`.
- Память/скиллы субагентов не ломают глобальный формат заметок.

## Risks and alternatives

- **Todo-фазы ломают JSONL** — решается `#[serde(default)]` и чтением
  `done` как `Done`; старые сессии проверяются тестом.
- **Фоновые субагенты и отмена** — общий latch `cancel` плюс флаг
  задачи; `task_cancel` убивает дерево shell; осиротевшие потоки не
  пишут в сессию после отмены.
- **Git worktree** — требует git и чистого дерева; при ошибке
  `isolate: true` возвращается ошибка инструмента, а не тихий откат.
  Ветка остаётся после отчёта, авто-merge выполняется только по явному
  `merge: true`.
- **Авто-merge** — опасен при грязном дереве, сдвинувшемся `HEAD` или
  конфликте; поэтому только opt-in, с проверками до старта и после
  завершения, `git merge --abort` при конфликте и сохранением ветки для
  ручного разбора.
- **Web** — риск SSRF/огромных ответов: только http/https, таймаут,
  лимит размера, обрезка; локальные адреса по умолчанию запрещены
  (кроме явного `allow_local: true` в конфиге).
- **Хуки** — произвольный shell: только по явному конфигу, таймаут,
  вывод в ленту; ошибки не роняют ход.
- **Подсветка** — самописная, без полного парсера; неизвестные языки
  остаются как есть.

## Verification

- `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D
  warnings`, `cargo test --workspace` в `tking-agent`; для интеграции —
  те же проверки в `tking`.
- Unit-тесты по каждому пункту (P1-6…P2-15), включая обратную
  совместимость форматов и scripted-провайдер.
- Реальное окно tking: Phase 0 целиком; после каждого релиза — ручной
  прогон новых сценариев (todo-фазы, `/open`, фоновый субагент,
  `webfetch`, LSP-переход, хук, diff-блок) с записью в `docs/history.md`.
- Субагент `task` проверяется реальным вызовом в сессии (не только
  unit-тестами): ответ субагента, отмена и событие завершения в ленте.
- Релизы: CI success, тег, release, `SHA256SUMS`, `agent.exe --version`,
  `extensions/index.json` указывает на новый ассет.

## Out of scope

- Code-mode/eval-ядро, computer use, image gen, relay, DAG-воркфлоу,
  WASM-плагины.
- PTY через мост tking и `terminal.pty` (решено в agent-0.2: persistent
  `cmd.exe` + `visible` для интерактива).
- Alternate screen и полноэкранный TUI.
- Автоматический merge worktree субагентов без явного `merge: true`
  (по умолчанию ветка остаётся для ручного merge).
- `web_search` (провайдер и ключ не выбраны; в 0.6.0 только `webfetch`).
- Хуки на ход `turn_start`/`turn_end` (в 0.7.0 только `pre_tool`/`post_tool`).
- macOS/Linux/Accessibility — это работа tking, не агента.

## Resolved questions (2026-12-16)

- **Worktree в 0.5.0?** Да: `task isolate: true` создаёт git worktree и
  ветку `tking-agent/<id>`; по умолчанию субагент работает в общей папке.
- **`web_search`?** Не нужен: в 0.6.0 только `webfetch`.
- **Хуки хода?** Нет: в 0.7.0 только `pre_tool`/`post_tool`.
