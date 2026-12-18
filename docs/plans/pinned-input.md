# Pinned input and model line, no flicker on typing

Date: 2026-12-18. Status: agreed with the user, not started.

## Goal

Remove the flicker while typing (and while streaming) in the agent TUI and pin
the message input to the bottom of the window, with the agent version, model
and tokens line right under the input, like omo and opencode.

## Current state

- The TUI is inline: after the last output it draws a live region
  `[completion overlay][status row][prompt+input]`. On every key:
  `clear_live()` (MoveUp + `Clear(FromCursorDown)` + flush), then
  `draw_frame()` (second flush). Two frames per key with a full clear — that
  is the flicker. During streaming every chunk does `clear_footer` + text +
  `draw_footer` — three flushes.
- The status row (`agent 0.7.3 · provider/model · exec` + `tokens · $ · pane ·
  cwd · …`) sits **above** the input and scrolls away with the transcript;
  when the transcript is shorter than the screen the input is not at the
  bottom. `Event::Resize` is not handled in `main.rs`.
- The tking terminal (libghostty-vt) already supports the alternate screen
  (used by the U1 pager), scroll regions (DECSTBM) and synchronized output
  (mode 2026).

## Steps

1. `src/tui.rs` — pinned bottom panel geometry. Layout by (width, height):
   bottom block = `overlay_rows` (completion) + input rows (wrapped and
   multiline, grows up to ~min(8, h/2)) + 1 status row; transcript area is
   rows `1..h-B` via `ESC[1;{top}r`. Set the region in `enter()`, reset
   `ESC[r` and clear the panel in `leave()`, re-set it when the block height
   changes. Transcript output goes only inside the region (explicit
   transcript cursor; `print_line`/`print_styled` pre-wrap with `wrap_line`),
   so output scrolls inside the region into scrollback while the panel stays
   put.
2. `src/tui.rs` — one frame per update. `draw_live` builds the whole bottom
   block in one buffer: `ESC[?2026h` + absolute positioning per row
   (`ESC[{row};1H` + content + `ESC[K`) + cursor into the input position +
   `ESC[?2026l`, one `write_out`. No `Clear(FromCursorDown)`. Keep the last
   drawn frame and skip unchanged rows — typing repaints only the input row,
   the model row is untouched. Tick/status refresh does not flicker either.
3. `src/tui.rs` — block order: completion overlay on top, then the input
   (`> ` + text), **below it** the model/status row: left `agent <version> ·
   <provider>/<model> · exec|PLAN`, right `tokens in/out · $cost · pane ·
   cwd · todo · bg/agents` (same content as `build_status` /
   `build_status_right`, narrow-width compression and `bg/agents` priority
   kept). During a turn the input row is replaced by one phase row
   `⠋ thinking… 0:03 · Esc to cancel`; the model row stays. Streaming writes
   only to the transcript region — the footer is not redrawn per chunk (one
   flush per chunk).
4. `src/tui.rs` — modals and pager: chooser/picker/`confirm`/`ask_text`
   temporarily expand the bottom block to their rows (recomputing the region)
   and restore the panel on close; `browse_transcript` (alt screen) restores
   the region and redraws the panel on exit.
5. `src/main.rs` — handle `Event::Resize`: `tui.resize()` (recompute the
   region, transcript cursor to the bottom of the new region, redraw the
   panel). Drop redundant `draw_live` calls where nothing changed (the frame
   diff skips the write anyway).
6. `src/tui.rs` tests — update tests tied to the old live-region escape
   sequences (`the_live_region_stays_on_the_status_row_while_typing`,
   `live_layout_tracks_wrapped_and_multiline_input`,
   `overlay_rows_extend_the_live_region_above_the_status`,
   `clear_erases_the_overlay_rows_that_were_actually_drawn`, `footer_*`,
   `placeholder_is_drawn_only_for_empty_input`). Add tests: the input frame
   has no `\x1b[J`; the model row is the bottom screen row with the input
   above it; region `ESC[1;{h-B}r`; output never leaves the region; resize
   recomputes; an unchanged frame is not written; the panel is restored after
   a modal and the pager.
7. Docs and release: README (pinned input and model row), `docs/state.md` /
   `docs/history.md`; release as a feature → minor 0.8.0 (`Cargo.toml`,
   `Cargo.lock`, `manifest.json`, `chore: release 0.8.0`, tag `v0.8.0`,
   catalog in `tking`).

## Contracts

CLI, config and bridge events/notifications do not change. `Tui` public
methods stay; `resize()` is added. The visual contract changes on purpose:
the status row moves under the input and is pinned to the bottom.

## Risks and alternatives

- Scroll regions go through ConPTY → libghostty-vt; libghostty-vt supports
  DECSTBM, but live QA in tking is required (typing, streaming, pane resize,
  pager, choosers).
- Synchronized output 2026 is best-effort: if ConPTY drops it, the flicker
  is still gone thanks to a single flush and no `Clear`.
- Alternative — full-screen alt-screen TUI like opencode — rejected: loses
  native scrollback, needs a styled transcript buffer and re-wrapping, and
  rewrites every output path.

## Verification

`cargo fmt --check`, `cargo clippy --all-targets`, `cargo test`; manual QA in
a tking pane: typing without flicker, input at the bottom even with an empty
transcript, model row under it, long answer streams without flicker and
scrolls, PageUp/Ctrl+F and return, Esc during a turn, pane resize.

## Out of scope

Mouse/scrollbar, new status fields, full alt-screen mode, tking terminal
changes.
