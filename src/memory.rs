use std::fs;
use std::path::Path;

use crate::config::memory_dir;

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

pub fn list() -> Vec<String> {
    list_in(&memory_dir())
}

pub fn read(name: &str) -> Result<String, String> {
    read_in(&memory_dir(), name)
}

pub fn write(name: &str, content: &str) -> Result<(), String> {
    write_in(&memory_dir(), name, content)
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
}
