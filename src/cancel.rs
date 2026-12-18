use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind};

use crate::input::ctrl_letter;

static CANCELLED: AtomicBool = AtomicBool::new(false);
static RESIZED: AtomicBool = AtomicBool::new(false);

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

/// True once after a terminal resize was seen by [`poll`], so the turn loop
/// can repaint the panel even when a blocking tool consumed the event.
pub fn take_resized() -> bool {
    RESIZED.swap(false, Ordering::SeqCst)
}

fn note_resized() {
    RESIZED.store(true, Ordering::SeqCst);
}

pub fn set() {
    CANCELLED.store(true, Ordering::SeqCst);
}

/// Latches cancellation on Esc or Ctrl+C. Call from the UI thread; worker
/// threads only read `requested()`.
pub fn poll() -> bool {
    if requested() {
        return true;
    }
    while event::poll(Duration::from_millis(0)).unwrap_or(false) {
        match event::read() {
            Ok(Event::Key(key)) if key.kind != KeyEventKind::Release => {
                if is_cancel_key(&key) {
                    set();
                    return true;
                }
            }
            Ok(Event::Resize(_, _)) => {
                note_resized();
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    requested()
}

fn is_cancel_key(key: &KeyEvent) -> bool {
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
    fn a_seen_resize_is_taken_once() {
        let _ = take_resized();
        note_resized();
        assert!(take_resized());
        assert!(!take_resized(), "the flag clears after one repaint");
    }
}
