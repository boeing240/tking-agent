use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

pub struct Bridge {
    writer: File,
    replies: Receiver<Value>,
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
        let reader_file = file
            .try_clone()
            .map_err(|err| format!("cannot clone bridge handle: {err}"))?;
        let (replies_tx, replies) = channel();
        let (events_tx, events) = channel();
        thread::spawn(move || {
            let reader = BufReader::new(reader_file);
            for line in reader.lines() {
                let Ok(line) = line else {
                    break;
                };
                if line.trim().is_empty() {
                    continue;
                }
                let Ok(value) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if value.get("event").is_some() {
                    if events_tx.send(value).is_err() {
                        break;
                    }
                } else if value.get("id").is_some() && replies_tx.send(value).is_err() {
                    break;
                }
            }
        });
        let bridge = Bridge {
            writer: file,
            replies,
            events,
            next_id: 0,
            surface_id: String::new(),
            surface_title: String::new(),
            pane: 0,
            linked: None,
            permissions: Vec::new(),
            theme: HashMap::new(),
            theme_changed: false,
        };
        let _ = token;
        Ok(bridge)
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
        self.writer
            .write_all(line.as_bytes())
            .and_then(|_| self.writer.write_all(b"\n"))
            .and_then(|_| self.writer.flush())
            .map_err(|err| format!("bridge write failed: {err}"))?;
        loop {
            match self.replies.recv_timeout(Duration::from_secs(300)) {
                Ok(value) => {
                    if value["id"].as_u64() != Some(id) {
                        continue;
                    }
                    if let Some(error) = value.get("error").and_then(Value::as_str) {
                        return Err(error.to_owned());
                    }
                    return Ok(value.get("result").cloned().unwrap_or(Value::Null));
                }
                Err(RecvTimeoutError::Timeout) => {
                    return Err(format!("bridge request `{method}` timed out"));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err("bridge closed".to_owned());
                }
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

    pub fn notify(&mut self, title: &str, body: &str) -> Result<(), String> {
        if !self.has_permission("notify") {
            return Err("notify permission not granted".to_owned());
        }
        self.request("notify", json!({"title": title, "body": body}))?;
        Ok(())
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
    fn result_summary_truncates_long_json() {
        let value = json!({"text": "abcdefghijklmnopqrstuvwxyz"});
        let summary = summarize_result(&value, 10);
        assert_eq!(summary.chars().count(), 11);
        assert!(summary.ends_with('…'));
        assert_eq!(summarize_result(&json!({"ok": true}), 100), "{\"ok\":true}");
    }
}
