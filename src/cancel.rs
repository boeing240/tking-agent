use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};

static CANCELLED: AtomicBool = AtomicBool::new(false);

pub fn reset() {
    CANCELLED.store(false, Ordering::SeqCst);
}

pub fn requested() -> bool {
    CANCELLED.load(Ordering::SeqCst)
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
                if key.code == KeyCode::Esc
                    || (key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL))
                {
                    set();
                    return true;
                }
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    requested()
}
