use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::Tui;
use super::input::{COMPLETION_VISIBLE, PICKER_VISIBLE};
use super::keys::{
    ChooseAction, PickerItem, PickerOutcome, PickerState, choose_action, chooser_key_ignored,
    picker_action,
};
use super::text::{char_width, truncate_cells};
use super::theme::{paint, paint_highlighted};
use crate::frontend::Input;

impl Tui {
    pub(super) fn show_modal(&mut self, lines: Vec<String>, cursor: Option<usize>) {
        self.modal_lines = Some(lines);
        self.modal_cursor = cursor;
        self.draw_live();
    }

    pub(super) fn close_modal(&mut self) {
        self.modal_lines = None;
        self.modal_cursor = None;
        self.draw_live();
    }

    /// `[y/N]` prompt: a modal from the bridge, a plain stdin line in a
    /// terminal.
    pub fn confirm(&mut self, prompt: &str) -> bool {
        let Some(answer) = self.prompt_line(&format!("{prompt} [y/N] ")) else {
            return false;
        };
        matches!(answer.trim().chars().next(), Some('y' | 'Y'))
    }

    pub fn ask_text(&mut self, prompt: &str) -> Option<String> {
        let answer = self.prompt_line(&format!("{prompt}: "))?;
        let answer = answer.trim().to_owned();
        if answer.is_empty() {
            None
        } else {
            Some(answer)
        }
    }

    /// Shows `text` as a one-line modal with the cursor after it and reads
    /// a line: from the frontend (stdin) or, when it has no line input (the
    /// bridge), from the pending inputs up to Enter.
    fn prompt_line(&mut self, text: &str) -> Option<String> {
        if !self.raw {
            self.write_out(text);
            return self.frontend.read_line();
        }
        self.modal_line_input(text)
    }

    fn modal_line_input(&mut self, prompt: &str) -> Option<String> {
        use crossterm::event::KeyEventKind;
        let mut line = String::new();
        let mut esc = false;
        let width = self.terminal_width().max(1);
        let (clipped, cells) = truncate_cells(prompt, width);
        self.show_modal(vec![paint(&clipped, self.theme.accent)], Some(cells));
        let result = loop {
            match self.poll_input(Duration::from_millis(50)) {
                Some(Input::Resize(_, _)) => self.resize(),
                Some(Input::Paste(text)) => {
                    line.push_str(&text.replace(['\r', '\n'], " "));
                }
                Some(Input::Key(key)) => {
                    if key.kind == KeyEventKind::Release {
                        continue;
                    }
                    if esc && key.code == KeyCode::Esc {
                        break None;
                    }
                    esc = false;
                    match key.code {
                        KeyCode::Enter => break Some(line),
                        KeyCode::Esc => esc = true,
                        KeyCode::Backspace => {
                            line.pop();
                        }
                        KeyCode::Char(_) if crate::input::ctrl_letter(&key) == Some('c') => {
                            break None;
                        }
                        KeyCode::Char(ch)
                            if !key.modifiers.contains(KeyModifiers::CONTROL)
                                && !key.modifiers.contains(KeyModifiers::ALT) =>
                        {
                            line.push(ch);
                        }
                        KeyCode::Tab => line.push('\t'),
                        _ => {}
                    }
                    let width = self.terminal_width().max(1);
                    let (clipped, cells) = truncate_cells(&format!("{prompt}{line}"), width);
                    self.show_modal(vec![paint(&clipped, self.theme.accent)], Some(cells));
                }
                None => {
                    if self.frontend.is_closed() {
                        break None;
                    }
                }
            }
        };
        self.close_modal();
        result
    }

    pub(super) fn chooser_lines(
        &self,
        title: &str,
        message: &str,
        options: &[String],
        selected: usize,
        width: usize,
        highlights: Option<&[Vec<(usize, usize)>]>,
    ) -> Vec<String> {
        let mut lines = Vec::new();
        let (title, _) = truncate_cells(title, width);
        lines.push(paint(&title, self.theme.accent));
        for line in message.lines() {
            let (clipped, _) = truncate_cells(line, width);
            lines.push(paint(&clipped, self.theme.dim));
        }
        lines.push(String::new());
        for (index, option) in options.iter().enumerate() {
            let marker = if index == selected { "▸ " } else { "  " };
            let prefix = format!("{marker}{}. ", index + 1);
            let prefix_width: usize = prefix.chars().map(char_width).sum();
            let base = if index == selected {
                self.theme.accent
            } else {
                None
            };
            if prefix_width >= width {
                let (clipped, _) = truncate_cells(&prefix, width);
                lines.push(paint(&clipped, base));
                continue;
            }
            let (clipped, _) = truncate_cells(option, width - prefix_width);
            let matches = highlights
                .and_then(|list| list.get(index))
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let styled = paint_highlighted(&clipped, base, self.theme.accent, matches);
            lines.push(format!("{}{styled}", paint(&prefix, base)));
        }
        lines
    }

    pub fn choose(&mut self, title: &str, message: &str, options: &[String]) -> Option<usize> {
        self.choose_highlighted(title, message, options, None)
    }

    pub fn choose_highlighted(
        &mut self,
        title: &str,
        message: &str,
        options: &[String],
        highlights: Option<&[Vec<(usize, usize)>]>,
    ) -> Option<usize> {
        if options.is_empty() {
            return None;
        }
        let width = self.terminal_width().max(1);
        let mut selected = 0usize;
        self.show_modal(
            self.chooser_lines(title, message, options, selected, width, highlights),
            None,
        );
        let opened = Instant::now();
        let result = loop {
            let mut keys = Vec::new();
            let mut pasted = false;
            let mut wait = Duration::from_millis(50);
            while let Some(input) = self.poll_input(wait) {
                match input {
                    Input::Key(key) => {
                        keys.push(key);
                        wait = Duration::from_millis(25);
                    }
                    Input::Resize(_, _) => {
                        self.resize();
                    }
                    Input::Paste(_) => {
                        // A pasted burst must not pick an option: ignore it.
                        pasted = true;
                    }
                }
            }
            if pasted {
                continue;
            }
            let Some(key) = keys.first().copied() else {
                if self.frontend.is_closed() {
                    break None;
                }
                continue;
            };
            if chooser_key_ignored(&key, opened.elapsed(), keys.len()) {
                continue;
            }
            match choose_action(key.code, selected, options.len()) {
                ChooseAction::Up => {
                    selected = if selected == 0 {
                        options.len() - 1
                    } else {
                        selected - 1
                    };
                }
                ChooseAction::Down => {
                    selected = (selected + 1) % options.len();
                }
                ChooseAction::Select(index) => break Some(index),
                ChooseAction::Confirm => break Some(selected),
                ChooseAction::Cancel => break None,
                ChooseAction::None => continue,
            }
            let width = self.terminal_width().max(1);
            self.show_modal(
                self.chooser_lines(title, message, options, selected, width, highlights),
                None,
            );
        };
        self.close_modal();
        result
    }

    pub(super) fn picker_lines(&self, state: &PickerState, width: usize) -> Vec<String> {
        let mut lines = Vec::new();
        let (title, _) = truncate_cells(state.title, width);
        lines.push(paint(&title, self.theme.accent));
        for line in state.message.lines() {
            let (clipped, _) = truncate_cells(line, width);
            lines.push(paint(&clipped, self.theme.dim));
        }
        let prefix = "filter: ";
        let prefix_width: usize = prefix.chars().map(char_width).sum();
        let (clipped_query, _) =
            truncate_cells(&state.query, width.saturating_sub(prefix_width + 1));
        let body = if state.query.is_empty() {
            let (placeholder, _) =
                truncate_cells("type to filter", width.saturating_sub(prefix_width + 1));
            format!(
                "{}{}",
                paint(&placeholder, self.theme.dim),
                paint("▏", self.theme.accent)
            )
        } else {
            paint(&format!("{clipped_query}▏"), self.theme.accent)
        };
        lines.push(format!("{}{body}", paint(prefix, self.theme.dim)));
        lines.push(String::new());
        if state.filtered.is_empty() {
            let text = if state.items.is_empty() {
                "no sessions"
            } else {
                "no matches"
            };
            lines.push(paint(text, self.theme.dim));
            return lines;
        }
        let start = if state.selected >= PICKER_VISIBLE {
            state.selected + 1 - PICKER_VISIBLE
        } else {
            0
        };
        let end = (start + PICKER_VISIBLE).min(state.filtered.len());
        if start > 0 {
            lines.push(paint(&format!("  … {start} above"), self.theme.dim));
        }
        let needle = state.query.trim();
        for position in start..end {
            let item = &state.items[state.filtered[position]];
            let is_selected = position == state.selected;
            let marker = if is_selected { "▸ " } else { "  " };
            let base = if is_selected { self.theme.accent } else { None };
            let marker_width: usize = marker.chars().map(char_width).sum();
            let (clipped, _) = truncate_cells(&item.label, width.saturating_sub(marker_width));
            let matches = if needle.is_empty() {
                Vec::new()
            } else {
                crate::find_ci_matches(&clipped, needle)
            };
            let styled = paint_highlighted(&clipped, base, self.theme.accent, &matches);
            lines.push(format!("{}{styled}", paint(marker, base)));
        }
        if end < state.filtered.len() {
            lines.push(paint(
                &format!("  … {} below", state.filtered.len() - end),
                self.theme.dim,
            ));
        }
        lines
    }

    /// Interactive list with a live filter: typing narrows the items, Up/Down
    /// (and PageUp/PageDown) move, Enter returns the index into `items`, Esc
    /// cancels. Returns `None` when `items` is empty.
    pub fn pick_filtered(
        &mut self,
        title: &str,
        message: &str,
        items: &[PickerItem],
        initial_query: &str,
    ) -> Option<usize> {
        if items.is_empty() {
            return None;
        }
        let width = self.terminal_width().max(1);
        let mut state = PickerState::new(title, message, items, initial_query);
        self.show_modal(self.picker_lines(&state, width), None);
        let result = loop {
            let key = loop {
                if let Some(input) = self.poll_input(Duration::from_millis(50)) {
                    match input {
                        Input::Key(key) => break key,
                        Input::Resize(_, _) => self.resize(),
                        Input::Paste(_) => {}
                    }
                } else if self.frontend.is_closed() {
                    break KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
                }
            };
            match state.apply(picker_action(&key)) {
                PickerOutcome::Cancelled => break None,
                PickerOutcome::Selected(index) => break Some(index),
                PickerOutcome::Continue => {
                    let width = self.terminal_width().max(1);
                    self.show_modal(self.picker_lines(&state, width), None);
                }
            }
        };
        self.close_modal();
        result
    }

    pub(super) fn overlay_lines(&self, width: usize) -> Vec<String> {
        let Some(state) = self.completion.as_ref() else {
            return Vec::new();
        };
        let start = if state.selected >= COMPLETION_VISIBLE {
            state.selected + 1 - COMPLETION_VISIBLE
        } else {
            0
        };
        let mut lines = Vec::new();
        for (offset, item) in state
            .items
            .iter()
            .enumerate()
            .skip(start)
            .take(COMPLETION_VISIBLE)
        {
            let selected = offset == state.selected;
            let marker = if selected { "▸ " } else { "  " };
            let text = format!("{marker}{}  {}", item.label, item.detail);
            let (clipped, _) = truncate_cells(&text, width);
            if selected {
                lines.push(paint(&clipped, self.theme.accent));
            } else {
                lines.push(paint(&clipped, self.theme.dim));
            }
        }
        lines
    }
}
