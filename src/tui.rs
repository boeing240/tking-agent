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
        if !self.live_drawn {
            return;
        }
        let mut out = stdout();
        let _ = execute!(
            out,
            MoveUp(2),
            MoveToColumn(0),
            Clear(ClearType::FromCursorDown)
        );
        let _ = out.flush();
        self.live_drawn = false;
    }

    pub fn draw_live(&mut self) {
        if self.live_drawn {
            self.clear_live();
        }
        let status_line = self.status_line();
        let mut out = stdout();
        let _ = write!(
            out,
            "\r{status_line}\x1b[K\r\n{}{}\x1b[K\r",
            paint(&self.prompt, self.theme.accent),
            self.input.replace('\n', "\r\n")
        );
        let column = self.cursor_column();
        if column > 0 {
            let _ = execute!(out, MoveRight(column as u16));
        }
        let _ = out.flush();
        self.live_drawn = true;
    }

    fn cursor_before_line(&self) -> usize {
        let before: String = self.input.chars().take(self.cursor).collect();
        match before.rfind('\n') {
            Some(index) => before[index + 1..].chars().count(),
            None => before.chars().count(),
        }
    }

    fn cursor_column(&self) -> usize {
        let before: String = self.input.chars().take(self.cursor).collect();
        let prompt_width = if before.contains('\n') {
            0
        } else {
            self.prompt.chars().count()
        };
        prompt_width + self.cursor_before_line()
    }

    pub fn status_line(&self) -> String {
        let width = crossterm::terminal::size()
            .map(|(cols, _)| cols as usize)
            .unwrap_or(80);
        let plain = self.status.clone();
        if plain.chars().count() > width {
            plain.chars().take(width).collect()
        } else {
            paint(&plain, self.theme.dim)
        }
    }

    pub fn print_line(&mut self, text: &str) {
        self.clear_live();
        let converted = text.replace('\n', "\r\n");
        self.write_out(&format!("{converted}\r\n"));
    }

    pub fn print_styled(&mut self, text: &str, color: Option<Rgb>) {
        self.clear_live();
        let converted = text.replace('\n', "\r\n");
        self.write_out(&format!("{}\r\n", paint(&converted, color)));
    }

    pub fn stream_chunk(&mut self, text: &str) {
        self.clear_live();
        let converted = text.replace('\n', "\r\n");
        self.write_out(&converted);
    }

    pub fn end_stream(&mut self) {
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
