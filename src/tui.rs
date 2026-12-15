use std::collections::HashMap;
use std::io::{Write, stdin, stdout};

use crossterm::cursor::{MoveRight, MoveToColumn, MoveUp};
use crossterm::event::{
    DisableBracketedPaste, EnableBracketedPaste, KeyCode, KeyEvent, KeyModifiers,
};
use crossterm::execute;
use crossterm::terminal::{Clear, ClearType, disable_raw_mode, enable_raw_mode};

type Rgb = (u8, u8, u8);

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Theme {
    pub fg: Option<Rgb>,
    pub accent: Option<Rgb>,
    pub dim: Option<Rgb>,
    pub error: Option<Rgb>,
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
        Theme {
            fg,
            accent: get("TKING_THEME_ANSI_4").or_else(|| get("TKING_THEME_CURSOR")),
            dim: get("TKING_THEME_ANSI_8").or_else(|| {
                fg.map(|(r, g, b)| {
                    (
                        (r as u16 / 2 + 64) as u8,
                        (g as u16 / 2 + 64) as u8,
                        (b as u16 / 2 + 64) as u8,
                    )
                })
            }),
            error: get("TKING_THEME_ANSI_1"),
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputAction {
    None,
    Submit(String),
    Cancel,
    Exit,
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
}

/// Cells a character takes in the terminal: control characters take none and
/// East Asian wide characters take two.
fn char_width(ch: char) -> usize {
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

pub struct Tui {
    pub theme: Theme,
    pub prompt: String,
    pub status: String,
    pub input: String,
    pub cursor: usize,
    history: Vec<String>,
    history_index: Option<usize>,
    stashed: String,
    live_drawn: bool,
    raw: bool,
    turn_active: bool,
    footer_drawn: bool,
    footer_below: bool,
    stream_col: usize,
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
            input: String::new(),
            cursor: 0,
            history: Vec::new(),
            history_index: None,
            stashed: String::new(),
            live_drawn: false,
            raw: false,
            turn_active: false,
            footer_drawn: false,
            footer_below: false,
            stream_col: 0,
        }
    }

    pub fn enter(&mut self) -> Result<(), String> {
        enable_raw_mode().map_err(|err| err.to_string())?;
        let mut out = stdout();
        let _ = execute!(out, EnableBracketedPaste);
        self.raw = true;
        Ok(())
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
        self.clear_footer();
        if !self.live_drawn {
            return;
        }
        let sequence = self.live_clear_sequence(self.terminal_width());
        self.write_out(&sequence);
        self.live_drawn = false;
    }

    /// Starts a turn: the status row stays on screen as a footer below the
    /// streamed answer until the turn ends.
    pub fn begin_turn(&mut self) {
        self.turn_active = true;
        self.stream_col = 0;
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
        let (status_line, status_width) = self.status_line_with_width(width);
        let mut text = String::from("\r");
        text.push_str(&status_line);
        if status_width < width {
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
        if self.live_drawn {
            self.clear_live();
        }
        let sequence = self.live_draw_sequence(self.terminal_width());
        self.write_out(&sequence);
        self.live_drawn = true;
    }

    /// The terminal width in cells.
    fn terminal_width(&self) -> usize {
        crossterm::terminal::size()
            .map(|(cols, _)| cols as usize)
            .unwrap_or(80)
            .max(1)
    }

    /// Where the cursor sits inside the live region and how tall the input
    /// area is, for a terminal `width` cells wide.
    fn live_layout(&self, width: usize) -> LiveLayout {
        let width = width.max(1);
        let prompt = self.prompt.chars().count();
        let target = prompt + self.cursor;
        let mut row = 0usize;
        let mut column = 0usize;
        let mut cursor = None;
        for (consumed, ch) in self.prompt.chars().chain(self.input.chars()).enumerate() {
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
        }
    }

    /// The escape sequence that erases the live region and leaves the cursor
    /// on the status row.
    fn live_clear_sequence(&self, width: usize) -> String {
        let layout = self.live_layout(width);
        let mut out = Vec::new();
        let _ = execute!(
            out,
            MoveUp((1 + layout.cursor_row).min(u16::MAX as usize) as u16),
            MoveToColumn(0),
            Clear(ClearType::FromCursorDown)
        );
        String::from_utf8_lossy(&out).into_owned()
    }

    /// The escape sequence that paints the status row and the input area,
    /// leaving the cursor at its editing position.
    fn live_draw_sequence(&self, width: usize) -> String {
        let (status_line, status_width) = self.status_line_with_width(width);
        let layout = self.live_layout(width);
        let mut text = String::from("\r");
        text.push_str(&status_line);
        if status_width < width {
            text.push_str("\x1b[K");
        }
        text.push_str("\r\n");
        text.push_str(&paint(&self.prompt, self.theme.accent));
        text.push_str(&self.input.replace('\n', "\r\n"));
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

    fn status_line_with_width(&self, width: usize) -> (String, usize) {
        let total: usize = self.status.chars().map(char_width).sum();
        if total <= width {
            return (paint(&self.status, self.theme.dim), total);
        }
        let mut plain = String::new();
        let mut used = 0usize;
        for ch in self.status.chars() {
            let cell = char_width(ch);
            if used + cell > width {
                break;
            }
            used += cell;
            plain.push(ch);
        }
        (plain, used)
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

    pub fn print_line(&mut self, text: &str) {
        let converted = text.replace('\n', "\r\n");
        if self.turn_active {
            self.write_turn_line(&converted);
            return;
        }
        self.clear_live();
        self.write_out(&format!("{converted}\r\n"));
    }

    pub fn print_styled(&mut self, text: &str, color: Option<Rgb>) {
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
            let width = self.terminal_width().max(1);
            let converted = self.advance_stream(text, width);
            self.write_out(&converted);
            self.draw_footer();
            return;
        }
        self.clear_live();
        let converted = text.replace('\n', "\r\n");
        self.write_out(&converted);
    }

    pub fn end_stream(&mut self) {
        if self.turn_active {
            self.clear_footer();
            self.write_out("\r\n");
            self.stream_col = 0;
            self.draw_footer();
            return;
        }
        self.write_out("\r\n");
    }

    pub fn confirm(&mut self, prompt: &str) -> bool {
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
        if self.turn_active {
            self.draw_footer();
        }
        matches!(line.trim().chars().next(), Some('y' | 'Y'))
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> InputAction {
        let modifiers = key.modifiers;
        match key.code {
            KeyCode::Enter if modifiers.contains(KeyModifiers::SHIFT) => {
                self.insert_char('\n');
                InputAction::None
            }
            KeyCode::Enter => {
                let text = std::mem::take(&mut self.input);
                self.cursor = 0;
                self.history_index = None;
                self.stashed.clear();
                if !text.trim().is_empty() {
                    if self.history.last().map(String::as_str) != Some(text.as_str()) {
                        self.history.push(text.clone());
                    }
                    InputAction::Submit(text)
                } else {
                    InputAction::None
                }
            }
            KeyCode::Esc => {
                if self.input.is_empty() {
                    InputAction::Cancel
                } else {
                    self.input.clear();
                    self.cursor = 0;
                    self.history_index = None;
                    InputAction::None
                }
            }
            KeyCode::Char('c') if modifiers.contains(KeyModifiers::CONTROL) => InputAction::Exit,
            KeyCode::Char(ch)
                if !modifiers.contains(KeyModifiers::CONTROL)
                    && !modifiers.contains(KeyModifiers::ALT) =>
            {
                self.insert_char(ch);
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
                self.history_prev();
                InputAction::None
            }
            KeyCode::Down => {
                self.history_next();
                InputAction::None
            }
            _ => InputAction::None,
        }
    }

    pub fn insert_text(&mut self, text: &str) {
        for ch in text.chars() {
            if ch == '\r' {
                continue;
            }
            self.insert_char(ch);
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
    fn parses_hex_colors_and_builds_theme() {
        assert_eq!(parse_hex("#1a2B3c"), Some((0x1a, 0x2b, 0x3c)));
        assert_eq!(parse_hex("bad"), None);
        let mut map = HashMap::new();
        map.insert("TKING_THEME_FOREGROUND".to_owned(), "#ffffff".to_owned());
        map.insert("TKING_THEME_ANSI_4".to_owned(), "#0000ff".to_owned());
        let theme = Theme::from_map(&map);
        assert_eq!(theme.fg, Some((255, 255, 255)));
        assert_eq!(theme.accent, Some((0, 0, 255)));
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
    fn the_live_region_stays_on_the_status_row_while_typing() {
        let mut tui = Tui::new();
        tui.status = "agent status".to_owned();
        for ch in "ыыыыы".chars() {
            tui.handle_key(key(KeyCode::Char(ch), KeyModifiers::NONE));
            let clear = tui.live_clear_sequence(80);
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
        assert!(tui.live_clear_sequence(10).contains("\x1b[2A"));

        tui.input = "ab\ncd".to_owned();
        tui.cursor = 5;
        let layout = tui.live_layout(80);
        assert_eq!((layout.cursor_row, layout.cursor_column), (1, 2));
        assert_eq!(layout.rows, 2);
        tui.cursor = 1;
        let layout = tui.live_layout(80);
        assert_eq!((layout.cursor_row, layout.cursor_column), (0, 3));
        assert!(tui.live_clear_sequence(80).contains("\x1b[1A"));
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
}
