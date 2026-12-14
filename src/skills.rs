use std::fs;
use std::path::Path;

use crate::config::skills_dir;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillInfo {
    pub name: String,
    pub description: String,
}

pub fn list_in(dir: &Path) -> Vec<SkillInfo> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut skills = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path().join("SKILL.md");
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        let description = parse_description(&text);
        skills.push(SkillInfo { name, description });
    }
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    skills
}

pub fn load_in(dir: &Path, name: &str) -> Result<String, String> {
    if name.is_empty() || name.contains(['/', '\\', ':', '.']) {
        return Err(format!("`{name}` is not a skill name"));
    }
    let path = dir.join(name).join("SKILL.md");
    fs::read_to_string(&path).map_err(|err| format!("cannot read skill `{name}`: {err}"))
}

pub fn list() -> Vec<SkillInfo> {
    list_in(&skills_dir())
}

pub fn load(name: &str) -> Result<String, String> {
    load_in(&skills_dir(), name)
}

fn parse_description(text: &str) -> String {
    let mut in_front = false;
    for line in text.lines() {
        let line = line.trim();
        if line == "---" {
            in_front = !in_front;
            continue;
        }
        if in_front && let Some(value) = line.strip_prefix("description:") {
            return value.trim().trim_matches('"').to_owned();
        }
        if !in_front && !line.is_empty() && !line.starts_with('#') {
            return line.chars().take(80).collect();
        }
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_and_loads_skill_markdown() {
        let dir = std::env::temp_dir().join(format!("tking-agent-skills-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("demo")).unwrap();
        fs::write(
            dir.join("demo").join("SKILL.md"),
            "---\nname: demo\ndescription: Demo skill\n---\n\nDo the thing.\n",
        )
        .unwrap();
        let skills = list_in(&dir);
        assert_eq!(
            skills,
            vec![SkillInfo {
                name: "demo".to_owned(),
                description: "Demo skill".to_owned()
            }]
        );
        assert!(load_in(&dir, "demo").unwrap().contains("Do the thing"));
        assert!(load_in(&dir, "../x").is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
