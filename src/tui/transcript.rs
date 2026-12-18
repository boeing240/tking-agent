use std::io::{Write, stdout};
use std::time::Duration;

use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::event::{self, Event, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{EnterAlternateScreen, LeaveAlternateScreen};

use super::Tui;
use super::keys::{PagerOutcome, apply_pager_key};
use super::text::{
    CellLayout, LayoutOp, sanitize_line, sanitize_styled, truncate_cells, wrap_styled,
};
use super::theme::{Rgb, paint, paint_highlighted};

/// Scroll and search state over the printed transcript, wrapped to the
/// terminal width.
pub(super) struct TranscriptView {
    pub(super) rows: Vec<String>,
    pub(super) offset: usize,
    pub(super) viewport: usize,
    pub(super) query: String,
    pub(super) searching: bool,
    pub(super) matches: Vec<usize>,
    pub(super) active: Option<usize>,
}

impl TranscriptView {
    pub(super) fn new(lines: &[String], width: usize, viewport: usize) -> TranscriptView {
        let mut rows = Vec::new();
        for line in lines {
            rows.extend(wrap_styled(line, width));
        }
        TranscriptView {
            rows,
            offset: 0,
            viewport: viewport.max(1),
            query: String::new(),
            searching: false,
            matches: Vec::new(),
            active: None,
        }
    }

    pub(super) fn max_offset(&self) -> usize {
        self.rows.len().saturating_sub(self.viewport)
    }

    fn clamp(&mut self) {
        self.offset = self.offset.min(self.max_offset());
    }

    pub(super) fn scroll_up(&mut self, rows: usize) {
        self.offset = self.offset.saturating_sub(rows);
    }

    pub(super) fn scroll_down(&mut self, rows: usize) {
        self.offset = (self.offset + rows).min(self.max_offset());
    }

    pub(super) fn jump_to(&mut self, row: usize) {
        self.offset = row.saturating_sub(self.viewport / 2);
        self.clamp();
    }

    fn collect_matches(&mut self) {
        self.matches.clear();
        self.active = None;
        let needle = self.query.trim();
        if needle.is_empty() {
            return;
        }
        for (row, text) in self.rows.iter().enumerate() {
            if !crate::find_ci_matches(text, needle).is_empty() {
                self.matches.push(row);
            }
        }
    }

    pub(super) fn refresh_matches(&mut self) {
        self.collect_matches();
        if self.matches.is_empty() {
            return;
        }
        let index = self
            .matches
            .iter()
            .position(|&row| row >= self.offset)
            .unwrap_or(0);
        self.active = Some(index);
        self.jump_to(self.matches[index]);
    }

    fn rebuild(&mut self, lines: &[String], width: usize, viewport: usize) {
        let offset = self.offset;
        let query = std::mem::take(&mut self.query);
        let searching = self.searching;
        *self = TranscriptView::new(lines, width, viewport);
        self.query = query;
        self.searching = searching;
        self.offset = offset.min(self.max_offset());
        self.refresh_matches();
    }

    pub(super) fn step_match(&mut self, delta: isize) {
        if self.matches.is_empty() {
            return;
        }
        let len = self.matches.len() as isize;
        let current = self.active.map(|index| index as isize).unwrap_or(0);
        let next = (current + delta).rem_euclid(len) as usize;
        self.active = Some(next);
        self.jump_to(self.matches[next]);
    }

    pub(super) fn active_row(&self) -> Option<usize> {
        self.active
            .and_then(|index| self.matches.get(index))
            .copied()
    }
}

impl Tui {
    /// Writes transcript text inside the scroll region, wrapping at `width`
    /// and scrolling the region at its bottom row. Styles pass through.
    pub(super) fn emit_transcript(&mut self, text: &str, width: usize, top: usize) -> String {
        if text.is_empty() {
            return String::new();
        }
        let width = width.max(1);
        let top = top.max(1);
        let (mut row, col) = self.transcript_pos;
        let col = if row >= top {
            row = top - 1;
            self.pending_wrap = false;
            self.transcript_rows = row;
            0
        } else {
            col
        };
        let mut out = String::new();
        let mut placed = false;
        let mut layout = CellLayout::new(text, width, col, self.pending_wrap);
        while let Some(op) = layout.next_op() {
            match op {
                LayoutOp::Escape(seq) => {
                    if !placed {
                        out.push_str(&format!("\x1b[{};{}H", row + 1, col + 1));
                        placed = true;
                    }
                    out.push_str(&seq);
                }
                LayoutOp::Cell(ch) => {
                    if !placed {
                        out.push_str(&format!("\x1b[{};{}H", row + 1, col + 1));
                        placed = true;
                    }
                    out.push(ch);
                }
                LayoutOp::Newline | LayoutOp::Wrap => {
                    if !placed {
                        out.push_str(&format!("\x1b[{};{}H", row + 1, col + 1));
                        placed = true;
                    }
                    out.push_str("\r\n\x1b[K");
                    if row + 1 >= top {
                        row = top - 1;
                    } else {
                        row += 1;
                    }
                }
            }
        }
        let col = layout.col();
        let pending = layout.pending();
        self.transcript_pos = (row, col);
        self.pending_wrap = pending;
        let used = if pending || col > 0 { row + 1 } else { row };
        self.transcript_rows = self.transcript_rows.max(used).min(top);
        out
    }

    pub(super) fn write_transcript(&mut self, styled: &str) {
        if !self.raw {
            self.write_out(&styled.replace('\n', "\r\n"));
            return;
        }
        let (width, height) = self.terminal_size();
        if self
            .drawn
            .as_ref()
            .is_some_and(|panel| panel.width != width || panel.height != height)
        {
            // The terminal resized before the resize event was handled: move
            // the region first so this text lands inside it, and leave the
            // stale panel geometry so the next draw repaints everything.
            let layout = self.frame_layout(width, height);
            let sequence = self.install_region(width, height);
            self.clamp_transcript_to_region(&layout);
            if !sequence.is_empty() {
                self.write_out(&sequence);
            }
        }
        let (width, height) = self.terminal_size();
        let top = if self.region_top > 0 {
            self.region_top
        } else {
            height
        };
        let sequence = self.emit_transcript(styled, width, top);
        if !sequence.is_empty() {
            self.write_out(&sequence);
        }
    }

    /// The last `max_rows` wrapped rows of the stored transcript, oldest
    /// first, styled for `width`.
    pub(super) fn transcript_tail(&self, width: usize, max_rows: usize) -> Vec<String> {
        if max_rows == 0 {
            return Vec::new();
        }
        let mut rows: Vec<String> = Vec::new();
        for line in self.transcript_styled.iter().rev() {
            let mut wrapped = wrap_styled(line, width);
            wrapped.reverse();
            for row in wrapped {
                rows.push(row);
                if rows.len() >= max_rows {
                    break;
                }
            }
            if rows.len() >= max_rows {
                break;
            }
        }
        rows.reverse();
        rows
    }

    fn record_styled(&mut self, plain: &str, styled: &str) {
        let styled_lines: Vec<&str> = styled.split('\n').collect();
        for (index, line) in plain.split('\n').enumerate() {
            self.transcript.push(sanitize_line(line));
            let styled_line = styled_lines.get(index).copied().unwrap_or(line);
            self.transcript_styled.push(sanitize_styled(styled_line));
        }
    }

    pub(super) fn record_text(&mut self, text: &str) {
        self.record_styled(text, text);
    }

    fn record_stream(&mut self, rendered: &str) {
        if rendered.is_empty() {
            return;
        }
        let text = rendered.strip_suffix('\n').unwrap_or(rendered);
        self.record_styled(text, text);
    }

    pub fn print_line(&mut self, text: &str) {
        self.record_text(text);
        self.write_transcript(&format!("{text}\n"));
    }

    pub fn print_styled(&mut self, text: &str, color: Option<Rgb>) {
        let styled = text
            .split('\n')
            .map(|line| paint(line, color))
            .collect::<Vec<_>>()
            .join("\n");
        self.record_styled(text, &styled);
        self.write_transcript(&format!("{styled}\n"));
    }

    pub fn stream_chunk(&mut self, text: &str) {
        let rendered = self.markdown.feed(text, &self.theme);
        self.record_stream(&rendered);
        if !rendered.is_empty() {
            self.write_transcript(&rendered);
        }
    }

    pub fn end_stream(&mut self) {
        let flushed = self.markdown.flush(&self.theme);
        self.record_stream(&flushed);
        if !flushed.is_empty() {
            self.write_transcript(&flushed);
        }
        if self.turn_active && (self.transcript_pos.1 != 0 || self.pending_wrap) {
            self.write_transcript("\n");
        }
    }

    pub(super) fn transcript_lines(
        &self,
        view: &TranscriptView,
        width: usize,
        height: usize,
    ) -> Vec<String> {
        let total = view.rows.len();
        let start = view.offset.min(total);
        let end = (start + view.viewport).min(total);
        let position = if total == 0 {
            "empty".to_owned()
        } else {
            format!("{}-{} of {total}", start + 1, end)
        };
        let needle = view.query.trim();
        let chrome = height >= 3;
        let mut lines = Vec::new();
        if chrome {
            let header = if needle.is_empty() {
                format!("transcript · {position}")
            } else {
                format!(
                    "transcript · {position} · /{needle} ({} matches)",
                    view.matches.len()
                )
            };
            let (header, _) = truncate_cells(&header, width);
            lines.push(paint(&header, self.theme.accent));
        }
        let active = view.active_row();
        for (row, text) in view.rows.iter().enumerate().take(end).skip(start) {
            let matches = if needle.is_empty() {
                Vec::new()
            } else {
                crate::find_ci_matches(text, needle)
            };
            let base = if active == Some(row) {
                self.theme.dim
            } else {
                None
            };
            let (clipped, _) = truncate_cells(text, width);
            lines.push(paint_highlighted(
                &clipped,
                base,
                self.theme.accent,
                &matches,
            ));
        }
        for _ in end..(start + view.viewport) {
            lines.push(String::new());
        }
        if chrome {
            let footer = if view.searching {
                let count = if needle.is_empty() {
                    String::new()
                } else {
                    format!("  {} matches", view.matches.len())
                };
                format!("search: {}▏{count}", view.query)
            } else if needle.is_empty() {
                "↑/↓ PgUp/PgDn scroll · / or Ctrl+F search · Esc close".to_owned()
            } else {
                format!(
                    "/{needle} · {} matches · n/N next/prev · / new search · Esc close",
                    view.matches.len()
                )
            };
            let (footer, _) = truncate_cells(&footer, width);
            lines.push(paint(&footer, self.theme.dim));
        }
        lines.truncate(height.max(1));
        lines
    }

    fn draw_transcript(&self, view: &TranscriptView, width: usize, height: usize) {
        let lines = self.transcript_lines(view, width, height);
        let mut buffer = Vec::new();
        let _ = execute!(buffer, MoveTo(0, 0));
        let mut out = String::from_utf8_lossy(&buffer).into_owned();
        for (index, line) in lines.iter().enumerate() {
            out.push_str("\r\x1b[K");
            out.push_str(line);
            if index + 1 < lines.len() {
                out.push_str("\r\n");
            }
        }
        self.write_out(&out);
    }

    /// Opens the scrollback pager over the printed transcript on the alternate
    /// screen. PageUp opens it scrolled up one page; Ctrl+F opens the search
    /// prompt. Esc returns to the prompt.
    pub fn browse_transcript(&mut self, start_search: bool, scroll_up: bool) {
        let (width, height) = self.terminal_size();
        let mut width = width.max(1);
        let mut height = height.max(1);
        let mut view =
            TranscriptView::new(&self.transcript, width, height.saturating_sub(2).max(1));
        view.offset = view.max_offset();
        if scroll_up {
            view.scroll_up(view.viewport);
        }
        view.searching = start_search;
        let mut screen = stdout();
        let _ = execute!(screen, EnterAlternateScreen, Hide);
        self.draw_transcript(&view, width, height);
        loop {
            let key = loop {
                if event::poll(Duration::from_millis(50)).unwrap_or(false) {
                    match event::read() {
                        Ok(Event::Key(key)) if key.kind != KeyEventKind::Release => break key,
                        Ok(Event::Resize(cols, rows)) => {
                            width = (cols as usize).max(1);
                            height = (rows as usize).max(1);
                            view.rebuild(&self.transcript, width, height.saturating_sub(2).max(1));
                            self.draw_transcript(&view, width, height);
                        }
                        _ => {}
                    }
                }
            };
            if apply_pager_key(&key, &mut view) == PagerOutcome::Close {
                break;
            }
            self.draw_transcript(&view, width, height);
        }
        let mut screen = stdout();
        let _ = execute!(screen, Show, LeaveAlternateScreen);
        let _ = screen.flush();
        self.restore_panel();
    }

    /// Restores the scroll region and the panel after the alternate screen
    /// (the pager) handed the terminal back.
    pub(super) fn restore_panel(&mut self) {
        let (width, height) = self.terminal_size();
        if self
            .drawn
            .as_ref()
            .is_some_and(|panel| panel.width != width || panel.height != height)
        {
            // A resize happened while the pager owned the screen: clear the
            // stale region rows and repaint the transcript at the new width.
            self.region_top = 0;
            self.drawn = None;
            let sequence = self.resize_sequence();
            if !sequence.is_empty() {
                self.write_out(&sequence);
            }
            return;
        }
        let layout = self.frame_layout(width, height);
        // The pager leaves the transcript cursor alone when the panel fills
        // the terminal, matching the pre-split behavior.
        if layout.top > 0 {
            self.clamp_transcript_to_region(&layout);
        }
        self.region_top = 0;
        self.drawn = None;
        let sequence = self.render_panel(width, height);
        if !sequence.is_empty() {
            self.write_out(&sequence);
        }
    }
}
