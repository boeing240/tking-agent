use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use serde_json::Value;

use crate::provider::{self, Provider};
use crate::{config, skills, subagent, worktree};

use super::Agent;

pub(super) struct PendingTask {
    pub(super) index: usize,
    pub(super) prompt: String,
    pub(super) provider: Arc<dyn Provider>,
    pub(super) max_steps: usize,
    pub(super) preloaded: String,
    pub(super) started: Instant,
    pub(super) worktree: Option<worktree::Worktree>,
}

pub(super) struct TaskPlan {
    pub(super) provider: Arc<dyn Provider>,
    pub(super) max_steps: usize,
    pub(super) preloaded: String,
}

impl Agent {
    pub(super) fn task_provider(
        &self,
        name: Option<&str>,
        profile: Option<&str>,
    ) -> Result<Arc<dyn Provider>, String> {
        if let Some(profile) = profile {
            return provider::create_profile(&self.config, profile);
        }
        match name {
            Some(name) if name != self.provider_name => provider::create(&self.config, name),
            _ => Ok(Arc::clone(&self.provider)),
        }
    }

    pub(super) fn task_plan(&self, task: &TaskArgs) -> Result<TaskPlan, String> {
        self.task_plan_in(task, &config::skills_dir())
    }

    /// Resolves the subagent setup for one `task` call: a configured category
    /// supplies the default provider/profile, `max_steps` and preloaded
    /// skills; explicit arguments win over the category.
    pub(super) fn task_plan_in(
        &self,
        task: &TaskArgs,
        skills_dir: &Path,
    ) -> Result<TaskPlan, String> {
        let mut provider = task.provider.clone();
        let mut profile = task.profile.clone();
        let mut max_steps = task.max_steps;
        let mut default_steps = subagent::DEFAULT_STEPS;
        let mut preloaded = String::new();
        if let Some(name) = task.category.as_deref() {
            let category = self
                .config
                .categories
                .get(name)
                .ok_or_else(|| format!("unknown category `{name}`"))?;
            if category.provider.is_some() && category.profile.is_some() {
                return Err(format!(
                    "category `{name}` cannot set both `provider` and `profile`"
                ));
            }
            if category.max_steps == Some(0) {
                return Err(format!(
                    "category `{name}` `max_steps` must be a positive integer"
                ));
            }
            if provider.is_none() && profile.is_none() {
                provider = category.provider.clone();
                profile = category.profile.clone();
            }
            if max_steps.is_none() {
                max_steps = category.max_steps;
            }
            if is_review_category(name) {
                default_steps = subagent::MAX_STEPS;
            }
            preloaded = skills::preload_prompt(skills_dir, name, &category.skills)?;
        }
        let max_steps = max_steps
            .unwrap_or(default_steps)
            .clamp(1, subagent::MAX_STEPS);
        let provider = self.task_provider(provider.as_deref(), profile.as_deref())?;
        Ok(TaskPlan {
            provider,
            max_steps,
            preloaded,
        })
    }
}

/// Review subagents read many files before they answer, so a category whose
/// name mentions review defaults to the full step budget.
fn is_review_category(name: &str) -> bool {
    name.split(|ch: char| !ch.is_ascii_alphanumeric())
        .any(|part| matches!(part.to_ascii_lowercase().as_str(), "review" | "reviewer"))
}

#[derive(Debug)]
pub(super) struct TaskArgs {
    pub(super) prompt: String,
    pub(super) category: Option<String>,
    pub(super) provider: Option<String>,
    pub(super) profile: Option<String>,
    pub(super) max_steps: Option<usize>,
    pub(super) background: bool,
    pub(super) isolate: bool,
    pub(super) merge: bool,
}

pub(super) fn task_args(args: &Value) -> Result<TaskArgs, String> {
    let prompt = args
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if prompt.trim().is_empty() {
        return Err("missing `prompt` argument".to_owned());
    }
    let category = match args.get("category") {
        None | Some(Value::Null) => None,
        Some(Value::String(name)) => {
            let name = name.trim();
            (!name.is_empty()).then(|| name.to_owned())
        }
        Some(_) => return Err("`category` must be a string".to_owned()),
    };
    let provider = match args.get("provider") {
        None | Some(Value::Null) => None,
        Some(Value::String(name)) => {
            let name = name.trim();
            (!name.is_empty()).then(|| name.to_owned())
        }
        Some(_) => return Err("`provider` must be a string".to_owned()),
    };
    let profile = match args.get("profile") {
        None | Some(Value::Null) => None,
        Some(Value::String(name)) => {
            let name = name.trim();
            (!name.is_empty()).then(|| name.to_owned())
        }
        Some(_) => return Err("`profile` must be a string".to_owned()),
    };
    if provider.is_some() && profile.is_some() {
        return Err("`profile` cannot be combined with `provider`".to_owned());
    }
    let max_steps = match args.get("max_steps") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_u64()
                .filter(|steps| *steps > 0)
                .ok_or_else(|| "`max_steps` must be a positive integer".to_owned())?
                .min(subagent::MAX_STEPS as u64) as usize,
        ),
    };
    let background = match args.get("background") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => return Err("`background` must be a boolean".to_owned()),
    };
    let isolate = match args.get("isolate") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => return Err("`isolate` must be a boolean".to_owned()),
    };
    let merge = match args.get("merge") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => return Err("`merge` must be a boolean".to_owned()),
    };
    if merge && !isolate {
        return Err("`merge` requires `isolate: true`".to_owned());
    }
    Ok(TaskArgs {
        prompt,
        category,
        provider,
        profile,
        max_steps,
        background,
        isolate,
        merge,
    })
}
