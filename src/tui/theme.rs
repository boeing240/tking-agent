use std::collections::HashMap;

pub(super) type Rgb = (u8, u8, u8);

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

pub(super) fn paint_bold(text: &str, color: Option<Rgb>) -> String {
    match color {
        Some((r, g, b)) => format!("\x1b[1;38;2;{r};{g};{b}m{text}\x1b[0m"),
        None => format!("\x1b[1m{text}\x1b[0m"),
    }
}

pub(super) fn paint_highlighted(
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
