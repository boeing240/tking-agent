use std::io::{Write, stdout};
use std::time::Instant;

use crossterm::cursor::Hide;
use crossterm::event::{DisableBracketedPaste, EnableBracketedPaste};
use crossterm::execute;
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};

use crate::config;
use crate::render::{MarkdownLite, spinner_frame};

use super::Tui;
use super::input::{PANEL_MAX_INPUT_ROWS, PLACEHOLDER, load_history};
use super::text::{char_width, format_clock, truncate_cells, wrap_styled};
use super::theme::{Theme, paint};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Phase {
    pub label: String,
    pub started: Instant,
}

/// The bottom block of one frame: rows top to bottom, where the cursor sits
/// inside it, and the last row of the transcript scroll region above it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FrameLayout {
    /// Last row of the transcript scroll region (0 means no region).
    pub(super) top: usize,
    /// Bottom block rows, top to bottom.
    pub(super) rows: Vec<String>,
    /// Hardware cursor as (row index inside the block, 0-based column).
    pub(super) cursor: Option<(usize, usize)>,
    /// True when the cursor is hidden (a turn or a modal without text input).
    pub(super) hidden: bool,
}

/// The bottom block that is currently on screen, for row-level diffing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DrawnPanel {
    pub(super) width: usize,
    pub(super) height: usize,
    pub(super) top: usize,
    pub(super) rows: Vec<String>,
    pub(super) cursor: Option<(usize, usize)>,
    pub(super) hidden: bool,
}

impl Tui {
    pub fn new() -> Tui {
        Tui {
            theme: Theme::from_env(),
            prompt: "> ".to_owned(),
            status: String::new(),
            status_right: Vec::new(),
            status_plan: false,
            phase: None,
            input: String::new(),
            input_hint: None,
            cursor: 0,
            providers: Vec::new(),
            profiles: Vec::new(),
            sessions: Vec::new(),
            custom_commands: Vec::new(),
            history: Vec::new(),
            history_path: config::home().join("history"),
            history_index: None,
            stashed: String::new(),
            drawn: None,
            region_top: 0,
            transcript_pos: (0, 0),
            transcript_rows: 0,
            pending_wrap: false,
            modal_lines: None,
            modal_cursor: None,
            #[cfg(test)]
            size: None,
            raw: false,
            turn_active: false,
            tick_count: 0,
            markdown: MarkdownLite::new(),
            completion: None,
            completion_dismissed: None,
            transcript: Vec::new(),
            transcript_styled: Vec::new(),
            paste_blocks: Vec::new(),
            next_paste_id: 1,
        }
    }

    pub fn enter(&mut self) -> Result<(), String> {
        enable_raw_mode().map_err(|err| err.to_string())?;
        let mut out = stdout();
        let _ = execute!(out, EnableBracketedPaste, Hide);
        self.raw = true;
        self.history = load_history(&self.history_path);
        let (width, height) = self.terminal_size();
        self.transcript_pos = (0, 0);
        self.transcript_rows = 0;
        self.pending_wrap = false;
        let sequence = self.install_region(width, height);
        let _ = out.write_all(b"\x1b[2J\x1b[H");
        if !sequence.is_empty() {
            let _ = out.write_all(sequence.as_bytes());
        }
        let _ = out.flush();
        Ok(())
    }

    pub fn is_interactive(&self) -> bool {
        self.raw
    }

    pub fn leave(&mut self) {
        let sequence = self.leave_sequence();
        let mut out = stdout();
        let _ = out.write_all(sequence.as_bytes());
        let _ = execute!(out, DisableBracketedPaste);
        let _ = disable_raw_mode();
        self.raw = false;
        self.region_top = 0;
    }

    /// Erases the panel, drops the scroll region and puts the cursor back
    /// where the transcript continues so the shell prompt prints below it.
    pub(super) fn leave_sequence(&mut self) -> String {
        let clear = self.clear_frame().unwrap_or_default();
        let (_, height) = self.terminal_size();
        let row = self.transcript_pos.0.min(height.saturating_sub(1)) + 1;
        let column = self.transcript_pos.1 + 1;
        format!("{clear}\x1b[r\x1b[{row};{column}H\x1b[?25h\r\n")
    }

    pub(super) fn write_out(&self, text: &str) {
        let mut out = stdout();
        let _ = out.write_all(text.as_bytes());
        let _ = out.flush();
    }

    pub fn clear_live(&mut self) {
        if let Some(sequence) = self.clear_frame() {
            self.write_out(&sequence);
        }
    }

    /// Erases the panel that was actually drawn last, not one recomputed from
    /// the current state: the completion list may have shrunk or closed since.
    fn clear_frame(&mut self) -> Option<String> {
        let panel = self.drawn.take()?;
        let block_top = panel.height.saturating_sub(panel.rows.len()) + 1;
        Some(format!("\x1b[{block_top};1H\x1b[J\x1b[?25l"))
    }

    pub fn set_phase(&mut self, label: &str) {
        let same = self
            .phase
            .as_ref()
            .map(|phase| phase.label == label)
            .unwrap_or(false);
        if !same {
            self.phase = Some(Phase {
                label: label.to_owned(),
                started: Instant::now(),
            });
            self.refresh_footer();
        }
    }

    pub fn clear_phase(&mut self) {
        if self.phase.take().is_some() {
            self.refresh_footer();
        }
    }

    pub fn tick(&mut self) {
        self.tick_count += 1;
        if self.drawn.is_some() && self.tick_count.is_multiple_of(5) {
            self.refresh_footer();
        }
    }

    /// Starts a turn: the input row is replaced by the phase row until the
    /// turn ends and streamed output goes into the transcript region above
    /// the pinned panel.
    pub fn begin_turn(&mut self) {
        self.turn_active = true;
        self.markdown = MarkdownLite::new();
        self.draw_live();
    }

    /// Ends a turn, finishes a dangling streamed line and puts the input row
    /// back into the panel.
    pub fn end_turn(&mut self) {
        self.turn_active = false;
        if self.transcript_pos.1 != 0 || self.pending_wrap {
            self.write_transcript("\n");
        }
        self.draw_live();
    }

    /// Repaints the panel in place, e.g. after the status text changed. The
    /// row diff skips every unchanged row, so nothing flickers.
    pub fn refresh_footer(&mut self) {
        if self.drawn.is_some() {
            self.draw_live();
        }
    }

    /// The terminal width and height in cells.
    pub(super) fn terminal_size(&self) -> (usize, usize) {
        #[cfg(test)]
        if let Some(size) = self.size {
            return (size.0.max(1), size.1.max(1));
        }
        let (cols, rows) = crossterm::terminal::size().unwrap_or((80, 24));
        ((cols as usize).max(1), (rows as usize).max(1))
    }

    /// Installs the transcript scroll region for `width` x `height` and
    /// clears the rows the panel no longer covers. The transcript cursor is
    /// left alone; callers adjust it for the new region.
    pub(super) fn install_region(&mut self, width: usize, height: usize) -> String {
        let layout = self.frame_layout(width, height);
        let mut out = String::new();
        if self.region_top == layout.top {
            return out;
        }
        if layout.top == 0 {
            out.push_str("\x1b[r");
        } else {
            out.push_str(&format!("\x1b[1;{}r", layout.top));
        }
        if self.region_top > 0 && layout.top > self.region_top {
            for row in (self.region_top + 1)..=layout.top {
                out.push_str(&format!("\x1b[{row};1H\x1b[2K"));
            }
        }
        self.region_top = layout.top;
        self.transcript_rows = self.transcript_rows.min(layout.top);
        out
    }

    /// The model/status row: left `agent <version> · <provider>/<model> ·
    /// exec|PLAN`, right `tokens · $ · pane · cwd · todo · bg/agents`.
    fn model_row(&self, width: usize) -> String {
        self.status_line_with_width(width).0
    }

    /// The row that replaces the input while a turn or a phase is active.
    fn phase_row(&self, width: usize) -> String {
        let width = width.max(1);
        let (label, elapsed) = match &self.phase {
            Some(phase) => (phase.label.as_str(), format_clock(phase.started.elapsed())),
            None => ("thinking", "0:00".to_owned()),
        };
        let head = format!("{} {}… {elapsed}", spinner_frame(self.tick_count), label);
        let tail = " · Esc to cancel";
        let head_width: usize = head.chars().map(char_width).sum();
        let tail_width: usize = tail.chars().map(char_width).sum();
        if head_width + tail_width <= width {
            format!(
                "{}{}",
                paint(&head, self.theme.accent),
                paint(tail, self.theme.dim)
            )
        } else {
            let (clipped, _) = truncate_cells(&format!("{head}{tail}"), width);
            paint(&clipped, self.theme.accent)
        }
    }

    /// Wraps the prompt and the input into at most `cap` rows, keeping the
    /// cursor row visible, and returns the rows plus the cursor inside them.
    fn input_rows(&self, width: usize, cap: usize) -> (Vec<String>, Option<(usize, usize)>) {
        let width = width.max(1);
        let cap = cap.max(1);
        let prompt_chars = self.prompt.chars().count();
        let target = prompt_chars + self.display_cursor();
        let mut rows: Vec<String> = vec![String::new()];
        let mut row = 0usize;
        let mut column = 0usize;
        for ch in self.prompt.chars() {
            let cell = char_width(ch);
            if cell > 0 && column + cell > width && column > 0 {
                rows.push(String::new());
                row += 1;
                column = 0;
            }
            if cell > width {
                rows[row].push(' ');
                column = width;
                continue;
            }
            rows[row].push(ch);
            column += cell;
        }
        for line in rows.iter_mut() {
            *line = paint(line, self.theme.accent);
        }
        let mut cursor: Option<(usize, usize)> = None;
        let mut consumed = prompt_chars;
        if consumed == target {
            cursor = Some((row, column.min(width - 1)));
        }
        if self.input.is_empty() {
            let hint = self.input_hint.as_deref().unwrap_or(PLACEHOLDER);
            let (placeholder, placeholder_width) =
                truncate_cells(hint, width.saturating_sub(column));
            if placeholder_width > 0 {
                rows[row].push_str(&paint(&placeholder, self.theme.dim));
            }
        } else {
            let display = self.display_input();
            for ch in display.chars() {
                if consumed == target {
                    cursor = Some((row, column.min(width - 1)));
                }
                consumed += 1;
                if ch == '\n' {
                    rows.push(String::new());
                    row += 1;
                    column = 0;
                    continue;
                }
                let cell = char_width(ch);
                if cell > 0 && column + cell > width && column > 0 {
                    rows.push(String::new());
                    row += 1;
                    column = 0;
                }
                if cell > width {
                    rows[row].push(' ');
                    column = width;
                    continue;
                }
                rows[row].push(ch);
                column += cell;
            }
        }
        let cursor = cursor.unwrap_or((row, column.min(width - 1)));
        let total = rows.len();
        let start = if total > cap {
            let preferred = cursor.0.saturating_sub(cap - 1);
            preferred.min(total - cap)
        } else {
            0
        };
        let end = (start + cap).min(total);
        let window = rows[start..end].to_vec();
        (window, Some((cursor.0 - start, cursor.1)))
    }

    /// Lays out the bottom block for `width` x `height`: the modal rows or
    /// the completion overlay, then the input (or the phase row), then the
    /// model row; the transcript region ends right above it.
    pub(super) fn frame_layout(&self, width: usize, height: usize) -> FrameLayout {
        let width = width.max(1);
        let height = height.max(1);
        let max_block = if height > 2 { height - 1 } else { height };
        if let Some(lines) = &self.modal_lines {
            let mut rows: Vec<String> = Vec::new();
            for line in lines {
                rows.extend(wrap_styled(line, width));
            }
            let keep = max_block.saturating_sub(1).max(1);
            if rows.len() > keep {
                rows.drain(..rows.len() - keep);
            }
            rows.push(self.model_row(width));
            let mut cursor = match (self.modal_cursor, rows.len().checked_sub(2)) {
                (Some(column), Some(row)) => Some((row, column.min(width - 1))),
                _ => None,
            };
            if rows.len() > max_block {
                let drop = rows.len() - max_block;
                rows.drain(..drop);
                cursor = cursor.and_then(|(row, column)| {
                    if row >= drop {
                        Some((row - drop, column))
                    } else {
                        None
                    }
                });
            }
            let top = if rows.len() < height {
                height - rows.len()
            } else {
                0
            };
            return FrameLayout {
                top,
                rows,
                cursor,
                hidden: cursor.is_none(),
            };
        }
        let overlay_all = self.overlay_lines(width);
        let (input_rows, cursor) = if self.turn_active || self.phase.is_some() {
            (vec![self.phase_row(width)], None)
        } else {
            let cap = PANEL_MAX_INPUT_ROWS
                .min((height / 2).max(1))
                .min(max_block.saturating_sub(1).max(1));
            self.input_rows(width, cap)
        };
        let model = self.model_row(width);
        let keep_overlay = overlay_all
            .len()
            .min(max_block.saturating_sub(input_rows.len() + 1));
        let overlay_start = overlay_all.len() - keep_overlay;
        let mut rows: Vec<String> = Vec::with_capacity(keep_overlay + input_rows.len() + 1);
        rows.extend(overlay_all[overlay_start..].iter().cloned());
        let offset = rows.len();
        rows.extend(input_rows);
        rows.push(model);
        let mut cursor = cursor.map(|(r, c)| (offset + r, c));
        if rows.len() > max_block {
            let drop = rows.len() - max_block;
            rows.drain(..drop);
            cursor = cursor.and_then(|(row, column)| {
                if row >= drop {
                    Some((row - drop, column))
                } else {
                    None
                }
            });
        }
        let top = if rows.len() < height {
            height - rows.len()
        } else {
            0
        };
        FrameLayout {
            top,
            rows,
            cursor,
            hidden: cursor.is_none(),
        }
    }

    pub fn draw_live(&mut self) {
        let (width, height) = self.terminal_size();
        let sequence = self.render_panel(width, height);
        if !sequence.is_empty() {
            self.write_out(&sequence);
        }
    }

    /// Recomputes the region for the current terminal size, repaints the
    /// visible transcript tail from the stored lines and redraws the panel in
    /// full.
    pub fn resize(&mut self) {
        let sequence = self.resize_sequence();
        if !sequence.is_empty() {
            self.write_out(&sequence);
        }
    }

    pub(super) fn resize_sequence(&mut self) -> String {
        let (width, height) = self.terminal_size();
        if self
            .drawn
            .as_ref()
            .is_some_and(|panel| panel.width == width && panel.height == height)
        {
            return String::new();
        }
        let layout = self.frame_layout(width, height);
        let mut out = String::new();
        for row in 1..=layout.top {
            out.push_str(&format!("\x1b[{row};1H\x1b[2K"));
        }
        if layout.top == 0 {
            out.push_str("\x1b[r");
        } else {
            out.push_str(&format!("\x1b[1;{}r", layout.top));
        }
        self.region_top = layout.top;
        self.pending_wrap = false;
        self.drawn = None;
        if layout.top > 0 {
            let rows = self.transcript_tail(width, layout.top - 1);
            for (index, row) in rows.iter().enumerate() {
                out.push_str(&format!("\x1b[{};1H\x1b[2K{row}", index + 1));
            }
            let count = rows.len();
            self.transcript_pos = (count, 0);
            self.transcript_rows = count;
        } else {
            self.transcript_pos = (0, 0);
            self.transcript_rows = 0;
        }
        out.push_str(&self.render_panel(width, height));
        out
    }

    /// Keeps the transcript cursor and row count inside the scroll region
    /// above `layout`, resetting them when the panel leaves no region.
    pub(super) fn clamp_transcript_to_region(&mut self, layout: &FrameLayout) {
        if layout.top > 0 {
            if self.transcript_pos.0 >= layout.top {
                self.transcript_pos = (layout.top - 1, 0);
                self.pending_wrap = false;
                self.transcript_rows = self.transcript_pos.0;
            }
            self.transcript_rows = self.transcript_rows.min(layout.top);
        } else {
            self.transcript_pos = (0, 0);
            self.transcript_rows = 0;
            self.pending_wrap = false;
        }
    }

    /// Paints the bottom block for `width` x `height` as one synchronized
    /// frame, writing only the rows that differ from the last frame. Returns
    /// an empty string when nothing changed.
    pub(super) fn render_panel(&mut self, width: usize, height: usize) -> String {
        if self
            .drawn
            .as_ref()
            .is_some_and(|panel| panel.width != width || panel.height != height)
        {
            return self.resize_sequence();
        }
        let layout = self.frame_layout(width, height);
        let block_top = height.saturating_sub(layout.rows.len()) + 1;
        let prev = self.drawn.take();
        let old_top = self.region_top;
        let mut region_seq = String::new();
        if layout.top != old_top {
            if old_top > 0 && layout.top < old_top {
                let target = layout.top.saturating_sub(1);
                let scroll = self.transcript_pos.0.saturating_sub(target);
                if scroll > 0 {
                    region_seq.push_str(&format!("\x1b[{old_top};1H"));
                    for _ in 0..scroll {
                        region_seq.push_str("\r\n");
                    }
                    self.transcript_pos.0 -= scroll;
                    self.transcript_rows = self.transcript_rows.saturating_sub(scroll);
                    if self.transcript_pos.1 == 0 && !self.pending_wrap {
                        self.transcript_rows = self.transcript_pos.0;
                    }
                }
            }
            region_seq.push_str(&self.install_region(width, height));
            self.clamp_transcript_to_region(&layout);
        }
        let same_geometry = prev.as_ref().is_some_and(|panel| {
            panel.width == width && panel.height == height && panel.top == layout.top
        });
        let mut body = String::new();
        let mut rows_changed = false;
        for (index, row) in layout.rows.iter().enumerate() {
            let previous = if same_geometry {
                prev.as_ref().and_then(|panel| panel.rows.get(index))
            } else {
                None
            };
            if previous != Some(row) {
                body.push_str(&format!("\x1b[{};1H\x1b[2K", block_top + index));
                body.push_str(row);
                rows_changed = true;
            }
        }
        let cursor_seq = if layout.hidden {
            "\x1b[?25l".to_owned()
        } else if let Some((row, column)) = layout.cursor {
            format!("\x1b[{};{}H\x1b[?25h", block_top + row, column + 1)
        } else {
            "\x1b[?25l".to_owned()
        };
        let cursor_changed = prev.as_ref().is_none_or(|panel| {
            panel.cursor != layout.cursor
                || panel.hidden != layout.hidden
                || panel.width != width
                || panel.height != height
                || panel.top != layout.top
        });
        let panel = DrawnPanel {
            width,
            height,
            top: layout.top,
            rows: layout.rows,
            cursor: layout.cursor,
            hidden: layout.hidden,
        };
        if !rows_changed && !cursor_changed && region_seq.is_empty() {
            self.drawn = Some(panel);
            return String::new();
        }
        let mut out = String::from("\x1b[?2026h");
        out.push_str(&region_seq);
        out.push_str(&body);
        if rows_changed || cursor_changed || !region_seq.is_empty() {
            out.push_str(&cursor_seq);
        }
        out.push_str("\x1b[?2026l");
        self.drawn = Some(panel);
        out
    }

    fn styled_status_left(&self, left: &str) -> String {
        if self.status_plan
            && let Some(index) = left.find("PLAN")
        {
            let before = &left[..index];
            let after = &left[index + 4..];
            let mut styled = String::new();
            if !before.is_empty() {
                styled.push_str(&paint(before, self.theme.dim));
            }
            styled.push_str(&paint("PLAN", self.theme.accent));
            if !after.is_empty() {
                styled.push_str(&paint(after, self.theme.dim));
            }
            return styled;
        }
        paint(left, self.theme.dim)
    }

    pub(super) fn status_line_with_width(&self, width: usize) -> (String, usize) {
        self.status_line_with_right(width, &self.status_right)
    }

    fn status_line_with_right(&self, width: usize, right_parts: &[String]) -> (String, usize) {
        let left = self.status.as_str();
        let left_width: usize = left.chars().map(char_width).sum();
        if left_width >= width {
            let (plain, used) = truncate_cells(left, width);
            return (paint(&plain, self.theme.dim), used);
        }
        let left_styled = self.styled_status_left(left);
        if right_parts.is_empty() {
            return (left_styled, left_width);
        }
        let mut chosen: Option<(String, usize)> = None;
        for drop in 0..right_parts.len() {
            let candidate = right_parts[drop..].join(" · ");
            let candidate_width: usize = candidate.chars().map(char_width).sum();
            if left_width + 1 + candidate_width <= width {
                chosen = Some((candidate, candidate_width));
                break;
            }
        }
        match chosen {
            Some((right, right_width)) => {
                let pad = width - left_width - right_width;
                let mut styled = String::new();
                styled.push_str(&left_styled);
                styled.push_str(&" ".repeat(pad));
                styled.push_str(&paint(&right, self.theme.dim));
                (styled, left_width + pad + right_width)
            }
            None => (left_styled, left_width),
        }
    }

    pub(super) fn terminal_width(&self) -> usize {
        self.terminal_size().0
    }

    pub fn status_line(&self) -> String {
        self.status_line_with_width(self.terminal_width()).0
    }
}
