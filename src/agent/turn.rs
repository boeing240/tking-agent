use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEventKind};
use serde_json::Value;

use crate::config::Policy;
use crate::frontend::Input;
use crate::input::ctrl_letter;
use crate::provider::{Message, Request, StreamEvent, ToolCall, ToolSpec};
use crate::tools::{self, ToolContext, ToolOutcome};
use crate::tui::Tui;
use crate::usage::{estimate_bytes, estimate_tokens};
use crate::{cancel, lsp, render, subagent, worktree};

use super::Agent;
use super::chat::{PLAN_OPTIONS, PlanChoice, apply_plan_choice, quote_selection};
use super::compact::{Compaction, is_context_overflow};
use super::prompt::is_read_only;
use super::task::{PendingTask, TaskPlan, task_args};

const NOTIFY_AFTER: Duration = Duration::from_secs(15);
pub(super) const NOTIFY_ERROR_CHARS: usize = 160;

/// How a turn ended, so the completion notification can say what happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TurnOutcome {
    Finished,
    Cancelled,
    StepLimit(usize),
}

impl Agent {
    pub fn run_turn(&mut self, prompt: &str, tui: &mut Tui) -> Result<(), String> {
        let started = Instant::now();
        let result = self.run_turn_inner(prompt, tui);
        // The Esc/Ctrl+C latch belongs to the turn that just returned: a
        // modal or a bridge request after it must not read it as cancelled.
        cancel::reset();
        tui.clear_phase();
        let body = turn_notification(&result);
        self.notify_turn_finished(started.elapsed(), &body);
        self.update_status(tui);
        self.refresh_sessions(tui);
        result.map(|_| ())
    }

    pub(super) fn notify_turn_finished(&mut self, elapsed: Duration, body: &str) {
        let allowed = self
            .bridge
            .as_ref()
            .map(|bridge| bridge.has_permission("notify"))
            .unwrap_or(false);
        if !should_notify(elapsed, allowed) {
            return;
        }
        if let Some(bridge) = self.bridge.as_mut() {
            let _ = bridge.notify("tking-agent", body);
        }
    }

    pub(super) fn run_turn_inner(
        &mut self,
        prompt: &str,
        tui: &mut Tui,
    ) -> Result<TurnOutcome, String> {
        cancel::reset();
        self.reload_if_changed(tui);
        let content = quote_selection(prompt, self.selection.as_deref());
        let user_message = Message::user(content);
        self.session.append(&user_message)?;
        self.messages.push(user_message);
        self.maybe_compact(tui);
        let mut overflow_retried = false;
        let step_limit = self
            .config
            .max_turn_steps
            .map(|steps| steps as usize)
            .filter(|steps| *steps > 0);
        let mut steps = 0usize;
        loop {
            if let Some(limit) = step_limit
                && steps >= limit
            {
                tui.print_styled(
                    &format!("stopped after {limit} steps (max_turn_steps in config)"),
                    tui.theme.error,
                );
                return Ok(TurnOutcome::StepLimit(limit));
            }
            steps += 1;
            self.drain_background_events(tui)?;
            let mut specs = tools::specs();
            if self.plan_mode {
                specs.retain(|spec| is_read_only(&spec.name));
            }
            let mcp_tools = self.mcp.list_tools();
            let mut all_tools: Vec<ToolSpec> = specs;
            all_tools.extend(
                mcp_tools
                    .into_iter()
                    .filter(|spec| !self.plan_mode || is_read_only(&spec.name)),
            );
            let mut messages = Vec::with_capacity(self.messages.len() + 1);
            messages.push(Message::system(self.system_prompt()));
            messages.extend(self.messages.clone());
            let request = Request {
                model: self.provider.model().to_owned(),
                messages: messages.clone(),
                tools: all_tools,
                max_tokens: self.config.max_tokens,
            };
            tui.set_phase("thinking");
            let (text, calls, cancelled) = match self.stream_step(&request, tui) {
                Ok(step) => step,
                Err(err) if !overflow_retried && is_context_overflow(&err) => {
                    overflow_retried = true;
                    tui.print_line("[context limit reached, compacting]");
                    match self.compact(tui, true) {
                        Compaction::Compacted => continue,
                        Compaction::Cancelled => {
                            tui.print_line("[cancelled]");
                            return Ok(TurnOutcome::Cancelled);
                        }
                        Compaction::Skipped => return Err(err),
                    }
                }
                Err(err) => return Err(err),
            };
            if cancelled {
                tui.print_line("[cancelled]");
                if !text.is_empty() {
                    let message = Message::assistant(text);
                    self.session.append(&message)?;
                    self.messages.push(message);
                }
                return Ok(TurnOutcome::Cancelled);
            }
            let mut assistant = Message::assistant(text.clone());
            assistant.tool_calls = calls.clone();
            self.session.append(&assistant)?;
            self.messages.push(assistant);
            if calls.is_empty() {
                if self.plan_mode {
                    tui.print_line("[plan mode] accept the plan to execute it");
                    let options = PLAN_OPTIONS.map(str::to_owned);
                    let index = self.choose(
                        tui,
                        "Plan ready",
                        "Accept the plan, edit it, or cancel?",
                        &options,
                    );
                    let choice = apply_plan_choice(&mut self.plan_mode, index);
                    match choice {
                        PlanChoice::Accept => {
                            return self.run_turn_inner("Proceed with the plan.", tui);
                        }
                        PlanChoice::Edit => {
                            tui.set_input_hint("Describe what to add or change in the plan");
                            tui.print_line(
                                "[plan mode] tell me what to add or change in the plan, then send",
                            );
                            return Ok(TurnOutcome::Finished);
                        }
                        PlanChoice::Cancel => {
                            tui.print_line("[plan mode] plan not accepted; still in plan mode");
                            return Ok(TurnOutcome::Finished);
                        }
                    }
                }
                return Ok(TurnOutcome::Finished);
            }
            for call in &calls {
                let (label, detail) = render::tool_call_line(&call.name, &call.arguments);
                let line = if detail.is_empty() {
                    format!("● {label}")
                } else {
                    format!("● {label} · {detail}")
                };
                tui.print_styled(&line, tui.theme.accent);
            }
            let outcomes = self.run_calls(&calls, tui);
            if cancel::requested() {
                tui.print_line("[cancelled]");
                return Ok(TurnOutcome::Cancelled);
            }
            for (call, (outcome, elapsed)) in calls.iter().zip(outcomes) {
                render_outcome(tui, call, &outcome, elapsed);
                let mut content = outcome.content;
                if content.chars().count() > 16_000 {
                    content = content.chars().take(16_000).collect();
                }
                let message = Message::tool(call.id.clone(), content);
                self.session.append(&message)?;
                self.messages.push(message);
            }
        }
    }

    fn stream_step(
        &mut self,
        request: &Request,
        tui: &mut Tui,
    ) -> Result<(String, Vec<ToolCall>, bool), String> {
        let result = self.stream_step_inner(request, tui);
        self.usage.clear_live();
        self.update_status(tui);
        tui.refresh_footer();
        result
    }

    fn stream_step_inner(
        &mut self,
        request: &Request,
        tui: &mut Tui,
    ) -> Result<(String, Vec<ToolCall>, bool), String> {
        let (tx, rx) = mpsc::channel::<Result<StreamEvent, String>>();
        let provider = Arc::clone(&self.provider);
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
        let estimate_input: u64 = request.messages.iter().map(estimate_message).sum();
        self.usage.set_live(estimate_input, 0);
        tui.status_right = self.build_status_right();
        tui.refresh_footer();
        let mut text = String::new();
        let mut calls = Vec::new();
        let mut turn_input = 0u64;
        let mut turn_output = 0u64;
        let mut streaming = false;
        let mut cancelled = false;
        loop {
            tui.tick();
            if cancel::take_resized() {
                tui.resize();
            }
            self.drain_background_events(tui)?;
            match tui.poll_input(Duration::from_millis(20)) {
                Some(Input::Resize(_, _)) => tui.resize(),
                Some(Input::Key(key)) if key.kind != KeyEventKind::Release => {
                    if key.code == KeyCode::Esc {
                        cancel_flag.store(true, Ordering::SeqCst);
                        cancelled = true;
                        break;
                    }
                    if ctrl_letter(&key) == Some('c') {
                        cancel_flag.store(true, Ordering::SeqCst);
                        cancelled = true;
                        self.quit_requested = true;
                        break;
                    }
                }
                _ => {}
            }
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok(Ok(StreamEvent::Text(chunk))) => {
                    text.push_str(&chunk);
                    self.usage
                        .set_live(estimate_input, estimate_stream_output(&text, &calls));
                    tui.status_right = self.build_status_right();
                    if !streaming {
                        streaming = true;
                        tui.set_phase("streaming");
                    }
                    tui.stream_chunk(&chunk);
                }
                Ok(Ok(StreamEvent::ToolCall(call))) => {
                    calls.push(call);
                    self.usage
                        .set_live(estimate_input, estimate_stream_output(&text, &calls));
                    tui.status_right = self.build_status_right();
                    tui.refresh_footer();
                }
                Ok(Ok(StreamEvent::Usage { input, output })) => {
                    turn_input += input;
                    turn_output += output;
                }
                Ok(Ok(StreamEvent::Done)) => {}
                Ok(Err(err)) => {
                    if streaming {
                        tui.end_stream();
                    }
                    return Err(err);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        if streaming {
            tui.end_stream();
        }
        if !cancelled {
            let _ = handle.join();
        }
        if !cancelled {
            if turn_input == 0 {
                turn_input = estimate_input;
            }
            if turn_output == 0 {
                turn_output = estimate_stream_output(&text, &calls);
            }
            self.usage
                .add_for(&request.model, turn_input, turn_output, &self.config);
        }
        Ok((text, calls, cancelled))
    }

    pub(super) fn run_calls(
        &mut self,
        calls: &[ToolCall],
        tui: &mut Tui,
    ) -> Vec<(ToolOutcome, Duration)> {
        let mut outcomes: Vec<Option<(ToolOutcome, Duration)>> =
            (0..calls.len()).map(|_| None).collect();
        let mut parallel: Vec<PendingTask> = Vec::new();
        let mut ran = vec![false; calls.len()];
        for (index, call) in calls.iter().enumerate() {
            if cancel::requested() {
                break;
            }
            tui.set_phase("waiting for approval");
            match self.authorize(call, tui) {
                Ok(()) => {
                    if let Err(reason) = self.run_pre_tool_hooks(call, tui) {
                        outcomes[index] = Some((ToolOutcome::err(reason), Duration::ZERO));
                        continue;
                    }
                    ran[index] = true;
                    if call.name == "task" {
                        let args: Value =
                            serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
                        match task_args(&args) {
                            Ok(task) => match self.task_plan(&task) {
                                Ok(TaskPlan {
                                    provider,
                                    max_steps,
                                    preloaded,
                                }) => {
                                    let prepared = if task.isolate {
                                        worktree::Worktree::create_with(&self.root, task.merge).map(
                                            |wt| {
                                                let path = wt.path.clone();
                                                (path, Some(wt))
                                            },
                                        )
                                    } else {
                                        Ok((self.root.clone(), None))
                                    };
                                    match prepared {
                                        Ok((root, worktree)) => {
                                            if task.background {
                                                let started = Instant::now();
                                                let handle = subagent::spawn_background(
                                                    subagent::SubagentRequest {
                                                        prompt: task.prompt,
                                                        provider,
                                                        config: self.config.clone(),
                                                        root,
                                                        max_steps,
                                                        preloaded,
                                                    },
                                                    worktree,
                                                );
                                                let id = self.background.register_agent(handle);
                                                outcomes[index] = Some((
                                                    ToolOutcome::ok(format!(
                                                        "started background subagent {id}"
                                                    )),
                                                    started.elapsed(),
                                                ));
                                                self.update_status(tui);
                                                tui.refresh_footer();
                                            } else {
                                                parallel.push(PendingTask {
                                                    index,
                                                    prompt: task.prompt,
                                                    provider,
                                                    max_steps,
                                                    preloaded,
                                                    started: Instant::now(),
                                                    worktree,
                                                });
                                            }
                                        }
                                        Err(err) => {
                                            outcomes[index] =
                                                Some((ToolOutcome::err(err), Duration::ZERO));
                                        }
                                    }
                                }
                                Err(err) => {
                                    outcomes[index] = Some((ToolOutcome::err(err), Duration::ZERO));
                                }
                            },
                            Err(err) => {
                                outcomes[index] = Some((ToolOutcome::err(err), Duration::ZERO));
                            }
                        }
                    } else {
                        tui.set_phase(&format!("running {}", call.name));
                        let started = Instant::now();
                        let outcome = self.execute_call(call, tui);
                        outcomes[index] = Some((outcome, started.elapsed()));
                        self.update_status(tui);
                        tui.refresh_footer();
                    }
                }
                Err(reason) => {
                    outcomes[index] = Some((ToolOutcome::err(reason), Duration::ZERO));
                }
            }
        }
        if !parallel.is_empty() {
            tui.set_phase("running task");
            let config = self.config.clone();
            let root = self.root.clone();
            let (tx, rx) = mpsc::channel();
            let total = parallel.len();
            let mut starts: HashMap<usize, Instant> = HashMap::new();
            let abandoned = Arc::new(AtomicBool::new(false));
            for task in parallel {
                starts.insert(task.index, task.started);
                let config = config.clone();
                let base_root = root.clone();
                let abandoned = Arc::clone(&abandoned);
                let tx = tx.clone();
                thread::spawn(move || {
                    let task_root = task
                        .worktree
                        .as_ref()
                        .map(|wt| wt.path.clone())
                        .unwrap_or(base_root);
                    let result = subagent::run(subagent::SubagentRequest {
                        prompt: task.prompt,
                        provider: task.provider,
                        config,
                        root: task_root,
                        max_steps: task.max_steps,
                        preloaded: task.preloaded,
                    });
                    let result = if abandoned.load(Ordering::SeqCst) || cancel::requested() {
                        Err("cancelled".to_owned())
                    } else {
                        result
                    };
                    let outcome = match (result, task.worktree) {
                        (Ok(text), Some(mut wt)) => match wt.commit() {
                            Ok(report) => {
                                let mut content = format!("{text}\n\n{}", report.render());
                                let mut detached = true;
                                if let Err(err) = wt.detach(true) {
                                    detached = false;
                                    content
                                        .push_str(&format!("\n[worktree cleanup failed: {err}]"));
                                }
                                if detached && wt.merge_requested() {
                                    match wt.merge_into_base() {
                                        Ok(summary) => {
                                            content = format!(
                                                "{text}\n\n{}",
                                                report.render_merged(&summary)
                                            );
                                        }
                                        Err(err) => {
                                            content.push_str(&format!(
                                                "\nmerge failed: {err} (branch {} kept)",
                                                wt.branch
                                            ));
                                        }
                                    }
                                }
                                ToolOutcome::ok(content)
                            }
                            Err(err) => ToolOutcome::err(format!(
                                "worktree commit failed: {err} (worktree kept at {})",
                                wt.path.display()
                            )),
                        },
                        (Ok(text), None) => ToolOutcome::ok(text),
                        (Err(err), Some(mut wt)) => {
                            let mut content = err;
                            if let Err(clean_err) = wt.detach(false) {
                                content
                                    .push_str(&format!("\n[worktree cleanup failed: {clean_err}]"));
                            }
                            ToolOutcome::err(content)
                        }
                        (Err(err), None) => ToolOutcome::err(err),
                    };
                    let _ = tx.send((task.index, outcome));
                });
            }
            let mut received = 0;
            while received < total {
                if cancel::take_resized() {
                    tui.resize();
                }
                tui.tick();
                let _ = self.drain_background_events(tui);
                if let Some(input) = tui.poll_input(Duration::from_millis(0)) {
                    cancel::note_input(input);
                }
                if cancel::requested() {
                    abandoned.store(true, Ordering::SeqCst);
                    break;
                }
                match rx.recv_timeout(Duration::from_millis(50)) {
                    Ok((index, outcome)) => {
                        let elapsed = starts
                            .get(&index)
                            .map(|start| start.elapsed())
                            .unwrap_or_default();
                        outcomes[index] = Some((outcome, elapsed));
                        received += 1;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        }
        let resolved: Vec<(ToolOutcome, Duration)> = outcomes
            .into_iter()
            .map(|outcome| {
                outcome.unwrap_or_else(|| (ToolOutcome::err("cancelled"), Duration::ZERO))
            })
            .collect();
        if !cancel::requested() {
            for (index, (outcome, _)) in resolved.iter().enumerate() {
                if ran[index] {
                    self.run_post_tool_hooks(&calls[index], outcome, tui);
                }
            }
        }
        resolved
    }

    pub(super) fn choose(
        &mut self,
        tui: &mut Tui,
        title: &str,
        message: &str,
        options: &[String],
    ) -> Option<usize> {
        self.choose_highlighted(tui, title, message, options, None)
    }

    pub(super) fn choose_highlighted(
        &mut self,
        tui: &mut Tui,
        title: &str,
        message: &str,
        options: &[String],
        highlights: Option<&[Vec<(usize, usize)>]>,
    ) -> Option<usize> {
        if let Some(bridge) = self.bridge.as_mut()
            && let Ok(index) = bridge.dialog_choose(title, message, options)
        {
            return index;
        }
        tui.set_phase("waiting for approval");
        let result = tui.choose_highlighted(title, message, options, highlights);
        tui.clear_phase();
        result
    }

    fn authorize(&mut self, call: &ToolCall, tui: &mut Tui) -> Result<(), String> {
        if self.plan_mode && !is_read_only(&call.name) {
            return Err(format!(
                "plan mode is read-only; `{}` is disabled until the plan is accepted",
                call.name
            ));
        }
        match self.permissions.policy(&call.name) {
            Policy::Allow => Ok(()),
            Policy::Deny => Err(format!("permission denied by config: `{}`", call.name)),
            Policy::Ask => {
                if self.session_allow.contains(&call.name) {
                    return Ok(());
                }
                let (label, detail) = render::tool_call_line(&call.name, &call.arguments);
                let message = if detail.is_empty() {
                    format!("Allow `{label}`?")
                } else {
                    format!("Allow `{label}`?\n{detail}")
                };
                let options = [
                    "Allow once".to_owned(),
                    "Allow for session".to_owned(),
                    "Deny".to_owned(),
                ];
                match self.choose(tui, "Agent permission", &message, &options) {
                    Some(0) => Ok(()),
                    Some(1) => {
                        self.session_allow.insert(call.name.clone());
                        Ok(())
                    }
                    _ => Err(format!("permission denied by user: `{}`", call.name)),
                }
            }
        }
    }

    pub(super) fn execute_call(&mut self, call: &ToolCall, tui: &mut Tui) -> ToolOutcome {
        let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
        if call.name == "ask_user" {
            return self.ask_user(&args, tui);
        }
        if call.name == "lsp_diagnostics" {
            let Some(path) = args["path"].as_str() else {
                return ToolOutcome::err("missing `path` argument");
            };
            return match tools::resolve(&self.root, path)
                .and_then(|full| self.lsp.diagnostics(&self.root, &full))
            {
                Ok(text) => ToolOutcome::ok(text),
                Err(err) => ToolOutcome::err(err),
            };
        }
        if matches!(
            call.name.as_str(),
            "lsp_definition" | "lsp_references" | "lsp_hover"
        ) {
            let Some(path) = args["path"].as_str() else {
                return ToolOutcome::err("missing `path` argument");
            };
            let Some(line) = args["line"].as_u64() else {
                return ToolOutcome::err("missing `line` argument");
            };
            let Some(character) = args["character"].as_u64() else {
                return ToolOutcome::err("missing `character` argument");
            };
            let (line, character) = match lsp::lsp_position(line, character) {
                Ok(position) => position,
                Err(err) => return ToolOutcome::err(err),
            };
            let full = match tools::resolve(&self.root, path) {
                Ok(full) => full,
                Err(err) => return ToolOutcome::err(err),
            };
            let result = match call.name.as_str() {
                "lsp_definition" => self.lsp.definition(&self.root, &full, line, character),
                "lsp_references" => self.lsp.references(&self.root, &full, line, character),
                _ => self.lsp.hover(&self.root, &full, line, character),
            };
            return match result {
                Ok(text) => ToolOutcome::ok(text),
                Err(err) => ToolOutcome::err(err),
            };
        }
        if call.name == "lsp_document_symbols" {
            let Some(path) = args["path"].as_str() else {
                return ToolOutcome::err("missing `path` argument");
            };
            return match tools::resolve(&self.root, path)
                .and_then(|full| self.lsp.document_symbols(&self.root, &full))
            {
                Ok(text) => ToolOutcome::ok(text),
                Err(err) => ToolOutcome::err(err),
            };
        }
        if call.name == "lsp_rename" {
            let Some(path) = args["path"].as_str() else {
                return ToolOutcome::err("missing `path` argument");
            };
            let Some(line) = args["line"].as_u64() else {
                return ToolOutcome::err("missing `line` argument");
            };
            let Some(character) = args["character"].as_u64() else {
                return ToolOutcome::err("missing `character` argument");
            };
            let Some(new_name) = args["new_name"].as_str() else {
                return ToolOutcome::err("missing `new_name` argument");
            };
            let (line, character) = match lsp::lsp_position(line, character) {
                Ok(position) => position,
                Err(err) => return ToolOutcome::err(err),
            };
            let full = match tools::resolve(&self.root, path) {
                Ok(full) => full,
                Err(err) => return ToolOutcome::err(err),
            };
            return match self
                .lsp
                .rename(&self.root, &full, line, character, new_name)
            {
                Ok(text) => ToolOutcome::ok(text),
                Err(err) => ToolOutcome::err(err),
            };
        }
        if call.name == "mcp_list_resources" {
            let Some(server) = args["server"].as_str() else {
                return ToolOutcome::err("missing `server` argument");
            };
            return match self.mcp.list_resources(server) {
                Ok(text) => ToolOutcome::ok(text),
                Err(err) => ToolOutcome::err(err),
            };
        }
        if call.name == "mcp_read_resource" {
            let Some(server) = args["server"].as_str() else {
                return ToolOutcome::err("missing `server` argument");
            };
            let Some(uri) = args["uri"].as_str() else {
                return ToolOutcome::err("missing `uri` argument");
            };
            return match self.mcp.read_resource(server, uri) {
                Ok(text) => ToolOutcome::ok(text),
                Err(err) => ToolOutcome::err(err),
            };
        }
        if call.name == "mcp_list_resource_templates" {
            let Some(server) = args["server"].as_str() else {
                return ToolOutcome::err("missing `server` argument");
            };
            return match self.mcp.list_resource_templates(server) {
                Ok(text) => ToolOutcome::ok(text),
                Err(err) => ToolOutcome::err(err),
            };
        }
        if call.name == "mcp_list_prompts" {
            let Some(server) = args["server"].as_str() else {
                return ToolOutcome::err("missing `server` argument");
            };
            return match self.mcp.list_prompts(server) {
                Ok(text) => ToolOutcome::ok(text),
                Err(err) => ToolOutcome::err(err),
            };
        }
        if call.name == "mcp_get_prompt" {
            let Some(server) = args["server"].as_str() else {
                return ToolOutcome::err("missing `server` argument");
            };
            let Some(name) = args["name"].as_str() else {
                return ToolOutcome::err("missing `name` argument");
            };
            return match self.mcp.get_prompt(server, name, &args["arguments"]) {
                Ok(text) => ToolOutcome::ok(text),
                Err(err) => ToolOutcome::err(err),
            };
        }
        if call.name.starts_with("mcp__") {
            return match self.mcp.call(&call.name, &args) {
                Ok(text) => ToolOutcome::ok(text),
                Err(err) => ToolOutcome::err(err),
            };
        }
        let outcome = {
            let mut tick = || tui.tick();
            let mut ctx = ToolContext {
                root: self.root.clone(),
                config: &self.config,
                bridge: self.bridge.as_mut(),
                todos: &mut self.todos,
                background: &mut self.background,
                shell: &mut self.shell,
                cancel: None,
                tick: Some(&mut tick),
                interactive: true,
            };
            tools::execute(&call.name, &args, &mut ctx)
        };
        if !outcome.is_error
            && matches!(call.name.as_str(), "edit" | "write")
            && !self.config.lsp_servers.is_empty()
            && let Some(path) = args["path"].as_str()
            && let Ok(full) = tools::resolve(&self.root, path)
            && let Ok(report) = self.lsp.diagnostics(&self.root, &full)
        {
            return ToolOutcome::ok(format!("{}\n\ndiagnostics:\n{report}", outcome.content));
        }
        outcome
    }

    fn ask_user(&mut self, args: &Value, tui: &mut Tui) -> ToolOutcome {
        let question = args["question"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_owned();
        if question.is_empty() {
            return ToolOutcome::err("missing `question` argument");
        }
        let options: Vec<String> = args["options"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let allow_free = args["allow_free_text"].as_bool().unwrap_or(true);
        if options.is_empty() {
            return match tui.ask_text(&question) {
                Some(answer) => ToolOutcome::ok(answer),
                None => ToolOutcome::err("user cancelled"),
            };
        }
        let mut choices = options.clone();
        if allow_free {
            choices.push("Other…".to_owned());
        }
        match self.choose(tui, "Question", &question, &choices) {
            Some(index) if index < options.len() => ToolOutcome::ok(options[index].clone()),
            Some(_) => match tui.ask_text("Your answer") {
                Some(answer) => ToolOutcome::ok(answer),
                None => ToolOutcome::err("user cancelled"),
            },
            None => ToolOutcome::err("user cancelled"),
        }
    }

    pub fn drain_background_events(&mut self, tui: &mut Tui) -> Result<bool, String> {
        let mut drained = false;
        for event in self.background.drain_finished() {
            drained = true;
            let content = if event.agent {
                format!(
                    "[background subagent {} finished: {}]\n{}",
                    event.id, event.status, event.tail
                )
            } else {
                format!(
                    "[background task {} finished: {}]\n{}",
                    event.id, event.status, event.tail
                )
            };
            tui.print_styled(&content, tui.theme.dim);
            let message = Message::user(content);
            self.session.append(&message)?;
            self.messages.push(message);
        }
        if drained {
            self.update_status(tui);
            tui.refresh_footer();
        }
        Ok(drained)
    }
}

fn estimate_stream_output(text: &str, calls: &[ToolCall]) -> u64 {
    let bytes = text.len()
        + calls
            .iter()
            .map(|call| call.name.len() + call.arguments.len())
            .sum::<usize>();
    estimate_bytes(bytes)
}

pub(super) fn estimate_message(message: &Message) -> u64 {
    estimate_tokens(&message.content)
        + message
            .tool_calls
            .iter()
            .map(|call| estimate_tokens(&call.name) + estimate_tokens(&call.arguments))
            .sum::<u64>()
}

pub fn should_notify(elapsed: Duration, bridge_notify: bool) -> bool {
    bridge_notify && elapsed >= NOTIFY_AFTER
}

/// Body of the completion notification for how the turn actually ended.
pub(super) fn turn_notification(outcome: &Result<TurnOutcome, String>) -> String {
    match outcome {
        Ok(TurnOutcome::Finished) => "Turn finished".to_owned(),
        Ok(TurnOutcome::Cancelled) => "Turn cancelled".to_owned(),
        Ok(TurnOutcome::StepLimit(limit)) => format!("Paused after {limit} steps"),
        Err(err) => {
            let line = err.replace(['\r', '\n'], " ");
            let mut text: String = line.chars().take(NOTIFY_ERROR_CHARS).collect();
            if line.chars().count() > NOTIFY_ERROR_CHARS {
                text.push('…');
            }
            format!("Turn failed: {text}")
        }
    }
}

fn render_outcome(tui: &mut Tui, call: &ToolCall, outcome: &ToolOutcome, elapsed: Duration) {
    let color = if outcome.is_error {
        tui.theme.error
    } else {
        tui.theme.dim
    };
    let (icon, header, preview) = render::tool_result_lines(&call.name, outcome, elapsed);
    tui.print_styled(&format!("  {icon} {header}"), color);
    let diff = if outcome.is_error {
        Vec::new()
    } else {
        render::diff_preview(&call.name, &call.arguments, &tui.theme)
    };
    if !diff.is_empty() {
        for line in diff {
            tui.print_styled(&format!("    {line}"), None);
        }
    } else if !preview.is_empty() {
        let indented = preview
            .iter()
            .map(|line| format!("    {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        tui.print_styled(&indented, color);
    }
}
