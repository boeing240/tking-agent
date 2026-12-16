use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{global_memory_dir, memory_dir};

pub const PROMPT_BUDGET_BYTES: usize = 6 * 1024;
const NOTES_NOTE: &str = "notes";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    Project,
    Global,
}

impl Scope {
    pub fn parse(text: &str) -> Result<Scope, String> {
        match text.trim().to_ascii_lowercase().as_str() {
            "project" | "" => Ok(Scope::Project),
            "global" => Ok(Scope::Global),
            other => Err(format!("unknown scope `{other}`; use project or global")),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Scope::Project => "project",
            Scope::Global => "global",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteRef {
    pub scope: Scope,
    pub name: String,
}

fn safe_name(name: &str) -> Result<String, String> {
    let name = name.trim().trim_end_matches(".md");
    if name.is_empty() || name.contains(['/', '\\', ':', '.']) || name.contains("..") {
        return Err(format!("`{name}` is not a note name"));
    }
    Ok(name.to_owned())
}

pub fn list_in(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("md") {
                return None;
            }
            path.file_stem()
                .and_then(|stem| stem.to_str())
                .map(str::to_owned)
        })
        .collect();
    names.sort();
    names
}

pub fn read_in(dir: &Path, name: &str) -> Result<String, String> {
    let name = safe_name(name)?;
    fs::read_to_string(dir.join(format!("{name}.md")))
        .map_err(|err| format!("cannot read note `{name}`: {err}"))
}

pub fn write_in(dir: &Path, name: &str, content: &str) -> Result<(), String> {
    let name = safe_name(name)?;
    fs::create_dir_all(dir).map_err(|err| format!("cannot create {}: {err}", dir.display()))?;
    fs::write(dir.join(format!("{name}.md")), content)
        .map_err(|err| format!("cannot write note `{name}`: {err}"))
}

pub fn dir_for(root: &Path, scope: Scope) -> PathBuf {
    match scope {
        Scope::Project => memory_dir(root),
        Scope::Global => global_memory_dir(),
    }
}

pub fn list_for(root: &Path) -> Vec<NoteRef> {
    let mut notes = Vec::new();
    for name in list_in(&memory_dir(root)) {
        notes.push(NoteRef {
            scope: Scope::Project,
            name,
        });
    }
    for name in list_in(&global_memory_dir()) {
        notes.push(NoteRef {
            scope: Scope::Global,
            name,
        });
    }
    notes
}

pub fn read_for(root: &Path, scope: Option<Scope>, name: &str) -> Result<String, String> {
    match scope {
        Some(scope) => read_in(&dir_for(root, scope), name),
        None => read_in(&memory_dir(root), name).or_else(|_| read_in(&global_memory_dir(), name)),
    }
}

pub fn write_for(root: &Path, scope: Scope, name: &str, content: &str) -> Result<(), String> {
    write_in(&dir_for(root, scope), name, content)
}

fn first_line(text: &str) -> String {
    text.lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("")
        .trim()
        .chars()
        .take(80)
        .collect()
}

fn truncate_bytes(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = text[..end].to_owned();
    out.push_str("\n… (truncated)");
    out
}

pub fn prompt_section(root: &Path) -> String {
    let project_notes = read_in(&memory_dir(root), NOTES_NOTE).unwrap_or_default();
    let global_notes = read_in(&global_memory_dir(), NOTES_NOTE).unwrap_or_default();
    let notes = list_for(root);
    let other: Vec<&NoteRef> = notes
        .iter()
        .filter(|note| note.name != NOTES_NOTE)
        .collect();
    if project_notes.trim().is_empty() && global_notes.trim().is_empty() && other.is_empty() {
        return String::new();
    }
    let mut out = String::from("\n# Memory\n");
    let mut budget = PROMPT_BUDGET_BYTES;
    for (label, text) in [
        (Scope::Project, project_notes),
        (Scope::Global, global_notes),
    ] {
        if text.trim().is_empty() {
            continue;
        }
        if budget == 0 {
            out.push_str(&format!(
                "[{} notes truncated by the prompt budget]\n",
                label.label()
            ));
            continue;
        }
        let header = format!("## {} notes\n", label.label());
        let available = budget.saturating_sub(header.len());
        let body = truncate_bytes(text.trim_end(), available);
        budget = budget.saturating_sub(header.len() + body.len());
        out.push_str(&header);
        out.push_str(&body);
        out.push('\n');
    }
    if !other.is_empty() {
        out.push_str("Other notes:\n");
        for note in other {
            let content = read_in(&dir_for(root, note.scope), &note.name).unwrap_or_default();
            out.push_str(&format!(
                "- {}/{} — {}\n",
                note.scope.label(),
                note.name,
                first_line(&content)
            ));
        }
    }
    out
}

pub fn list() -> Vec<String> {
    list_in(&global_memory_dir())
}

pub fn read(name: &str) -> Result<String, String> {
    read_in(&global_memory_dir(), name)
}

pub fn write(name: &str, content: &str) -> Result<(), String> {
    write_in(&global_memory_dir(), name, content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_round_trip_and_reject_traversal() {
        let dir = std::env::temp_dir().join(format!("tking-agent-memory-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        write_in(&dir, "project", "remember this").unwrap();
        assert_eq!(read_in(&dir, "project").unwrap(), "remember this");
        assert_eq!(list_in(&dir), vec!["project".to_owned()]);
        assert!(read_in(&dir, "../secret").is_err());
        assert!(write_in(&dir, "a/b", "x").is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn projects_are_isolated_and_read_falls_back_to_global() {
        let root_a = PathBuf::from("C:\\Work\\ProjectA");
        let root_b = PathBuf::from("C:\\Work\\ProjectB");
        let project_dir = memory_dir(&root_a);
        let _ = fs::remove_dir_all(&project_dir);
        write_for(&root_a, Scope::Project, "local", "project only").unwrap();
        assert_eq!(read_for(&root_a, None, "local").unwrap(), "project only");
        assert!(read_for(&root_b, None, "local").is_err());
        assert_eq!(
            read_for(&root_a, Some(Scope::Project), "local").unwrap(),
            "project only"
        );
        let global_name = format!("test-global-{}", std::process::id());
        write_for(&root_a, Scope::Global, &global_name, "global note").unwrap();
        assert_eq!(
            read_for(&root_b, None, &global_name).unwrap(),
            "global note"
        );
        assert!(read_for(&root_a, Some(Scope::Project), &global_name).is_err());
        let listed = list_for(&root_a);
        assert!(listed.contains(&NoteRef {
            scope: Scope::Project,
            name: "local".to_owned()
        }));
        assert!(listed.contains(&NoteRef {
            scope: Scope::Global,
            name: global_name.clone()
        }));
        let _ = fs::remove_dir_all(&project_dir);
        let _ = fs::remove_file(global_memory_dir().join(format!("{global_name}.md")));
    }

    #[test]
    fn scope_parsing_and_traversal_refusal() {
        assert_eq!(Scope::parse("project").unwrap(), Scope::Project);
        assert_eq!(Scope::parse("GLOBAL").unwrap(), Scope::Global);
        assert!(Scope::parse("other").is_err());
        let root = PathBuf::from("C:\\Work\\ProjectA");
        assert!(write_for(&root, Scope::Project, "../escape", "x").is_err());
        assert!(read_for(&root, Some(Scope::Global), "../escape").is_err());
    }

    #[test]
    fn prompt_section_keeps_notes_full_and_others_summarized_within_budget() {
        let root = PathBuf::from(format!("C:\\Work\\Prompt{}", std::process::id()));
        let dir = memory_dir(&root);
        let _ = fs::remove_dir_all(&dir);
        write_for(&root, Scope::Project, "notes", &"n".repeat(4000)).unwrap();
        write_for(
            &root,
            Scope::Project,
            "extra",
            "first line of extra\nsecond",
        )
        .unwrap();
        let section = prompt_section(&root);
        assert!(section.contains("## project notes"));
        assert!(section.contains("- project/extra — first line of extra"));
        let notes_block: String = section
            .lines()
            .filter(|line| line.starts_with('n'))
            .collect();
        assert!(notes_block.len() <= PROMPT_BUDGET_BYTES);
        let global_notes = global_memory_dir().join("notes.md");
        let had_global = global_notes.exists();
        let saved = if had_global {
            fs::read(&global_notes).ok()
        } else {
            None
        };
        write_for(&root, Scope::Global, "notes", &"g".repeat(4000)).unwrap();
        let section = prompt_section(&root);
        let body: String = section
            .lines()
            .filter(|line| line.starts_with('n') || line.starts_with('g'))
            .collect();
        assert!(body.len() <= PROMPT_BUDGET_BYTES + 32);
        assert!(section.contains("truncated"));
        match saved {
            Some(bytes) => fs::write(&global_notes, bytes).unwrap(),
            None => {
                let _ = fs::remove_file(&global_notes);
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
