use std::fs;
use std::path::{Path, PathBuf};

pub const MAX_FILE_BYTES: usize = 16 * 1024;
pub const MAX_TOTAL_BYTES: usize = 32 * 1024;
const TRUNCATED_MARKER: &str = "\n… (truncated)";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstructionFile {
    pub path: PathBuf,
    pub text: String,
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

/// Loads project instruction files from `root` up to `home` (never above
/// it), in each directory `AGENTS.md` then `CLAUDE.md`, ordered from the
/// most general directory to the most specific one.
pub fn load(root: &Path) -> Vec<InstructionFile> {
    load_until(root, home_dir().as_deref())
}

pub fn load_until(root: &Path, home: Option<&Path>) -> Vec<InstructionFile> {
    let home_canon = home.and_then(|dir| dir.canonicalize().ok());
    let mut chain: Vec<PathBuf> = Vec::new();
    let mut current = Some(root.to_path_buf());
    while let Some(dir) = current {
        chain.push(dir.clone());
        if let Some(home) = home {
            let is_home =
                dir == home || (home_canon.is_some() && dir.canonicalize().ok() == home_canon);
            if is_home {
                break;
            }
        }
        current = dir.parent().map(Path::to_path_buf);
    }
    chain.reverse();
    let mut files = Vec::new();
    let mut budget = MAX_TOTAL_BYTES;
    for dir in chain {
        for name in ["AGENTS.md", "CLAUDE.md"] {
            let path = dir.join(name);
            let Ok(bytes) = fs::read(&path) else {
                continue;
            };
            let text = String::from_utf8_lossy(&bytes).into_owned();
            let limit = if budget > MAX_FILE_BYTES {
                MAX_FILE_BYTES
            } else {
                budget.saturating_sub(TRUNCATED_MARKER.len())
            };
            if limit == 0 {
                return files;
            }
            let (mut text, truncated) = truncate_bytes(&text, limit);
            if truncated {
                text.push_str(TRUNCATED_MARKER);
            }
            budget = budget.saturating_sub(text.len());
            files.push(InstructionFile { path, text });
            if budget == 0 {
                return files;
            }
        }
    }
    files
}

fn truncate_bytes(text: &str, limit: usize) -> (String, bool) {
    if text.len() <= limit {
        return (text.to_owned(), false);
    }
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_owned(), true)
}

pub fn prompt_section(files: &[InstructionFile]) -> String {
    if files.is_empty() {
        return String::new();
    }
    let mut out = String::from("# Project instructions\n");
    for file in files {
        out.push_str(&format!(
            "\n## {}\n{}\n",
            file.path.display(),
            file.text.trim_end()
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_tree(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("tking-agent-instr-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn loads_parent_before_child_and_agents_before_claude() {
        let home = temp_tree("order");
        let project = home.join("work").join("app");
        fs::create_dir_all(&project).unwrap();
        fs::write(home.join("AGENTS.md"), "home rules").unwrap();
        fs::write(home.join("work").join("CLAUDE.md"), "work claude").unwrap();
        fs::write(home.join("work").join("AGENTS.md"), "work agents").unwrap();
        fs::write(project.join("CLAUDE.md"), "app claude").unwrap();
        fs::write(project.join("AGENTS.md"), "app agents").unwrap();
        let files = load_until(&project, Some(&home));
        let names: Vec<String> = files
            .iter()
            .map(|file| {
                file.path
                    .strip_prefix(&home)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        assert_eq!(
            names,
            vec![
                "AGENTS.md",
                "work/AGENTS.md",
                "work/CLAUDE.md",
                "work/app/AGENTS.md",
                "work/app/CLAUDE.md",
            ]
        );
        let section = prompt_section(&files);
        assert!(section.starts_with("# Project instructions"));
        assert!(section.find("home rules").unwrap() < section.find("app agents").unwrap());
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn missing_files_yield_an_empty_list() {
        let home = temp_tree("empty");
        let project = home.join("app");
        fs::create_dir_all(&project).unwrap();
        assert!(load_until(&project, Some(&home)).is_empty());
        assert_eq!(prompt_section(&[]), "");
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn files_are_truncated_per_file_and_in_total() {
        let home = temp_tree("limits");
        let project = home.join("app");
        fs::create_dir_all(&project).unwrap();
        fs::write(project.join("AGENTS.md"), "a".repeat(MAX_FILE_BYTES + 100)).unwrap();
        fs::write(project.join("CLAUDE.md"), "b".repeat(MAX_FILE_BYTES + 100)).unwrap();
        let files = load_until(&project, Some(&home));
        assert_eq!(files.len(), 2);
        assert!(files[0].text.contains("(truncated)"));
        assert!(files[0].text.len() <= MAX_FILE_BYTES + TRUNCATED_MARKER.len() + 1);
        assert!(files[1].text.len() <= MAX_FILE_BYTES + TRUNCATED_MARKER.len() + 1);

        let big = temp_tree("total");
        let child = big.join("app");
        fs::create_dir_all(&child).unwrap();
        fs::write(big.join("AGENTS.md"), "x".repeat(MAX_FILE_BYTES)).unwrap();
        fs::write(big.join("CLAUDE.md"), "y".repeat(MAX_FILE_BYTES)).unwrap();
        fs::write(child.join("AGENTS.md"), "z".repeat(MAX_FILE_BYTES)).unwrap();
        let files = load_until(&child, Some(&big));
        let total: usize = files.iter().map(|file| file.text.len()).sum();
        assert!(total <= MAX_TOTAL_BYTES + 3 * (TRUNCATED_MARKER.len() + 1));
        assert_eq!(files.len(), 2);
        assert!(files[1].text.contains("(truncated)"));
        let _ = fs::remove_dir_all(&home);
        let _ = fs::remove_dir_all(&big);
    }
}
