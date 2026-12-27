use std::collections::VecDeque;
use std::io::{self, Write, stdout};
use std::sync::Arc;
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::bridge::{BridgeLink, Inbox};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    Key(KeyEvent),
    Paste(String),
    Resize(usize, usize),
}

/// What the UI talks to: the real terminal (crossterm + stdout) or, in
/// agent-mode, the tking pane that owns the screen and sends input.
pub trait Frontend {
    fn is_raw(&self) -> bool;
    fn enter(&mut self) -> Result<(), String>;
    fn leave(&mut self);
    fn write(&mut self, text: &str);
    fn size(&self) -> (usize, usize);
    /// Non-blocking when `wait` is zero: the next input already waiting.
    fn poll(&mut self, wait: Duration) -> Option<Input>;
    /// A line for two-step prompts (`[y/N]`, a typed answer); only the real
    /// terminal has one.
    fn read_line(&mut self) -> Option<String> {
        None
    }
    /// Bridge events waiting to be handled by the agent loop; the terminal
    /// has none.
    fn take_events(&mut self) -> Vec<Value> {
        Vec::new()
    }
    /// Lets the frontend deliver what it buffered (the bridge frame).
    fn sync(&mut self) {}
    /// True once the input source is gone for good (the bridge closed).
    fn is_closed(&self) -> bool {
        false
    }
}

/// The terminal agent.exe is started in: crossterm events, raw mode, stdout.
pub struct StdFrontend;

impl Frontend for StdFrontend {
    fn is_raw(&self) -> bool {
        crossterm::terminal::is_raw_mode_enabled().unwrap_or(false)
    }

    fn enter(&mut self) -> Result<(), String> {
        enable_raw_mode().map_err(|err| err.to_string())
    }

    fn leave(&mut self) {
        let _ = disable_raw_mode();
    }

    fn write(&mut self, text: &str) {
        let mut out = stdout();
        let _ = out.write_all(text.as_bytes());
        let _ = out.flush();
    }

    fn size(&self) -> (usize, usize) {
        let (cols, rows) = crossterm::terminal::size().unwrap_or((80, 24));
        ((cols as usize).max(1), (rows as usize).max(1))
    }

    fn poll(&mut self, wait: Duration) -> Option<Input> {
        if !event::poll(wait).unwrap_or(false) {
            return None;
        }
        match event::read().ok()? {
            Event::Key(key) if key.kind != KeyEventKind::Release => Some(Input::Key(key)),
            Event::Resize(cols, rows) => Some(Input::Resize(
                (cols as usize).max(1),
                (rows as usize).max(1),
            )),
            Event::Paste(text) => Some(Input::Paste(text)),
            _ => None,
        }
    }

    fn read_line(&mut self) -> Option<String> {
        let mut line = String::new();
        io::stdin().read_line(&mut line).ok()?;
        Some(line)
    }
}

/// The tking pane that started `agent --agent-mode`: frames go out as
/// `agent.frame` commands, keys/paste/resize come in as `agent.input`. The
/// bridge itself stays in the agent (events and requests); the frontend
/// works through its link and inbox, so both share one pipe.
pub struct BridgeFrontend {
    link: BridgeLink,
    inbox: Arc<Inbox>,
    cols: usize,
    rows: usize,
    frame: String,
    pending: VecDeque<Input>,
    closed: bool,
    leaving: bool,
}

impl BridgeFrontend {
    pub fn new(link: BridgeLink, inbox: Arc<Inbox>) -> Result<BridgeFrontend, String> {
        if link.pane == 0 {
            return Err("agent-mode needs a pane (hello returned none)".to_owned());
        }
        let mut frontend = BridgeFrontend {
            link,
            inbox,
            cols: 80,
            rows: 24,
            frame: String::new(),
            pending: VecDeque::new(),
            closed: false,
            leaving: false,
        };
        if let Ok(context) = frontend.link.context_pane()
            && let (Some(cols), Some(rows)) = (
                context["cols"].as_u64().filter(|cols| *cols > 0),
                context["rows"].as_u64().filter(|rows| *rows > 0),
            )
        {
            frontend.cols = cols as usize;
            frontend.rows = rows as usize;
        }
        Ok(frontend)
    }

    fn apply(&mut self, params: &Value) {
        match apply_input(params) {
            Ok(Some(input)) => {
                if let Input::Resize(cols, rows) = &input {
                    self.cols = *cols;
                    self.rows = *rows;
                }
                self.pending.push_back(input);
            }
            Ok(None) => {}
            Err(err) => crate::debug_log(&format!("agent.input: {err}")),
        }
    }

    /// Decodes the `agent.input` commands waiting in the inbox and pops the
    /// next input.
    fn take_ready(&mut self) -> Option<Input> {
        while let Some(command) = self.inbox.pop_input() {
            self.apply(&command["params"]);
        }
        self.pending.pop_front()
    }

    /// Sends the buffered frame as one `agent.frame` command. Called right
    /// before the loop waits for input.
    pub fn flush_frame(&mut self) {
        if self.frame.is_empty() || self.closed {
            return;
        }
        let ansi = std::mem::take(&mut self.frame);
        if let Err(err) = self.link.send_command("agent.frame", json!({"ansi": ansi})) {
            self.closed = true;
            crate::debug_log(&format!("agent.frame: {err}"));
        }
    }
}

/// `agent.input` params → an [`Input`]: a key event, a paste, or a resize.
pub fn apply_input(params: &Value) -> Result<Option<Input>, String> {
    match params["kind"].as_str() {
        Some("key") => decode_key(&params["key"]).map(|key| Some(Input::Key(key))),
        Some("paste") => Ok(params["text"]
            .as_str()
            .filter(|text| !text.is_empty())
            .map(|text| Input::Paste(text.to_owned()))),
        Some("resize") => {
            let cols = params["cols"].as_u64().unwrap_or(0) as usize;
            let rows = params["rows"].as_u64().unwrap_or(0) as usize;
            if cols == 0 || rows == 0 {
                return Ok(None);
            }
            Ok(Some(Input::Resize(cols, rows)))
        }
        other => Err(format!("unknown input kind {other:?}")),
    }
}

impl Frontend for BridgeFrontend {
    fn is_raw(&self) -> bool {
        true
    }

    fn enter(&mut self) -> Result<(), String> {
        Ok(())
    }

    fn is_closed(&self) -> bool {
        self.closed || self.link.is_closed()
    }

    fn leave(&mut self) {
        if self.leaving || self.closed || self.link.is_closed() {
            return;
        }
        self.leaving = true;
        self.flush_frame();
        let _ = self.link.send_command("agent.exit", json!({"code": 0}));
        // The process exits right after the UI loop: wait for the io thread
        // to put the final frame and `agent.exit` on the pipe.
        self.link.flush(Duration::from_secs(1));
    }

    fn write(&mut self, text: &str) {
        self.frame.push_str(text);
    }

    fn size(&self) -> (usize, usize) {
        (self.cols.max(1), self.rows.max(1))
    }

    fn poll(&mut self, wait: Duration) -> Option<Input> {
        if let Some(input) = self.take_ready() {
            return Some(input);
        }
        self.flush_frame();
        if self.link.is_closed() {
            self.closed = true;
            crate::cancel::set();
            return None;
        }
        if self.inbox.wait_input(wait) {
            return self.take_ready();
        }
        if self.link.is_closed() {
            self.closed = true;
            crate::cancel::set();
        }
        None
    }

    fn take_events(&mut self) -> Vec<Value> {
        self.inbox.take_others()
    }

    fn sync(&mut self) {
        self.flush_frame();
    }
}

/// The cancel latch's input source in agent-mode: scans the pane's
/// `agent.input` commands while a turn blocks, latches cancellation on
/// Esc/Ctrl+C (or a closed bridge: tking closed the pane) and puts every
/// other input back so the frontend still sees it after the turn.
pub fn cancel_source(
    inbox: Arc<Inbox>,
    link: BridgeLink,
) -> impl Fn() -> Option<Input> + Send + Sync + 'static {
    move || {
        let mut cancel = None;
        let mut keep = Vec::new();
        while let Some(command) = inbox.pop_input() {
            match apply_input(&command["params"]) {
                Ok(Some(input)) if crate::cancel::is_cancel_input(&input) => {
                    if cancel.is_none() {
                        cancel = Some(input);
                    }
                }
                Ok(Some(_)) => keep.push(command),
                Ok(None) => {}
                Err(err) => crate::debug_log(&format!("agent.input: {err}")),
            }
        }
        inbox.push_front_inputs(keep);
        if cancel.is_some() {
            return cancel;
        }
        if link.is_closed() {
            crate::cancel::set();
        }
        None
    }
}

/// One `agent.input {kind:"key"}` payload as tking sends it: the physical
/// `GhosttyKey` code (`key`), the Ghostty modifier bits (`mods`), the layout
/// text, the action (0 release, 1 press, 2 repeat) and the unshifted char.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct WireKey {
    pub key: i32,
    #[serde(default)]
    pub mods: u16,
    #[serde(default)]
    pub text: String,
    #[serde(default = "press_action")]
    pub action: i32,
    #[serde(default)]
    pub unshifted: Option<char>,
}

fn press_action() -> i32 {
    1
}

const GHOSTTY_MODS_SHIFT: u16 = 1 << 0;
const GHOSTTY_MODS_CTRL: u16 = 1 << 1;
const GHOSTTY_MODS_ALT: u16 = 1 << 2;
const GHOSTTY_MODS_SUPER: u16 = 1 << 3;

/// The crossterm modifier mask for a Ghostty modifier mask.
pub fn crossterm_mods(mods: u16) -> KeyModifiers {
    let mut out = KeyModifiers::NONE;
    if mods & GHOSTTY_MODS_SHIFT != 0 {
        out |= KeyModifiers::SHIFT;
    }
    if mods & GHOSTTY_MODS_CTRL != 0 {
        out |= KeyModifiers::CONTROL;
    }
    if mods & GHOSTTY_MODS_ALT != 0 {
        out |= KeyModifiers::ALT;
    }
    if mods & GHOSTTY_MODS_SUPER != 0 {
        out |= KeyModifiers::SUPER;
    }
    out
}

/// Ghostty modifier bits for a crossterm modifier mask.
pub fn ghostty_mods(mods: KeyModifiers) -> u16 {
    let mut out = 0;
    if mods.contains(KeyModifiers::SHIFT) {
        out |= GHOSTTY_MODS_SHIFT;
    }
    if mods.contains(KeyModifiers::CONTROL) {
        out |= GHOSTTY_MODS_CTRL;
    }
    if mods.contains(KeyModifiers::ALT) {
        out |= GHOSTTY_MODS_ALT;
    }
    if mods.contains(KeyModifiers::SUPER) {
        out |= GHOSTTY_MODS_SUPER;
    }
    out
}

/// Restores a crossterm `KeyEvent` from the tking wire key: the physical key
/// gives the crossterm code, the layout `text`/`unshifted` give the produced
/// character (so the Russian layout and Ctrl+letter reach the same code
/// paths as a real terminal). Unknown codes yield `KeyCode::Null`.
pub fn decode_key(value: &Value) -> Result<KeyEvent, String> {
    let wire: WireKey =
        serde_json::from_value(value.clone()).map_err(|err| format!("bad key: {err}"))?;
    let kind = match wire.action {
        0 => KeyEventKind::Release,
        1 => KeyEventKind::Press,
        2 => KeyEventKind::Repeat,
        other => return Err(format!("bad key action {other}")),
    };
    let modifiers = crossterm_mods(wire.mods);
    let code = wire_code(&wire);
    Ok(KeyEvent::new_with_kind(code, modifiers, kind))
}

fn wire_code(wire: &WireKey) -> KeyCode {
    let text = wire.text.chars().next().filter(|ch| !ch.is_control());
    let unshifted = wire.unshifted.filter(|ch| !ch.is_control());
    match wire.key {
        53 => KeyCode::Backspace,
        58 | 97 => KeyCode::Enter,
        76 => KeyCode::Left,
        77 => KeyCode::Right,
        78 => KeyCode::Up,
        75 => KeyCode::Down,
        71 => KeyCode::Home,
        69 => KeyCode::End,
        74 => KeyCode::PageUp,
        73 => KeyCode::PageDown,
        64 => KeyCode::Tab,
        68 => KeyCode::Delete,
        72 => KeyCode::Insert,
        120 => KeyCode::Esc,
        63 => KeyCode::Char(' '),
        121..=144 => KeyCode::F((wire.key - 120) as u8),
        // Letters and digits: the layout text wins, else the physical key.
        20..=45 => text
            .or(unshifted)
            .map(KeyCode::Char)
            .unwrap_or_else(|| KeyCode::Char(letter_for(wire.key))),
        6..=15 => text.or(unshifted).map(KeyCode::Char).unwrap_or_else(|| {
            KeyCode::Char(char::from_digit((wire.key - 6) as u32, 10).unwrap_or('?'))
        }),
        1 => KeyCode::Char(text.or(unshifted).unwrap_or('`')),
        2 => KeyCode::Char(text.or(unshifted).unwrap_or('\\')),
        3 => KeyCode::Char(text.or(unshifted).unwrap_or('[')),
        4 => KeyCode::Char(text.or(unshifted).unwrap_or(']')),
        5 => KeyCode::Char(text.or(unshifted).unwrap_or(',')),
        16 => KeyCode::Char(text.or(unshifted).unwrap_or('=')),
        46 => KeyCode::Char(text.or(unshifted).unwrap_or('-')),
        47 => KeyCode::Char(text.or(unshifted).unwrap_or('.')),
        48 => KeyCode::Char(text.or(unshifted).unwrap_or('\'')),
        49 => KeyCode::Char(text.or(unshifted).unwrap_or(';')),
        50 => KeyCode::Char(text.or(unshifted).unwrap_or('/')),
        _ => text
            .or(unshifted)
            .map(KeyCode::Char)
            .unwrap_or(KeyCode::Null),
    }
}

fn letter_for(code: i32) -> char {
    // 20..=45 is A..=Z in the GhosttyKey order.
    char::from_u32('a' as u32 + (code - 20) as u32).unwrap_or('?')
}

/// Encodes a crossterm key event as the tking wire form (`{key, mods, text,
/// action, unshifted}`) for tests; the inverse of [`decode_key`].
#[cfg(test)]
pub fn encode_key(key: &KeyEvent) -> Value {
    let (code, text, unshifted) = match key.code {
        KeyCode::Char(ch) => (char_code(ch), ch.to_string(), Some(ch)),
        KeyCode::Enter => (58, String::new(), None),
        KeyCode::Backspace => (53, String::new(), None),
        KeyCode::Left => (76, String::new(), None),
        KeyCode::Right => (77, String::new(), None),
        KeyCode::Up => (78, String::new(), None),
        KeyCode::Down => (75, String::new(), None),
        KeyCode::Home => (71, String::new(), None),
        KeyCode::End => (69, String::new(), None),
        KeyCode::PageUp => (74, String::new(), None),
        KeyCode::PageDown => (73, String::new(), None),
        KeyCode::Tab => (64, String::new(), None),
        KeyCode::Delete => (68, String::new(), None),
        KeyCode::Insert => (72, String::new(), None),
        KeyCode::Esc => (120, String::new(), None),
        KeyCode::F(number) => (120 + i32::from(number), String::new(), None),
        _ => (0, String::new(), None),
    };
    json!({
        "key": code,
        "mods": ghostty_mods(key.modifiers),
        "text": text,
        "action": match key.kind {
            KeyEventKind::Release => 0,
            KeyEventKind::Press => 1,
            KeyEventKind::Repeat => 2,
        },
        "unshifted": unshifted,
    })
}

#[cfg(test)]
fn char_code(ch: char) -> i32 {
    let lower = ch.to_ascii_lowercase();
    if lower.is_ascii_lowercase() {
        return 20 + (lower as i32 - 'a' as i32);
    }
    if lower.is_ascii_digit() {
        return 6 + (lower as i32 - '0' as i32);
    }
    match ch {
        ' ' => 63,
        '`' => 1,
        '\\' => 2,
        '[' => 3,
        ']' => 4,
        ',' => 5,
        '=' => 16,
        '-' => 46,
        '.' => 47,
        '\'' => 48,
        ';' => 49,
        '/' => 50,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wire(key: KeyEvent) -> Value {
        encode_key(&key)
    }

    #[test]
    fn letters_and_digits_decode_from_the_layout_text_and_the_physical_key() {
        let key = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE);
        assert_eq!(decode_key(&wire(key)).unwrap(), key);
        let key = KeyEvent::new(KeyCode::Char('5'), KeyModifiers::SHIFT);
        assert_eq!(decode_key(&wire(key)).unwrap(), key);

        // Russian layout: physical A, text "ф".
        let ru = json!({"key": 20, "mods": 0, "text": "ф", "action": 1, "unshifted": "a"});
        assert_eq!(
            decode_key(&ru).unwrap(),
            KeyEvent::new(KeyCode::Char('ф'), KeyModifiers::NONE)
        );
        // Ctrl+С on a Russian layout: no text, unshifted "с".
        let ru_ctrl = json!({"key": 22, "mods": 2, "text": "", "action": 1, "unshifted": "с"});
        assert_eq!(
            decode_key(&ru_ctrl).unwrap(),
            KeyEvent::new(KeyCode::Char('с'), KeyModifiers::CONTROL)
        );
        // A key with no text at all still maps to the physical letter.
        let bare = json!({"key": 23, "mods": 0, "text": "", "action": 1});
        assert_eq!(
            decode_key(&bare).unwrap(),
            KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE)
        );
    }

    #[test]
    fn named_keys_actions_and_modifiers_survive_the_wire_form() {
        for code in [
            KeyCode::Enter,
            KeyCode::Backspace,
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Home,
            KeyCode::End,
            KeyCode::PageUp,
            KeyCode::PageDown,
            KeyCode::Tab,
            KeyCode::Delete,
            KeyCode::Insert,
            KeyCode::Esc,
            KeyCode::F(1),
            KeyCode::F(12),
            KeyCode::Char(' '),
        ] {
            for (mods, kind) in [
                (KeyModifiers::NONE, KeyEventKind::Press),
                (
                    KeyModifiers::SHIFT | KeyModifiers::CONTROL,
                    KeyEventKind::Press,
                ),
                (KeyModifiers::ALT, KeyEventKind::Repeat),
                (KeyModifiers::NONE, KeyEventKind::Release),
            ] {
                let key = KeyEvent::new_with_kind(code, mods, kind);
                assert_eq!(decode_key(&wire(key)).unwrap(), key, "{code:?} {kind:?}");
            }
        }
    }

    #[test]
    fn malformed_keys_are_rejected_not_guessed() {
        assert!(decode_key(&json!({"key": 58, "action": 9})).is_err());
        assert!(decode_key(&json!({"mods": 1})).is_err());
        assert!(decode_key(&json!({"key": "enter"})).is_err());
        assert!(decode_key(&json!(null)).is_err());
        // Unknown key codes are tolerated and become Null (dropped by the
        // input handlers).
        let unknown = decode_key(&json!({"key": 999, "mods": 0, "text": "", "action": 1})).unwrap();
        assert_eq!(unknown.code, KeyCode::Null);
    }

    #[test]
    fn ghostty_and_crossterm_modifier_masks_round_trip() {
        for mods in [
            KeyModifiers::NONE,
            KeyModifiers::SHIFT,
            KeyModifiers::CONTROL,
            KeyModifiers::ALT,
            KeyModifiers::SUPER,
            KeyModifiers::SHIFT | KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
        ] {
            assert_eq!(crossterm_mods(ghostty_mods(mods)), mods);
        }
    }

    #[test]
    fn agent_input_kinds_map_to_keys_paste_and_resize() {
        let key = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE);
        let encoded = wire(key);
        assert_eq!(
            apply_input(&json!({"kind": "key", "key": encoded})).unwrap(),
            Some(Input::Key(key))
        );
        assert_eq!(
            apply_input(&json!({"kind": "paste", "text": "two\nlines"})).unwrap(),
            Some(Input::Paste("two\nlines".to_owned()))
        );
        assert_eq!(
            apply_input(&json!({"kind": "paste", "text": ""})).unwrap(),
            None
        );
        assert_eq!(
            apply_input(&json!({"kind": "resize", "cols": 100, "rows": 30})).unwrap(),
            Some(Input::Resize(100, 30))
        );
        assert_eq!(
            apply_input(&json!({"kind": "resize", "cols": 0, "rows": 0})).unwrap(),
            None
        );
        assert!(apply_input(&json!({"kind": "scroll", "lines": -3})).is_err());
        assert!(apply_input(&json!({"kind": "key", "key": {"key": "bogus"}})).is_err());
        assert!(apply_input(&json!({})).is_err());
    }

    #[test]
    fn literal_ghostty_wire_codes_decode_to_the_crossterm_keys() {
        // Literal wire keys as tking sends them (GhosttyKey values).
        for (wire, code) in [
            (
                json!({"key": 120, "mods": 0, "text": "", "action": 1}),
                KeyCode::Esc,
            ),
            (
                json!({"key": 58, "mods": 0, "text": "\r", "action": 1}),
                KeyCode::Enter,
            ),
            (
                json!({"key": 53, "mods": 0, "text": "", "action": 1}),
                KeyCode::Backspace,
            ),
            (
                json!({"key": 64, "mods": 0, "text": "\t", "action": 1}),
                KeyCode::Tab,
            ),
            (
                json!({"key": 76, "mods": 0, "text": "", "action": 1}),
                KeyCode::Left,
            ),
            (
                json!({"key": 77, "mods": 0, "text": "", "action": 1}),
                KeyCode::Right,
            ),
            (
                json!({"key": 78, "mods": 0, "text": "", "action": 1}),
                KeyCode::Up,
            ),
            (
                json!({"key": 75, "mods": 0, "text": "", "action": 1}),
                KeyCode::Down,
            ),
            (
                json!({"key": 71, "mods": 0, "text": "", "action": 1}),
                KeyCode::Home,
            ),
            (
                json!({"key": 69, "mods": 0, "text": "", "action": 1}),
                KeyCode::End,
            ),
            (
                json!({"key": 74, "mods": 0, "text": "", "action": 1}),
                KeyCode::PageUp,
            ),
            (
                json!({"key": 73, "mods": 0, "text": "", "action": 1}),
                KeyCode::PageDown,
            ),
            (
                json!({"key": 68, "mods": 0, "text": "", "action": 1}),
                KeyCode::Delete,
            ),
            (
                json!({"key": 72, "mods": 0, "text": "", "action": 1}),
                KeyCode::Insert,
            ),
            (
                json!({"key": 63, "mods": 0, "text": " ", "action": 1}),
                KeyCode::Char(' '),
            ),
            (
                json!({"key": 121, "mods": 0, "text": "", "action": 1}),
                KeyCode::F(1),
            ),
            (
                json!({"key": 132, "mods": 0, "text": "", "action": 1}),
                KeyCode::F(12),
            ),
        ] {
            assert_eq!(decode_key(&wire).unwrap().code, code, "{wire}");
        }
    }

    fn fake_bridge() -> crate::bridge::Bridge {
        let mut bridge = crate::bridge::Bridge::fake(|method, _| match method {
            "context.pane" => Ok(json!({"cols": 100, "rows": 30})),
            _ => Ok(Value::Null),
        });
        bridge.pane = 7;
        bridge
    }

    #[test]
    fn the_frontend_reads_keys_paste_and_resize_from_the_inbox() {
        let bridge = fake_bridge();
        let inbox = bridge.inbox();
        let mut frontend = BridgeFrontend::new(bridge.link(), inbox.clone()).unwrap();
        assert_eq!(frontend.size(), (100, 30));
        inbox.push(json!({"command": "agent.input", "params": {"kind": "key", "key": {"key": 120, "mods": 0, "text": "", "action": 1}}}));
        inbox.push(json!({"command": "agent.input", "params": {"kind": "paste", "text": "hi"}}));
        inbox.push(json!({"command": "agent.input", "params": {"kind": "resize", "cols": 120, "rows": 40}}));
        assert_eq!(
            frontend.poll(Duration::from_millis(50)),
            Some(Input::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)))
        );
        assert_eq!(
            frontend.poll(Duration::from_millis(50)),
            Some(Input::Paste("hi".to_owned()))
        );
        assert_eq!(
            frontend.poll(Duration::from_millis(50)),
            Some(Input::Resize(120, 40))
        );
        assert_eq!(
            frontend.size(),
            (120, 40),
            "a resize input updates the size the TUI draws at"
        );
        assert_eq!(frontend.poll(Duration::ZERO), None);
        assert!(!frontend.is_closed());
    }

    #[test]
    fn a_queued_input_is_returned_without_waiting_again() {
        let bridge = fake_bridge();
        let inbox = bridge.inbox();
        let mut frontend = BridgeFrontend::new(bridge.link(), inbox.clone()).unwrap();
        inbox.push(json!({"command": "agent.input", "params": {"kind": "paste", "text": "a"}}));
        inbox.push(json!({"command": "agent.input", "params": {"kind": "paste", "text": "b"}}));
        assert_eq!(
            frontend.poll(Duration::from_millis(500)),
            Some(Input::Paste("a".to_owned()))
        );
        let start = std::time::Instant::now();
        assert_eq!(
            frontend.poll(Duration::from_millis(500)),
            Some(Input::Paste("b".to_owned()))
        );
        assert!(
            start.elapsed() < Duration::from_millis(200),
            "waited {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn commands_that_are_not_input_are_kept_for_the_agent() {
        let bridge = fake_bridge();
        let inbox = bridge.inbox();
        let mut frontend = BridgeFrontend::new(bridge.link(), inbox.clone()).unwrap();
        inbox.push(json!({"command": "agent.other", "params": {"x": 1}}));
        assert_eq!(frontend.poll(Duration::ZERO), None);
        let events = frontend.take_events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["command"], "agent.other");
        assert!(frontend.take_events().is_empty());
    }

    #[test]
    fn the_cancel_source_reads_esc_and_ctrl_c_from_the_inbox() {
        let bridge = fake_bridge();
        let inbox = bridge.inbox();
        let source = cancel_source(inbox.clone(), bridge.link());
        assert!(source().is_none());
        inbox.push(json!({"command": "agent.input", "params": {"kind": "key", "key": {"key": 120, "mods": 0, "text": "", "action": 1}}}));
        let input = source().expect("Esc from the pane");
        assert!(matches!(input, Input::Key(key) if crate::cancel::is_cancel_key(&key)));
        inbox.push(json!({"command": "agent.input", "params": {"kind": "key", "key": {"key": 22, "mods": 2, "text": "", "action": 1, "unshifted": "с"}}}));
        let input = source().expect("Ctrl+С from the pane");
        assert!(matches!(input, Input::Key(key) if crate::cancel::is_cancel_key(&key)));
        assert!(source().is_none());
    }

    #[test]
    fn the_cancel_source_leaves_other_inputs_to_the_frontend() {
        let bridge = fake_bridge();
        let inbox = bridge.inbox();
        let source = cancel_source(inbox.clone(), bridge.link());
        let key = |code: i32, text: &str| json!({"command": "agent.input", "params": {"kind": "key", "key": {"key": code, "mods": 0, "text": text, "action": 1}}});
        inbox.push(key(20, "a"));
        inbox.push(key(120, ""));
        inbox.push(key(21, "b"));
        inbox.push(json!({"command": "agent.input", "params": {"kind": "paste", "text": "hi"}}));
        let input = source().expect("Esc from the pane");
        assert!(matches!(input, Input::Key(key) if crate::cancel::is_cancel_key(&key)));
        let mut frontend = BridgeFrontend::new(bridge.link(), inbox.clone()).unwrap();
        assert_eq!(
            frontend.poll(Duration::ZERO),
            Some(Input::Key(KeyEvent::new(
                KeyCode::Char('a'),
                KeyModifiers::NONE
            )))
        );
        assert_eq!(
            frontend.poll(Duration::ZERO),
            Some(Input::Key(KeyEvent::new(
                KeyCode::Char('b'),
                KeyModifiers::NONE
            )))
        );
        assert_eq!(
            frontend.poll(Duration::ZERO),
            Some(Input::Paste("hi".to_owned()))
        );
        assert_eq!(frontend.poll(Duration::ZERO), None);
    }
}
