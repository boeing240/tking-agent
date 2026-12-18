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

fn valid_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(['/', '\\', ':', '.'])
}

pub fn load_in(dir: &Path, name: &str) -> Result<String, String> {
    if !valid_name(name) {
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

/// Builds the system-prompt section for a category's preloaded skills.
/// An empty list yields an empty string; an invalid or missing skill is an
/// error so a broken category fails before the subagent starts.
pub fn preload_prompt(dir: &Path, category: &str, names: &[String]) -> Result<String, String> {
    if names.is_empty() {
        return Ok(String::new());
    }
    let mut prompt = format!("Preloaded skills for category `{category}`:\n");
    for raw in names {
        let name = raw.trim();
        if !valid_name(name) {
            return Err(format!(
                "category `{category}` has an invalid skill name `{name}`"
            ));
        }
        let path = dir.join(name).join("SKILL.md");
        let content = match fs::read_to_string(&path) {
            Ok(content) => content,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(format!(
                    "category `{category}` refers to unknown skill `{name}`"
                ));
            }
            Err(err) => return Err(format!("cannot read skill `{name}`: {err}")),
        };
        prompt.push_str(&format!("\n## {name}\n{}\n", content.trim_end()));
    }
    Ok(prompt)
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

    #[test]
    fn preload_prompt_includes_skills_and_reports_unknown_names() {
        let dir =
            std::env::temp_dir().join(format!("tking-agent-skill-preload-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("review")).unwrap();
        fs::write(
            dir.join("review").join("SKILL.md"),
            "---\nname: review\ndescription: Review code\n---\n\nCheck every diff.\n",
        )
        .unwrap();
        assert_eq!(preload_prompt(&dir, "quick", &[]).unwrap(), "");
        let text = preload_prompt(&dir, "reviewer", &[" review ".to_owned()]).unwrap();
        assert!(text.starts_with("Preloaded skills for category `reviewer`:\n"));
        assert!(text.contains("## review\n"));
        assert!(text.contains("Check every diff."));
        let err = preload_prompt(&dir, "reviewer", &["nope".to_owned()]).unwrap_err();
        assert_eq!(err, "category `reviewer` refers to unknown skill `nope`");
        let err = preload_prompt(&dir, "reviewer", &["../x".to_owned()]).unwrap_err();
        assert_eq!(err, "category `reviewer` has an invalid skill name `../x`");
        let _ = fs::remove_dir_all(&dir);
    }
}
