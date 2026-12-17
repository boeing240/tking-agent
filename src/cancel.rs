use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};

static CANCELLED: AtomicBool = AtomicBool::new(false);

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
