# State

> Current position; evidence `docs/history.md`. Keep under 10 KB.
> Last updated: 2026-12-27 (стандартизация документации)

## Goal

AI-агент для tking: `agent.exe` — расширение из каталога tking, TUI и
agent-mode в панели. Последний релиз 0.11.1 (2026-12-19); каталог
`tking/extensions/index.json` указывает на 0.11.1 (api 2, `min_tking` 0.14.0).

## Now

- Все планы закрыты — [индекс](plans/README.md): 0.2–0.7 (`agent-next`),
  0.7.3–0.9 (`agent-0.8`), `pinned-input`, `module-split`, `agent-mode`
  (0.10.0–0.11.1).
- Открытого плана нет; следующий шаг — новый план в `docs/plans/` из
  отложенного бэклога ([ROADMAP](ROADMAP.md)).
- Для tking 0.14.4, фикс 2/3 (2026-12-27): `BridgeFrontend::apply` пишет
  `cols/rows` из `Input::Resize` до очереди — `size()` и `Tui::resize()`
  видят новый размер панели. Релиз 0.11.2 ещё не выпущен.
- Связанные доки tking: `tking/docs/state.md`, протокол agent-mode —
  `tking/docs/plans/agent-mode.md`.

## Pitfalls

- Windows: `Event::Paste` не приходит; `tui::key_input` делит серии клавиш
  на вставки (пауза 25 мс), `collect_paste` склеивает 120 мс, chooser
  игнорирует вставленный Enter 120 мс; bracketed paste через ConPTY
  недоступен.
- Config: PowerShell 5.1 `Set-Content -Encoding UTF8` пишет BOM;
  `config::strip_bom` снимает его до `serde_json` (0.7.1).
- Hooks: `cmd` в CP437 превращает кириллицу в `????`; вывод хука эмитит
  байты CP866 через PowerShell `OpenStandardOutput().Write` (`f2ef38a`).
- `WinHttpReadData` блокирует до заполнения буфера: 512 байт → ~0.3 s
  батчи; SSE-декод — UTF-8 по строкам.
- Agent-mode: `agent.frame`/`agent.input`/`agent.exit`; ввод только при
  `Running` (после hello); ключ `{key, mods, text, action, unshifted}`; см.
  `tking/docs/plans/agent-mode.md`. `BridgeFrontend` обновляет `cols/rows`
  в `apply()` при `Input::Resize`, иначе `size()` остаётся старым (80×24).
- Субагенты: `isolate` — worktree `%LOCALAPPDATA%\tking-agent\worktrees\<id>`
  на ветке `tking-agent/<id>`; `merge` только при чистом main и том же
  `HEAD`; лимит шагов даёт `partial_report`; review-категории по умолчанию
  32 шага.
- crossterm шлёт Press+Release: `KeyEventKind::Release` игнорируется;
  `tui::ctrl_letter` мапит ЙЦУКЕН в QWERTY.
