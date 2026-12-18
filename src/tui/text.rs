use std::time::Duration;

use crate::render::strip_ansi;

pub(super) fn format_clock(elapsed: Duration) -> String {
    let total = elapsed.as_secs();
    format!("{}:{:02}", total / 60, total % 60)
}

/// One step of laying out text into terminal cells.
pub(super) enum LayoutOp {
    /// An escape sequence passed through without taking cells.
    Escape(String),
    /// An explicit `\n` line break.
    Newline,
    /// A wrap to the next row: a pending wrap or a cell that does not fit.
    Wrap,
    /// A character placed in the current row without a wrap check.
    Cell(char),
}

/// Lays styled text out one cell at a time, tracking the column and a pending
/// wrap so `wrap_styled` and `emit_transcript` share one engine (tabs stop
/// every 8 columns, wide characters take two cells, escapes take none).
pub(super) struct CellLayout<'a> {
    chars: std::iter::Peekable<std::str::Chars<'a>>,
    width: usize,
    col: usize,
    pending: bool,
    pending_char: Option<char>,
    tab_target: Option<usize>,
}

impl<'a> CellLayout<'a> {
    pub(super) fn new(text: &'a str, width: usize, col: usize, pending: bool) -> CellLayout<'a> {
        CellLayout {
            chars: text.chars().peekable(),
            width: width.max(1),
            col,
            pending,
            pending_char: None,
            tab_target: None,
        }
    }

    pub(super) fn col(&self) -> usize {
        self.col
    }

    pub(super) fn pending(&self) -> bool {
        self.pending
    }

    fn parse_escape(&mut self) -> String {
        let mut seq = String::from("\x1b");
        match self.chars.peek().copied() {
            Some('[') => {
                seq.push(self.chars.next().unwrap());
                for next in self.chars.by_ref() {
                    seq.push(next);
                    if ('\x40'..='\x7e').contains(&next) {
                        break;
                    }
                }
            }
            Some(']' | 'P' | '_' | '^' | 'X') => {
                seq.push(self.chars.next().unwrap());
                let mut escaped = false;
                for next in self.chars.by_ref() {
                    seq.push(next);
                    if next == '\x07' || (escaped && next == '\\') {
                        break;
                    }
                    escaped = next == '\x1b';
                }
            }
            Some(other) => {
                seq.push(other);
                self.chars.next();
            }
            None => {}
        }
        seq
    }

    pub(super) fn next_op(&mut self) -> Option<LayoutOp> {
        loop {
            if let Some(target) = self.tab_target {
                if self.col >= target {
                    self.tab_target = None;
                    continue;
                }
                if self.pending || self.col + 1 > self.width {
                    self.pending = false;
                    self.col = 0;
                    self.tab_target = Some(target.saturating_sub(self.width));
                    return Some(LayoutOp::Wrap);
                }
                self.col += 1;
                if self.col >= self.width {
                    self.pending = true;
                }
                return Some(LayoutOp::Cell(' '));
            }
            let ch = match self.pending_char.take() {
                Some(ch) => ch,
                None => self.chars.next()?,
            };
            match ch {
                '\x1b' => return Some(LayoutOp::Escape(self.parse_escape())),
                '\r' => continue,
                '\n' => {
                    self.col = 0;
                    self.pending = false;
                    return Some(LayoutOp::Newline);
                }
                '\t' => {
                    self.tab_target = Some(self.col + (8 - self.col % 8));
                }
                _ => {
                    let cell = char_width(ch);
                    if cell == 0 {
                        return Some(LayoutOp::Cell(ch));
                    }
                    if self.pending || (self.col + cell > self.width && self.col > 0) {
                        self.pending = false;
                        self.col = 0;
                        self.pending_char = Some(ch);
                        return Some(LayoutOp::Wrap);
                    }
                    if cell > self.width {
                        self.col = self.width;
                        self.pending = true;
                        return Some(LayoutOp::Cell(' '));
                    }
                    self.col += cell;
                    if self.col >= self.width {
                        self.pending = true;
                    }
                    return Some(LayoutOp::Cell(ch));
                }
            }
        }
    }
}

/// Splits styled text (ANSI SGR sequences allowed) into rows of `width` cells.
/// Escape sequences pass through without taking cells.
pub(super) fn wrap_styled(text: &str, width: usize) -> Vec<String> {
    let mut rows = Vec::new();
    let mut row = String::new();
    let mut layout = CellLayout::new(text, width, 0, false);
    while let Some(op) = layout.next_op() {
        match op {
            LayoutOp::Escape(seq) => row.push_str(&seq),
            LayoutOp::Cell(ch) => row.push(ch),
            LayoutOp::Newline | LayoutOp::Wrap => rows.push(std::mem::take(&mut row)),
        }
    }
    rows.push(row);
    rows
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

pub(super) fn truncate_cells(text: &str, width: usize) -> (String, usize) {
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
pub(super) fn sanitize_line(text: &str) -> String {
    clean_line(&strip_ansi(text))
}

/// Keeps ANSI SGR colour sequences but drops every other escape sequence,
/// expands tabs to 8-column stops and drops CR and control characters. The
/// result can be replayed by `wrap_styled` to repaint a transcript line.
pub(super) fn sanitize_styled(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut col = 0usize;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    let mut seq = String::from("\x1b[");
                    let mut sgr = true;
                    for next in chars.by_ref() {
                        seq.push(next);
                        if ('\x40'..='\x7e').contains(&next) {
                            if next != 'm' {
                                sgr = false;
                            }
                            break;
                        }
                    }
                    if sgr {
                        out.push_str(&seq);
                    }
                }
                Some(']' | 'P' | '_' | '^' | 'X') => {
                    chars.next();
                    let mut escaped = false;
                    for next in chars.by_ref() {
                        if next == '\x07' || (escaped && next == '\\') {
                            break;
                        }
                        escaped = next == '\x1b';
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
            continue;
        }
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

pub(super) fn line_label(lines: usize) -> String {
    if lines == 1 {
        "1 line".to_owned()
    } else {
        format!("{lines} lines")
    }
}

pub(super) fn paste_label(id: usize, lines: usize, chars: usize) -> String {
    format!("[paste #{id}: {}, {chars} chars]", line_label(lines))
}

/// Cleans pasted text: CRLF/CR become LF, escape sequences (OSC/DCS/APC/PM/SOS
/// up to BEL or ST) are stripped before splitting into lines, and every line
/// has tabs expanded and control characters dropped.
pub(super) fn sanitize_paste(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let plain = strip_ansi(&normalized);
    plain
        .split('\n')
        .map(clean_line)
        .collect::<Vec<_>>()
        .join("\n")
}
