use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::config::sessions_dir;
use crate::provider::Message;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    #[serde(flatten)]
    message: Message,
    at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInfo {
    pub id: String,
    pub updated: u64,
    pub preview: String,
    pub messages: usize,
}

pub struct Session {
    dir: PathBuf,
    id: String,
}

impl Session {
    pub fn new(root: &Path) -> Result<Session, String> {
        let dir = sessions_dir(root);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let id = format!("{now}");
        fs::create_dir_all(&dir)
            .map_err(|err| format!("cannot create {}: {err}", dir.display()))?;
        Ok(Session { dir, id })
    }

    pub fn open(root: &Path, id: &str) -> Result<Session, String> {
        let dir = sessions_dir(root);
        if !dir.join(format!("{id}.jsonl")).exists() {
            return Err(format!("no session `{id}`"));
        }
        Ok(Session {
            dir,
            id: id.to_owned(),
        })
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn path(&self) -> PathBuf {
        self.dir.join(format!("{}.jsonl", self.id))
    }

    pub fn append(&self, message: &Message) -> Result<(), String> {
        let entry = Entry {
            message: message.clone(),
            at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
        };
        let line = serde_json::to_string(&entry).map_err(|err| err.to_string())?;
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.path())
            .map_err(|err| format!("cannot write {}: {err}", self.path().display()))?;
        writeln!(file, "{line}").map_err(|err| err.to_string())
    }

    pub fn load(&self) -> Result<Vec<Message>, String> {
        load_messages(&self.path())
    }

    pub fn rewrite(&self, messages: &[Message]) -> Result<(), String> {
        let path = self.path();
        let temp = path.with_extension("jsonl.tmp");
        let mut text = String::new();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        for message in messages {
            let entry = Entry {
                message: message.clone(),
                at: now,
            };
            let line = serde_json::to_string(&entry).map_err(|err| err.to_string())?;
            text.push_str(&line);
            text.push('\n');
        }
        fs::write(&temp, text).map_err(|err| format!("cannot write {}: {err}", temp.display()))?;
        fs::rename(&temp, &path).map_err(|err| format!("cannot replace {}: {err}", path.display()))
    }

    pub fn list(root: &Path) -> Vec<SessionInfo> {
        let dir = sessions_dir(root);
        let Ok(entries) = fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut sessions = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
                continue;
            }
            let Some(id) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            let messages = load_messages(&path).unwrap_or_default();
            let updated = messages
                .last()
                .map(|_| {
                    fs::metadata(&path)
                        .and_then(|meta| meta.modified())
                        .ok()
                        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                        .map(|duration| duration.as_millis() as u64)
                        .unwrap_or(0)
                })
                .unwrap_or(0);
            let preview = messages
                .iter()
                .find(|message| message.role == "user")
                .map(|message| truncate(&message.content, 60))
                .unwrap_or_default();
            sessions.push(SessionInfo {
                id: id.to_owned(),
                updated,
                preview,
                messages: messages.len(),
            });
        }
        sessions.sort_by_key(|item| std::cmp::Reverse(item.updated));
        sessions
    }

    pub fn latest(root: &Path) -> Option<SessionInfo> {
        Session::list(root).into_iter().next()
    }
}

fn load_messages(path: &Path) -> Result<Vec<Message>, String> {
    let file =
        fs::File::open(path).map_err(|err| format!("cannot read {}: {err}", path.display()))?;
    let reader = BufReader::new(file);
    let mut messages = Vec::new();
    for line in reader.lines() {
        let line = line.map_err(|err| err.to_string())?;
        if line.trim().is_empty() {
            continue;
        }
        let entry: Entry = serde_json::from_str(&line).map_err(|err| err.to_string())?;
        messages.push(entry.message);
    }
    Ok(messages)
}

fn truncate(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(limit).collect();
    out.push('…');
    out
}

pub fn format_time(ms: u64) -> String {
    let secs = ms / 1000;
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
        rem / 3600,
        (rem % 3600) / 60
    )
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { y + 1 } else { y }, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::ToolCall;

    fn temp_root(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("tking-agent-session-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn messages_and_tool_calls_round_trip_through_jsonl() {
        let root = temp_root("roundtrip");
        let session = Session::new(&root).unwrap();
        let user = Message::user("hello");
        let mut assistant = Message::assistant("checking");
        assistant.tool_calls.push(ToolCall {
            id: "c1".to_owned(),
            name: "read".to_owned(),
            arguments: r#"{"path":"a.txt"}"#.to_owned(),
        });
        let tool = Message::tool("c1", "contents");
        session.append(&user).unwrap();
        session.append(&assistant).unwrap();
        session.append(&tool).unwrap();
        let loaded = session.load().unwrap();
        assert_eq!(loaded, vec![user, assistant, tool]);
        let listed = Session::list(&root);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, session.id());
        assert_eq!(listed[0].preview, "hello");
        assert_eq!(listed[0].messages, 3);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rewrite_replaces_the_session_file_with_compacted_messages() {
        let root = temp_root("rewrite");
        let session = Session::new(&root).unwrap();
        session.append(&Message::user("one")).unwrap();
        session.append(&Message::assistant("two")).unwrap();
        let summary = Message::system("Summary of earlier conversation: stuff");
        session
            .rewrite(&[summary.clone(), Message::user("tail")])
            .unwrap();
        let loaded = session.load().unwrap();
        assert_eq!(loaded, vec![summary, Message::user("tail")]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn timestamps_format_as_utc_dates() {
        assert_eq!(format_time(0), "1970-01-01 00:00");
        assert_eq!(format_time(1_704_067_200_000), "2024-01-01 00:00");
        assert_eq!(
            format_time(1_704_067_200_000 + 3_661_000),
            "2024-01-01 01:01"
        );
    }
}
