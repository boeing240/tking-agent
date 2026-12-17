use std::collections::HashMap;
use std::io::{Write, stdin, stdout};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crossterm::cursor::{Hide, MoveRight, MoveTo, MoveToColumn, MoveUp, Show};
use crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers,
};
use crossterm::execute;
use crossterm::terminal::{
    Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};

use crate::config;
use crate::input::ctrl_letter;
use crate::render::{MarkdownLite, format_elapsed, spinner_frame, strip_ansi};
use crate::slash;

type Rgb = (u8, u8, u8);

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Theme {
    pub fg: Option<Rgb>,
    pub accent: Option<Rgb>,
    pub dim: Option<Rgb>,
    pub error: Option<Rgb>,
    pub keyword: Option<Rgb>,
    pub string: Option<Rgb>,
    pub number: Option<Rgb>,
}

impl Theme {
    pub fn from_env() -> Theme {
        let mut map = HashMap::new();
        for (key, value) in std::env::vars() {
            if key.starts_with("TKING_THEME_") {
                map.insert(key, value);
            }
        }
        Theme::from_map(&map)
    }

    pub fn from_map(map: &HashMap<String, String>) -> Theme {
        let get = |key: &str| map.get(key).and_then(|value| parse_hex(value));
        let fg = get("TKING_THEME_FOREGROUND");
        let accent = get("TKING_THEME_ANSI_4").or_else(|| get("TKING_THEME_CURSOR"));
        let dim = get("TKING_THEME_ANSI_8").or_else(|| {
            fg.map(|(r, g, b)| {
                (
                    (r as u16 / 2 + 64) as u8,
                    (g as u16 / 2 + 64) as u8,
                    (b as u16 / 2 + 64) as u8,
                )
            })
        });
        Theme {
            fg,
            accent,
            dim,
            error: get("TKING_THEME_ANSI_1"),
            keyword: get("TKING_THEME_ANSI_5").or(accent),
            string: get("TKING_THEME_ANSI_2").or(accent),
            number: get("TKING_THEME_ANSI_6").or(accent),
        }
    }

    pub fn apply_map(&mut self, map: &HashMap<String, String>) {
        *self = Theme::from_map(map);
    }
}

pub fn parse_hex(text: &str) -> Option<Rgb> {
    let text = text.trim().trim_start_matches('#');
    if text.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&text[0..2], 16).ok()?;
    let g = u8::from_str_radix(&text[2..4], 16).ok()?;
    let b = u8::from_str_radix(&text[4..6], 16).ok()?;
    Some((r, g, b))
}

pub fn paint(text: &str, color: Option<Rgb>) -> String {
    match color {
        Some((r, g, b)) => format!("\x1b[38;2;{r};{g};{b}m{text}\x1b[0m"),
        None => text.to_owned(),
    }
}

fn paint_bold(text: &str, color: Option<Rgb>) -> String {
    match color {
        Some((r, g, b)) => format!("\x1b[1;38;2;{r};{g};{b}m{text}\x1b[0m"),
        None => format!("\x1b[1m{text}\x1b[0m"),
    }
}

fn paint_highlighted(
    text: &str,
    base: Option<Rgb>,
    highlight: Option<Rgb>,
    matches: &[(usize, usize)],
) -> String {
    if matches.is_empty() {
        return paint(text, base);
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut cursor = 0usize;
    for &(start, end) in matches {
        let start = start.min(chars.len());
        let end = end.min(chars.len()).max(start);
        if start > cursor {
            let segment: String = chars[cursor..start].iter().collect();
            out.push_str(&paint(&segment, base));
        }
        if end > start {
            let segment: String = chars[start..end].iter().collect();
            out.push_str(&paint_bold(&segment, highlight));
        }
        cursor = end;
    }
    if cursor < chars.len() {
        let segment: String = chars[cursor..].iter().collect();
        out.push_str(&paint(&segment, base));
    }
    out
}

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
pub fn key_input(first: KeyEvent, mut next: impl FnMut() -> Option<KeyEvent>) -> Vec<KeyInput> {
    let mut batch = vec![first];
    while batch.len() < 1_000_000 {
        match next() {
            Some(key) => batch.push(key),
            None => break,
        }
    }
    let mut inputs = Vec::new();
    let mut run: Vec<KeyEvent> = Vec::new();
    let flush = |run: &mut Vec<KeyEvent>, inputs: &mut Vec<KeyInput>| {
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
    };
    for key in batch {
        if is_paste_key(&key).is_some() {
            run.push(key);
        } else {
            flush(&mut run, &mut inputs);
            inputs.push(KeyInput::Key(key));
        }
    }
    flush(&mut run, &mut inputs);
    inputs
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
pub struct Phase {
    pub label: String,
    pub started: Instant,
}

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
enum PickerOutcome {
    Continue,
    Selected(usize),
    Cancelled,
}

struct PickerState<'a> {
    title: &'a str,
    message: &'a str,
    items: &'a [PickerItem],
    query: String,
    filtered: Vec<usize>,
    selected: usize,
}

impl<'a> PickerState<'a> {
    fn new(title: &'a str, message: &'a str, items: &'a [PickerItem], query: &str) -> Self {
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

    fn refilter(&mut self) {
        self.selected = 0;
        self.filtered = filter_picker(self.items, &self.query);
    }

    fn apply(&mut self, action: PickerAction) -> PickerOutcome {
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

fn chooser_key_ignored(key: &KeyEvent, elapsed: Duration, burst: usize) -> bool {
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

/// Where the cursor sits inside the live region and how tall the input area
/// is, for a terminal `width` cells wide.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LiveLayout {
    /// Rows between the status row and the cursor's row.
    cursor_row: usize,
    /// Column of the cursor inside its row.
    cursor_column: usize,
    /// Rows the input area (prompt and input) spans.
    rows: usize,
    /// Column where the input ends; `width` means the last row is full.
    end_column: usize,
    /// Rows the completion list takes above the status row.
    overlay_rows: usize,
}

/// Cells a character takes in the terminal: control characters take none and
/// East Asian wide characters take two.
pub fn char_width(ch: char) -> usize {
    let code = ch as u32;
    if code < 0x20 || (0x7f..0xa0).contains(&code) {
        return 0;
    }
    if (0x300..=0x36f).contains(&code) || (0x200b..=0x200f).contains(&code) || code == 0xfe0f {
        return 0;
    }
    let wide = (0x1100..=0x115f).contains(&code)
        || (0x2e80..=0xa4cf).contains(&code)
        || (0xac00..=0xd7a3).contains(&code)
        || (0xf900..=0xfaff).contains(&code)
        || (0xfe30..=0xfe4f).contains(&code)
        || (0xff00..=0xff60).contains(&code)
        || (0xffe0..=0xffe6).contains(&code)
        || (0x1f300..=0x1f64f).contains(&code)
        || (0x1f900..=0x1f9ff).contains(&code)
        || (0x20000..=0x3fffd).contains(&code);
    if wide { 2 } else { 1 }
}

fn truncate_cells(text: &str, width: usize) -> (String, usize) {
    let mut plain = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
        let cell = char_width(ch);
        if used + cell > width {
            break;
        }
        used += cell;
        plain.push(ch);
    }
    (plain, used)
}

/// Splits one logical line into terminal-width rows.
fn wrap_line(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut rows = Vec::new();
    let mut row = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
        let cell = char_width(ch);
        if cell == 0 {
            row.push(ch);
            continue;
        }
        if used + cell > width && used > 0 {
            rows.push(std::mem::take(&mut row));
            used = 0;
        }
        if cell > width {
            row.push(' ');
            used = width;
            continue;
        }
        row.push(ch);
        used += cell;
    }
    rows.push(row);
    rows
}

/// Expands tabs to 8-column stops and drops CR and control characters.
fn clean_line(plain: &str) -> String {
    let mut out = String::with_capacity(plain.len());
    let mut col = 0usize;
    for ch in plain.chars() {
        match ch {
            '\t' => {
                let spaces = 8 - (col % 8);
                for _ in 0..spaces {
                    out.push(' ');
                }
                col += spaces;
            }
            '\r' => {}
            ch if ch.is_control() => {}
            ch => {
                out.push(ch);
                col += char_width(ch);
            }
        }
    }
    out
}

/// Cleans one transcript line: strips ANSI/OSC sequences, expands tabs to
/// the next 8-column stop, and drops CR and other control characters.
fn sanitize_line(text: &str) -> String {
    clean_line(&strip_ansi(text))
}

fn line_label(lines: usize) -> String {
    if lines == 1 {
        "1 line".to_owned()
    } else {
        format!("{lines} lines")
    }
}

fn paste_label(id: usize, lines: usize, chars: usize) -> String {
    format!("[paste #{id}: {}, {chars} chars]", line_label(lines))
}

/// Cleans pasted text: CRLF/CR become LF, escape sequences (OSC/DCS/APC/PM/SOS
/// up to BEL or ST) are stripped before splitting into lines, and every line
/// has tabs expanded and control characters dropped.
fn sanitize_paste(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let plain = strip_ansi(&normalized);
    plain
        .split('\n')
        .map(clean_line)
        .collect::<Vec<_>>()
        .join("\n")
}

fn is_bg_badge(part: &str) -> bool {
    let count = part
        .strip_prefix("bg ")
        .or_else(|| part.strip_prefix("agents "));
    count.is_some_and(|count| !count.is_empty() && count.chars().all(|ch| ch.is_ascii_digit()))
}

fn load_history(path: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.replace("\\n", "\n"))
        .collect()
}

fn save_history(path: &Path, history: &[String]) -> Result<(), String> {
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

const COMPLETION_VISIBLE: usize = 6;
const PICKER_VISIBLE: usize = 10;
const PLACEHOLDER: &str = "Enter send · Shift+Enter newline · / commands";

/// Scroll and search state over the printed transcript, wrapped to the
/// terminal width.
struct TranscriptView {
    rows: Vec<String>,
    offset: usize,
    viewport: usize,
    query: String,
    searching: bool,
    matches: Vec<usize>,
    active: Option<usize>,
}

impl TranscriptView {
    fn new(lines: &[String], width: usize, viewport: usize) -> TranscriptView {
        let mut rows = Vec::new();
        for line in lines {
            rows.extend(wrap_line(line, width));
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

    fn max_offset(&self) -> usize {
        self.rows.len().saturating_sub(self.viewport)
    }

    fn clamp(&mut self) {
        self.offset = self.offset.min(self.max_offset());
    }

    fn scroll_up(&mut self, rows: usize) {
        self.offset = self.offset.saturating_sub(rows);
    }

    fn scroll_down(&mut self, rows: usize) {
        self.offset = (self.offset + rows).min(self.max_offset());
    }

    fn jump_to(&mut self, row: usize) {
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

    fn refresh_matches(&mut self) {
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

    fn step_match(&mut self, delta: isize) {
        if self.matches.is_empty() {
            return;
        }
        let len = self.matches.len() as isize;
        let current = self.active.map(|index| index as isize).unwrap_or(0);
        let next = (current + delta).rem_euclid(len) as usize;
        self.active = Some(next);
        self.jump_to(self.matches[next]);
    }

    fn active_row(&self) -> Option<usize> {
        self.active
            .and_then(|index| self.matches.get(index))
            .copied()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PagerOutcome {
    Continue,
    Close,
}

fn apply_pager_key(key: &KeyEvent, view: &mut TranscriptView) -> PagerOutcome {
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

/// A multiline or large paste collapsed to one marker character in the input;
/// the text is expanded back on submit. The marker is a private-use character
/// that cannot be typed and is chosen to be absent from the input, the paste
/// text, the stashed draft and the history.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PasteBlock {
    marker: char,
    id: usize,
    text: String,
    lines: usize,
    chars: usize,
}

/// Pasted text up to this many characters on one line goes inline; anything
/// longer or multiline becomes a paste block.
const PASTE_INLINE_MAX_CHARS: usize = 500;

pub struct Tui {
    pub theme: Theme,
    pub prompt: String,
    pub status: String,
    pub status_right: Vec<String>,
    pub status_plan: bool,
    pub phase: Option<Phase>,
    pub input: String,
    pub input_hint: Option<String>,
    pub cursor: usize,
    pub providers: Vec<String>,
    pub profiles: Vec<String>,
    pub sessions: Vec<(String, String)>,
    pub custom_commands: Vec<slash::CustomCommand>,
    history: Vec<String>,
    history_path: PathBuf,
    history_index: Option<usize>,
    stashed: String,
    drawn_layout: Option<LiveLayout>,
    raw: bool,
    turn_active: bool,
    footer_drawn: bool,
    footer_below: bool,
    stream_col: usize,
    tick_count: usize,
    markdown: MarkdownLite,
    completion: Option<CompletionState>,
    completion_dismissed: Option<String>,
    transcript: Vec<String>,
    paste_blocks: Vec<PasteBlock>,
    next_paste_id: usize,
}

impl Default for Tui {
    fn default() -> Tui {
        Tui::new()
    }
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
            drawn_layout: None,
            raw: false,
            turn_active: false,
            footer_drawn: false,
            footer_below: false,
            stream_col: 0,
            tick_count: 0,
            markdown: MarkdownLite::new(),
            completion: None,
            completion_dismissed: None,
            transcript: Vec::new(),
            paste_blocks: Vec::new(),
            next_paste_id: 1,
        }
    }

    pub fn enter(&mut self) -> Result<(), String> {
        enable_raw_mode().map_err(|err| err.to_string())?;
        let mut out = stdout();
        let _ = execute!(out, EnableBracketedPaste);
        self.raw = true;
        self.history = load_history(&self.history_path);
        Ok(())
    }

    pub fn is_interactive(&self) -> bool {
        self.raw
    }

    pub fn leave(&mut self) {
        self.clear_live();
        let mut out = stdout();
        let _ = execute!(out, DisableBracketedPaste);
        let _ = writeln!(out);
        let _ = disable_raw_mode();
        self.raw = false;
    }

    fn write_out(&self, text: &str) {
        let mut out = stdout();
        let _ = out.write_all(text.as_bytes());
        let _ = out.flush();
    }

    pub fn clear_live(&mut self) {
        if let Some(sequence) = self.clear_frame() {
            self.write_out(&sequence);
        }
    }

    /// Erases the frame that was actually drawn last, not one recomputed from
    /// the current state: the completion list may have shrunk or closed since.
    fn clear_frame(&mut self) -> Option<String> {
        self.clear_footer();
        let layout = self.drawn_layout.take()?;
        Some(self.live_clear_sequence(&layout))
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
            if self.footer_drawn {
                self.refresh_footer();
            }
        }
    }

    pub fn clear_phase(&mut self) {
        if self.phase.take().is_some() && self.footer_drawn {
            self.refresh_footer();
        }
    }

    pub fn tick(&mut self) {
        self.tick_count += 1;
        if self.footer_drawn && self.tick_count.is_multiple_of(5) {
            self.refresh_footer();
        }
    }

    /// Starts a turn: the status row stays on screen as a footer below the
    /// streamed answer until the turn ends.
    pub fn begin_turn(&mut self) {
        self.turn_active = true;
        self.stream_col = 0;
        self.markdown = MarkdownLite::new();
        self.draw_footer();
    }

    /// Ends a turn and removes the footer, leaving the cursor where the next
    /// live region should be drawn.
    pub fn end_turn(&mut self) {
        self.turn_active = false;
        self.clear_footer();
        if self.stream_col > 0 {
            self.write_out("\r\n");
            self.stream_col = 0;
        }
    }

    /// Repaints the footer in place, e.g. after the status text changed.
    pub fn refresh_footer(&mut self) {
        if !self.footer_drawn {
            return;
        }
        let width = self.terminal_width().max(1);
        let line = self.footer_line(width);
        self.write_out(&format!("\r{line}"));
    }

    fn footer_line(&self, width: usize) -> String {
        let mut text = String::from("\r");
        let mut used = 0usize;
        if let Some(phase) = &self.phase {
            let plain = format!(
                "{} {}… {}",
                spinner_frame(self.tick_count),
                phase.label,
                format_elapsed(phase.started.elapsed())
            );
            let phase_width: usize = plain.chars().map(char_width).sum();
            if phase_width + 3 < width {
                text.push_str(&paint(&plain, self.theme.accent));
                text.push_str(&paint(" · ", self.theme.dim));
                used += phase_width + 3;
                // Keep the `bg N` and `agents N` badges before the long
                // status so the phase line does not push them off a narrow
                // footer.
                let mut right_parts = self.status_right.clone();
                let mut badges: Vec<String> = Vec::new();
                let mut index = right_parts.len();
                while index > 0 {
                    index -= 1;
                    if !is_bg_badge(&right_parts[index]) {
                        continue;
                    }
                    let badge_width: usize = right_parts[index].chars().map(char_width).sum();
                    if used + badge_width + 3 > width {
                        break;
                    }
                    let badge = right_parts.remove(index);
                    used += badge_width + 3;
                    badges.insert(0, badge);
                }
                for badge in &badges {
                    text.push_str(&paint(badge, self.theme.dim));
                    text.push_str(&paint(" · ", self.theme.dim));
                }
                let remaining = width - used;
                let (status_line, status_width) =
                    self.status_line_with_right(remaining, &right_parts);
                text.push_str(&status_line);
                used += status_width;
            } else {
                let (mut clipped, mut clipped_width) = truncate_cells(&plain, width);
                let plain_width: usize = plain.chars().map(char_width).sum();
                if clipped_width < plain_width && width > 0 {
                    let (mut head, head_width) = truncate_cells(&plain, width - 1);
                    head.push('…');
                    clipped = head;
                    clipped_width = head_width + 1;
                }
                text.push_str(&paint(&clipped, self.theme.accent));
                used += clipped_width;
            }
        } else {
            let (status_line, status_width) = self.status_line_with_width(width);
            text.push_str(&status_line);
            used = status_width;
        }
        if used < width {
            text.push_str("\x1b[K");
        }
        text
    }

    fn draw_footer(&mut self) {
        if self.footer_drawn {
            return;
        }
        let width = self.terminal_width().max(1);
        self.footer_below = self.stream_col > 0;
        if self.footer_below {
            self.write_out("\r\n");
        }
        let line = self.footer_line(width);
        self.write_out(&line);
        self.footer_drawn = true;
    }

    fn clear_footer(&mut self) {
        if !self.footer_drawn {
            return;
        }
        let mut out = Vec::new();
        let _ = execute!(out, MoveToColumn(0), Clear(ClearType::FromCursorDown));
        if self.footer_below {
            let _ = execute!(out, MoveUp(1));
        }
        if self.stream_col > 0 {
            let _ = execute!(
                out,
                MoveRight(self.stream_col.min(u16::MAX as usize) as u16)
            );
        }
        self.write_out(&String::from_utf8_lossy(&out));
        self.footer_drawn = false;
    }

    /// Converts streamed text to terminal output and advances `stream_col`,
    /// including wrapping and the pending-wrap state of a full row.
    fn advance_stream(&mut self, text: &str, width: usize) -> String {
        let width = width.max(1);
        let mut col = self.stream_col;
        let mut out = String::new();
        for ch in text.chars() {
            if ch == '\n' {
                out.push_str("\r\n");
                col = 0;
                continue;
            }
            if ch == '\r' {
                out.push('\r');
                col = 0;
                continue;
            }
            let cell = char_width(ch);
            if cell == 0 {
                out.push(ch);
                continue;
            }
            if col >= width {
                col = 0;
            }
            if col + cell > width {
                col = 0;
            }
            out.push(ch);
            col += cell;
        }
        if col >= width {
            out.push_str("\r\n");
            col = 0;
        }
        self.stream_col = col;
        out
    }

    pub fn draw_live(&mut self) {
        if self.drawn_layout.is_some() {
            self.clear_live();
        }
        let sequence = self.draw_frame(self.terminal_width());
        self.write_out(&sequence);
    }

    fn draw_frame(&mut self, width: usize) -> String {
        let layout = self.live_layout(width);
        let sequence = self.live_draw_sequence(width);
        self.drawn_layout = Some(layout);
        sequence
    }

    /// The terminal width in cells.
    fn terminal_width(&self) -> usize {
        crossterm::terminal::size()
            .map(|(cols, _)| cols as usize)
            .unwrap_or(80)
            .max(1)
    }

    fn live_layout(&self, width: usize) -> LiveLayout {
        let width = width.max(1);
        let prompt = self.prompt.chars().count();
        let target = prompt + self.display_cursor();
        let display = self.display_input();
        let mut row = 0usize;
        let mut column = 0usize;
        let mut cursor = None;
        for (consumed, ch) in self.prompt.chars().chain(display.chars()).enumerate() {
            if consumed == target {
                cursor = Some((row, column.min(width - 1)));
            }
            if ch == '\n' {
                row += 1;
                column = 0;
                continue;
            }
            let cell = char_width(ch);
            if column + cell > width {
                row += 1;
                column = 0;
            }
            column += cell;
        }
        let (cursor_row, cursor_column) = cursor.unwrap_or((row, column.min(width - 1)));
        LiveLayout {
            cursor_row,
            cursor_column,
            rows: row + 1,
            end_column: column.min(width),
            overlay_rows: self.overlay_rows(),
        }
    }

    /// The escape sequence that erases a drawn live region and leaves the
    /// cursor on the status row.
    fn live_clear_sequence(&self, layout: &LiveLayout) -> String {
        let mut out = Vec::new();
        let _ = execute!(
            out,
            MoveUp((1 + layout.overlay_rows + layout.cursor_row).min(u16::MAX as usize) as u16),
            MoveToColumn(0),
            Clear(ClearType::FromCursorDown)
        );
        String::from_utf8_lossy(&out).into_owned()
    }

    /// The escape sequence that paints the completion overlay, the status row
    /// and the input area, leaving the cursor at its editing position.
    fn live_draw_sequence(&self, width: usize) -> String {
        let layout = self.live_layout(width);
        let mut text = String::from("\r");
        for line in self.overlay_lines(width) {
            text.push_str(&line);
            text.push_str("\x1b[K\r\n");
        }
        let (status_line, status_width) = self.status_line_with_width(width);
        text.push_str(&status_line);
        if status_width < width {
            text.push_str("\x1b[K");
        }
        text.push_str("\r\n");
        text.push_str(&paint(&self.prompt, self.theme.accent));
        if self.input.is_empty() {
            let prompt_width: usize = self.prompt.chars().map(char_width).sum();
            let hint = self.input_hint.as_deref().unwrap_or(PLACEHOLDER);
            let (placeholder, placeholder_width) =
                truncate_cells(hint, width.saturating_sub(prompt_width));
            if placeholder_width > 0 {
                text.push_str(&paint(&placeholder, self.theme.dim));
            }
        } else {
            text.push_str(&self.display_input().replace('\n', "\r\n"));
        }
        if layout.end_column < width {
            text.push_str("\x1b[K");
        }
        text.push('\r');
        let up = layout.rows - 1 - layout.cursor_row;
        if up > 0 {
            let mut out = Vec::new();
            let _ = execute!(out, MoveUp(up.min(u16::MAX as usize) as u16));
            text.push_str(&String::from_utf8_lossy(&out));
        }
        if layout.cursor_column > 0 {
            let mut out = Vec::new();
            let _ = execute!(
                out,
                MoveRight(layout.cursor_column.min(u16::MAX as usize) as u16)
            );
            text.push_str(&String::from_utf8_lossy(&out));
        }
        text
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

    fn status_line_with_width(&self, width: usize) -> (String, usize) {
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

    pub fn status_line(&self) -> String {
        self.status_line_with_width(self.terminal_width()).0
    }

    fn write_turn_line(&mut self, converted: &str) {
        self.clear_footer();
        if self.stream_col > 0 {
            self.write_out("\r\n");
            self.stream_col = 0;
        }
        self.write_out(&format!("{converted}\r\n"));
        self.draw_footer();
    }

    fn record_text(&mut self, text: &str) {
        for line in text.split('\n') {
            self.transcript.push(sanitize_line(line));
        }
    }

    fn record_stream(&mut self, rendered: &str) {
        if rendered.is_empty() {
            return;
        }
        let text = rendered.strip_suffix('\n').unwrap_or(rendered);
        for line in text.split('\n') {
            self.transcript.push(sanitize_line(line));
        }
    }

    pub fn print_line(&mut self, text: &str) {
        self.record_text(text);
        let converted = text.replace('\n', "\r\n");
        if self.turn_active {
            self.write_turn_line(&converted);
            return;
        }
        self.clear_live();
        self.write_out(&format!("{converted}\r\n"));
    }

    pub fn print_styled(&mut self, text: &str, color: Option<Rgb>) {
        self.record_text(text);
        let converted = text.replace('\n', "\r\n");
        if self.turn_active {
            self.write_turn_line(&paint(&converted, color));
            return;
        }
        self.clear_live();
        self.write_out(&format!("{}\r\n", paint(&converted, color)));
    }

    pub fn stream_chunk(&mut self, text: &str) {
        if self.turn_active {
            self.clear_footer();
            let rendered = self.markdown.feed(text, &self.theme);
            self.record_stream(&rendered);
            if !rendered.is_empty() {
                let width = self.terminal_width().max(1);
                let converted = self.advance_stream(&rendered, width);
                self.write_out(&converted);
            }
            self.draw_footer();
            return;
        }
        self.clear_live();
        let rendered = self.markdown.feed(text, &self.theme);
        self.record_stream(&rendered);
        let converted = rendered.replace('\n', "\r\n");
        self.write_out(&converted);
    }

    pub fn end_stream(&mut self) {
        if self.turn_active {
            self.clear_footer();
            let flushed = self.markdown.flush(&self.theme);
            self.record_stream(&flushed);
            if !flushed.is_empty() {
                let width = self.terminal_width().max(1);
                let converted = self.advance_stream(&flushed, width);
                self.write_out(&converted);
            }
            if self.stream_col > 0 {
                self.write_out("\r\n");
                self.stream_col = 0;
            }
            self.draw_footer();
            return;
        }
        let flushed = self.markdown.flush(&self.theme);
        self.record_stream(&flushed);
        if !flushed.is_empty() {
            self.write_out(&flushed.replace('\n', "\r\n"));
        }
    }

    pub fn confirm(&mut self, prompt: &str) -> bool {
        let had_footer = self.footer_drawn;
        self.clear_footer();
        self.clear_live();
        if self.raw {
            let _ = disable_raw_mode();
        }
        let mut out = stdout();
        let _ = write!(out, "{prompt} [y/N] ");
        let _ = out.flush();
        let mut line = String::new();
        let _ = stdin().read_line(&mut line);
        if self.raw {
            let _ = enable_raw_mode();
        }
        self.stream_col = 0;
        if had_footer {
            self.draw_footer();
        }
        matches!(line.trim().chars().next(), Some('y' | 'Y'))
    }

    pub fn ask_text(&mut self, prompt: &str) -> Option<String> {
        let had_footer = self.footer_drawn;
        self.clear_footer();
        self.clear_live();
        if self.raw {
            let _ = disable_raw_mode();
        }
        let mut out = stdout();
        let _ = write!(out, "{prompt}: ");
        let _ = out.flush();
        let mut line = String::new();
        let _ = stdin().read_line(&mut line);
        if self.raw {
            let _ = enable_raw_mode();
        }
        self.stream_col = 0;
        if had_footer {
            self.draw_footer();
        }
        let answer = line.trim().to_owned();
        if answer.is_empty() {
            None
        } else {
            Some(answer)
        }
    }

    fn chooser_lines(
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

    fn draw_chooser(
        &mut self,
        title: &str,
        message: &str,
        options: &[String],
        selected: usize,
        width: usize,
        highlights: Option<&[Vec<(usize, usize)>]>,
    ) -> usize {
        let lines = self.chooser_lines(title, message, options, selected, width, highlights);
        let mut out = String::new();
        for line in &lines {
            out.push_str(&format!("\r{line}\x1b[K\r\n"));
        }
        self.write_out(&out);
        lines.len()
    }

    fn clear_drawn(&mut self, lines: usize) {
        let mut out = Vec::new();
        let _ = execute!(
            out,
            MoveUp(lines.min(u16::MAX as usize) as u16),
            MoveToColumn(0),
            Clear(ClearType::FromCursorDown)
        );
        self.write_out(&String::from_utf8_lossy(&out));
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
        let had_footer = self.footer_drawn;
        self.clear_footer();
        self.clear_live();
        let width = self.terminal_width().max(1);
        let mut selected = 0usize;
        let mut drawn = self.draw_chooser(title, message, options, selected, width, highlights);
        let opened = Instant::now();
        let result = loop {
            let mut keys = Vec::new();
            let mut wait = Duration::from_millis(50);
            while event::poll(wait).unwrap_or(false) {
                if let Ok(Event::Key(key)) = event::read()
                    && key.kind != KeyEventKind::Release
                {
                    keys.push(key);
                    wait = Duration::from_millis(25);
                }
            }
            let Some(key) = keys.first().copied() else {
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
            self.clear_drawn(drawn);
            drawn = self.draw_chooser(title, message, options, selected, width, highlights);
        };
        self.clear_drawn(drawn);
        if had_footer {
            self.draw_footer();
        }
        result
    }

    fn picker_lines(&self, state: &PickerState, width: usize) -> Vec<String> {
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

    fn draw_picker(&mut self, state: &PickerState, width: usize) -> usize {
        let lines = self.picker_lines(state, width);
        let mut out = String::new();
        for line in &lines {
            out.push_str(&format!("\r{line}\x1b[K\r\n"));
        }
        self.write_out(&out);
        lines.len()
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
        let had_footer = self.footer_drawn;
        self.clear_footer();
        self.clear_live();
        let width = self.terminal_width().max(1);
        let mut state = PickerState::new(title, message, items, initial_query);
        let mut drawn = self.draw_picker(&state, width);
        let result = loop {
            let key = loop {
                if event::poll(Duration::from_millis(50)).unwrap_or(false) {
                    match event::read() {
                        Ok(Event::Key(key)) if key.kind != KeyEventKind::Release => break key,
                        _ => {}
                    }
                }
            };
            match state.apply(picker_action(&key)) {
                PickerOutcome::Cancelled => break None,
                PickerOutcome::Selected(index) => break Some(index),
                PickerOutcome::Continue => {
                    self.clear_drawn(drawn);
                    drawn = self.draw_picker(&state, width);
                }
            }
        };
        self.clear_drawn(drawn);
        if had_footer {
            self.draw_footer();
        }
        result
    }

    fn transcript_lines(&self, view: &TranscriptView, width: usize, height: usize) -> Vec<String> {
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
        let (cols, rows) = crossterm::terminal::size().unwrap_or((80, 24));
        let mut width = (cols as usize).max(1);
        let mut height = (rows as usize).max(1);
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
    }

    pub fn set_input_hint(&mut self, hint: &str) {
        self.input_hint = Some(hint.to_owned());
    }

    pub fn completion(&self) -> Option<&CompletionState> {
        self.completion.as_ref()
    }

    fn overlay_rows(&self) -> usize {
        self.completion
            .as_ref()
            .map(|state| state.items.len().min(COMPLETION_VISIBLE))
            .unwrap_or(0)
    }

    fn overlay_lines(&self, width: usize) -> Vec<String> {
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

    fn refresh_completion(&mut self) {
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
    fn expanded_input(&self) -> String {
        let mut text = String::with_capacity(self.input.len());
        for ch in self.input.chars() {
            match self.paste_block(ch) {
                Some(block) => text.push_str(&block.text),
                None => text.push(ch),
            }
        }
        text
    }

    fn display_input(&self) -> String {
        let mut out = String::with_capacity(self.input.len());
        for ch in self.input.chars() {
            match self.paste_block(ch) {
                Some(block) => out.push_str(&paste_label(block.id, block.lines, block.chars)),
                None => out.push(ch),
            }
        }
        out
    }

    fn display_cursor(&self) -> usize {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    fn type_text(tui: &mut Tui, text: &str) {
        for ch in text.chars() {
            tui.handle_key(key(KeyCode::Char(ch), KeyModifiers::NONE));
        }
    }

    #[test]
    fn stream_tracks_wrapping_and_normalizes_a_full_row() {
        let mut tui = Tui::new();
        let out = tui.advance_stream("абвгд", 5);
        assert_eq!(out, "абвгд\r\n");
        assert_eq!(tui.stream_col, 0);
        let out = tui.advance_stream("абвгде", 5);
        assert_eq!(out, "абвгде");
        assert_eq!(tui.stream_col, 1);
        let out = tui.advance_stream("a\nb", 8);
        assert_eq!(out, "a\r\nb");
        assert_eq!(tui.stream_col, 1);
    }

    #[test]
    fn transcript_records_printed_and_streamed_lines_without_ansi() {
        let mut tui = Tui::new();
        tui.print_line("first\nsecond");
        tui.print_styled("styled", Some((1, 2, 3)));
        tui.stream_chunk("stream ");
        tui.stream_chunk("line\nnext");
        tui.end_stream();
        assert_eq!(
            tui.transcript,
            vec!["first", "second", "styled", "stream line", "next"]
        );
    }

    #[test]
    fn transcript_lines_sanitize_controls_tabs_and_escapes() {
        let mut tui = Tui::new();
        tui.print_line("a\tb\rjunk\x1b[2~text\x1b]0;title\x07ok");
        tui.print_line("\x1b[2~real");
        assert_eq!(tui.transcript, vec!["a       bjunktextok", "real"]);
        let view = TranscriptView::new(&tui.transcript, 5, 3);
        assert!(
            view.rows
                .iter()
                .all(|row| row.chars().map(char_width).sum::<usize>() <= 5)
        );
        let lines = tui.transcript_lines(&view, 5, 3);
        let plain: Vec<String> = lines.iter().map(|line| strip_ansi(line)).collect();
        assert!(
            plain
                .iter()
                .all(|line| !line.contains('\t') && !line.contains('\r'))
        );
        assert!(plain.iter().any(|line| line.contains("a    ")));
    }

    #[test]
    fn transcript_view_wraps_scrolls_and_searches() {
        let lines: Vec<String> = (0..20)
            .map(|index| format!("line {index} needle"))
            .collect();
        let mut view = TranscriptView::new(&lines, 40, 5);
        assert_eq!(view.rows.len(), 20);
        assert_eq!(view.max_offset(), 15);
        view.offset = view.max_offset();
        view.scroll_up(5);
        assert_eq!(view.offset, 10);
        view.scroll_down(100);
        assert_eq!(view.offset, 15);
        view.jump_to(10);
        assert_eq!(view.offset, 8);
        view.offset = 15;
        view.query = "NEEDLE".to_owned();
        view.refresh_matches();
        assert_eq!(view.matches, (0..20).collect::<Vec<_>>());
        assert_eq!(view.active, Some(15));
        assert_eq!(view.offset, 13);
        view.step_match(-1);
        assert_eq!(view.active, Some(14));
        view.step_match(1);
        assert_eq!(view.active, Some(15));
        view.step_match(10);
        assert_eq!(view.active, Some(5));
        view.query = "nothing".to_owned();
        view.refresh_matches();
        assert!(view.matches.is_empty());
        assert_eq!(view.active, None);
    }

    #[test]
    fn pager_keys_scroll_search_and_close() {
        let lines: Vec<String> = (0..30).map(|index| format!("row {index}")).collect();
        let mut view = TranscriptView::new(&lines, 20, 5);
        view.offset = view.max_offset();
        fn press(view: &mut TranscriptView, code: KeyCode, mods: KeyModifiers) -> PagerOutcome {
            apply_pager_key(&key(code, mods), view)
        }
        assert_eq!(
            press(&mut view, KeyCode::PageUp, KeyModifiers::NONE),
            PagerOutcome::Continue
        );
        assert_eq!(view.offset, 20);
        assert_eq!(
            press(&mut view, KeyCode::Home, KeyModifiers::NONE),
            PagerOutcome::Continue
        );
        assert_eq!(view.offset, 0);
        assert_eq!(
            press(&mut view, KeyCode::End, KeyModifiers::NONE),
            PagerOutcome::Continue
        );
        assert_eq!(view.offset, 25);
        assert_eq!(
            press(&mut view, KeyCode::Up, KeyModifiers::NONE),
            PagerOutcome::Continue
        );
        assert_eq!(view.offset, 24);
        assert_eq!(
            press(&mut view, KeyCode::Down, KeyModifiers::NONE),
            PagerOutcome::Continue
        );
        assert_eq!(view.offset, 25);
        assert_eq!(
            press(&mut view, KeyCode::PageUp, KeyModifiers::NONE),
            PagerOutcome::Continue
        );
        assert_eq!(view.offset, 20);
        assert_eq!(
            press(&mut view, KeyCode::PageDown, KeyModifiers::NONE),
            PagerOutcome::Continue
        );
        assert_eq!(view.offset, 25);
        assert_eq!(
            press(&mut view, KeyCode::Char('/'), KeyModifiers::NONE),
            PagerOutcome::Continue
        );
        assert!(view.searching);
        assert_eq!(
            press(&mut view, KeyCode::Char('2'), KeyModifiers::NONE),
            PagerOutcome::Continue
        );
        assert_eq!(view.query, "2");
        assert_eq!(
            view.matches,
            vec![2, 12, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29]
        );
        assert_eq!(view.active, Some(7));
        assert_eq!(
            press(&mut view, KeyCode::Char('9'), KeyModifiers::NONE),
            PagerOutcome::Continue
        );
        assert_eq!(view.query, "29");
        assert_eq!(view.matches, vec![29]);
        assert_eq!(
            press(&mut view, KeyCode::Backspace, KeyModifiers::NONE),
            PagerOutcome::Continue
        );
        assert_eq!(view.query, "2");
        assert_eq!(
            press(&mut view, KeyCode::Enter, KeyModifiers::NONE),
            PagerOutcome::Continue
        );
        assert!(!view.searching);
        assert_eq!(view.query, "2");
        let active = view.active_row();
        assert_eq!(
            press(&mut view, KeyCode::Char('n'), KeyModifiers::NONE),
            PagerOutcome::Continue
        );
        assert_ne!(view.active_row(), active);
        let active = view.active_row();
        assert_eq!(
            press(&mut view, KeyCode::Char('т'), KeyModifiers::NONE),
            PagerOutcome::Continue
        );
        assert_ne!(view.active_row(), active);
        let active = view.active_row();
        assert_eq!(
            press(&mut view, KeyCode::Char('N'), KeyModifiers::NONE),
            PagerOutcome::Continue
        );
        assert_ne!(view.active_row(), active);
        let active = view.active_row();
        assert_eq!(
            press(&mut view, KeyCode::Char('Т'), KeyModifiers::NONE),
            PagerOutcome::Continue
        );
        assert_ne!(view.active_row(), active);
        assert_eq!(
            press(&mut view, KeyCode::Char('а'), KeyModifiers::CONTROL),
            PagerOutcome::Continue
        );
        assert!(view.searching);
        assert_eq!(view.query, "");
        assert_eq!(
            press(&mut view, KeyCode::Char('с'), KeyModifiers::CONTROL),
            PagerOutcome::Close
        );
        assert!(view.searching);
        assert_eq!(
            press(&mut view, KeyCode::Esc, KeyModifiers::NONE),
            PagerOutcome::Continue
        );
        assert!(!view.searching);
        assert_eq!(
            press(&mut view, KeyCode::Esc, KeyModifiers::NONE),
            PagerOutcome::Close
        );
        assert_eq!(
            press(&mut view, KeyCode::Char('й'), KeyModifiers::NONE),
            PagerOutcome::Close
        );
        assert_eq!(
            press(&mut view, KeyCode::Char('c'), KeyModifiers::CONTROL),
            PagerOutcome::Close
        );
    }
    #[test]
    fn page_keys_and_ctrl_f_open_the_transcript() {
        let mut tui = Tui::new();
        assert_eq!(
            tui.handle_key(key(KeyCode::PageUp, KeyModifiers::NONE)),
            InputAction::Browse {
                search: false,
                scroll_up: true
            }
        );
        assert_eq!(
            tui.handle_key(key(KeyCode::PageDown, KeyModifiers::NONE)),
            InputAction::Browse {
                search: false,
                scroll_up: false
            }
        );
        assert_eq!(
            tui.handle_key(key(KeyCode::Char('f'), KeyModifiers::CONTROL)),
            InputAction::Browse {
                search: true,
                scroll_up: false
            }
        );
    }

    #[test]
    fn ctrl_shortcuts_follow_the_physical_key_on_the_russian_layout() {
        assert_eq!(
            ctrl_letter(&key(KeyCode::Char('а'), KeyModifiers::CONTROL)),
            Some('f')
        );
        assert_eq!(
            ctrl_letter(&key(KeyCode::Char('А'), KeyModifiers::CONTROL)),
            Some('f')
        );
        assert_eq!(
            ctrl_letter(&key(KeyCode::Char('с'), KeyModifiers::CONTROL)),
            Some('c')
        );
        assert_eq!(
            ctrl_letter(&key(KeyCode::Char('f'), KeyModifiers::NONE)),
            None
        );
        let mut tui = Tui::new();
        assert_eq!(
            tui.handle_key(key(KeyCode::Char('а'), KeyModifiers::CONTROL)),
            InputAction::Browse {
                search: true,
                scroll_up: false
            }
        );
        type_text(&mut tui, "two words");
        tui.handle_key(key(KeyCode::Char('ц'), KeyModifiers::CONTROL));
        assert_eq!(tui.input, "two ");
        assert_eq!(
            tui.handle_key(key(KeyCode::Char('с'), KeyModifiers::CONTROL)),
            InputAction::Exit
        );
    }

    #[test]
    fn transcript_view_wraps_long_and_empty_lines() {
        let view = TranscriptView::new(&["abcdefghij".to_owned()], 4, 3);
        assert_eq!(view.rows, vec!["abcd", "efgh", "ij"]);
        let view = TranscriptView::new(&["".to_owned()], 10, 3);
        assert_eq!(view.rows, vec![""]);
        let view = TranscriptView::new(&["日".to_owned()], 1, 3);
        assert_eq!(view.rows, vec![" "]);
    }

    #[test]
    fn parses_hex_colors_and_builds_theme() {
        assert_eq!(parse_hex("#1a2B3c"), Some((0x1a, 0x2b, 0x3c)));
        assert_eq!(parse_hex("bad"), None);
        let mut map = HashMap::new();
        map.insert("TKING_THEME_FOREGROUND".to_owned(), "#ffffff".to_owned());
        map.insert("TKING_THEME_ANSI_4".to_owned(), "#0000ff".to_owned());
        let theme = Theme::from_map(&map);
        assert_eq!(theme.fg, Some((255, 255, 255)));
        assert_eq!(theme.accent, Some((0, 0, 255)));
        assert_eq!(theme.keyword, Some((0, 0, 255)));
        assert_eq!(theme.string, Some((0, 0, 255)));
        assert_eq!(theme.number, Some((0, 0, 255)));
        map.insert("TKING_THEME_ANSI_5".to_owned(), "#ff00ff".to_owned());
        map.insert("TKING_THEME_ANSI_2".to_owned(), "#00ff00".to_owned());
        map.insert("TKING_THEME_ANSI_6".to_owned(), "#00ffff".to_owned());
        let theme = Theme::from_map(&map);
        assert_eq!(theme.keyword, Some((255, 0, 255)));
        assert_eq!(theme.string, Some((0, 255, 0)));
        assert_eq!(theme.number, Some((0, 255, 255)));
        assert_eq!(paint("x", Some((1, 2, 3))), "\x1b[38;2;1;2;3mx\x1b[0m");
    }

    #[test]
    fn enter_submits_and_shift_enter_inserts_newline() {
        let mut tui = Tui::new();
        type_text(&mut tui, "hello");
        tui.handle_key(key(KeyCode::Enter, KeyModifiers::SHIFT));
        type_text(&mut tui, "world");
        assert_eq!(tui.input, "hello\nworld");
        let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(action, InputAction::Submit("hello\nworld".to_owned()));
        assert_eq!(tui.input, "");
    }

    #[test]
    fn history_navigation_restores_the_draft() {
        let mut tui = Tui::new();
        type_text(&mut tui, "first");
        tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
        type_text(&mut tui, "second");
        tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
        type_text(&mut tui, "draft");
        tui.handle_key(key(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(tui.input, "second");
        tui.handle_key(key(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(tui.input, "first");
        tui.handle_key(key(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(tui.input, "second");
        tui.handle_key(key(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(tui.input, "draft");
    }

    #[test]
    fn history_persists_last_200_entries_to_disk() {
        let dir = std::env::temp_dir().join(format!("tking-agent-history-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("history");
        let mut entries: Vec<String> = (0..250).map(|index| format!("cmd {index}")).collect();
        entries.push("multi\nline".to_owned());
        save_history(&path, &entries).unwrap();
        let loaded = load_history(&path);
        assert_eq!(loaded.len(), 200);
        assert_eq!(loaded.first().unwrap(), "cmd 51");
        assert_eq!(loaded.last().unwrap(), "multi\nline");

        let mut tui = Tui::new();
        tui.history_path = path.clone();
        tui.raw = true;
        type_text(&mut tui, "saved-input");
        tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
        let saved = load_history(&path);
        assert_eq!(saved.last().unwrap(), "saved-input");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_live_region_stays_on_the_status_row_while_typing() {
        let mut tui = Tui::new();
        tui.status = "agent status".to_owned();
        for ch in "ыыыыы".chars() {
            tui.handle_key(key(KeyCode::Char(ch), KeyModifiers::NONE));
            let clear = tui.live_clear_sequence(&tui.live_layout(80));
            assert!(
                clear.contains("\x1b[1A"),
                "the clear moves up one row to the status line: {clear:?}"
            );
            assert!(
                !clear.contains("\x1b[2A"),
                "the clear must not climb above the status line: {clear:?}"
            );
            let draw = tui.live_draw_sequence(80);
            assert!(
                !draw.contains("\x1b[1A"),
                "draw stays on its rows: {draw:?}"
            );
        }
    }

    #[test]
    fn live_layout_tracks_wrapped_and_multiline_input() {
        let mut tui = Tui::new();
        type_text(&mut tui, "привет");
        let layout = tui.live_layout(80);
        assert_eq!((layout.cursor_row, layout.cursor_column), (0, 8));
        assert_eq!(layout.rows, 1);

        tui.input = "1234567890123".to_owned();
        tui.cursor = 13;
        let layout = tui.live_layout(10);
        assert_eq!((layout.cursor_row, layout.cursor_column), (1, 5));
        assert_eq!(layout.rows, 2);
        assert!(
            tui.live_clear_sequence(&tui.live_layout(10))
                .contains("\x1b[2A")
        );

        tui.input = "ab\ncd".to_owned();
        tui.cursor = 5;
        let layout = tui.live_layout(80);
        assert_eq!((layout.cursor_row, layout.cursor_column), (1, 2));
        assert_eq!(layout.rows, 2);
        tui.cursor = 1;
        let layout = tui.live_layout(80);
        assert_eq!((layout.cursor_row, layout.cursor_column), (0, 3));
        assert!(
            tui.live_clear_sequence(&tui.live_layout(80))
                .contains("\x1b[1A")
        );
        assert!(tui.live_draw_sequence(80).contains("\x1b[1A"));
    }

    #[test]
    fn status_is_truncated_by_cells_not_chars() {
        let mut tui = Tui::new();
        tui.status = "日本語のステータス".to_owned();
        let (line, width) = tui.status_line_with_width(9);
        assert_eq!(width, 8);
        assert_eq!(line, "日本語の");
    }

    #[test]
    fn status_compresses_the_right_side_on_narrow_width() {
        let mut tui = Tui::new();
        tui.status = "agent 0.2.0 · p/m · exec".to_owned();
        tui.status_right = vec![
            "tokens 10/20".to_owned(),
            "$0.0010".to_owned(),
            "pane 2".to_owned(),
            "cwd tking".to_owned(),
            "todo 1/3".to_owned(),
        ];
        let full = tui.status_right.join(" · ");
        let expected_width = tui.status.chars().count() + 1 + full.chars().count();
        let (line, width) = tui.status_line_with_width(expected_width);
        assert_eq!(width, expected_width);
        assert!(line.contains(&full));

        let (line, width) = tui.status_line_with_width(expected_width - 5);
        assert!(width <= expected_width - 5);
        assert!(line.contains("agent 0.2.0 · p/m · exec"));
        assert!(!line.contains("tokens 10/20"), "{line}");
        assert!(line.contains("cwd tking"), "{line}");

        let (line, width) = tui.status_line_with_width(10);
        assert_eq!(width, 10);
        assert_eq!(line, "agent 0.2.");
    }

    #[test]
    fn plan_mode_is_highlighted_in_the_status() {
        let mut tui = Tui::new();
        tui.theme.accent = Some((0, 0, 255));
        tui.theme.dim = Some((128, 128, 128));
        tui.status = "agent 0.2.0 · p/m · PLAN".to_owned();
        tui.status_plan = true;
        let (line, _) = tui.status_line_with_width(80);
        assert!(line.contains("\x1b[38;2;0;0;255mPLAN\x1b[0m"), "{line}");
    }

    #[test]
    fn footer_shows_phase_and_survives_a_narrow_terminal() {
        let mut tui = Tui::new();
        tui.status = "agent 0.2.0 · p/m · exec".to_owned();
        let plain = tui.footer_line(80);
        assert!(plain.contains("agent 0.2.0"));
        tui.set_phase("running shell");
        let with_phase = tui.footer_line(80);
        assert!(with_phase.contains("running shell…"), "{with_phase}");
        assert!(with_phase.contains("agent 0.2.0"), "{with_phase}");
        let narrow = tui.footer_line(5);
        assert!(narrow.contains("running") || narrow.contains('…'));
        tui.clear_phase();
        assert!(!tui.footer_line(80).contains("running shell"));
        let mut tui = Tui::new();
        tui.input = "hi".to_owned();
        tui.cursor = 2;
        for width in 0..5 {
            let _ = tui.live_draw_sequence(width);
            let _ = tui.live_clear_sequence(&tui.live_layout(width));
            let _ = tui.footer_line(width);
            let _ = tui.status_line_with_width(width);
        }
    }

    #[test]
    fn footer_keeps_background_badge_before_the_status_during_a_phase() {
        let mut tui = Tui::new();
        tui.status = "agent 0.3.2 · fixture2/fixture-model-2 · exec".to_owned();
        tui.status_right = vec![
            "tokens 10/20".to_owned(),
            "$0.0010".to_owned(),
            "pane 2".to_owned(),
            "tking".to_owned(),
            "todo 1/3".to_owned(),
            "bg 1".to_owned(),
            "agents 2".to_owned(),
        ];
        tui.set_phase("thinking");
        let line = tui.footer_line(70);
        let badge = line.find("bg 1").unwrap_or_else(|| panic!("{line}"));
        let agents = line.find("agents 2").unwrap_or_else(|| panic!("{line}"));
        let status = line.find("agent 0.3.2").unwrap_or_else(|| panic!("{line}"));
        assert!(line.contains("thinking…"), "{line}");
        assert!(badge < status, "{line}");
        assert!(agents < status, "{line}");
        assert!(badge < agents, "{line}");
        assert_eq!(line.matches("bg 1").count(), 1, "{line}");
        assert_eq!(line.matches("agents 2").count(), 1, "{line}");
        tui.clear_phase();
        let idle = tui.footer_line(140);
        assert!(idle.contains("bg 1"), "{idle}");
        assert!(idle.contains("agents 2"), "{idle}");
        assert!(
            idle.find("bg 1").unwrap() > idle.find("agent 0.3.2").unwrap(),
            "{idle}"
        );
    }

    #[test]
    fn editing_and_escape_work() {
        let mut tui = Tui::new();
        type_text(&mut tui, "abc");
        tui.handle_key(key(KeyCode::Left, KeyModifiers::NONE));
        tui.handle_key(key(KeyCode::Backspace, KeyModifiers::NONE));
        assert_eq!(tui.input, "ac");
        assert_eq!(tui.cursor, 1);
        tui.handle_key(key(KeyCode::Delete, KeyModifiers::NONE));
        assert_eq!(tui.input, "a");
        assert_eq!(
            tui.handle_key(key(KeyCode::Esc, KeyModifiers::NONE)),
            InputAction::None
        );
        assert_eq!(tui.input, "");
        assert_eq!(
            tui.handle_key(key(KeyCode::Esc, KeyModifiers::NONE)),
            InputAction::Cancel
        );
        assert_eq!(
            tui.handle_key(key(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            InputAction::Exit
        );
    }

    #[test]
    fn word_and_line_editing_shortcuts_work() {
        let mut tui = Tui::new();
        type_text(&mut tui, "one two three");
        tui.handle_key(key(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(tui.input, "one two ");
        tui.handle_key(key(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(tui.input, "one ");
        tui.handle_key(key(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(tui.input, "");

        type_text(&mut tui, "alpha beta gamma");
        for _ in 0..2 {
            tui.handle_key(key(KeyCode::Left, KeyModifiers::CONTROL));
        }
        assert_eq!(tui.cursor, 6, "cursor lands at the start of `beta`");
        tui.handle_key(key(KeyCode::Right, KeyModifiers::CONTROL));
        assert_eq!(tui.cursor, 10, "cursor lands at the end of `beta`");
        tui.handle_key(key(KeyCode::Home, KeyModifiers::NONE));
        tui.handle_key(key(KeyCode::Char('k'), KeyModifiers::CONTROL));
        assert_eq!(tui.input, "");

        type_text(&mut tui, "first line\nsecond");
        tui.handle_key(key(KeyCode::Left, KeyModifiers::CONTROL));
        tui.handle_key(key(KeyCode::Left, KeyModifiers::CONTROL));
        assert_eq!(tui.cursor, 11);
        tui.handle_key(key(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(tui.input, "first line\nsecond");
    }

    #[test]
    fn multiline_up_and_down_move_the_cursor_before_history() {
        let mut tui = Tui::new();
        type_text(&mut tui, "old");
        tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
        type_text(&mut tui, "ab");
        tui.handle_key(key(KeyCode::Enter, KeyModifiers::SHIFT));
        type_text(&mut tui, "cd");
        assert_eq!(tui.input, "ab\ncd");
        tui.handle_key(key(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(tui.cursor, 2, "moved to the end of the first line");
        assert_eq!(tui.input, "ab\ncd");
        tui.handle_key(key(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(tui.input, "old", "at the first line Up goes to history");
        tui.input = "ab\ncd".to_owned();
        tui.cursor = 0;
        tui.handle_key(key(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(tui.cursor, 3, "moved to the start of the second line");
        tui.handle_key(key(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(tui.cursor, 5);
    }

    #[test]
    fn completion_filters_commands_accepts_and_closes() {
        let mut tui = Tui::new();
        tui.providers = vec!["openai".to_owned(), "starimg".to_owned()];
        tui.sessions = vec![("abc123".to_owned(), "fix the bug".to_owned())];
        type_text(&mut tui, "/");
        let state = tui.completion().unwrap();
        assert_eq!(state.items.len(), slash::COMMANDS.len());
        assert_eq!(state.span, (0, 1));
        type_text(&mut tui, "mo");
        let state = tui.completion().unwrap();
        assert_eq!(state.items.len(), 1);
        assert_eq!(state.items[0].label, "/model");
        tui.handle_key(key(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(tui.input, "/model ");
        let state = tui.completion().unwrap();
        assert_eq!(state.items.len(), 2);
        assert_eq!(state.selected, 0);
        tui.handle_key(key(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(tui.completion().unwrap().selected, 1);
        tui.handle_key(key(KeyCode::Up, KeyModifiers::NONE));
        tui.handle_key(key(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(tui.completion().unwrap().selected, 1);
        tui.handle_key(key(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(tui.input, "/model starimg");
        assert!(tui.completion().is_some());
        let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(action, InputAction::Submit("/model starimg".to_owned()));

        type_text(&mut tui, "/resume ab");
        let state = tui.completion().unwrap();
        assert_eq!(state.items[0].label, "abc123");
        tui.handle_key(key(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(tui.input, "/resume abc123");
        let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(action, InputAction::Submit("/resume abc123".to_owned()));

        type_text(&mut tui, "/fork ab");
        let state = tui.completion().unwrap();
        assert_eq!(state.items[0].label, "abc123");
        tui.handle_key(key(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(tui.input, "/fork abc123");
        let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(action, InputAction::Submit("/fork abc123".to_owned()));

        type_text(&mut tui, "/mod");
        assert!(tui.completion().is_some());
        tui.handle_key(key(KeyCode::Esc, KeyModifiers::NONE));
        assert!(tui.completion().is_none());
        assert_eq!(tui.input, "/mod");
        tui.handle_key(key(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(tui.input, "");
    }

    #[test]
    fn completion_lists_profiles_before_providers_for_model() {
        let mut tui = Tui::new();
        tui.profiles = vec!["smol".to_owned()];
        tui.providers = vec!["openai".to_owned()];
        type_text(&mut tui, "/model ");
        let state = tui.completion().unwrap();
        assert_eq!(state.items.len(), 2);
        assert_eq!(state.items[0].label, "smol");
        assert_eq!(state.items[0].detail, "profile");
        assert_eq!(state.items[1].label, "openai");
        assert_eq!(state.items[1].detail, "provider");
        type_text(&mut tui, "s");
        let state = tui.completion().unwrap();
        assert_eq!(state.items.len(), 1);
        assert_eq!(state.items[0].label, "smol");
    }

    #[test]
    fn completion_includes_custom_commands() {
        let mut tui = Tui::new();
        tui.custom_commands = vec![slash::CustomCommand {
            name: "review".to_owned(),
            description: "Review changes".to_owned(),
            template: "Look at $ARGUMENTS".to_owned(),
        }];
        type_text(&mut tui, "/rev");
        let state = tui.completion().unwrap();
        assert_eq!(state.items.len(), 1);
        assert_eq!(state.items[0].label, "/review");
        assert_eq!(state.items[0].detail, "Review changes");
        tui.handle_key(key(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(tui.input, "/review ");
    }

    #[test]
    fn overlay_rows_extend_the_live_region_above_the_status() {
        let mut tui = Tui::new();
        type_text(&mut tui, "/");
        let layout = tui.live_layout(80);
        assert_eq!(layout.overlay_rows, COMPLETION_VISIBLE);
        let draw = tui.live_draw_sequence(80);
        assert!(draw.contains("/model"), "{draw}");
        let clear = tui.live_clear_sequence(&layout);
        assert!(
            clear.contains(&format!("\x1b[{}A", 1 + layout.overlay_rows)),
            "{clear:?}"
        );
        tui.input = "/model ".to_owned();
        tui.cursor = 7;
        tui.providers = vec!["a".to_owned()];
        tui.refresh_completion();
        let layout = tui.live_layout(80);
        assert_eq!(layout.overlay_rows, 1);
        let draw = tui.live_draw_sequence(80);
        assert!(draw.contains("provider"), "{draw}");
    }

    #[test]
    fn clear_erases_the_overlay_rows_that_were_actually_drawn() {
        let mut tui = Tui::new();
        type_text(&mut tui, "/");
        let draw = tui.draw_frame(80);
        assert!(draw.contains("/model"), "{draw}");
        assert_eq!(tui.drawn_layout.unwrap().overlay_rows, COMPLETION_VISIBLE);

        // The list shrinks after a filter narrows it.
        type_text(&mut tui, "mo");
        assert_eq!(tui.live_layout(80).overlay_rows, 1);
        let clear = tui.clear_frame().unwrap();
        assert!(
            clear.contains(&format!("\x1b[{}A", 1 + COMPLETION_VISIBLE)),
            "the clear must cover the six rows drawn earlier: {clear:?}"
        );

        // Esc closes the list; the next clear still erases the one-row frame.
        let _ = tui.draw_frame(80);
        tui.handle_key(key(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(tui.live_layout(80).overlay_rows, 0);
        let clear = tui.clear_frame().unwrap();
        assert!(clear.contains("\x1b[2A"), "{clear:?}");
        assert!(tui.drawn_layout.is_none());
    }

    #[test]
    fn enter_sends_while_the_completion_list_is_open() {
        let mut tui = Tui::new();
        tui.providers = vec!["openai".to_owned(), "starimg".to_owned()];
        type_text(&mut tui, "/model");
        assert!(tui.completion().is_some());
        let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(action, InputAction::Submit("/model".to_owned()));
        assert!(tui.completion().is_none());

        type_text(&mut tui, "/model ");
        assert_eq!(tui.completion().unwrap().items.len(), 2);
        let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(action, InputAction::Submit("/model ".to_owned()));
    }

    #[test]
    fn chooser_highlights_search_matches() {
        let mut tui = Tui::new();
        tui.theme.accent = Some((0, 0, 255));
        let options = vec![
            "123 · a NEEDLE in text".to_owned(),
            "456 · unrelated".to_owned(),
        ];
        let highlights = vec![crate::find_ci_matches(&options[0], "needle"), Vec::new()];
        let lines = tui.chooser_lines(
            "Resume session",
            "Sessions matching `needle`",
            &options,
            1,
            80,
            Some(&highlights),
        );
        let matched = lines.iter().find(|line| line.contains("123 ·")).unwrap();
        assert!(
            matched.contains(&paint_bold("NEEDLE", tui.theme.accent)),
            "{matched}"
        );
        let unrelated = lines.iter().find(|line| line.contains("456 ·")).unwrap();
        assert!(!unrelated.contains("\x1b[1"), "{unrelated}");

        let selected_lines = tui.chooser_lines(
            "Resume session",
            "Choose",
            &options,
            0,
            80,
            Some(&highlights),
        );
        let selected = selected_lines
            .iter()
            .find(|line| line.contains("123 ·"))
            .unwrap();
        assert!(
            selected.starts_with(&paint("▸ 1. ", tui.theme.accent)),
            "{selected}"
        );
    }

    #[test]
    fn picker_filters_case_insensitively_and_keeps_all_on_empty_query() {
        let items = vec![
            PickerItem {
                label: "123 · Auth cleanup".to_owned(),
                filter: "123 Auth cleanup fix login".to_owned(),
            },
            PickerItem {
                label: "456 · Docs".to_owned(),
                filter: "456 Docs write readme".to_owned(),
            },
        ];
        assert_eq!(filter_picker(&items, ""), vec![0, 1]);
        assert_eq!(filter_picker(&items, "  "), vec![0, 1]);
        assert_eq!(filter_picker(&items, "LOGIN"), vec![0]);
        assert_eq!(filter_picker(&items, "docs"), vec![1]);
        assert!(filter_picker(&items, "missing").is_empty());
    }

    #[test]
    fn picker_keys_map_typing_navigation_and_cancel() {
        assert_eq!(
            picker_action(&key(KeyCode::Char('a'), KeyModifiers::NONE)),
            PickerAction::Char('a')
        );
        assert_eq!(
            picker_action(&key(KeyCode::Backspace, KeyModifiers::NONE)),
            PickerAction::Backspace
        );
        assert_eq!(
            picker_action(&key(KeyCode::Char('u'), KeyModifiers::CONTROL)),
            PickerAction::Clear
        );
        assert_eq!(
            picker_action(&key(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            PickerAction::Cancel
        );
        assert_eq!(
            picker_action(&key(KeyCode::Esc, KeyModifiers::NONE)),
            PickerAction::Cancel
        );
        assert_eq!(
            picker_action(&key(KeyCode::Enter, KeyModifiers::NONE)),
            PickerAction::Confirm
        );
        assert_eq!(
            picker_action(&key(KeyCode::Up, KeyModifiers::NONE)),
            PickerAction::Up
        );
        assert_eq!(
            picker_action(&key(KeyCode::Down, KeyModifiers::NONE)),
            PickerAction::Down
        );
        assert_eq!(
            picker_action(&key(KeyCode::PageUp, KeyModifiers::NONE)),
            PickerAction::PageUp
        );
        assert_eq!(
            picker_action(&key(KeyCode::PageDown, KeyModifiers::NONE)),
            PickerAction::PageDown
        );
        assert_eq!(
            picker_action(&key(KeyCode::Char('a'), KeyModifiers::CONTROL)),
            PickerAction::None
        );
        assert_eq!(
            picker_action(&key(KeyCode::Char('г'), KeyModifiers::CONTROL)),
            PickerAction::Clear
        );
        assert_eq!(
            picker_action(&key(KeyCode::Char('с'), KeyModifiers::CONTROL)),
            PickerAction::Cancel
        );
        assert_eq!(
            picker_action(&key(KeyCode::Tab, KeyModifiers::NONE)),
            PickerAction::None
        );
    }

    #[test]
    fn picker_state_moves_wraps_clamps_and_refilters() {
        let items: Vec<PickerItem> = (0..12)
            .map(|i| PickerItem {
                label: format!("{i} · session {i}"),
                filter: format!("{i} session {i}"),
            })
            .collect();
        let mut state = PickerState::new("Sessions", "", &items, "");
        assert_eq!(state.apply(PickerAction::Up), PickerOutcome::Continue);
        assert_eq!(state.selected, 11);
        state.apply(PickerAction::Down);
        assert_eq!(state.selected, 0);
        for _ in 0..11 {
            state.apply(PickerAction::Down);
        }
        assert_eq!(state.selected, 11);
        state.apply(PickerAction::PageUp);
        assert_eq!(state.selected, 1);
        state.apply(PickerAction::PageDown);
        assert_eq!(state.selected, 11);

        state.apply(PickerAction::Backspace);
        assert_eq!(
            state.selected, 11,
            "empty backspace must not move selection"
        );
        state.apply(PickerAction::Clear);
        assert_eq!(state.selected, 11, "empty clear must not move selection");

        for ch in "session 1".chars() {
            state.apply(PickerAction::Char(ch));
        }
        assert_eq!(state.query, "session 1");
        assert_eq!(state.selected, 0);
        assert_eq!(state.filtered, vec![1, 10, 11]);
        state.selected = 2;
        assert_eq!(
            state.apply(PickerAction::Confirm),
            PickerOutcome::Selected(11)
        );
        state.apply(PickerAction::Backspace);
        assert_eq!(state.query, "session ");
        assert_eq!(state.selected, 0);
        assert_eq!(state.filtered.len(), 12);

        state.query = "zzz".to_owned();
        state.refilter();
        assert!(state.filtered.is_empty());
        assert_eq!(state.apply(PickerAction::Confirm), PickerOutcome::Continue);
        assert_eq!(state.apply(PickerAction::Up), PickerOutcome::Continue);
        assert_eq!(state.selected, 0);
        assert_eq!(state.apply(PickerAction::Cancel), PickerOutcome::Cancelled);
    }

    #[test]
    fn picker_lines_show_filter_selection_highlight_and_window() {
        let mut tui = Tui::new();
        tui.theme.accent = Some((0, 0, 255));
        let items: Vec<PickerItem> = (0..15)
            .map(|i| PickerItem {
                label: format!("{i} · session {i}"),
                filter: format!("{i} session {i}"),
            })
            .collect();

        let mut state = PickerState::new("Sessions", "type to filter", &items, "");
        let lines = tui.picker_lines(&state, 80);
        assert!(lines.iter().any(|line| line.contains("Sessions")));
        assert!(lines.iter().any(|line| line.contains("filter: ")));
        let first = lines
            .iter()
            .find(|line| line.contains("0 · session 0"))
            .unwrap();
        assert!(first.starts_with(&paint("▸ ", tui.theme.accent)));
        assert!(lines.iter().any(|line| line.contains("… 5 below")));
        assert!(!lines.iter().any(|line| line.contains("14 · session 14")));

        state.selected = 12;
        let lines = tui.picker_lines(&state, 80);
        assert!(lines.iter().any(|line| line.contains("… 3 above")));
        assert!(lines.iter().any(|line| line.contains("… 2 below")));
        let selected = lines
            .iter()
            .find(|line| line.contains("12 · session 12"))
            .unwrap();
        assert!(selected.starts_with(&paint("▸ ", tui.theme.accent)));

        let mut state = PickerState::new("Sessions", "", &items, "SESSION 1");
        assert_eq!(state.filtered, vec![1, 10, 11, 12, 13, 14]);
        state.selected = 5;
        let lines = tui.picker_lines(&state, 80);
        assert!(
            lines
                .iter()
                .any(|line| line.contains("filter: ") && line.contains("SESSION 1"))
        );
        let highlighted = lines.iter().find(|line| line.contains("10 · ")).unwrap();
        assert!(
            highlighted.contains(&paint_bold("session 1", tui.theme.accent)),
            "{highlighted}"
        );

        let state = PickerState::new("Sessions", "", &items, "zzz");
        let lines = tui.picker_lines(&state, 80);
        assert!(lines.iter().any(|line| line.contains("no matches")));
    }

    #[test]
    fn chooser_key_actions_map_arrows_enter_esc_and_digits() {
        assert_eq!(choose_action(KeyCode::Up, 0, 3), ChooseAction::Up);
        assert_eq!(choose_action(KeyCode::Down, 0, 3), ChooseAction::Down);
        assert_eq!(choose_action(KeyCode::Enter, 0, 3), ChooseAction::Confirm);
        assert_eq!(choose_action(KeyCode::Esc, 0, 3), ChooseAction::Cancel);
        assert_eq!(
            choose_action(KeyCode::Char('2'), 0, 3),
            ChooseAction::Select(1)
        );
        assert_eq!(choose_action(KeyCode::Char('9'), 0, 3), ChooseAction::None);
        assert_eq!(choose_action(KeyCode::Char('x'), 0, 3), ChooseAction::None);
        assert_eq!(choose_action(KeyCode::Enter, 0, 0), ChooseAction::None);
    }

    #[test]
    fn placeholder_is_drawn_only_for_empty_input() {
        let mut tui = Tui::new();
        let draw = tui.live_draw_sequence(80);
        assert!(draw.contains("Enter send"), "{draw}");
        type_text(&mut tui, "x");
        let draw = tui.live_draw_sequence(80);
        assert!(!draw.contains("Enter send"), "{draw}");
    }

    #[test]
    fn input_hint_replaces_the_placeholder_until_submit() {
        let mut tui = Tui::new();
        tui.set_input_hint("Describe what to add to the plan");
        let draw = tui.live_draw_sequence(80);
        assert!(draw.contains("Describe what to add to the plan"), "{draw}");
        assert!(!draw.contains("Enter send"), "{draw}");
        type_text(&mut tui, "add tests");
        let draw = tui.live_draw_sequence(80);
        assert!(!draw.contains("Describe what to add to the plan"), "{draw}");
        tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
        let draw = tui.live_draw_sequence(80);
        assert!(draw.contains("Enter send"), "{draw}");
        assert!(tui.input_hint.is_none());
    }

    #[test]
    fn paste_sanitizes_control_sequences_and_newlines() {
        assert_eq!(
            sanitize_paste("a\r\nb\rc\x1b[31mred\x1b[0m\x07\tz\n"),
            "a\nb\ncred    z\n"
        );
        assert_eq!(
            sanitize_paste("  keep\n\nindent\n\n"),
            "  keep\n\nindent\n\n"
        );
        assert_eq!(sanitize_paste("\x1b]0;title\x07tail"), "tail");
        assert_eq!(sanitize_paste("\x1b]0;title\nbody\x07tail"), "\nbodytail");
        assert_eq!(sanitize_paste("line1\x1b\nline2"), "line1\nline2");
        assert_eq!(sanitize_paste("a\x1b[31\nhello"), "a\nhello");
        assert_eq!(sanitize_paste("a\x1bPpayload\nb"), "a\nb");
        assert_eq!(sanitize_paste("a\x1b_payload\x1b\\b"), "ab");
        assert_eq!(sanitize_paste("a\u{009b}31mb"), "ab");
        assert_eq!(sanitize_paste("a\u{009d}0;t\u{009c}b"), "ab");
    }

    #[test]
    fn small_single_line_paste_inserts_inline_at_the_cursor() {
        let mut tui = Tui::new();
        tui.paste("\x1b[31m\x07\r\n");
        assert_eq!(tui.input, "");
        tui.paste("hello world");
        assert_eq!(tui.input, "hello world");
        tui.cursor = 5;
        tui.paste(" there");
        assert_eq!(tui.input, "hello there world");
        assert_eq!(tui.cursor, 11);
        let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(action, InputAction::Submit("hello there world".to_owned()));
    }

    #[test]
    fn paste_with_a_trailing_newline_becomes_a_block() {
        let mut tui = Tui::new();
        tui.paste("hello world\n");
        let draw = tui.live_draw_sequence(80);
        assert!(draw.contains("[paste #1: 2 lines, 12 chars]"), "{draw}");
        assert_eq!(tui.expanded_input(), "hello world\n");
        let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(
            action,
            InputAction::ConfirmPaste {
                text: "hello world\n".to_owned(),
                summary: "2 lines, 12 chars".to_owned(),
            }
        );
    }

    #[test]
    fn queued_key_burst_with_newlines_is_one_paste() {
        let rest = vec![
            key(KeyCode::Char('b'), KeyModifiers::NONE),
            key(KeyCode::Enter, KeyModifiers::CONTROL),
            key(KeyCode::Char('c'), KeyModifiers::NONE),
        ];
        let mut iter = rest.into_iter();
        let input = key_input(key(KeyCode::Char('a'), KeyModifiers::NONE), &mut || {
            iter.next()
        });
        assert_eq!(input, vec![KeyInput::Paste("ab\nc".to_owned())]);

        let input = key_input(key(KeyCode::Enter, KeyModifiers::NONE), &mut || None);
        assert_eq!(
            input,
            vec![KeyInput::Key(key(KeyCode::Enter, KeyModifiers::NONE))]
        );

        let mut iter = vec![key(KeyCode::Enter, KeyModifiers::NONE)].into_iter();
        let input = key_input(key(KeyCode::Enter, KeyModifiers::NONE), &mut || iter.next());
        assert_eq!(input, vec![KeyInput::Paste("\n\n".to_owned())]);
        let mut tui = Tui::new();
        if let [KeyInput::Paste(text)] = input.as_slice() {
            tui.paste(text);
        }
        assert_eq!(tui.input, "");
    }

    #[test]
    fn key_burst_with_non_text_keys_replays_every_key() {
        let left = key(KeyCode::Left, KeyModifiers::NONE);
        let backspace = key(KeyCode::Backspace, KeyModifiers::NONE);
        let ctrl_c = key(KeyCode::Char('c'), KeyModifiers::CONTROL);
        let batch = vec![
            key(KeyCode::Char('b'), KeyModifiers::NONE),
            left,
            backspace,
            ctrl_c,
        ];
        let mut iter = batch.clone().into_iter();
        let input = key_input(key(KeyCode::Char('a'), KeyModifiers::NONE), &mut || {
            iter.next()
        });
        assert_eq!(
            input,
            vec![
                KeyInput::Paste("ab".to_owned()),
                KeyInput::Key(left),
                KeyInput::Key(backspace),
                KeyInput::Key(ctrl_c),
            ]
        );

        let mut iter = vec![key(KeyCode::Left, KeyModifiers::NONE)].into_iter();
        let input = key_input(key(KeyCode::Left, KeyModifiers::NONE), &mut || iter.next());
        assert_eq!(
            input,
            vec![
                KeyInput::Key(key(KeyCode::Left, KeyModifiers::NONE)),
                KeyInput::Key(key(KeyCode::Left, KeyModifiers::NONE)),
            ]
        );
    }

    #[test]
    fn paste_burst_without_newlines_stays_inline_and_submits() {
        let mut iter = vec![key(KeyCode::Char('i'), KeyModifiers::NONE)].into_iter();
        let input = key_input(key(KeyCode::Char('h'), KeyModifiers::NONE), &mut || {
            iter.next()
        });
        let mut tui = Tui::new();
        for input in input {
            match input {
                KeyInput::Paste(text) => tui.paste(&text),
                KeyInput::Key(key) => {
                    tui.handle_key(key);
                }
            }
        }
        assert_eq!(tui.input, "hi");
        let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(action, InputAction::Submit("hi".to_owned()));
    }

    #[test]
    fn lone_pasted_newline_is_never_a_submit() {
        let inputs = key_input(key(KeyCode::Enter, KeyModifiers::CONTROL), &mut || None);
        assert_eq!(inputs, vec![KeyInput::Paste("\n".to_owned())]);
        let mut tui = Tui::new();
        type_text(&mut tui, "draft");
        for input in inputs {
            if let KeyInput::Paste(text) = input {
                tui.paste(&text);
            }
        }
        assert_eq!(tui.input, "draft");
        assert!(tui.paste_blocks.is_empty());
        let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::CONTROL));
        assert_eq!(action, InputAction::None);
        assert_eq!(tui.input, "draft");
        let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(action, InputAction::Submit("draft".to_owned()));
    }

    #[test]
    fn mixed_batch_keeps_pasted_newlines_inside_paste_text() {
        let batch = vec![
            key(KeyCode::Char('b'), KeyModifiers::NONE),
            key(KeyCode::Enter, KeyModifiers::CONTROL),
            key(KeyCode::Char('c'), KeyModifiers::NONE),
            key(KeyCode::Backspace, KeyModifiers::NONE),
        ];
        let mut iter = batch.into_iter();
        let inputs = key_input(key(KeyCode::Char('a'), KeyModifiers::NONE), &mut || {
            iter.next()
        });
        assert_eq!(
            inputs,
            vec![
                KeyInput::Paste("ab\nc".to_owned()),
                KeyInput::Key(key(KeyCode::Backspace, KeyModifiers::NONE)),
            ]
        );
        let mut tui = Tui::new();
        let mut submitted = false;
        for input in inputs {
            match input {
                KeyInput::Paste(text) => tui.paste(&text),
                KeyInput::Key(key) => {
                    if matches!(tui.handle_key(key), InputAction::Submit(_)) {
                        submitted = true;
                    }
                }
            }
        }
        assert!(!submitted);
        assert_eq!(tui.input, "");
        assert!(tui.paste_blocks.is_empty());
    }

    #[test]
    fn paste_continuation_merges_chunks_and_stops_at_a_typed_key() {
        let events = vec![
            Event::Key(key(KeyCode::Char('c'), KeyModifiers::NONE)),
            Event::Key(key(KeyCode::Enter, KeyModifiers::CONTROL)),
            Event::Key(key(KeyCode::Char('d'), KeyModifiers::NONE)),
            Event::Key(key(KeyCode::Enter, KeyModifiers::NONE)),
            Event::Key(key(KeyCode::Char('x'), KeyModifiers::NONE)),
        ];
        let mut iter = events.into_iter();
        let (text, deferred) = collect_paste("a\nb".to_owned(), Duration::from_millis(120), |_| {
            iter.next()
        });
        assert_eq!(text, "a\nbc\nd");
        assert_eq!(deferred.len(), 1);
        assert!(matches!(
            &deferred[0],
            Event::Key(k) if k.code == KeyCode::Enter && k.modifiers == KeyModifiers::NONE
        ));
        assert!(matches!(
            iter.next(),
            Some(Event::Key(k)) if k.code == KeyCode::Char('x')
        ));

        let events: Vec<Event> = (0..200)
            .map(|_| Event::Key(key(KeyCode::Char('y'), KeyModifiers::NONE)))
            .collect();
        let mut iter = events.into_iter();
        let (merged, deferred) =
            collect_paste("x".repeat(400), Duration::from_millis(120), |_| iter.next());
        assert_eq!(merged.chars().count(), 600);
        assert!(deferred.is_empty());
        let mut tui = Tui::new();
        tui.paste(&merged);
        let draw = tui.live_draw_sequence(80);
        assert!(draw.contains("[paste #1: 1 line, 600 chars]"), "{draw}");
    }

    #[test]
    fn chooser_ignores_pasted_keys_and_repeat_enter() {
        let enter = key(KeyCode::Enter, KeyModifiers::NONE);
        assert!(!chooser_key_ignored(&enter, Duration::from_millis(500), 1));
        assert!(chooser_key_ignored(&enter, Duration::from_millis(10), 1));
        assert!(chooser_key_ignored(
            &key(KeyCode::Enter, KeyModifiers::CONTROL),
            Duration::from_millis(500),
            1
        ));
        let mut repeat = enter;
        repeat.kind = KeyEventKind::Repeat;
        assert!(chooser_key_ignored(&repeat, Duration::from_millis(500), 1));
        assert!(chooser_key_ignored(
            &key(KeyCode::Char('1'), KeyModifiers::NONE),
            Duration::from_millis(500),
            2
        ));
        assert!(!chooser_key_ignored(
            &key(KeyCode::Char('1'), KeyModifiers::NONE),
            Duration::from_millis(500),
            1
        ));
    }

    #[test]
    fn multiline_paste_becomes_a_block_and_needs_confirmation() {
        let mut tui = Tui::new();
        tui.paste("first\nsecond");
        let draw = tui.live_draw_sequence(80);
        assert!(draw.contains("[paste #1: 2 lines, 12 chars]"), "{draw}");
        assert!(!draw.contains("second"), "{draw}");
        let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(
            action,
            InputAction::ConfirmPaste {
                text: "first\nsecond".to_owned(),
                summary: "2 lines, 12 chars".to_owned(),
            }
        );
        assert_eq!(tui.expanded_input(), "first\nsecond");
        let action = tui.finish_submit("first\nsecond".to_owned());
        assert_eq!(action, InputAction::Submit("first\nsecond".to_owned()));
        assert!(tui.input.is_empty());
        assert!(tui.paste_blocks.is_empty());
        assert_eq!(
            tui.history.last().map(String::as_str),
            Some("first\nsecond")
        );
    }

    #[test]
    fn large_single_line_paste_becomes_a_block() {
        let mut tui = Tui::new();
        tui.paste(&"x".repeat(500));
        assert_eq!(tui.input, "x".repeat(500));
        let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(action, InputAction::Submit(text) if text.len() == 500));

        let mut tui = Tui::new();
        let big = "x".repeat(501);
        tui.paste(&big);
        assert!(
            tui.live_draw_sequence(80)
                .contains("[paste #1: 1 line, 501 chars]")
        );
        let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(
            action,
            InputAction::ConfirmPaste {
                text: big,
                summary: "1 line, 501 chars".to_owned(),
            }
        );
    }

    #[test]
    fn paste_blocks_expand_around_typed_text_and_stay_distinct() {
        let mut tui = Tui::new();
        type_text(&mut tui, "see ");
        tui.paste("a\nb");
        type_text(&mut tui, " and ");
        tui.paste("c\nd");
        let draw = tui.live_draw_sequence(80);
        assert!(
            draw.contains("see [paste #1: 2 lines, 3 chars] and [paste #2: 2 lines, 3 chars]"),
            "{draw}"
        );
        assert_eq!(tui.expanded_input(), "see a\nb and c\nd");
        let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(
            action,
            InputAction::ConfirmPaste {
                text: "see a\nb and c\nd".to_owned(),
                summary: "2 pastes, 4 lines, 6 chars".to_owned(),
            }
        );
    }

    #[test]
    fn history_literal_token_text_is_not_expanded() {
        let mut tui = Tui::new();
        tui.history.push("[paste #1: 2 lines, 3 chars]".to_owned());
        tui.paste("a\nb");
        tui.handle_key(key(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(tui.input, "[paste #1: 2 lines, 3 chars]");
        let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(
            action,
            InputAction::Submit("[paste #1: 2 lines, 3 chars]".to_owned())
        );
    }

    #[test]
    fn history_navigation_keeps_paste_blocks_for_the_stashed_draft() {
        let mut tui = Tui::new();
        tui.history.push("older".to_owned());
        tui.paste("a\nb");
        tui.handle_key(key(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(tui.input, "older");
        tui.paste("c\nd");
        tui.handle_key(key(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(tui.expanded_input(), "a\nb");
        let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(
            action,
            InputAction::ConfirmPaste {
                text: "a\nb".to_owned(),
                summary: "2 lines, 3 chars".to_owned(),
            }
        );
    }

    #[test]
    fn editing_a_paste_block_is_atomic() {
        let mut tui = Tui::new();
        tui.paste("one\ntwo");
        assert!(
            tui.live_draw_sequence(80)
                .contains("[paste #1: 2 lines, 7 chars]")
        );
        tui.handle_key(key(KeyCode::Backspace, KeyModifiers::NONE));
        assert!(tui.input.is_empty());
        let draw = tui.live_draw_sequence(80);
        assert!(!draw.contains("[paste"), "{draw}");
        type_text(&mut tui, "plain");
        let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(action, InputAction::Submit("plain".to_owned()));

        let mut tui = Tui::new();
        type_text(&mut tui, "a ");
        tui.paste("one\ntwo");
        tui.handle_key(key(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(tui.input, "a ");
        let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(action, InputAction::Submit("a ".to_owned()));

        let mut tui = Tui::new();
        tui.paste("one\ntwo");
        tui.cursor = 0;
        tui.handle_key(key(KeyCode::Delete, KeyModifiers::NONE));
        assert!(tui.input.is_empty());

        tui.paste("one\ntwo");
        tui.handle_key(key(KeyCode::Esc, KeyModifiers::NONE));
        assert!(tui.input.is_empty());
        assert!(tui.paste_blocks.is_empty());
    }

    #[test]
    fn typing_around_a_paste_block_keeps_it_expandable() {
        let mut tui = Tui::new();
        type_text(&mut tui, "before ");
        tui.paste("one\ntwo");
        type_text(&mut tui, " after");
        let draw = tui.live_draw_sequence(80);
        assert!(
            draw.contains("before [paste #1: 2 lines, 7 chars] after"),
            "{draw}"
        );
        let layout = tui.live_layout(80);
        let label_width = "[paste #1: 2 lines, 7 chars]".chars().count();
        assert_eq!(
            layout.cursor_column,
            2 + "before ".len() + label_width + " after".len()
        );
        let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(
            action,
            InputAction::ConfirmPaste {
                text: "before one\ntwo after".to_owned(),
                summary: "2 lines, 7 chars".to_owned(),
            }
        );
    }

    #[test]
    fn inline_paste_containing_a_block_marker_becomes_a_block() {
        let mut tui = Tui::new();
        tui.paste("one\ntwo");
        let marker = tui.paste_blocks[0].marker;
        tui.paste(&format!("x{marker}y"));
        let draw = tui.live_draw_sequence(80);
        assert!(
            draw.contains("[paste #1: 2 lines, 7 chars][paste #2: 1 line, 3 chars]"),
            "{draw}"
        );
        assert_eq!(tui.expanded_input(), format!("one\ntwox{marker}y"));
        tui.handle_key(key(KeyCode::Char(marker), KeyModifiers::NONE));
        assert_eq!(tui.expanded_input(), format!("one\ntwox{marker}y{marker}"));
        assert_eq!(tui.paste_blocks.len(), 3);
    }
}
