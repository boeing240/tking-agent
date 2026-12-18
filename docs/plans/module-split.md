# tking-agent: разбиение разросшихся модулей (P3-18)

Date: 2026-12-18. Status: одобрен; P3-18a, P3-18b и P3-18c сделаны (2026-12-18),
план закрыт.
Источник: долг P3-18 из `docs/plans/agent-0.8.md` (review M6 и L8 в
`.omo/evidence/pinned-input-code-review-round3.md`, M2 в
`.omo/evidence/t2-task-category-code-review.md` и L5 в
`.omo/evidence/t3-mcp-prompts-lsp-symbols-rename-code-review*.md`).

## Цель

Разбить три разросшихся модуля `tking-agent` на подмодули без изменения
поведения, убрать дублирование переноса строк (L8) и повтор блока
`clamp_transcript_to_region` (L9). Публичные пути, CLI, конфиг, мост и
вывод TUI не меняются; существующие тесты остаются зелёными без ослабления.

## Текущее состояние (0.9.0, `aa1f56a`)

| Файл | Всего строк | Прод | Тесты |
|------|-------------|------|-------|
| `src/lib.rs` | 6439 | 2854 | 3585 (`#[cfg(test)] mod tests` с 2854) |
| `src/tui.rs` | 4955 | 3019 | 1936 (с 3019) |
| `src/tools.rs` | 3084 | 2155 | 929 (с 2155) |

- Порог запаха — 250 «чистых» LOC на модуль (`programming` smell 1 /
  `remove-ai-slops` category 10); все три файла превышают его в 8–25 раз.
- Ревью pinned-input: M6 (`tui.rs` разбить на `tui/panel.rs`,
  `tui/transcript.rs`, `tui/modal.rs`), L8 (три переноса: `wrap_styled`,
  `wrap_line`, инлайн-цикл в `emit_transcript`), L9 (блок клэмпа
  `transcript_pos`/`transcript_rows` повторён в `render_panel`,
  `write_transcript`, `restore_panel`).
- Ревью T2: M1 (сгруппировать параметры `subagent::run`/
  `spawn_background` в тип) — отдельный долг, не смешивается с P3-18.
- Ревью pinned-input L10–L12 (нет прямого теста resize-роутинга в
  `lib.rs`; высота ≤2; гонка A→B→A) — поведенческие заметки, вне рамок
  P3-18.

## Атомарные пункты (каждый — отдельная сессия и коммит)

Порядок: `P3-18a` → `P3-18b` → `P3-18c`.

### P3-18a — `src/tui.rs` → `src/tui/`

Статус: сделано (2026-12-18), ревью APPROVE/WATCH, findings исправлены.

Корень `src/tui.rs` остаётся точкой входа модуля `crate::tui`: объявления
`mod`, `pub use` всех нынешних публичных имён (`Tui`, `Theme`, `parse_hex`,
`paint`, `InputAction`, `KeyInput`, `paste_continuation_char`, `key_input`,
`collect_paste`, `Phase`, `CompletionItem`, `CompletionState`, `PickerItem`,
`PickerAction`, `picker_action`, `filter_picker`, `ChooseAction`,
`choose_action`, `char_width`, публичные методы `Tui`), структура `Tui`,
`impl Default` и `#[cfg(test)] mod tests;`.

Подмодули (все `impl Tui`/`impl TranscriptView` в подмодулях законны:
приватные поля `Tui` видны в дочерних модулях `tui`; для тестов и соседей
нужные хелперы помечаются `pub(super)`):

- `src/tui/theme.rs` — `Rgb`, `Theme`, `impl Theme`, `parse_hex`, `paint`,
  `paint_bold`, `paint_highlighted`.
- `src/tui/keys.rs` — `InputAction`, `KeyInput`, `is_paste_key`,
  `paste_continuation_char`, `key_input`, `collect_paste`, `PickerItem`,
  `PickerAction`, `picker_action`, `filter_picker`, `PickerState`,
  `PickerOutcome`, `ChooseAction`, `chooser_key_ignored`, `choose_action`,
  `PagerOutcome`, `apply_pager_key`.
- `src/tui/text.rs` — `char_width`, `truncate_cells`, `wrap_styled`,
  `clean_line`, `sanitize_line`, `sanitize_styled`, `sanitize_paste`,
  `line_label`, `paste_label`, `format_clock`, плюс общий движок переноса
  (см. L8 ниже); `wrap_line` удаляется (см. L8).
- `src/tui/panel.rs` — `FrameLayout`, `DrawnPanel`, `Phase`; методы `Tui`:
  `new`, `enter`, `leave`, `leave_sequence`, `is_interactive`, `write_out`,
  `clear_live`, `clear_frame`, `set_phase`, `clear_phase`, `tick`,
  `begin_turn`, `end_turn`, `refresh_footer`, `terminal_size`,
  `install_region`, `model_row`, `phase_row`, `input_rows`, `frame_layout`,
  `draw_live`, `resize`, `resize_sequence`, `render_panel`,
  `styled_status_left`, `status_line_with_width`,
  `status_line_with_right`, `terminal_width`, `status_line`, а также новый
  `clamp_transcript_to_region` (L9).
- `src/tui/transcript.rs` — `TranscriptView`, `impl TranscriptView`,
  `emit_transcript`, `write_transcript`, `transcript_tail`, `record_styled`,
  `record_text`, `record_stream`, `print_line`, `print_styled`,
  `stream_chunk`, `end_stream`, `transcript_lines`, `draw_transcript`,
  `browse_transcript`, `restore_panel`.
- `src/tui/modal.rs` — `show_modal`, `close_modal`, `confirm`, `ask_text`,
  `chooser_lines`, `choose`, `choose_highlighted`, `picker_lines`,
  `pick_filtered`, `overlay_lines`.
- `src/tui/input.rs` — `PasteBlock`, `PASTE_INLINE_MAX_CHARS`,
  `PANEL_MAX_INPUT_ROWS`, `COMPLETION_VISIBLE`, `PICKER_VISIBLE`,
  `PLACEHOLDER`, `CompletionItem`, `CompletionState`, `load_history`,
  `save_history`, `set_input_hint`, `completion`, `compute_completion`,
  `refresh_completion`, `completion_result`, `accept_completion`,
  `completion_move`, `handle_key`, `handle_key_inner`, `paste`,
  `pick_marker`, `insert_paste_block`, `prune_paste_blocks`, `paste_block`,
  `input_references_paste`, `expanded_input`, `display_input`,
  `display_cursor`, `paste_summary`, `finish_submit`, `insert_char`,
  `byte_index`, `prev_word_boundary`, `next_word_boundary`,
  `line_start_index`, `line_end_index`, `delete_range`,
  `delete_word_before`, `delete_to_line_start`, `delete_to_line_end`,
  `move_up_line`, `move_down_line`, `history_prev`, `history_next`.
- `src/tui/tests.rs` — текущий `mod tests` (1936 строк) переносится как
  есть; меняются только импорты/видимость (`pub(super)`), ни один тест не
  удаляется и не ослабляется.

L8 — один перенос на все три места: вынести в `tui/text.rs` общий
пошаговый движок раскладки клеток (SGR/OSC-проход, табы до 8-колоночных
стопов, широкие символы, `pending_wrap`), из которого `wrap_styled`
собирает строки, а `emit_transcript` — курсорные/скролл-последовательности.
`wrap_line` удаляется: `TranscriptView` получает уже очищенные строки
(`sanitize_line`), поэтому вызывает `wrap_styled`. Поведение (включая
перенос таба по границе, L4) фиксируется существующими тестами
`transcript_output_wraps_and_never_leaves_the_region`,
`transcript_view_wraps_long_and_empty_lines`,
`a_tab_that_wraps_does_not_add_a_second_tab_stop`,
`transcript_view_wraps_scrolls_and_searches`; при необходимости —
точечный тест на совпадение вывода.

L9 — `clamp_transcript_to_region(&mut self, layout: &FrameLayout)` в
`tui/panel.rs`, вместо трёх копий в `render_panel`, `write_transcript`,
`restore_panel`.

### P3-18b — `src/tools.rs` → `src/tools/`

Статус: сделано (2026-12-18), ревью APPROVE
(`.omo/evidence/p3-18b-code-review.md`), findings нет.

Корень `src/tools.rs`: `ToolOutcome`, `ToolContext`, `execute`,
`execute_inner`, `arg_str`/`arg_bool`/`arg_u64`, `mod`/`pub use` всех
нынешних публичных имён (`ToolOutcome`, `TodoStatus`, `TodoItem`,
`BackgroundTasks`, `BgEvent`, `PersistentShell`, `ToolContext`, `execute`,
`resolve`, `glob_match`, `tail_chars`, `render_todos`, `specs`, а также
`pub(crate)` `kill_tree` и `decode_output`, которыми пользуется `lib.rs`).

Подмодули:

- `src/tools/fs.rs` — `tool_read`, `tool_write`, `tool_edit`,
  `display_relative`, `tool_glob`, `walk_files`, `glob_match`,
  `match_segments`, `match_segment`, `tool_grep`, `resolve`.
- `src/tools/process.rs` — `BackgroundTasks`, `BgTask`, `BgEvent`,
  `exit_label`, `task_text`, `encode_command`, `clean_output`,
  `strip_prompt_tokens`, `decode_codepage`, `decode_output`, `kill_tree`,
  `spawn_reader`, `shell_command`, `SHELL_*`, `ShellProcess`,
  `PersistentShell`, `spawn_shell_reader`, `child_pids`, `kill_tree_pid`,
  `find_marker`, `tool_shell`, `tool_shell_input`, `tool_shell_signal`,
  `tail_chars`, `tool_bash_output`, `tool_bash_kill`.
- `src/tools/todo.rs` — `TodoStatus`, `TodoItem`, `TodoItemRaw`,
  `From<TodoItemRaw>`, `parse_todo_status`, `parse_todo_item`, `tool_todo`,
  `render_todos`, `render_todo_line`.
- `src/tools/misc.rs` — `tool_skill`, `tool_memory`, `tool_task_output`,
  `tool_task_send`, `tool_task_cancel`, `cancel_check`, `tool_webfetch`.
- `src/tools/specs.rs` — `specs()`.
- `src/tools/tests.rs` — текущий `mod tests` (929 строк) как есть, с
  правкой импортов/видимости (тесты трогают только приватные
  `decode_codepage`, `strip_prompt_tokens` и `PersistentShell.inner` —
  делаем их `pub(super)`/доступ через тот же модуль).

### P3-18c — `src/lib.rs` → `src/agent.rs` + `src/agent/`

Статус: сделано (2026-12-18), ревью самостоятельно (пользователь попросил не
запускать ревьюера), findings нет — `.omo/evidence/p3-18c-self-review.md`;
отчёт `omo-native-code-reviewer` — APPROVE/WATCH без findings
(`.omo/evidence/p3-18c-code-review.md`). Фактические границы: тесты в 8
файлах по темам (`chat.rs` и `prompt.rs` добавлены к 6 из плана),
`PendingTask`/`TaskPlan` — в `task.rs`.

Корень `src/lib.rs`: объявления `pub mod`, `pub use` всех нынешних
корневых публичных имён (`Agent`, `Options`, `debug_log`, `resolve_root`,
`todo_badge`, `is_read_only`, `quote_selection`, `format_panes`,
`format_context`, `should_notify`, `normalize_whitespace`,
`find_ci_matches`, `truncate_chars`, `display_sessions`, `welcome`,
`input_action_name`) — так внешние пути `agent::Agent` и т. п. не меняются.

- `src/agent.rs` — корень модуля `crate::agent` (`mod turn; mod chat; ...`,
  `#[cfg(test)] mod tests;`), `Agent` (структура и поля), `Options`,
  `PendingTask`, `TaskPlan`, `debug_log`, `root_with_cwd`, `resolve_root`,
  `Agent::new`, `reload_if_changed`, `switch_provider`,
  `persist_default_selection`, `switch_model`, `model_choices`,
  `build_status`, `build_status_right`, `update_status`, `attach_context`,
  `process_bridge_events`, `shutdown`.
- `src/agent/turn.rs` — `TurnOutcome`, `run_turn`, `notify_turn_finished`,
  `run_turn_inner`, `stream_step`, `stream_step_inner`, `run_calls`,
  `choose`, `choose_highlighted`, `authorize`, `execute_call`, `ask_user`,
  `drain_background_events`, `render_outcome`, `turn_notification`,
  `should_notify`, `estimate_stream_output`, `estimate_message`,
  `summarize_messages`, `NOTIFY_*`.
- `src/agent/compact.rs` — `is_context_overflow`, `SummaryOutcome`,
  `Compaction`, `context_window`, `compact_provider`, `compact_now`,
  `maybe_compact`, `compact`, `apply_compaction`, `summarize_with_model`.
- `src/agent/chat.rs` — сессии (`new_session`, `load_session`,
  `fork_session`, `resume_session`, `delete_session`, `refresh_sessions`),
  `handle_slash`, команды tking-панелей (`open_in_tking`,
  `list_tking_panes`, `focus_tking_pane`, `type_in_tking_pane`), пикеры
  (`session_picker_items`, `session_option`, `display_sessions`,
  `PLAN_OPTIONS`, `PlanChoice`, `apply_plan_choice`), а также
  `normalize_whitespace`, `find_ci_matches`, `truncate_chars`,
  `format_panes`, `format_context`, `quote_selection`, `welcome`,
  `todo_badge`, `input_action_name`.
- `src/agent/hooks.rs` — `HOOK_OUTPUT_LIMIT`, `HOOK_FEED_LINE_LIMIT`,
  `HookRun`, `hook_payload`, `run_hook`, `hook_preview`, `hook_detail`,
  `run_pre_tool_hooks`, `run_post_tool_hooks`.
- `src/agent/task.rs` — `TaskArgs`, `task_args`, `task_provider`,
  `task_plan`, `task_plan_in`.
- `src/agent/prompt.rs` — `system_prompt`, `is_read_only` (если не
  оставлен в корне).
- `src/agent/tests.rs` + `src/agent/tests/` — текущий `mod tests`
  (3585 строк) переезжает в дочерний модуль `agent::tests`: оттуда видны
  приватные поля `Agent` (`config_path`, `config_stamp`, `session_allow`),
  а приватные хелперы подмодулей `agent::turn`/`chat`/`compact`/`task`/
  `hooks`/`prompt` помечаются `pub(super)`. Тесты разносятся по тематическим
  файлам (`sessions.rs`, `turn.rs`, `compact.rs`, `tasks.rs`, `hooks.rs`,
  `config.rs`) с общими хелперами (`test_agent`, `ScriptedProvider` и др.)
  в корне `tests.rs`; тесты переносятся как есть.

Точные границы переносов уточняются компилятором при реализации;
критерий — ни один файл не остаётся с сотнями строк одной ответственности.

## Контракты

- Поведение не меняется: вывод TUI, escape-последовательности панели,
  CLI-флаги, конфиг, формат сессий, мост и инструменты — прежние.
- Публичные пути `agent::*`, `agent::tui::*`, `agent::tools::*`
  сохраняются через `pub use`.
- Существующие 297 lib + 2 bin тестов остаются и проходят; допускаются
  только правки импортов/видимости. Новые тесты — только на L8/L9, если
  существующих не хватает.
- Версия и релиз: поведение не меняется, поэтому бамп версии/тег не
  требуется; при желании обновить ассет — отдельный шаг `REL-0.9.1`.

## Риски и альтернативы

- Приватность между подмодулями: поля `Tui`/`Agent` видны в дочерних
  модулях, но приватные хелперы соседей — нет; расширяем видимость до
  `pub(super)` точечно, без `pub(crate)` без нужды.
- L8 — единственное не-перемещение; риск регрессии переноса/табов/широких
  символов закрывается существующими тестами и живым ConPTY QA.
- Альтернатива «оставить как есть» отклонена: долг блокирует следующую
  крупную фичу (ревью T2/T3 прямо откладывают его на P3-18).
- Альтернатива «сделать всё одним коммитом» отклонена: правило
  `AGENTS.md` — один атомарный пункт на сессию.

## Проверка

- Каждый пункт: `cargo fmt --all --check`,
  `cargo clippy --all-targets -- -D warnings`, `cargo test`
  (ожидание: 297 lib + 2 bin, 0 failed).
- `P3-18a` дополнительно: живой ConPTY QA через `Session` tking (ввод,
  `/help`, resize, pager, chooser) — панель и перенос не изменились.
- Перед коммитом — ревью `omo-native-code-reviewer`; после пуша — CI
  (GNU+MinGW) зелёный.
- Документация: отметить пункт в этом плане, обновить `docs/state.md`
  (< 10 КБ) и `docs/history.md` в `tking`, закоммитить и запушить оба
  репозитория.
## Вне рамок

- Поведенческие фиксы L10–L12 из ревью pinned-input.
- Новые фичи и новый бэклог-план; изменения `tking` кроме docs.

## Закрытый долг после плана

- T2 M1 (тип для параметров `subagent::run`/`spawn_background`) —
  сделано (2026-12-18, `tking-agent`, не выпущен): `subagent::SubagentRequest`
  (поля `prompt`, `provider`, `config`, `root`, `max_steps`, `preloaded`)
  принимают `subagent::run(request)` и
  `subagent::spawn_background(request, worktree)`; вызовы в
  `agent/turn.rs` и тестах переведены на именованные поля. `cargo fmt
  --all --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`
  (294 lib + 2 bin passed; 5 `tui::tests` падают и на базовом коммите —
  env ANSI, не связаны).
