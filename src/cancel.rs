use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};

use crate::frontend::Input;
use crate::input::ctrl_letter;

static CANCELLED: AtomicBool = AtomicBool::new(false);
static RESIZED: AtomicBool = AtomicBool::new(false);
static SOURCE: OnceLock<Box<dyn Fn() -> Option<Input> + Send + Sync>> = OnceLock::new();

/// A per-request cancellation token. Unlike the global [`requested`] flag it
/// can be handed to a provider stream or a background subagent without one
/// Esc cancelling every other operation.
#[derive(Clone)]
pub struct CancelToken {
    check: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl CancelToken {
    pub fn new(check: impl Fn() -> bool + Send + Sync + 'static) -> CancelToken {
        CancelToken {
            check: Arc::new(check),
        }
    }

    pub fn flag(flag: Arc<AtomicBool>) -> CancelToken {
        CancelToken::new(move || flag.load(Ordering::SeqCst))
    }

    pub fn requested(&self) -> bool {
        (self.check)()
    }
}

pub fn reset() {
    CANCELLED.store(false, Ordering::SeqCst);
}

pub fn requested() -> bool {
    CANCELLED.load(Ordering::SeqCst)
}

/// True once after a terminal resize was seen by [`poll_with`], so the turn
/// loop can repaint the panel even when a blocking tool consumed the event.
pub fn take_resized() -> bool {
    RESIZED.swap(false, Ordering::SeqCst)
}

fn note_resized() {
    RESIZED.store(true, Ordering::SeqCst);
}

pub fn set() {
    CANCELLED.store(true, Ordering::SeqCst);
}

/// Feeds one input to the cancel latch: Esc/Ctrl+C sets [`set`], a resize
/// marks [`take_resized`].
pub fn note_input(input: Input) {
    if is_cancel_input(&input) {
        set();
    } else if let Input::Resize(_, _) = input {
        note_resized();
    }
}

/// Esc or Ctrl+C on a press/repeat: a released key is not a cancel.
pub fn is_cancel_input(input: &Input) -> bool {
    match input {
        Input::Key(key) => key.kind != KeyEventKind::Release && is_cancel_key(key),
        _ => false,
    }
}

/// Latches cancellation on Esc or Ctrl+C and notes resizes. Call from the UI
/// thread with a non-blocking `next(wait)` (0 ms wait) or with crossterm's
/// `event::poll` fallback (when no UI loop holds the input); worker threads
/// only read `requested()`.
pub fn poll_with(mut next: impl FnMut(Duration) -> Option<Input>) -> bool {
    if requested() {
        return true;
    }
    while let Some(input) = next(Duration::ZERO) {
        note_input(input);
        if requested() {
            return true;
        }
    }
    requested()
}

/// Installs the input source for agent-mode: [`poll`] then reads pending
/// input from there instead of the process's terminal (agent-mode has no
/// terminal; keys arrive as bridge commands).
pub fn set_source(source: impl Fn() -> Option<Input> + Send + Sync + 'static) {
    let _ = SOURCE.set(Box::new(source));
}

/// Latches cancellation from the installed input source (agent-mode), or
/// from the process's own crossterm events in a terminal.
pub fn poll() -> bool {
    if let Some(source) = SOURCE.get() {
        let source: &dyn Fn() -> Option<Input> = source.as_ref();
        return poll_with(|_| source());
    }
    poll_with(|wait| {
        use crossterm::event;
        if !event::poll(wait).unwrap_or(false) {
            return None;
        }
        match event::read() {
            Ok(event::Event::Key(key)) => Some(Input::Key(key)),
            Ok(event::Event::Resize(cols, rows)) => {
                Some(Input::Resize(cols as usize, rows as usize))
            }
            _ => None,
        }
    })
}

pub fn is_cancel_key(key: &KeyEvent) -> bool {
    key.code == KeyCode::Esc || ctrl_letter(key) == Some('c')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn cancel_key_matches_esc_and_ctrl_c_in_any_layout() {
        assert!(is_cancel_key(&key(KeyCode::Esc, KeyModifiers::NONE)));
        assert!(is_cancel_key(&key(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL
        )));
        assert!(is_cancel_key(&key(
            KeyCode::Char('с'),
            KeyModifiers::CONTROL
        )));
        assert!(!is_cancel_key(&key(
            KeyCode::Char('f'),
            KeyModifiers::CONTROL
        )));
        assert!(!is_cancel_key(&key(KeyCode::Char('c'), KeyModifiers::NONE)));
    }

    #[test]
    fn a_released_cancel_key_is_not_a_cancel() {
        let press = Input::Key(key(KeyCode::Esc, KeyModifiers::NONE));
        let release = Input::Key(KeyEvent::new_with_kind(
            KeyCode::Esc,
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ));
        assert!(is_cancel_input(&press));
        assert!(!is_cancel_input(&release));
        assert!(!is_cancel_input(&Input::Paste("esc".to_owned())));
    }

    #[test]
    fn a_seen_resize_is_taken_once() {
        let _ = take_resized();
        note_resized();
        assert!(take_resized());
        assert!(!take_resized(), "the flag clears after one repaint");
    }
}
