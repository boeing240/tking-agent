use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::config::sessions_dir;
use crate::provider::Message;
use crate::{find_ci_matches, normalize_whitespace};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    #[serde(flatten)]
    message: Message,
    at: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub created: u64,
    #[serde(default)]
    pub pinned: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInfo {
    pub id: String,
    pub updated: u64,
    pub created: u64,
    pub preview: String,
    pub title: Option<String>,
    pub pinned: bool,
    pub messages: usize,
}

impl SessionInfo {
    /// Explicit `/rename` title, else the first user message.
    pub fn display_title(&self) -> &str {
        self.title
            .as_deref()
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .unwrap_or_else(|| self.preview.trim())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionMatch {
    pub info: SessionInfo,
    pub snippet: String,
}

pub struct Session {
    dir: PathBuf,
    id: String,
}

impl Session {
    pub fn new(root: &Path) -> Result<Session, String> {
        Session::create(root, None)
    }

    fn create(root: &Path, avoid: Option<&str>) -> Result<Session, String> {
        let dir = sessions_dir(root);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        fs::create_dir_all(&dir)
            .map_err(|err| format!("cannot create {}: {err}", dir.display()))?;
        let id = next_free_id(&dir, now, avoid).to_string();
        Ok(Session { dir, id })
    }

    pub fn fork(root: &Path, source_id: &str) -> Result<(Session, Vec<Message>), String> {
        let source = Session::open(root, source_id)?;
        let messages = source.load()?;
        let forked = Session::from_messages(root, &messages, source_id)?;
        Ok((forked, messages))
    }

    pub fn from_messages(
        root: &Path,
        messages: &[Message],
        avoid: &str,
    ) -> Result<Session, String> {
        let forked = Session::create(root, Some(avoid))?;
        if !messages.is_empty() {
            forked.rewrite(messages)?;
        }
        Ok(forked)
    }

    pub fn open(root: &Path, id: &str) -> Result<Session, String> {
        if !valid_id(id) {
            return Err(format!("invalid session id `{id}`"));
        }
        let dir = sessions_dir(root);
        if !dir.join(format!("{id}.jsonl")).exists() {
            return Err(format!("no session `{id}`"));
        }
        Ok(Session {
            dir,
            id: id.to_owned(),
        })
    }

    pub fn exists(root: &Path, id: &str) -> bool {
        valid_id(id) && sessions_dir(root).join(format!("{id}.jsonl")).is_file()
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
        read_sessions(root)
            .into_iter()
            .map(|(info, _)| info)
            .collect()
    }

    pub fn search(root: &Path, query: &str) -> Vec<SessionMatch> {
        let needle = normalize_whitespace(query);
        if needle.is_empty() {
            return Vec::new();
        }
        let mut matches = Vec::new();
        for (info, messages) in read_sessions(root) {
            let id_match = !find_ci_matches(&info.id, &needle).is_empty();
            let title_match = info.title.as_deref().is_some_and(|title| {
                !find_ci_matches(&normalize_whitespace(title), &needle).is_empty()
            });
            let mut message_match = None;
            for message in &messages {
                let normalized = normalize_whitespace(&message.content);
                if let Some(&(start, end)) = find_ci_matches(&normalized, &needle).first() {
                    message_match = Some((normalized, start, end));
                    break;
                }
            }
            if !id_match && !title_match && message_match.is_none() {
                continue;
            }
            let snippet = match message_match {
                Some((text, start, end)) => snippet_around(&text, start, end),
                None => info.display_title().to_owned(),
            };
            matches.push(SessionMatch { info, snippet });
        }
        matches
    }

    pub fn latest(root: &Path) -> Option<SessionInfo> {
        Session::list(root).into_iter().next()
    }

    /// Opens an exact session id, or the most recent session matching `query`
    /// by id, title or message text.
    pub fn resolve(root: &Path, query: &str) -> Result<Session, String> {
        if Session::exists(root, query) {
            return Session::open(root, query);
        }
        let Some(first) = Session::search(root, query).into_iter().next() else {
            return Err(format!("no sessions match `{query}`"));
        };
        Session::open(root, &first.info.id)
    }

    pub fn meta(root: &Path, id: &str) -> SessionMeta {
        if !valid_id(id) {
            return SessionMeta::default();
        }
        read_meta(&sessions_dir(root), id)
    }

    /// Writes the sidecar `<id>.meta.json`; an empty title clears it.
    pub fn rename(root: &Path, id: &str, title: &str) -> Result<(), String> {
        if !valid_id(id) {
            return Err(format!("invalid session id `{id}`"));
        }
        let dir = sessions_dir(root);
        let mut meta = read_meta(&dir, id);
        let title = title.trim();
        meta.title = if title.is_empty() {
            None
        } else {
            Some(title.to_owned())
        };
        ensure_created(&dir, id, &mut meta);
        write_meta(&dir, id, &meta)
    }

    pub fn set_pinned(root: &Path, id: &str, pinned: bool) -> Result<(), String> {
        if !valid_id(id) {
            return Err(format!("invalid session id `{id}`"));
        }
        let dir = sessions_dir(root);
        let mut meta = read_meta(&dir, id);
        meta.pinned = pinned;
        ensure_created(&dir, id, &mut meta);
        write_meta(&dir, id, &meta)
    }

    pub fn delete(root: &Path, id: &str) -> Result<(), String> {
        let session = Session::open(root, id)?;
        let path = session.path();
        fs::remove_file(&path).map_err(|err| format!("cannot remove {}: {err}", path.display()))?;
        // The session is gone once its JSONL is removed; a leftover sidecar is harmless.
        let _ = fs::remove_file(meta_path(&session.dir, id));
        Ok(())
    }
}

fn meta_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.meta.json"))
}

fn read_meta(dir: &Path, id: &str) -> SessionMeta {
    fs::read_to_string(meta_path(dir, id))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn write_meta(dir: &Path, id: &str, meta: &SessionMeta) -> Result<(), String> {
    let path = meta_path(dir, id);
    let temp = dir.join(format!("{id}.meta.json.tmp"));
    let text = serde_json::to_string_pretty(meta).map_err(|err| err.to_string())?;
    fs::write(&temp, text).map_err(|err| format!("cannot write {}: {err}", temp.display()))?;
    fs::rename(&temp, &path).map_err(|err| format!("cannot replace {}: {err}", path.display()))
}

fn ensure_created(dir: &Path, id: &str, meta: &mut SessionMeta) {
    if meta.created == 0 {
        meta.created = file_created_ms(&dir.join(format!("{id}.jsonl")));
    }
}

fn file_created_ms(path: &Path) -> u64 {
    let Ok(meta) = fs::metadata(path) else {
        return 0;
    };
    meta.created()
        .or_else(|_| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && !id.contains(['/', '\\', ':']) && !id.contains("..")
}

fn next_free_id(dir: &Path, start: u64, avoid: Option<&str>) -> u64 {
    let mut id = start;
    loop {
        let text = id.to_string();
        if avoid != Some(text.as_str()) && !dir.join(format!("{text}.jsonl")).exists() {
            return id;
        }
        id += 1;
    }
}

fn read_sessions(root: &Path) -> Vec<(SessionInfo, Vec<Message>)> {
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
            .map(|message| truncate(&normalize_whitespace(&message.content), 60))
            .unwrap_or_default();
        let meta = read_meta(&dir, id);
        let created = if meta.created != 0 {
            meta.created
        } else {
            let created = file_created_ms(&path);
            if created != 0 { created } else { updated }
        };
        let info = SessionInfo {
            id: id.to_owned(),
            updated,
            created,
            preview,
            title: meta.title,
            pinned: meta.pinned,
            messages: messages.len(),
        };
        sessions.push((info, messages));
    }
    sessions.sort_by_key(|(info, _)| std::cmp::Reverse(info.updated));
    sessions
}

fn snippet_around(text: &str, start_char: usize, end_char: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    let start_char = start_char.min(chars.len());
    let end_char = end_char.min(chars.len()).max(start_char);
    let start = start_char.saturating_sub(24);
    let end = (end_char + 24).min(chars.len());
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(&chars[start..end]);
    if end < chars.len() {
        out.push('…');
    }
    out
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

pub fn format_table(sessions: &[SessionInfo]) -> String {
    if sessions.is_empty() {
        return "no sessions\n".to_owned();
    }
    let mut out = format!(
        "{:<3} {:<16} {:<16} {:>4}  {}\n",
        "PIN", "ID", "UPDATED", "MSGS", "TITLE"
    );
    for info in sessions {
        let pin = if info.pinned { "★" } else { "" };
        out.push_str(&format!(
            "{pin:<3} {:<16} {:<16} {:>4}  {}\n",
            info.id,
            format_time(info.updated),
            info.messages,
            info.display_title()
        ));
    }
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
        let _ = fs::remove_dir_all(crate::config::sessions_dir(&dir));
        dir
    }

    fn set_updated_ms(path: &Path, ms: u64) {
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(UNIX_EPOCH + std::time::Duration::from_millis(ms))
            .unwrap();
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
    fn search_finds_sessions_by_text_and_id_without_touching_them() {
        let root = temp_root("search");
        let first = Session::new(&root).unwrap();
        first.append(&Message::user("first question")).unwrap();
        first
            .append(&Message::assistant("the unique needle is here"))
            .unwrap();
        let first_path = first.path();
        let first_before = fs::read(&first_path).unwrap();
        let second = Session::new(&root).unwrap();
        second.append(&Message::user("unrelated topic")).unwrap();
        let second_before = fs::read(second.path()).unwrap();

        let by_text = Session::search(&root, "NEEDLE");
        assert_eq!(by_text.len(), 1);
        assert_eq!(by_text[0].info.id, first.id());
        assert!(
            by_text[0].snippet.contains("needle"),
            "{}",
            by_text[0].snippet
        );

        let by_id = Session::search(&root, &first.id()[..4]);
        assert!(by_id.iter().any(|item| item.info.id == first.id()));

        let other = Session::search(&root, "unrelated");
        assert_eq!(other.len(), 1);
        assert_eq!(other[0].info.id, second.id());
        assert!(Session::search(&root, "no such text").is_empty());

        assert_eq!(fs::read(&first_path).unwrap(), first_before);
        assert_eq!(fs::read(second.path()).unwrap(), second_before);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn fork_copies_messages_and_leaves_the_source_untouched() {
        let root = temp_root("fork");
        let source = Session::new(&root).unwrap();
        source.append(&Message::user("one")).unwrap();
        source.append(&Message::assistant("two")).unwrap();
        let before = fs::read(source.path()).unwrap();

        let (forked, messages) = Session::fork(&root, source.id()).unwrap();
        assert_ne!(forked.id(), source.id());
        assert_eq!(
            messages,
            vec![Message::user("one"), Message::assistant("two")]
        );
        assert_eq!(forked.load().unwrap(), messages);

        forked.append(&Message::user("three")).unwrap();
        assert_eq!(forked.load().unwrap().len(), 3);
        assert_eq!(source.load().unwrap().len(), 2);
        assert_eq!(fs::read(source.path()).unwrap(), before);
        assert!(Session::fork(&root, "missing").is_err());
        assert!(Session::fork(&root, "../outside").is_err());
        assert!(Session::open(&root, "../outside").is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn session_ids_skip_existing_files() {
        let root = temp_root("ids");
        let dir = sessions_dir(&root);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("100.jsonl"), "").unwrap();
        fs::write(dir.join("101.jsonl"), "").unwrap();
        assert_eq!(next_free_id(&dir, 100, None), 102);
        assert_eq!(next_free_id(&dir, 99, None), 99);
        assert_eq!(next_free_id(&dir, 99, Some("99")), 102);
        assert_eq!(next_free_id(&dir, 102, Some("102")), 103);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn search_handles_unicode_folding_and_whitespace() {
        let root = temp_root("search-unicode");
        let session = Session::new(&root).unwrap();
        session
            .append(&Message::user(format!(
                "{} needle here\n\n  hello   world",
                "İ".repeat(40)
            )))
            .unwrap();
        let by_needle = Session::search(&root, "NEEDLE");
        assert_eq!(by_needle.len(), 1);
        assert!(
            by_needle[0].snippet.contains("needle"),
            "{}",
            by_needle[0].snippet
        );
        let by_words = Session::search(&root, "hello world");
        assert_eq!(by_words.len(), 1);
        assert!(
            by_words[0].snippet.contains("hello world"),
            "{}",
            by_words[0].snippet
        );
        assert!(Session::exists(&root, session.id()));
        assert!(!Session::exists(&root, "../outside"));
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

    #[test]
    fn rename_and_pin_store_sidecar_metadata_without_touching_jsonl() {
        let root = temp_root("meta");
        let session = Session::new(&root).unwrap();
        session
            .append(&Message::user("fix the\n  login bug"))
            .unwrap();
        let before = fs::read(session.path()).unwrap();

        let listed = Session::list(&root);
        assert_eq!(listed[0].display_title(), "fix the login bug");
        assert!(!listed[0].pinned);
        assert!(listed[0].created > 0);
        assert_eq!(listed[0].title, None);

        Session::rename(&root, session.id(), "  Auth cleanup  ").unwrap();
        Session::set_pinned(&root, session.id(), true).unwrap();
        let listed = Session::list(&root);
        assert_eq!(listed[0].title.as_deref(), Some("Auth cleanup"));
        assert_eq!(listed[0].display_title(), "Auth cleanup");
        assert!(listed[0].pinned);
        assert_eq!(fs::read(session.path()).unwrap(), before);
        let meta = dir_of(&root).join(format!("{}.meta.json", session.id()));
        let text = fs::read_to_string(meta).unwrap();
        assert!(text.contains("Auth cleanup"));
        assert!(text.contains("\"pinned\": true"));

        let found = Session::search(&root, "auth cleanup");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].snippet, "Auth cleanup");

        Session::rename(&root, session.id(), "   ").unwrap();
        let listed = Session::list(&root);
        assert_eq!(listed[0].title, None);
        assert_eq!(listed[0].display_title(), "fix the login bug");
        assert!(listed[0].pinned);

        assert!(Session::rename(&root, "../outside", "x").is_err());
        assert!(Session::set_pinned(&root, "../outside", true).is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn delete_removes_the_jsonl_and_its_meta_sidecar() {
        let root = temp_root("delete");
        let first = Session::new(&root).unwrap();
        first.append(&Message::user("one")).unwrap();
        let second = Session::new(&root).unwrap();
        second.append(&Message::user("two")).unwrap();
        Session::rename(&root, first.id(), "keep me").unwrap();
        Session::set_pinned(&root, second.id(), true).unwrap();
        let second_jsonl = fs::read(second.path()).unwrap();

        Session::delete(&root, first.id()).unwrap();
        assert!(!Session::exists(&root, first.id()));
        assert!(
            !dir_of(&root)
                .join(format!("{}.meta.json", first.id()))
                .exists()
        );
        assert_eq!(Session::list(&root).len(), 1);
        assert_eq!(Session::list(&root)[0].id, second.id());
        assert_eq!(fs::read(second.path()).unwrap(), second_jsonl);

        assert!(Session::delete(&root, first.id()).is_err());
        assert!(Session::delete(&root, "../outside").is_err());
        assert!(Session::exists(&root, second.id()));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_prefers_exact_ids_and_picks_the_most_recent_query_match() {
        let root = temp_root("resolve");
        let first = Session::new(&root).unwrap();
        first.append(&Message::user("alpha needle")).unwrap();
        set_updated_ms(&first.path(), 1_000_000);
        let second = Session::new(&root).unwrap();
        second.append(&Message::user("beta needle")).unwrap();
        set_updated_ms(&second.path(), 2_000_000);

        assert_eq!(
            Session::resolve(&root, first.id()).unwrap().id(),
            first.id()
        );
        assert_eq!(Session::resolve(&root, "needle").unwrap().id(), second.id());
        assert_eq!(Session::resolve(&root, "alpha").unwrap().id(), first.id());
        assert!(
            Session::resolve(&root, "no such text")
                .err()
                .unwrap()
                .contains("no sessions match")
        );
        assert!(
            Session::resolve(&root, "../outside")
                .err()
                .unwrap()
                .contains("no sessions match")
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn table_lists_sessions_with_pin_marker_and_title() {
        let root = temp_root("table");
        let first = Session::new(&root).unwrap();
        first.append(&Message::user("alpha session")).unwrap();
        Session::rename(&root, first.id(), "Auth cleanup").unwrap();
        Session::set_pinned(&root, first.id(), true).unwrap();
        let table = format_table(&Session::list(&root));
        let header: Vec<&str> = table.lines().next().unwrap().split_whitespace().collect();
        assert_eq!(header, vec!["PIN", "ID", "UPDATED", "MSGS", "TITLE"]);
        let row = table
            .lines()
            .find(|line| line.contains(first.id()))
            .unwrap();
        let fields: Vec<&str> = row.split_whitespace().collect();
        assert_eq!(fields[0], "★", "{row}");
        assert_eq!(fields[4], "1", "{row}");
        assert!(row.contains("Auth cleanup"), "{row}");
        assert_eq!(format_table(&[]), "no sessions\n");
        let _ = fs::remove_dir_all(&root);
    }

    fn dir_of(root: &Path) -> PathBuf {
        sessions_dir(root)
    }
}
