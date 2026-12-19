use std::time::Duration;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::input::ctrl_letter;

use super::input::PICKER_VISIBLE;
use super::transcript::TranscriptView;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputAction {
    None,
    Submit(String),
    ConfirmPaste { text: String, summary: String },
    Cancel,
    Exit,
    Browse { search: bool, scroll_up: bool },
}

/// One logical input segment: an individual key press, or a burst of plain
/// text keys (a paste delivered by ConPTY) collapsed into text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyInput {
    Key(KeyEvent),
    Paste(String),
}

fn is_paste_key(key: &KeyEvent) -> Option<char> {
    match key.code {
        KeyCode::Char(ch)
            if !key.modifiers.contains(KeyModifiers::CONTROL)
                && !key.modifiers.contains(KeyModifiers::ALT) =>
        {
            Some(ch)
        }
        KeyCode::Enter => Some('\n'),
        KeyCode::Tab
            if !key.modifiers.contains(KeyModifiers::CONTROL)
                && !key.modifiers.contains(KeyModifiers::ALT) =>
        {
            Some('\t')
        }
        _ => None,
    }
}

/// A key that continues an already-started paste: plain text characters, tabs
/// and the ConPTY pasted-newline signature (`Enter + CONTROL`). A plain Enter
/// is a deliberate submit, not paste text.
pub fn paste_continuation_char(key: &KeyEvent) -> Option<char> {
    match key.code {
        KeyCode::Char(ch)
            if !key.modifiers.contains(KeyModifiers::CONTROL)
                && !key.modifiers.contains(KeyModifiers::ALT) =>
        {
            Some(ch)
        }
        KeyCode::Enter if key.modifiers.contains(KeyModifiers::CONTROL) => Some('\n'),
        KeyCode::Tab
            if !key.modifiers.contains(KeyModifiers::CONTROL)
                && !key.modifiers.contains(KeyModifiers::ALT) =>
        {
            Some('\t')
        }
        _ => None,
    }
}

/// Collects the key events that follow `first` in a fast burst (`next` returns
/// `None` once the input has been idle for a few milliseconds). ConPTY
/// delivers a paste as individual key events, with newlines as `Enter +
/// CONTROL`, so consecutive runs of two or more text keys become pasted text
/// (newlines become text instead of submitting the prompt) and a lone
/// `Enter + CONTROL` is a pasted newline, never a submit. Every other key
/// (arrows, Backspace, Esc, Ctrl/Alt combinations, a plain Enter) stays an
/// individual key in the original order.
#[cfg(test)]
pub fn key_input(first: KeyEvent, mut next: impl FnMut() -> Option<KeyEvent>) -> Vec<KeyInput> {
    let mut batch = vec![first];
    while batch.len() < 1_000_000 {
        match next() {
            Some(key) => batch.push(key),
            None => break,
        }
    }
    batch_inputs(batch)
}

pub fn batch_inputs(keys: Vec<KeyEvent>) -> Vec<KeyInput> {
    let mut inputs = Vec::new();
    let mut run: Vec<KeyEvent> = Vec::new();
    for key in keys {
        if is_paste_key(&key).is_some() {
            run.push(key);
        } else {
            flush_run(&mut run, &mut inputs);
            inputs.push(KeyInput::Key(key));
        }
    }
    flush_run(&mut run, &mut inputs);
    inputs
}

fn flush_run(run: &mut Vec<KeyEvent>, inputs: &mut Vec<KeyInput>) {
    if run.is_empty() {
        return;
    }
    if run.len() == 1 {
        let key = run.pop().unwrap();
        let pasted_newline =
            key.code == KeyCode::Enter && key.modifiers.contains(KeyModifiers::CONTROL);
        if pasted_newline {
            inputs.push(KeyInput::Paste("\n".to_owned()));
        } else {
            inputs.push(KeyInput::Key(key));
        }
        return;
    }
    let mut text = String::new();
    for key in run.drain(..) {
        if let Some(ch) = is_paste_key(&key) {
            text.push(ch);
        }
    }
    inputs.push(KeyInput::Paste(text));
}

/// Merges the keys that continue a paste (each `next(idle)` waits up to `idle`
/// for one event) into one string, so a paste delivered in several chunks is
/// classified (inline vs block) as a whole. Non-continuation keys and non-key
/// events are returned in order for the caller to handle afterwards.
pub fn collect_paste(
    mut text: String,
    idle: Duration,
    mut next: impl FnMut(Duration) -> Option<Event>,
) -> (String, Vec<Event>) {
    let mut deferred = Vec::new();
    while let Some(event) = next(idle) {
        match event {
            Event::Key(key) if key.kind == KeyEventKind::Release => continue,
            Event::Key(key) => match paste_continuation_char(&key) {
                Some(ch) => text.push(ch),
                None => {
                    deferred.push(Event::Key(key));
                    break;
                }
            },
            other => deferred.push(other),
        }
    }
    (text, deferred)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerItem {
    pub label: String,
    pub filter: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerAction {
    Up,
    Down,
    PageUp,
    PageDown,
    Confirm,
    Cancel,
    Backspace,
    Clear,
    Char(char),
    None,
}

pub fn picker_action(key: &KeyEvent) -> PickerAction {
    if let Some(letter) = ctrl_letter(key) {
        return match letter {
            'u' => PickerAction::Clear,
            'c' => PickerAction::Cancel,
            _ => PickerAction::None,
        };
    }
    let control = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Up => PickerAction::Up,
        KeyCode::Down => PickerAction::Down,
        KeyCode::PageUp => PickerAction::PageUp,
        KeyCode::PageDown => PickerAction::PageDown,
        KeyCode::Enter => PickerAction::Confirm,
        KeyCode::Esc => PickerAction::Cancel,
        KeyCode::Backspace => PickerAction::Backspace,
        KeyCode::Char(ch) if !control && !key.modifiers.contains(KeyModifiers::ALT) => {
            PickerAction::Char(ch)
        }
        _ => PickerAction::None,
    }
}

pub fn filter_picker(items: &[PickerItem], query: &str) -> Vec<usize> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return (0..items.len()).collect();
    }
    items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.filter.to_lowercase().contains(&needle))
        .map(|(index, _)| index)
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PickerOutcome {
    Continue,
    Selected(usize),
    Cancelled,
}

pub(super) struct PickerState<'a> {
    pub(super) title: &'a str,
    pub(super) message: &'a str,
    pub(super) items: &'a [PickerItem],
    pub(super) query: String,
    pub(super) filtered: Vec<usize>,
    pub(super) selected: usize,
}

impl<'a> PickerState<'a> {
    pub(super) fn new(
        title: &'a str,
        message: &'a str,
        items: &'a [PickerItem],
        query: &str,
    ) -> Self {
        let query = query.trim().to_owned();
        let filtered = filter_picker(items, &query);
        PickerState {
            title,
            message,
            items,
            query,
            filtered,
            selected: 0,
        }
    }

    pub(super) fn refilter(&mut self) {
        self.selected = 0;
        self.filtered = filter_picker(self.items, &self.query);
    }

    pub(super) fn apply(&mut self, action: PickerAction) -> PickerOutcome {
        match action {
            PickerAction::Cancel => return PickerOutcome::Cancelled,
            PickerAction::Confirm => {
                if let Some(&index) = self.filtered.get(self.selected) {
                    return PickerOutcome::Selected(index);
                }
            }
            PickerAction::Up => {
                if !self.filtered.is_empty() {
                    self.selected = if self.selected == 0 {
                        self.filtered.len() - 1
                    } else {
                        self.selected - 1
                    };
                }
            }
            PickerAction::Down => {
                if !self.filtered.is_empty() {
                    self.selected = (self.selected + 1) % self.filtered.len();
                }
            }
            PickerAction::PageUp => {
                if !self.filtered.is_empty() {
                    self.selected = self.selected.saturating_sub(PICKER_VISIBLE);
                }
            }
            PickerAction::PageDown => {
                if !self.filtered.is_empty() {
                    self.selected = (self.selected + PICKER_VISIBLE).min(self.filtered.len() - 1);
                }
            }
            PickerAction::Backspace => {
                if !self.query.is_empty() {
                    self.query.pop();
                    self.refilter();
                }
            }
            PickerAction::Clear => {
                if !self.query.is_empty() {
                    self.query.clear();
                    self.refilter();
                }
            }
            PickerAction::Char(ch) => {
                self.query.push(ch);
                self.refilter();
            }
            PickerAction::None => {}
        }
        PickerOutcome::Continue
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChooseAction {
    Up,
    Down,
    Select(usize),
    Confirm,
    Cancel,
    None,
}

pub(super) fn chooser_key_ignored(key: &KeyEvent, elapsed: Duration, burst: usize) -> bool {
    if key.modifiers.contains(KeyModifiers::CONTROL) || key.modifiers.contains(KeyModifiers::ALT) {
        return true;
    }
    if burst > 1 {
        return true;
    }
    if key.kind == KeyEventKind::Repeat && matches!(key.code, KeyCode::Enter) {
        return true;
    }
    matches!(key.code, KeyCode::Enter) && elapsed < Duration::from_millis(120)
}

pub fn choose_action(code: KeyCode, _selected: usize, count: usize) -> ChooseAction {
    if count == 0 {
        return ChooseAction::None;
    }
    match code {
        KeyCode::Up => ChooseAction::Up,
        KeyCode::Down => ChooseAction::Down,
        KeyCode::Enter => ChooseAction::Confirm,
        KeyCode::Esc => ChooseAction::Cancel,
        KeyCode::Char(ch) => match ch.to_digit(10) {
            Some(digit) if digit >= 1 && (digit as usize) <= count => {
                ChooseAction::Select(digit as usize - 1)
            }
            _ => ChooseAction::None,
        },
        _ => ChooseAction::None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PagerOutcome {
    Continue,
    Close,
}

pub(super) fn apply_pager_key(key: &KeyEvent, view: &mut TranscriptView) -> PagerOutcome {
    let control = key.modifiers.contains(KeyModifiers::CONTROL);
    let ctrl = ctrl_letter(key);
    if view.searching {
        match key.code {
            KeyCode::Esc => {
                view.query.clear();
                view.refresh_matches();
                view.searching = false;
            }
            KeyCode::Enter => view.searching = false,
            KeyCode::Backspace => {
                view.query.pop();
                view.refresh_matches();
            }
            KeyCode::Char(_) if ctrl == Some('c') => return PagerOutcome::Close,
            KeyCode::Char(ch) if !control && !key.modifiers.contains(KeyModifiers::ALT) => {
                view.query.push(ch);
                view.refresh_matches();
            }
            _ => {}
        }
        return PagerOutcome::Continue;
    }
    match key.code {
        KeyCode::Esc => return PagerOutcome::Close,
        KeyCode::Char(_) if ctrl == Some('c') => return PagerOutcome::Close,
        KeyCode::Char('q') | KeyCode::Char('й') | KeyCode::Char('Й') if !control => {
            return PagerOutcome::Close;
        }
        KeyCode::Up => view.scroll_up(1),
        KeyCode::Down => view.scroll_down(1),
        KeyCode::PageUp => view.scroll_up(view.viewport),
        KeyCode::PageDown => view.scroll_down(view.viewport),
        KeyCode::Home => view.offset = 0,
        KeyCode::End => view.offset = view.max_offset(),
        KeyCode::Char('/') if !control => {
            view.searching = true;
            view.query.clear();
            view.refresh_matches();
        }
        KeyCode::Char(_) if ctrl == Some('f') => {
            view.searching = true;
            view.query.clear();
            view.refresh_matches();
        }
        KeyCode::Char('n') | KeyCode::Char('т') if !control => view.step_match(1),
        KeyCode::Char('N') | KeyCode::Char('Т') if !control => view.step_match(-1),
        KeyCode::Enter => view.step_match(1),
        _ => {}
    }
    PagerOutcome::Continue
}
