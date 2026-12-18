use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{ToolContext, arg_bool, arg_str};

pub fn resolve(root: &Path, path: &str) -> Result<PathBuf, String> {
    if path.is_empty() {
        return Err("empty path".to_owned());
    }
    let candidate = if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        root.join(path)
    };
    let root_canon = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let mut probe = candidate.clone();
    let mut suffix = Vec::new();
    while !probe.exists() {
        let Some(name) = probe.file_name().map(|name| name.to_os_string()) else {
            break;
        };
        suffix.push(name);
        if !probe.pop() {
            break;
        }
    }
    let mut full = probe.canonicalize().unwrap_or(probe);
    for part in suffix.iter().rev() {
        full.push(part);
    }
    if !full.starts_with(&root_canon) {
        return Err(format!("path `{path}` is outside the project"));
    }
    Ok(full)
}

pub(super) fn tool_read(args: &Value, ctx: &mut ToolContext<'_>) -> Result<String, String> {
    let path = resolve(&ctx.root, &arg_str(args, "path")?)?;
    let text = fs::read_to_string(&path)
        .map_err(|err| format!("cannot read {}: {err}", path.display()))?;
    let offset = args
        .get("offset")
        .and_then(Value::as_u64)
        .unwrap_or(1)
        .max(1) as usize;
    let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(2000) as usize;
    let mut out = String::new();
    for (index, line) in text.lines().enumerate() {
        let number = index + 1;
        if number < offset {
            continue;
        }
        if number >= offset + limit {
            out.push_str(&format!("… (truncated at line {number})\n"));
            break;
        }
        out.push_str(&format!("{number:>4}: {line}\n"));
    }
    if out.is_empty() {
        out.push_str("(empty file)");
    }
    Ok(out)
}

pub(super) fn tool_write(args: &Value, ctx: &mut ToolContext<'_>) -> Result<String, String> {
    let path = resolve(&ctx.root, &arg_str(args, "path")?)?;
    let content = arg_str(args, "content")?;
    let old_lines = fs::read_to_string(&path)
        .map(|text| text.lines().count())
        .unwrap_or(0);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("cannot create {}: {err}", parent.display()))?;
    }
    fs::write(&path, &content).map_err(|err| format!("cannot write {}: {err}", path.display()))?;
    Ok(format!(
        "wrote {} bytes to {} (+{} -{})",
        content.len(),
        display_relative(&ctx.root, &path),
        content.lines().count(),
        old_lines
    ))
}

pub(super) fn tool_edit(args: &Value, ctx: &mut ToolContext<'_>) -> Result<String, String> {
    let path = resolve(&ctx.root, &arg_str(args, "path")?)?;
    let old = arg_str(args, "old")?;
    let new = arg_str(args, "new")?;
    let replace_all = arg_bool(args, "replace_all", false);
    let text = fs::read_to_string(&path)
        .map_err(|err| format!("cannot read {}: {err}", path.display()))?;
    let count = text.matches(&old).count();
    if count == 0 {
        return Err("old text not found".to_owned());
    }
    if count > 1 && !replace_all {
        return Err(format!(
            "old text appears {count} times; add context or set replace_all"
        ));
    }
    let updated = if replace_all {
        text.replace(&old, &new)
    } else {
        text.replacen(&old, &new, 1)
    };
    fs::write(&path, updated).map_err(|err| format!("cannot write {}: {err}", path.display()))?;
    Ok(format!(
        "edited {} (+{} -{})",
        display_relative(&ctx.root, &path),
        new.lines().count(),
        old.lines().count()
    ))
}

fn display_relative(root: &Path, path: &Path) -> String {
    let canonical_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let relative = path
        .strip_prefix(root)
        .or_else(|_| path.strip_prefix(&canonical_root))
        .unwrap_or(path);
    let text = relative.to_string_lossy().replace('\\', "/");
    text.strip_prefix("//?/").unwrap_or(&text).to_owned()
}

pub(super) fn tool_glob(args: &Value, ctx: &mut ToolContext<'_>) -> Result<String, String> {
    let pattern = arg_str(args, "pattern")?;
    let mut results = Vec::new();
    walk_files(&ctx.root, &ctx.root, &mut results, 5000)?;
    let mut matched: Vec<String> = results
        .into_iter()
        .filter(|path| glob_match(&pattern, path))
        .collect();
    matched.sort();
    matched.truncate(200);
    if matched.is_empty() {
        return Ok("no files matched".to_owned());
    }
    Ok(matched.join("\n"))
}

fn walk_files(root: &Path, dir: &Path, out: &mut Vec<String>, limit: usize) -> Result<(), String> {
    if out.len() >= limit {
        return Ok(());
    }
    let entries =
        fs::read_dir(dir).map_err(|err| format!("cannot read {}: {err}", dir.display()))?;
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            if matches!(name.as_str(), ".git" | "target" | "node_modules" | "dist") {
                continue;
            }
            walk_files(root, &path, out, limit)?;
        } else {
            out.push(display_relative(root, &path));
        }
        if out.len() >= limit {
            break;
        }
    }
    Ok(())
}

pub fn glob_match(pattern: &str, path: &str) -> bool {
    let pat: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    match_segments(&pat, &parts)
}

fn match_segments(pat: &[&str], parts: &[&str]) -> bool {
    if pat.is_empty() {
        return parts.is_empty();
    }
    if pat[0] == "**" {
        return match_segments(&pat[1..], parts)
            || (!parts.is_empty() && match_segments(pat, &parts[1..]));
    }
    if parts.is_empty() || !match_segment(pat[0], parts[0]) {
        return false;
    }
    match_segments(&pat[1..], &parts[1..])
}

fn match_segment(pat: &str, text: &str) -> bool {
    let pat: Vec<char> = pat.chars().collect();
    let text: Vec<char> = text.chars().collect();
    fn inner(pat: &[char], text: &[char]) -> bool {
        if pat.is_empty() {
            return text.is_empty();
        }
        match pat[0] {
            '*' => inner(&pat[1..], text) || (!text.is_empty() && inner(pat, &text[1..])),
            '?' => !text.is_empty() && inner(&pat[1..], &text[1..]),
            ch => !text.is_empty() && text[0] == ch && inner(&pat[1..], &text[1..]),
        }
    }
    inner(&pat, &text)
}

pub(super) fn tool_grep(args: &Value, ctx: &mut ToolContext<'_>) -> Result<String, String> {
    let pattern = arg_str(args, "pattern")?;
    let case_insensitive = arg_bool(args, "case_insensitive", false);
    let base = match args.get("path").and_then(Value::as_str) {
        Some(path) if !path.is_empty() => resolve(&ctx.root, path)?,
        _ => ctx.root.clone(),
    };
    let needle = if case_insensitive {
        pattern.to_lowercase()
    } else {
        pattern.clone()
    };
    let mut files = Vec::new();
    if base.is_file() {
        files.push(display_relative(&ctx.root, &base));
    } else {
        walk_files(&ctx.root, &base, &mut files, 5000)?;
    }
    let mut out = Vec::new();
    for relative in files {
        if out.len() >= 200 {
            break;
        }
        let full = ctx.root.join(&relative);
        let Ok(metadata) = fs::metadata(&full) else {
            continue;
        };
        if metadata.len() > 2_000_000 {
            continue;
        }
        let Ok(text) = fs::read_to_string(&full) else {
            continue;
        };
        for (index, line) in text.lines().enumerate() {
            let haystack = if case_insensitive {
                line.to_lowercase()
            } else {
                line.to_owned()
            };
            if haystack.contains(&needle) {
                out.push(format!("{relative}:{}: {}", index + 1, line.trim_end()));
                if out.len() >= 200 {
                    break;
                }
            }
        }
    }
    if out.is_empty() {
        return Ok("no matches".to_owned());
    }
    Ok(out.join("\n"))
}
