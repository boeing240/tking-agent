mod input;
mod keys;
mod modal;
mod panel;
mod text;
mod theme;
mod transcript;

#[cfg(test)]
mod tests;

pub use input::{CompletionItem, CompletionState};
#[cfg(test)]
pub use keys::key_input;
pub use keys::{
    ChooseAction, InputAction, KeyInput, PickerAction, PickerItem, batch_inputs, choose_action,
    collect_paste, filter_picker, paste_continuation_char, picker_action,
};
pub use panel::Phase;
pub use text::char_width;
pub use theme::{Theme, paint, parse_hex};

use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::Duration;

use crate::frontend::{Frontend, Input};
use crate::render::MarkdownLite;
use crate::slash;
use input::PasteBlock;
use panel::DrawnPanel;

pub struct Tui {
    pub frontend: Box<dyn Frontend>,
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
    drawn: Option<DrawnPanel>,
    region_top: usize,
    transcript_pos: (usize, usize),
    transcript_rows: usize,
    pending_wrap: bool,
    modal_lines: Option<Vec<String>>,
    modal_cursor: Option<usize>,
    #[cfg(test)]
    size: Option<(usize, usize)>,
    raw: bool,
    turn_active: bool,
    tick_count: usize,
    markdown: MarkdownLite,
    completion: Option<CompletionState>,
    completion_dismissed: Option<String>,
    transcript: Vec<String>,
    transcript_styled: Vec<String>,
    paste_blocks: Vec<PasteBlock>,
    next_paste_id: usize,
    input_queue: VecDeque<Input>,
}

impl Default for Tui {
    fn default() -> Tui {
        Tui::new()
    }
}

impl Tui {
    /// Pops the next pending input: a key or paste the frontend queued
    /// (drag + drop, a bridge burst), or one from the frontend itself.
    pub fn poll_input(&mut self, wait: Duration) -> Option<Input> {
        self.frontend.sync();
        if let Some(input) = self.input_queue.pop_front() {
            return Some(input);
        }
        self.frontend.poll(wait)
    }

    pub fn push_input(&mut self, input: Input) {
        self.input_queue.push_back(input);
    }
}
