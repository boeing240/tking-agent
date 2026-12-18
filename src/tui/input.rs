use std::path::Path;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::input::ctrl_letter;
use crate::slash;

use super::Tui;
use super::keys::InputAction;
use super::text::{line_label, paste_label, sanitize_paste};

pub(super) fn load_history(path: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.replace("\\n", "\n"))
        .collect()
}

pub(super) fn save_history(path: &Path, history: &[String]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    let start = history.len().saturating_sub(200);
    let text: String = history[start..]
        .iter()
        .map(|line| format!("{}\n", line.replace('\n', "\\n")))
        .collect();
    std::fs::write(path, text).map_err(|err| err.to_string())
}

pub(super) const COMPLETION_VISIBLE: usize = 6;
pub(super) const PICKER_VISIBLE: usize = 10;
pub(super) const PLACEHOLDER: &str = "Enter send · Shift+Enter newline · / commands";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionItem {
    pub label: String,
    pub detail: String,
    pub insert: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionState {
    pub items: Vec<CompletionItem>,
    pub selected: usize,
    pub span: (usize, usize),
}

/// A multiline or large paste collapsed to one marker character in the input;
/// the text is expanded back on submit. The marker is a private-use character
/// that cannot be typed and is chosen to be absent from the input, the paste
/// text, the stashed draft and the history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PasteBlock {
    pub(super) marker: char,
    pub(super) id: usize,
    pub(super) text: String,
    pub(super) lines: usize,
    pub(super) chars: usize,
}

/// Pasted text up to this many characters on one line goes inline; anything
/// longer or multiline becomes a paste block.
const PASTE_INLINE_MAX_CHARS: usize = 500;

/// The input grows with wrapped text up to this many rows (or half the
/// terminal height, whichever is smaller).
pub(super) const PANEL_MAX_INPUT_ROWS: usize = 8;

impl Tui {
    pub fn set_input_hint(&mut self, hint: &str) {
        self.input_hint = Some(hint.to_owned());
    }

    pub fn completion(&self) -> Option<&CompletionState> {
        self.completion.as_ref()
    }

    fn compute_completion(&self) -> Option<CompletionState> {
        if self.cursor != self.input.chars().count() {
            return None;
        }
        if !self.input.starts_with('/') {
            return None;
        }
        let chars: Vec<char> = self.input.chars().collect();
        let Some(space) = chars.iter().position(|ch| ch.is_whitespace()) else {
            let prefix: String = chars[1..].iter().collect::<String>().to_lowercase();
            let mut items: Vec<CompletionItem> = slash::COMMANDS
                .iter()
                .filter(|command| command.name.starts_with(&prefix))
                .map(|command| CompletionItem {
                    label: format!("/{}", command.name),
                    detail: command.description.to_owned(),
                    insert: if command.args.is_empty() {
                        format!("/{}", command.name)
                    } else {
                        format!("/{} ", command.name)
                    },
                })
                .collect();
            items.extend(
                self.custom_commands
                    .iter()
                    .filter(|command| command.name.starts_with(&prefix))
                    .map(|command| CompletionItem {
                        label: format!("/{}", command.name),
                        detail: command.description.clone(),
                        insert: format!("/{} ", command.name),
                    }),
            );
            if items.is_empty() {
                return None;
            }
            return Some(CompletionState {
                items,
                selected: 0,
                span: (0, chars.len()),
            });
        };
        let command: String = chars[1..space].iter().collect();
        let arg_start = space + 1;
        let argument: String = chars[arg_start..].iter().collect();
        if argument.chars().any(char::is_whitespace) {
            return None;
        }
        let items: Vec<CompletionItem> = match command.as_str() {
            "model" => {
                let mut items: Vec<CompletionItem> = self
                    .profiles
                    .iter()
                    .filter(|profile| profile.starts_with(&argument))
                    .map(|profile| CompletionItem {
                        label: profile.clone(),
                        detail: "profile".to_owned(),
                        insert: profile.clone(),
                    })
                    .collect();
                items.extend(
                    self.providers
                        .iter()
                        .filter(|provider| provider.starts_with(&argument))
                        .map(|provider| CompletionItem {
                            label: provider.clone(),
                            detail: "provider".to_owned(),
                            insert: provider.clone(),
                        }),
                );
                items
            }
            "resume" | "fork" => self
                .sessions
                .iter()
                .filter(|(id, preview)| {
                    id.starts_with(&argument)
                        || preview.to_lowercase().contains(&argument.to_lowercase())
                })
                .map(|(id, preview)| CompletionItem {
                    label: id.clone(),
                    detail: preview.clone(),
                    insert: id.clone(),
                })
                .collect(),
            _ => return None,
        };
        if items.is_empty() {
            return None;
        }
        Some(CompletionState {
            items,
            selected: 0,
            span: (arg_start, chars.len()),
        })
    }

    pub(super) fn refresh_completion(&mut self) {
        if self.completion_dismissed.as_deref() == Some(self.input.as_str()) {
            self.completion = None;
            return;
        }
        self.completion_dismissed = None;
        self.completion = self.compute_completion();
    }

    fn completion_result(&self) -> Option<String> {
        let state = self.completion.as_ref()?;
        let item = state.items.get(state.selected)?;
        let chars: Vec<char> = self.input.chars().collect();
        let start = state.span.0.min(chars.len());
        let end = state.span.1.min(chars.len()).max(start);
        let mut result: String = chars[..start].iter().collect();
        result.push_str(&item.insert);
        result.extend(&chars[end..]);
        Some(result)
    }

    fn accept_completion(&mut self) {
        let Some(result) = self.completion_result() else {
            return;
        };
        self.input = result;
        self.cursor = self.input.chars().count();
        self.completion_dismissed = None;
        self.completion = self.compute_completion();
    }

    fn completion_move(&mut self, delta: isize) {
        if let Some(state) = self.completion.as_mut() {
            let len = state.items.len();
            if len == 0 {
                return;
            }
            let current = state.selected as isize;
            state.selected = (current + delta).rem_euclid(len as isize) as usize;
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> InputAction {
        let action = self.handle_key_inner(key);
        self.prune_paste_blocks();
        let moving_in_completion =
            self.completion.is_some() && matches!(key.code, KeyCode::Up | KeyCode::Down);
        if !moving_in_completion {
            self.refresh_completion();
        }
        action
    }

    fn handle_key_inner(&mut self, key: KeyEvent) -> InputAction {
        let modifiers = key.modifiers;
        let ctrl = ctrl_letter(&key);
        match key.code {
            KeyCode::Enter if modifiers.contains(KeyModifiers::SHIFT) => {
                self.insert_char('\n');
                InputAction::None
            }
            KeyCode::Enter if modifiers.contains(KeyModifiers::CONTROL) => InputAction::None,
            KeyCode::Enter => {
                if self.input_references_paste() {
                    return InputAction::ConfirmPaste {
                        text: self.expanded_input(),
                        summary: self.paste_summary(),
                    };
                }
                let text = self.input.clone();
                self.finish_submit(text)
            }
            KeyCode::Tab => {
                self.accept_completion();
                InputAction::None
            }
            KeyCode::Esc => {
                if self.completion.is_some() {
                    self.completion_dismissed = Some(self.input.clone());
                    self.completion = None;
                    return InputAction::None;
                }
                if self.input.is_empty() {
                    InputAction::Cancel
                } else {
                    self.input.clear();
                    self.paste_blocks.clear();
                    self.cursor = 0;
                    self.history_index = None;
                    InputAction::None
                }
            }
            KeyCode::Char(_) if ctrl == Some('c') => InputAction::Exit,
            KeyCode::Char(_) if ctrl == Some('w') => {
                self.delete_word_before();
                InputAction::None
            }
            KeyCode::Char(_) if ctrl == Some('u') => {
                self.delete_to_line_start();
                InputAction::None
            }
            KeyCode::Char(_) if ctrl == Some('k') => {
                self.delete_to_line_end();
                InputAction::None
            }
            KeyCode::PageUp => InputAction::Browse {
                search: false,
                scroll_up: true,
            },
            KeyCode::PageDown => InputAction::Browse {
                search: false,
                scroll_up: false,
            },
            KeyCode::Char(_) if ctrl == Some('f') => InputAction::Browse {
                search: true,
                scroll_up: false,
            },
            KeyCode::Left
                if modifiers.contains(KeyModifiers::CONTROL)
                    || modifiers.contains(KeyModifiers::ALT) =>
            {
                self.cursor = self.prev_word_boundary();
                InputAction::None
            }
            KeyCode::Right
                if modifiers.contains(KeyModifiers::CONTROL)
                    || modifiers.contains(KeyModifiers::ALT) =>
            {
                self.cursor = self.next_word_boundary();
                InputAction::None
            }
            KeyCode::Char(ch)
                if !modifiers.contains(KeyModifiers::CONTROL)
                    && !modifiers.contains(KeyModifiers::ALT) =>
            {
                if self.paste_block(ch).is_some() {
                    self.paste(&ch.to_string());
                } else {
                    self.insert_char(ch);
                }
                InputAction::None
            }
            KeyCode::Backspace => {
                if self.cursor > 0 {
                    let index = self.byte_index(self.cursor - 1);
                    self.input.remove(index);
                    self.cursor -= 1;
                }
                InputAction::None
            }
            KeyCode::Delete => {
                if self.cursor < self.input.chars().count() {
                    let index = self.byte_index(self.cursor);
                    self.input.remove(index);
                }
                InputAction::None
            }
            KeyCode::Left => {
                self.cursor = self.cursor.saturating_sub(1);
                InputAction::None
            }
            KeyCode::Right => {
                if self.cursor < self.input.chars().count() {
                    self.cursor += 1;
                }
                InputAction::None
            }
            KeyCode::Home => {
                self.cursor = 0;
                InputAction::None
            }
            KeyCode::End => {
                self.cursor = self.input.chars().count();
                InputAction::None
            }
            KeyCode::Up => {
                if self.completion.is_some() {
                    self.completion_move(-1);
                    return InputAction::None;
                }
                if !self.move_up_line() {
                    self.history_prev();
                }
                InputAction::None
            }
            KeyCode::Down => {
                if self.completion.is_some() {
                    self.completion_move(1);
                    return InputAction::None;
                }
                if !self.move_down_line() {
                    self.history_next();
                }
                InputAction::None
            }
            _ => InputAction::None,
        }
    }

    /// Handles a bracketed paste: control sequences and tabs are sanitized,
    /// small single-line text goes inline, and multiline or large text becomes
    /// a collapsed block that expands on submit after confirmation.
    pub fn paste(&mut self, text: &str) {
        let clean = sanitize_paste(text);
        if clean.trim().is_empty() {
            return;
        }
        let lines = clean.split('\n').count();
        let chars = clean.chars().count();
        let collides = clean
            .chars()
            .any(|ch| self.paste_blocks.iter().any(|block| block.marker == ch));
        if lines > 1 || chars > PASTE_INLINE_MAX_CHARS || collides {
            self.insert_paste_block(clean, lines, chars);
        } else {
            for ch in clean.chars() {
                self.insert_char(ch);
            }
        }
        self.refresh_completion();
    }

    fn pick_marker(&self, text: &str) -> char {
        let taken = |ch: char| {
            self.input.contains(ch)
                || text.contains(ch)
                || self.stashed.contains(ch)
                || self.history.iter().any(|entry| entry.contains(ch))
                || self.paste_blocks.iter().any(|block| block.marker == ch)
        };
        for range in [0xE000u32..=0xF8FF, 0xF0000..=0xFFFFD] {
            for code in range {
                if let Some(ch) = char::from_u32(code)
                    && !taken(ch)
                {
                    return ch;
                }
            }
        }
        '\u{E000}'
    }

    fn insert_paste_block(&mut self, text: String, lines: usize, chars: usize) {
        self.prune_paste_blocks();
        let marker = self.pick_marker(&text);
        let id = self.next_paste_id.max(1);
        self.next_paste_id = id + 1;
        let index = self.byte_index(self.cursor);
        self.input.insert(index, marker);
        self.cursor += 1;
        self.paste_blocks.push(PasteBlock {
            marker,
            id,
            text,
            lines,
            chars,
        });
    }

    fn prune_paste_blocks(&mut self) {
        self.paste_blocks.retain(|block| {
            self.input.contains(block.marker) || self.stashed.contains(block.marker)
        });
    }

    fn paste_block(&self, ch: char) -> Option<&PasteBlock> {
        self.paste_blocks.iter().find(|block| block.marker == ch)
    }

    fn input_references_paste(&self) -> bool {
        self.input.chars().any(|ch| self.paste_block(ch).is_some())
    }

    /// The input with every paste marker replaced by its text.
    pub(super) fn expanded_input(&self) -> String {
        let mut text = String::with_capacity(self.input.len());
        for ch in self.input.chars() {
            match self.paste_block(ch) {
                Some(block) => text.push_str(&block.text),
                None => text.push(ch),
            }
        }
        text
    }

    pub(super) fn display_input(&self) -> String {
        let mut out = String::with_capacity(self.input.len());
        for ch in self.input.chars() {
            match self.paste_block(ch) {
                Some(block) => out.push_str(&paste_label(block.id, block.lines, block.chars)),
                None => out.push(ch),
            }
        }
        out
    }

    pub(super) fn display_cursor(&self) -> usize {
        self.input
            .chars()
            .take(self.cursor)
            .map(|ch| match self.paste_block(ch) {
                Some(block) => paste_label(block.id, block.lines, block.chars)
                    .chars()
                    .count(),
                None => 1,
            })
            .sum()
    }

    fn paste_summary(&self) -> String {
        let blocks: Vec<&PasteBlock> = self
            .paste_blocks
            .iter()
            .filter(|block| self.input.contains(block.marker))
            .collect();
        let lines: usize = blocks.iter().map(|block| block.lines).sum();
        let chars: usize = blocks.iter().map(|block| block.chars).sum();
        let label = line_label(lines);
        if blocks.len() > 1 {
            format!("{} pastes, {label}, {chars} chars", blocks.len())
        } else {
            format!("{label}, {chars} chars")
        }
    }

    /// Finalizes a submit: clears the input and paste blocks, records history,
    /// and returns `Submit` (or `None` for blank input).
    pub fn finish_submit(&mut self, text: String) -> InputAction {
        self.input.clear();
        self.paste_blocks.clear();
        self.cursor = 0;
        self.history_index = None;
        self.stashed.clear();
        self.completion = None;
        if !text.trim().is_empty() {
            self.input_hint = None;
            if self.history.last().map(String::as_str) != Some(text.as_str()) {
                self.history.push(text.clone());
            }
            if self.raw {
                let _ = save_history(&self.history_path, &self.history);
            }
            InputAction::Submit(text)
        } else {
            InputAction::None
        }
    }

    fn insert_char(&mut self, ch: char) {
        let index = self.byte_index(self.cursor);
        self.input.insert(index, ch);
        self.cursor += 1;
    }

    fn byte_index(&self, char_index: usize) -> usize {
        self.input
            .char_indices()
            .nth(char_index)
            .map(|(index, _)| index)
            .unwrap_or(self.input.len())
    }

    fn prev_word_boundary(&self) -> usize {
        let chars: Vec<char> = self.input.chars().collect();
        let mut index = self.cursor.min(chars.len());
        while index > 0 && chars[index - 1].is_whitespace() && chars[index - 1] != '\n' {
            index -= 1;
        }
        if index > 0 && chars[index - 1] == '\n' {
            return index;
        }
        while index > 0 && !chars[index - 1].is_whitespace() {
            index -= 1;
        }
        index
    }

    fn next_word_boundary(&self) -> usize {
        let chars: Vec<char> = self.input.chars().collect();
        let len = chars.len();
        let mut index = self.cursor.min(len);
        while index < len && chars[index].is_whitespace() && chars[index] != '\n' {
            index += 1;
        }
        if index < len && chars[index] == '\n' {
            return index;
        }
        while index < len && !chars[index].is_whitespace() {
            index += 1;
        }
        index
    }

    fn line_start_index(&self) -> usize {
        let chars: Vec<char> = self.input.chars().collect();
        let mut index = self.cursor.min(chars.len());
        while index > 0 && chars[index - 1] != '\n' {
            index -= 1;
        }
        index
    }

    fn line_end_index(&self) -> usize {
        let chars: Vec<char> = self.input.chars().collect();
        let mut index = self.cursor.min(chars.len());
        while index < chars.len() && chars[index] != '\n' {
            index += 1;
        }
        index
    }

    fn delete_range(&mut self, start: usize, end: usize) {
        if start >= end {
            return;
        }
        let start_byte = self.byte_index(start);
        let end_byte = self.byte_index(end);
        self.input.replace_range(start_byte..end_byte, "");
        self.cursor = start;
    }

    fn delete_word_before(&mut self) {
        let start = self.prev_word_boundary();
        let cursor = self.cursor;
        self.delete_range(start, cursor);
    }

    fn delete_to_line_start(&mut self) {
        let start = self.line_start_index();
        let cursor = self.cursor;
        self.delete_range(start, cursor);
    }

    fn delete_to_line_end(&mut self) {
        let end = self.line_end_index();
        let cursor = self.cursor;
        self.delete_range(cursor, end);
    }

    fn move_up_line(&mut self) -> bool {
        let chars: Vec<char> = self.input.chars().collect();
        let cursor = self.cursor.min(chars.len());
        let mut line_start = cursor;
        while line_start > 0 && chars[line_start - 1] != '\n' {
            line_start -= 1;
        }
        if line_start == 0 {
            return false;
        }
        let column = cursor - line_start;
        let previous_end = line_start - 1;
        let mut previous_start = previous_end;
        while previous_start > 0 && chars[previous_start - 1] != '\n' {
            previous_start -= 1;
        }
        let previous_len = previous_end - previous_start;
        self.cursor = previous_start + column.min(previous_len);
        true
    }

    fn move_down_line(&mut self) -> bool {
        let chars: Vec<char> = self.input.chars().collect();
        let cursor = self.cursor.min(chars.len());
        let mut line_start = cursor;
        while line_start > 0 && chars[line_start - 1] != '\n' {
            line_start -= 1;
        }
        let column = cursor - line_start;
        let mut line_end = cursor;
        while line_end < chars.len() && chars[line_end] != '\n' {
            line_end += 1;
        }
        if line_end >= chars.len() {
            return false;
        }
        let next_start = line_end + 1;
        let mut next_end = next_start;
        while next_end < chars.len() && chars[next_end] != '\n' {
            next_end += 1;
        }
        let next_len = next_end - next_start;
        self.cursor = next_start + column.min(next_len);
        true
    }

    fn history_prev(&mut self) {
        if self.history.is_empty() {
            return;
        }
        match self.history_index {
            None => {
                self.stashed = self.input.clone();
                self.history_index = Some(self.history.len() - 1);
            }
            Some(index) if index > 0 => {
                self.history_index = Some(index - 1);
            }
            Some(_) => {}
        }
        if let Some(index) = self.history_index {
            self.input = self.history[index].clone();
            self.cursor = self.input.chars().count();
        }
    }

    fn history_next(&mut self) {
        let Some(index) = self.history_index else {
            return;
        };
        if index + 1 < self.history.len() {
            self.history_index = Some(index + 1);
            self.input = self.history[index + 1].clone();
        } else {
            self.history_index = None;
            self.input = std::mem::take(&mut self.stashed);
        }
        self.cursor = self.input.chars().count();
    }
}
