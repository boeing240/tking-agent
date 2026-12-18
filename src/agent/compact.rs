use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEventKind};

use crate::cancel;
use crate::provider::{self, Message, Provider, Request, StreamEvent};
use crate::tui::Tui;

use super::Agent;
use super::chat::truncate_chars;
use super::turn::estimate_message;

const DEFAULT_CONTEXT_WINDOW: u64 = 32_000;
const DEFAULT_COMPACT_AT: f64 = 0.75;
const MIN_COMPACT_KEEP: usize = 4;

impl Agent {
    pub(super) fn context_window(&self) -> u64 {
        self.config
            .resolve_model(&self.provider_name)
            .ok()
            .and_then(|provider| provider.context_window)
            .map(u64::from)
            .unwrap_or(DEFAULT_CONTEXT_WINDOW)
    }

    pub(super) fn compact_provider(&self) -> Arc<dyn Provider> {
        let configured = self
            .config
            .compact_profile
            .as_deref()
            .filter(|name| self.config.profile(name).is_some())
            .or_else(|| self.config.profile("smol").map(|_| "smol"));
        match configured {
            Some(name) if name != self.provider_name => {
                provider::create(&self.config, name).unwrap_or_else(|_| Arc::clone(&self.provider))
            }
            _ => Arc::clone(&self.provider),
        }
    }

    /// Manual `/compact`: summarizes everything before the last user turn
    /// even when the automatic threshold was not reached. The current turn
    /// stays intact when it fits the keep budget; otherwise only the last
    /// user prompt is kept, the same fallback as overflow recovery.
    pub(super) fn compact_now(&mut self, tui: &mut Tui) {
        let Some(last_user) = self
            .messages
            .iter()
            .rposition(|message| message.role == "user")
        else {
            tui.print_line("[nothing to compact]");
            return;
        };
        let has_older = self.messages[..last_user]
            .iter()
            .any(|message| message.role != "system");
        if !has_older {
            tui.print_line("[nothing to compact]");
            return;
        }
        let interactive = tui.is_interactive();
        if interactive {
            tui.begin_turn();
        }
        let _ = self.compact(tui, true);
        if interactive {
            tui.end_turn();
        }
    }

    pub(super) fn maybe_compact(&mut self, tui: &mut Tui) {
        let window = self.context_window();
        let compact_at = self
            .config
            .compact_at
            .unwrap_or(DEFAULT_COMPACT_AT)
            .clamp(0.1, 0.95);
        let threshold = (window as f64 * compact_at) as u64;
        let total: u64 = self.messages.iter().map(estimate_message).sum();
        if total < threshold || self.messages.len() <= MIN_COMPACT_KEEP {
            return;
        }
        let _ = self.compact(tui, false);
    }

    /// Summarizes older messages and keeps the recent ones. With `force` the
    /// size threshold is skipped and the history is always cut down: the last
    /// user prompt is kept, and when the current turn (assistant/tool steps)
    /// exceeds the keep budget the whole history is summarized down to that
    /// prompt, so a provider context-overflow error makes progress.
    pub(super) fn compact(&mut self, tui: &mut Tui, force: bool) -> Compaction {
        let keep_budget = ((self.context_window() as f64 * 0.25) as u64).max(1);
        if force {
            let Some(last_user) = self
                .messages
                .iter()
                .rposition(|message| message.role == "user")
            else {
                return Compaction::Skipped;
            };
            let suffix_tokens: u64 = self.messages[last_user..]
                .iter()
                .map(estimate_message)
                .sum();
            let has_older_history = self.messages[..last_user]
                .iter()
                .any(|message| message.role != "system");
            let (old, keep, summarized) =
                if last_user > 0 && has_older_history && suffix_tokens <= keep_budget {
                    (
                        self.messages[..last_user].to_vec(),
                        self.messages[last_user..].to_vec(),
                        last_user,
                    )
                } else if self.messages.len() > 1 {
                    // The current turn alone is too large: summarize the whole
                    // history (including current assistant/tool steps) and keep
                    // only the last user prompt so the retry has a small history.
                    (
                        self.messages.clone(),
                        vec![self.messages[last_user].clone()],
                        self.messages.len() - 1,
                    )
                } else {
                    return Compaction::Skipped;
                };
            return self.apply_compaction(tui, old, keep, summarized);
        }
        let mut kept = 0usize;
        let mut kept_tokens = 0u64;
        let mut cut = self.messages.len();
        while cut > 0 {
            let tokens = estimate_message(&self.messages[cut - 1]);
            if kept >= MIN_COMPACT_KEEP && kept_tokens + tokens > keep_budget {
                break;
            }
            kept += 1;
            kept_tokens += tokens;
            cut -= 1;
        }
        let original_cut = cut;
        while cut < self.messages.len() && self.messages[cut].role != "user" {
            cut += 1;
        }
        if cut >= self.messages.len() {
            let mut back = original_cut;
            while back > 0 && self.messages[back].role != "user" {
                back -= 1;
            }
            if back == 0 || self.messages[back].role != "user" {
                cut = 0;
            } else {
                cut = back;
            }
        }
        if cut == 0 || cut >= self.messages.len() {
            return Compaction::Skipped;
        }
        let old = self.messages[..cut].to_vec();
        let keep = self.messages[cut..].to_vec();
        self.apply_compaction(tui, old, keep, cut)
    }

    fn apply_compaction(
        &mut self,
        tui: &mut Tui,
        old: Vec<Message>,
        keep: Vec<Message>,
        summarized: usize,
    ) -> Compaction {
        let previous = self.messages.clone();
        let summary = match self.summarize_with_model(&old, tui) {
            SummaryOutcome::Summary(text) => text,
            SummaryOutcome::Cancelled => {
                tui.print_line("[compaction cancelled]");
                return Compaction::Cancelled;
            }
            SummaryOutcome::Failed => summarize_messages(&old),
        };
        self.messages = vec![Message::system(summary)];
        self.messages.extend(keep);
        if let Err(err) = self.session.rewrite(&self.messages) {
            self.messages = previous;
            tui.print_line(&format!("session save failed: {err}"));
            return Compaction::Skipped;
        }
        tui.print_line(&format!("[compacted {summarized} earlier messages]"));
        Compaction::Compacted
    }

    fn summarize_with_model(&mut self, messages: &[Message], tui: &mut Tui) -> SummaryOutcome {
        let provider = self.compact_provider();
        let model = provider.model().to_owned();
        let mut input = Vec::with_capacity(messages.len() + 1);
        input.push(Message::system(
            "You summarize earlier conversation for an ongoing coding session. Keep file paths, decisions, commands, errors and open tasks. Reply with a concise summary only.",
        ));
        input.extend(messages.iter().cloned());
        let request = Request {
            model: model.clone(),
            messages: input,
            tools: Vec::new(),
            max_tokens: self.config.max_tokens,
        };
        let (tx, rx) = mpsc::channel::<Result<StreamEvent, String>>();
        let request_clone = request.clone();
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let stream_cancel = cancel::CancelToken::flag(Arc::clone(&cancel_flag));
        let handle = thread::spawn(move || {
            let result = provider.stream(
                &request_clone,
                &mut |event| {
                    let _ = tx.send(Ok(event));
                },
                &stream_cancel,
            );
            if let Err(err) = result {
                let _ = tx.send(Err(err));
            }
        });
        tui.set_phase("compacting");
        let mut text = String::new();
        let mut cancelled = false;
        let mut failed = false;
        loop {
            tui.tick();
            if cancel::take_resized() {
                tui.resize();
            }
            if event::poll(Duration::from_millis(20)).unwrap_or(false) {
                match event::read() {
                    Ok(Event::Key(key))
                        if key.kind != KeyEventKind::Release && key.code == KeyCode::Esc =>
                    {
                        cancel_flag.store(true, Ordering::SeqCst);
                        cancelled = true;
                        break;
                    }
                    Ok(Event::Resize(_, _)) => tui.resize(),
                    _ => {}
                }
            }
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok(Ok(StreamEvent::Text(chunk))) => text.push_str(&chunk),
                Ok(Ok(StreamEvent::Usage { input, output })) => {
                    self.usage.add_for(&model, input, output, &self.config);
                    self.update_status(tui);
                    tui.refresh_footer();
                }
                Ok(Ok(_)) => {}
                Ok(Err(_)) => {
                    failed = true;
                    break;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        tui.clear_phase();
        if cancelled {
            return SummaryOutcome::Cancelled;
        }
        let _ = handle.join();
        let text = text.trim();
        if failed || text.is_empty() {
            return SummaryOutcome::Failed;
        }
        SummaryOutcome::Summary(format!(
            "Summary of earlier conversation: {}",
            truncate_chars(text, 6000)
        ))
    }
}

pub(super) fn is_context_overflow(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    const NEEDLES: &[&str] = &[
        "context_length_exceeded",
        "maximum context length",
        "context length exceeded",
        "context window exceeded",
        "exceeds the context window",
        "exceeds context window",
        "exceed context limit",
        "exceeds context limit",
        "context limit exceeded",
        "prompt is too long",
        "input is too long",
        "reduce the length of the messages",
    ];
    NEEDLES.iter().any(|needle| lower.contains(needle))
}

pub(super) fn summarize_messages(messages: &[Message]) -> String {
    let mut out = String::from("Summary of earlier conversation:\n");
    for message in messages {
        let text = truncate_chars(message.content.trim(), 200);
        let calls: Vec<String> = message
            .tool_calls
            .iter()
            .map(|call| format!("{}({})", call.name, truncate_chars(&call.arguments, 80)))
            .collect();
        if calls.is_empty() {
            out.push_str(&format!("{}: {}\n", message.role, text));
        } else {
            out.push_str(&format!(
                "{}: {} [tools: {}]\n",
                message.role,
                text,
                calls.join(", ")
            ));
        }
        if out.chars().count() > 4000 {
            break;
        }
    }
    truncate_chars(&out, 4000)
}

enum SummaryOutcome {
    Summary(String),
    Cancelled,
    Failed,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Compaction {
    Compacted,
    Skipped,
    Cancelled,
}
