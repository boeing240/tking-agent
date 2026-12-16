use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

struct Job {
    line: String,
    id: u64,
    done: Sender<Result<Value, String>>,
}

pub struct Bridge {
    jobs: Sender<Job>,
    events: Receiver<Value>,
    next_id: u64,
    pub surface_id: String,
    pub surface_title: String,
    pub pane: u64,
    pub linked: Option<u64>,
    pub permissions: Vec<String>,
    pub theme: HashMap<String, String>,
    pub theme_changed: bool,
}

impl Bridge {
    pub fn connect_from_env() -> Result<Option<Bridge>, String> {
        let Some(pipe) = std::env::var_os("TKING_BRIDGE") else {
            return Ok(None);
        };
        let token = std::env::var("TKING_BRIDGE_TOKEN").unwrap_or_default();
        let pipe = pipe.to_string_lossy().into_owned();
        let mut bridge = Bridge::connect(&pipe, &token)?;
        bridge.hello()?;
        bridge
            .request(
                "events.subscribe",
                json!({"events": ["command_finished", "focus_changed", "pane_closed", "theme_changed"]}),
            )
            .ok();
        Ok(Some(bridge))
    }

    fn connect(pipe: &str, token: &str) -> Result<Bridge, String> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(pipe)
            .map_err(|err| format!("cannot open bridge {pipe}: {err}"))?;
        let (jobs_tx, jobs) = channel::<Job>();
        let (events_tx, events) = channel();
        thread::spawn(move || io_loop(file, jobs, events_tx));
        let _ = token;
        Ok(Bridge {
            jobs: jobs_tx,
            events,
            next_id: 0,
            surface_id: String::new(),
            surface_title: String::new(),
            pane: 0,
            linked: None,
            permissions: Vec::new(),
            theme: HashMap::new(),
            theme_changed: false,
        })
    }

    fn hello(&mut self) -> Result<(), String> {
        let token = std::env::var("TKING_BRIDGE_TOKEN").unwrap_or_default();
        let result = self.request("hello", json!({"token": token, "api": 1}))?;
        self.surface_id = result["surface"]["id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        self.surface_title = result["surface"]["title"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        self.pane = result["pane"].as_u64().unwrap_or(0);
        self.linked = result["linked"].as_u64();
        self.permissions = result["permissions"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        if let Some(theme) = result["theme"].as_object() {
            self.theme = theme
                .iter()
                .filter_map(|(key, value)| value.as_str().map(|v| (key.clone(), v.to_owned())))
                .collect();
        }
        Ok(())
    }

    pub fn has_permission(&self, permission: &str) -> bool {
        self.permissions.iter().any(|item| item == permission)
    }

    pub fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.next_id += 1;
        let id = self.next_id;
        let line = json!({"id": id, "method": method, "params": params}).to_string();
        let (done, reply) = channel();
        self.jobs
            .send(Job { line, id, done })
            .map_err(|_| "bridge closed".to_owned())?;
        let deadline = std::time::Instant::now() + Duration::from_secs(300);
        loop {
            if crate::cancel::poll() {
                return Err("cancelled".to_owned());
            }
            let remaining = deadline
                .checked_duration_since(std::time::Instant::now())
                .unwrap_or(Duration::ZERO);
            match reply.recv_timeout(remaining.min(Duration::from_millis(100))) {
                Ok(outcome) => return outcome,
                Err(RecvTimeoutError::Timeout) => {
                    if std::time::Instant::now() >= deadline {
                        return Err(format!("bridge request {method} timed out"));
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return Err("bridge closed".to_owned()),
            }
        }
    }
    pub fn poll_event(&self) -> Option<Value> {
        self.events.try_recv().ok()
    }

    pub fn wait_event(&self, name: &str, timeout: Duration) -> Option<Value> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let remaining = deadline.checked_duration_since(std::time::Instant::now())?;
            match self
                .events
                .recv_timeout(remaining.min(Duration::from_millis(100)))
            {
                Ok(value) => {
                    if value["event"].as_str() == Some(name) {
                        return Some(value);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return None,
            }
        }
    }

    pub fn context_pane(&mut self) -> Result<Value, String> {
        let mut params = json!({});
        if let Some(linked) = self.linked {
            params["pane"] = json!(linked);
        }
        self.request("context.pane", params)
    }

    pub fn pane_run(&mut self, text: &str) -> Result<Value, String> {
        let mut params = json!({"text": text});
        if let Some(linked) = self.linked {
            params["pane"] = json!(linked);
        }
        self.request("pane.run", params)
    }

    pub fn dialog_confirm(&mut self, title: &str, message: &str) -> Result<bool, String> {
        if !self.has_permission("dialogs") {
            return Err("dialog permission not granted".to_owned());
        }
        let result = self.request(
            "dialog.confirm",
            json!({"title": title, "message": message}),
        )?;
        Ok(result["confirmed"].as_bool().unwrap_or(false))
    }

    pub fn dialog_choose(
        &mut self,
        title: &str,
        message: &str,
        options: &[String],
    ) -> Result<Option<usize>, String> {
        if !self.has_permission("dialogs") {
            return Err("dialog permission not granted".to_owned());
        }
        let result = self.request(
            "dialog.choose",
            json!({"title": title, "message": message, "options": options}),
        )?;
        Ok(choose_index(&result))
    }

    pub fn notify(&mut self, title: &str, body: &str) -> Result<(), String> {
        if !self.has_permission("notify") {
            return Err("notify permission not granted".to_owned());
        }
        self.request("notify", json!({"title": title, "body": body}))?;
        Ok(())
    }
}

fn choose_index(value: &Value) -> Option<usize> {
    value["index"]
        .as_u64()
        .and_then(|index| usize::try_from(index).ok())
}

fn io_loop(file: File, jobs: Receiver<Job>, events: Sender<Value>) {
    let mut reader = BufReader::new(file);
    while let Ok(job) = jobs.recv() {
        let written = reader
            .get_mut()
            .write_all(job.line.as_bytes())
            .and_then(|_| reader.get_mut().write_all(b"\n"))
            .and_then(|_| reader.get_mut().flush());
        if let Err(err) = written {
            let _ = job.done.send(Err(format!("bridge write failed: {err}")));
            return;
        }
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => {
                    let _ = job.done.send(Err("bridge closed".to_owned()));
                    return;
                }
                Ok(_) => {}
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            if value.get("event").is_some() {
                if events.send(value).is_err() {
                    return;
                }
                continue;
            }
            if value["id"].as_u64() != Some(job.id) {
                continue;
            }
            let outcome = match value.get("error").and_then(Value::as_str) {
                Some(error) => Err(error.to_owned()),
                None => Ok(value.get("result").cloned().unwrap_or(Value::Null)),
            };
            let _ = job.done.send(outcome);
            break;
        }
    }
}
pub fn summarize_result(value: &Value, limit: usize) -> String {
    let text = value.to_string();
    if text.chars().count() <= limit {
        return text;
    }
    let mut out: String = text.chars().take(limit).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choose_index_reads_the_reply_and_treats_null_as_cancel() {
        assert_eq!(choose_index(&json!({"index": 2})), Some(2));
        assert_eq!(choose_index(&json!({"index": 0})), Some(0));
        assert_eq!(choose_index(&json!({"index": null})), None);
        assert_eq!(choose_index(&json!({})), None);
        assert_eq!(choose_index(&json!({"index": -1})), None);
    }

    #[test]
    fn result_summary_truncates_long_json() {
        let value = json!({"text": "abcdefghijklmnopqrstuvwxyz"});
        let summary = summarize_result(&value, 10);
        assert_eq!(summary.chars().count(), 11);
        assert!(summary.ends_with('…'));
        assert_eq!(summarize_result(&json!({"ok": true}), 100), "{\"ok\":true}");
    }
}
