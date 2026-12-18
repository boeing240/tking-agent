use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use windows::Win32::Security::Credentials::{
    CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredFree, CredReadW, CredWriteW,
};
use windows::core::PWSTR;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    Openai,
    Anthropic,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderConfig {
    pub name: String,
    pub kind: ProviderKind,
    pub base_url: String,
    pub model: String,
    #[serde(default)]
    pub context_window: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProfileConfig {
    pub provider: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub context_window: Option<u32>,
}

/// A named preset for `task` subagents: model selection, default step limit
/// and skills preloaded into the subagent's system prompt.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct CategoryConfig {
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub profile: Option<String>,
    #[serde(default)]
    pub max_steps: Option<usize>,
    #[serde(default)]
    pub skills: Vec<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Policy {
    Ask,
    Allow,
    Deny,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpServerConfig {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LspServerConfig {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub languages: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HookConfig {
    #[serde(default = "default_hook_matcher")]
    pub matcher: String,
    pub command: String,
    #[serde(default = "default_hook_timeout_ms")]
    pub timeout_ms: u64,
}

impl HookConfig {
    /// Matches a tool name: `*` or an empty matcher matches every tool, a
    /// trailing `*` matches a prefix (`mcp__*`), anything else is an exact
    /// name.
    pub fn matches(&self, tool: &str) -> bool {
        let matcher = self.matcher.trim();
        if matcher.is_empty() || matcher == "*" {
            return true;
        }
        match matcher.strip_suffix('*') {
            Some(prefix) => tool.starts_with(prefix),
            None => matcher == tool,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct HooksConfig {
    #[serde(default)]
    pub pre_tool: Vec<HookConfig>,
    #[serde(default)]
    pub post_tool: Vec<HookConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct CostEntry {
    pub input: f64,
    pub output: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Config {
    #[serde(default)]
    pub providers: Vec<ProviderConfig>,
    #[serde(default)]
    pub profiles: HashMap<String, ProfileConfig>,
    #[serde(default)]
    pub categories: HashMap<String, CategoryConfig>,
    #[serde(default = "default_provider_name")]
    pub default_provider: String,
    #[serde(default)]
    pub compact_profile: Option<String>,
    #[serde(default)]
    pub permissions: HashMap<String, Policy>,
    #[serde(default)]
    pub mcp_servers: Vec<McpServerConfig>,
    #[serde(default)]
    pub lsp_servers: Vec<LspServerConfig>,
    #[serde(default)]
    pub cost: HashMap<String, CostEntry>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub max_turn_steps: Option<u32>,
    #[serde(default)]
    pub compact_at: Option<f64>,
    #[serde(default = "default_shell_timeout_ms")]
    pub shell_timeout_ms: u64,
    #[serde(default)]
    pub allow_local: bool,
    #[serde(default)]
    pub hooks: HooksConfig,
}

fn default_shell_timeout_ms() -> u64 {
    30_000
}

fn default_hook_matcher() -> String {
    "*".to_owned()
}

fn default_hook_timeout_ms() -> u64 {
    5_000
}

fn default_provider_name() -> String {
    "openai".to_owned()
}

impl Default for Config {
    fn default() -> Self {
        Config {
            providers: vec![
                ProviderConfig {
                    name: "openai".to_owned(),
                    kind: ProviderKind::Openai,
                    base_url: "https://api.openai.com/v1".to_owned(),
                    model: "gpt-4o-mini".to_owned(),
                    context_window: None,
                },
                ProviderConfig {
                    name: "anthropic".to_owned(),
                    kind: ProviderKind::Anthropic,
                    base_url: "https://api.anthropic.com".to_owned(),
                    model: "claude-3-5-sonnet-latest".to_owned(),
                    context_window: None,
                },
            ],
            profiles: HashMap::new(),
            categories: HashMap::new(),
            default_provider: default_provider_name(),
            compact_profile: None,
            permissions: HashMap::new(),
            mcp_servers: Vec::new(),
            lsp_servers: Vec::new(),
            cost: HashMap::new(),
            max_tokens: None,
            max_turn_steps: None,
            compact_at: None,
            shell_timeout_ms: default_shell_timeout_ms(),
            allow_local: false,
            hooks: HooksConfig::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Stamp {
    pub exists: bool,
    pub len: u64,
    pub modified: Option<std::time::SystemTime>,
}

pub fn stamp(path: &Path) -> Stamp {
    match fs::metadata(path) {
        Ok(meta) => Stamp {
            exists: true,
            len: meta.len(),
            modified: meta.modified().ok(),
        },
        Err(_) => Stamp::default(),
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Config, String> {
        if !path.exists() {
            return Ok(Config::default());
        }
        let text = fs::read_to_string(path)
            .map_err(|err| format!("cannot read {}: {err}", path.display()))?;
        serde_json::from_str(strip_bom(&text)).map_err(|err| format!("{}: {err}", path.display()))
    }

    pub fn load_stamped(path: &Path) -> Result<(Config, Stamp), String> {
        let stamp = stamp(path);
        let config = Config::load(path)?;
        Ok((config, stamp))
    }

    pub fn provider(&self, name: &str) -> Option<&ProviderConfig> {
        self.providers.iter().find(|item| item.name == name)
    }

    pub fn profile(&self, name: &str) -> Option<&ProfileConfig> {
        self.profiles.get(name)
    }

    /// Resolves a selection name to a provider config. A profile name wins
    /// over a provider with the same name; the profile's model and context
    /// window override the provider entry.
    pub fn resolve_model(&self, name: &str) -> Result<ProviderConfig, String> {
        if let Some(profile) = self.profiles.get(name) {
            let mut provider = self
                .provider(&profile.provider)
                .ok_or_else(|| {
                    format!(
                        "profile `{name}` refers to unknown provider `{}`",
                        profile.provider
                    )
                })?
                .clone();
            if let Some(model) = profile
                .model
                .as_deref()
                .map(str::trim)
                .filter(|model| !model.is_empty())
            {
                provider.model = model.to_owned();
            }
            if profile.context_window.is_some() {
                provider.context_window = profile.context_window;
            }
            return Ok(provider);
        }
        self.provider(name)
            .cloned()
            .ok_or_else(|| format!("unknown provider or profile `{name}`"))
    }

    pub fn policy(&self, tool: &str) -> Policy {
        if let Some(policy) = self.permissions.get(tool) {
            return *policy;
        }
        if tool == "webfetch"
            && let Some(policy) = self.permissions.get("web")
        {
            return *policy;
        }
        if matches!(
            tool,
            "mcp_list_resources"
                | "mcp_read_resource"
                | "mcp_list_resource_templates"
                | "mcp_list_prompts"
                | "mcp_get_prompt"
        ) && let Some(policy) = self.permissions.get("mcp")
        {
            return *policy;
        }
        if matches!(
            tool,
            "lsp_diagnostics"
                | "lsp_definition"
                | "lsp_references"
                | "lsp_hover"
                | "lsp_document_symbols"
                | "lsp_rename"
        ) && let Some(policy) = self.permissions.get("lsp")
        {
            return *policy;
        }
        if let Some((prefix, _)) = tool.split_once("__")
            && let Some(policy) = self.permissions.get(prefix)
        {
            return *policy;
        }
        match tool {
            "read"
            | "glob"
            | "grep"
            | "todo"
            | "skill"
            | "memory"
            | "bash_output"
            | "task_output"
            | "lsp_diagnostics"
            | "lsp_definition"
            | "lsp_references"
            | "lsp_hover"
            | "lsp_document_symbols"
            | "ask_user"
            | "mcp_list_resources"
            | "mcp_read_resource"
            | "mcp_list_resource_templates"
            | "mcp_list_prompts"
            | "mcp_get_prompt" => Policy::Allow,
            "write" | "edit" | "shell" | "shell_input" | "shell_signal" | "task" | "task_send"
            | "task_cancel" | "bash_kill" | "mcp" | "lsp" | "lsp_rename" | "webfetch" => {
                Policy::Ask
            }
            _ => Policy::Ask,
        }
    }
}

fn strip_bom(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

pub fn home() -> PathBuf {
    if let Some(dir) = std::env::var_os("TKING_AGENT_HOME") {
        return PathBuf::from(dir);
    }
    if let Some(dir) = std::env::var_os("APPDATA") {
        return PathBuf::from(dir).join("tking-agent");
    }
    PathBuf::from(".tking-agent")
}

pub fn config_path() -> PathBuf {
    home().join("config.json")
}

/// Writes the default selection into the config file: an existing file
/// keeps every other key as it is; a missing file gets the full config so
/// the default providers are not lost.
pub fn save_default_selection(path: &Path, config: &Config) -> Result<(), String> {
    let text = if path.exists() {
        let current = fs::read_to_string(path)
            .map_err(|err| format!("cannot read {}: {err}", path.display()))?;
        let mut value = serde_json::from_str::<serde_json::Value>(strip_bom(&current))
            .map_err(|err| format!("{}: {err}", path.display()))?;
        let object = value
            .as_object_mut()
            .ok_or_else(|| format!("{}: expected a JSON object", path.display()))?;
        object.insert(
            "default_provider".to_owned(),
            serde_json::Value::String(config.default_provider.clone()),
        );
        serde_json::to_string_pretty(&value).map_err(|err| err.to_string())?
    } else {
        serde_json::to_string_pretty(config).map_err(|err| err.to_string())?
    };
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|err| format!("cannot create {}: {err}", parent.display()))?;
    }
    fs::write(path, format!("{text}\n"))
        .map_err(|err| format!("cannot write {}: {err}", path.display()))
}

pub fn project_hash(root: &Path) -> String {
    let mut hasher = Sha256::new();
    hasher.update(root.to_string_lossy().to_lowercase().as_bytes());
    let digest = hasher.finalize();
    digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

pub fn sessions_dir(root: &Path) -> PathBuf {
    home().join("sessions").join(project_hash(root))
}

pub fn global_memory_dir() -> PathBuf {
    home().join("memory")
}

pub fn memory_dir(root: &Path) -> PathBuf {
    global_memory_dir()
        .join("projects")
        .join(project_hash(root))
}

pub fn skills_dir() -> PathBuf {
    home().join("skills")
}

fn credential_target(provider: &str) -> String {
    format!("tking-agent:{provider}")
}

/// The credential target as a NUL-terminated UTF-16 string; `CredWriteW`
/// and `CredReadW` both read it as a C string, so the terminator is part of
/// the name.
fn credential_target_utf16(provider: &str) -> Vec<u16> {
    credential_target(provider)
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect()
}

pub fn key_for(provider: &str) -> Option<String> {
    if let Ok(value) = std::env::var(format!(
        "TKING_AGENT_KEY_{}",
        provider.to_ascii_uppercase().replace('-', "_")
    )) && !value.is_empty()
    {
        return Some(value);
    }
    let target = credential_target_utf16(provider);
    let mut credential: *mut CREDENTIALW = std::ptr::null_mut();
    // SAFETY: `target` is a valid NUL-terminated UTF-16 string and the out
    // pointer is valid for the call.
    unsafe {
        CredReadW(
            windows::core::PCWSTR(target.as_ptr()),
            CRED_TYPE_GENERIC,
            0,
            &mut credential,
        )
    }
    .ok()?;
    if credential.is_null() {
        return None;
    }
    // SAFETY: CredReadW returned a valid credential; the blob is copied out
    // before CredFree releases it.
    let secret = unsafe {
        let item = &*credential;
        let bytes =
            std::slice::from_raw_parts(item.CredentialBlob, item.CredentialBlobSize as usize);
        let text = String::from_utf8_lossy(bytes).into_owned();
        CredFree(credential as *const std::ffi::c_void);
        text
    };
    if secret.is_empty() {
        None
    } else {
        Some(secret)
    }
}

pub fn set_key(provider: &str, secret: &str) -> Result<(), String> {
    let mut target = credential_target_utf16(provider);
    let mut blob = secret.as_bytes().to_vec();
    let credential = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(target.as_mut_ptr()),
        CredentialBlobSize: blob.len() as u32,
        CredentialBlob: blob.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        ..Default::default()
    };
    // SAFETY: all pointers in `credential` are valid for the duration of the
    // call and `target`/`blob` stay alive until after CredWriteW returns.
    unsafe { CredWriteW(&credential, 0) }.map_err(|err| format!("cannot store the key: {err}"))
}

pub fn delete_key(provider: &str) -> Result<(), String> {
    let target = credential_target_utf16(provider);
    // SAFETY: `target` is a valid NUL-terminated UTF-16 string.
    unsafe {
        windows::Win32::Security::Credentials::CredDeleteW(
            windows::core::PCWSTR(target.as_ptr()),
            CRED_TYPE_GENERIC,
            0,
        )
    }
    .map_err(|err| format!("cannot delete the key: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_has_two_providers_and_tool_policies() {
        let config = Config::default();
        assert!(config.provider("openai").is_some());
        assert!(config.provider("anthropic").is_some());
        assert_eq!(config.policy("read"), Policy::Allow);
        assert_eq!(config.policy("shell"), Policy::Ask);
        assert_eq!(config.policy("task_output"), Policy::Allow);
        assert_eq!(config.policy("task_send"), Policy::Ask);
        assert_eq!(config.policy("task_cancel"), Policy::Ask);
        assert_eq!(config.policy("mcp__x__y"), Policy::Ask);
        assert_eq!(config.policy("mcp_list_resources"), Policy::Allow);
        assert_eq!(config.policy("mcp_read_resource"), Policy::Allow);
        assert_eq!(config.policy("mcp_list_resource_templates"), Policy::Allow);
        assert_eq!(config.policy("mcp_list_prompts"), Policy::Allow);
        assert_eq!(config.policy("mcp_get_prompt"), Policy::Allow);
        assert_eq!(config.policy("lsp_diagnostics"), Policy::Allow);
        assert_eq!(config.policy("lsp_definition"), Policy::Allow);
        assert_eq!(config.policy("lsp_references"), Policy::Allow);
        assert_eq!(config.policy("lsp_hover"), Policy::Allow);
        assert_eq!(config.policy("lsp_document_symbols"), Policy::Allow);
        assert_eq!(config.policy("lsp_rename"), Policy::Ask);
        assert_eq!(config.policy("webfetch"), Policy::Ask);
        assert!(!config.allow_local);
    }

    #[test]
    fn permission_overrides_apply_to_exact_and_prefixed_tools() {
        let mut config = Config::default();
        config.permissions.insert("shell".to_owned(), Policy::Deny);
        config.permissions.insert("mcp".to_owned(), Policy::Allow);
        config.permissions.insert("web".to_owned(), Policy::Allow);
        assert_eq!(config.policy("shell"), Policy::Deny);
        assert_eq!(config.policy("mcp__srv__tool"), Policy::Allow);
        assert_eq!(config.policy("mcp_list_resources"), Policy::Allow);
        assert_eq!(config.policy("mcp_read_resource"), Policy::Allow);
        assert_eq!(config.policy("mcp_list_resource_templates"), Policy::Allow);
        assert_eq!(config.policy("mcp_list_prompts"), Policy::Allow);
        assert_eq!(config.policy("mcp_get_prompt"), Policy::Allow);
        assert_eq!(config.policy("webfetch"), Policy::Allow);
        config.permissions.insert("lsp".to_owned(), Policy::Deny);
        assert_eq!(config.policy("lsp_diagnostics"), Policy::Deny);
        assert_eq!(config.policy("lsp_definition"), Policy::Deny);
        assert_eq!(config.policy("lsp_hover"), Policy::Deny);
        assert_eq!(config.policy("lsp_document_symbols"), Policy::Deny);
        assert_eq!(config.policy("lsp_rename"), Policy::Deny);
        config
            .permissions
            .insert("lsp_definition".to_owned(), Policy::Allow);
        assert_eq!(config.policy("lsp_definition"), Policy::Allow);
        assert_eq!(config.policy("lsp_references"), Policy::Deny);
        config
            .permissions
            .insert("lsp_rename".to_owned(), Policy::Allow);
        assert_eq!(config.policy("lsp_rename"), Policy::Allow);
        config
            .permissions
            .insert("mcp_read_resource".to_owned(), Policy::Deny);
        assert_eq!(config.policy("mcp_read_resource"), Policy::Deny);
        config
            .permissions
            .insert("webfetch".to_owned(), Policy::Deny);
        assert_eq!(config.policy("webfetch"), Policy::Deny);
    }

    #[test]
    fn categories_parse_and_round_trip() {
        let config: Config = serde_json::from_str(
            r#"{"categories": {"reviewer": {"description": "Reviews", "provider": "openai", "max_steps": 4, "skills": ["review"]}, "quick": {}}}"#,
        )
        .unwrap();
        let reviewer = config.categories.get("reviewer").unwrap();
        assert_eq!(reviewer.description, "Reviews");
        assert_eq!(reviewer.provider.as_deref(), Some("openai"));
        assert_eq!(reviewer.profile, None);
        assert_eq!(reviewer.max_steps, Some(4));
        assert_eq!(reviewer.skills, vec!["review".to_owned()]);
        assert_eq!(
            config.categories.get("quick").unwrap(),
            &CategoryConfig::default()
        );
        let default: Config = serde_json::from_str("{}").unwrap();
        assert!(default.categories.is_empty());
        let text = serde_json::to_string(&config).unwrap();
        let round: Config = serde_json::from_str(&text).unwrap();
        assert_eq!(round.categories, config.categories);
    }

    #[test]
    fn allow_local_is_opt_in_and_round_trips() {
        let config: Config = serde_json::from_str(r#"{"allow_local": true}"#).unwrap();
        assert!(config.allow_local);
        let default: Config = serde_json::from_str("{}").unwrap();
        assert!(!default.allow_local);
        let text = serde_json::to_string(&config).unwrap();
        let parsed: Config = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed, config);
    }

    #[test]
    fn max_turn_steps_is_optional_and_round_trips() {
        let config: Config = serde_json::from_str(r#"{"max_turn_steps": 50}"#).unwrap();
        assert_eq!(config.max_turn_steps, Some(50));
        let parsed: Config = serde_json::from_str("{}").unwrap();
        assert_eq!(parsed.max_turn_steps, None);
        let text = serde_json::to_string(&config).unwrap();
        let again: Config = serde_json::from_str(&text).unwrap();
        assert_eq!(again, config);
    }

    #[test]
    fn profiles_resolve_provider_model_and_context_window() {
        let config: Config = serde_json::from_str(
            r#"{
                "providers": [
                    { "name": "local", "kind": "openai", "base_url": "http://127.0.0.1:1", "model": "base-model", "context_window": 32000 }
                ],
                "profiles": {
                    "smol": { "provider": "local", "model": "small-model", "context_window": 8000 },
                    "default": { "provider": "local" },
                    "broken": { "provider": "missing" }
                },
                "compact_profile": "smol"
            }"#,
        )
        .unwrap();
        assert_eq!(config.compact_profile.as_deref(), Some("smol"));
        let smol = config.resolve_model("smol").unwrap();
        assert_eq!(smol.name, "local");
        assert_eq!(smol.model, "small-model");
        assert_eq!(smol.context_window, Some(8000));
        let default = config.resolve_model("default").unwrap();
        assert_eq!(default.model, "base-model");
        assert_eq!(default.context_window, Some(32000));
        let plain = config.resolve_model("local").unwrap();
        assert_eq!(plain.model, "base-model");
        assert!(
            config
                .resolve_model("nope")
                .unwrap_err()
                .contains("unknown provider or profile `nope`")
        );
        assert!(
            config
                .resolve_model("broken")
                .unwrap_err()
                .contains("profile `broken` refers to unknown provider `missing`")
        );
    }

    #[test]
    fn load_accepts_utf8_bom_from_powershell_writers() {
        let root = std::env::temp_dir().join(format!(
            "tking-agent-config-bom-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("config.json");
        fs::write(
            &path,
            "\u{feff}{\"default_provider\": \"starimg\", \"providers\": [{\"name\": \"starimg\", \"kind\": \"openai\", \"base_url\": \"https://example.test/v1\", \"model\": \"m\", \"context_window\": 300000}]}",
        )
        .unwrap();
        let config = Config::load(&path).unwrap();
        assert_eq!(config.default_provider, "starimg");
        assert_eq!(
            config.provider("starimg").unwrap().context_window,
            Some(300000)
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn save_default_selection_accepts_utf8_bom() {
        let root = std::env::temp_dir().join(format!(
            "tking-agent-config-save-bom-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("config.json");
        fs::write(
            &path,
            "\u{feff}{\"default_provider\": \"openai\", \"custom_key\": 1}",
        )
        .unwrap();
        let config = Config {
            default_provider: "starimg".to_owned(),
            ..Config::default()
        };
        save_default_selection(&path, &config).unwrap();
        let saved_text = fs::read_to_string(&path).unwrap();
        assert!(!saved_text.starts_with('\u{feff}'));
        let saved: serde_json::Value = serde_json::from_str(&saved_text).unwrap();
        assert_eq!(saved["default_provider"], "starimg");
        assert_eq!(saved["custom_key"], 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn save_default_selection_keeps_other_keys_and_creates_the_file() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-config-save-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let path = root.join("config.json");
        fs::write(
            &path,
            r#"{ "default_provider": "openai", "custom_key": { "keep": true } }"#,
        )
        .unwrap();
        let config = Config {
            default_provider: "smol".to_owned(),
            ..Config::default()
        };
        save_default_selection(&path, &config).unwrap();
        let saved: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["default_provider"], "smol");
        assert_eq!(saved["custom_key"]["keep"], true);
        assert_eq!(Config::load(&path).unwrap().default_provider, "smol");

        let fresh = root.join("nested").join("config.json");
        let config = Config {
            default_provider: "openai".to_owned(),
            ..Config::default()
        };
        save_default_selection(&fresh, &config).unwrap();
        let loaded = Config::load(&fresh).unwrap();
        assert_eq!(loaded.default_provider, "openai");
        assert!(loaded.provider("openai").is_some());
        assert!(loaded.provider("anthropic").is_some());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn config_round_trips_json() {
        let mut config = Config::default();
        config.permissions.insert("write".to_owned(), Policy::Allow);
        config.profiles.insert(
            "smol".to_owned(),
            ProfileConfig {
                provider: "openai".to_owned(),
                model: Some("gpt-4o-mini".to_owned()),
                context_window: Some(8000),
            },
        );
        config.compact_profile = Some("smol".to_owned());
        config.mcp_servers.push(McpServerConfig {
            name: "demo".to_owned(),
            command: "node".to_owned(),
            args: vec!["server.js".to_owned()],
            env: HashMap::new(),
        });
        config.hooks.pre_tool.push(HookConfig {
            matcher: "shell".to_owned(),
            command: "echo no".to_owned(),
            timeout_ms: 1_000,
        });
        config.hooks.post_tool.push(HookConfig {
            matcher: "*".to_owned(),
            command: "echo done".to_owned(),
            timeout_ms: 5_000,
        });
        let text = serde_json::to_string(&config).unwrap();
        let parsed: Config = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed, config);
    }

    #[test]
    fn hooks_are_optional_and_round_trip() {
        let legacy: Config = serde_json::from_str(r#"{ "default_provider": "openai" }"#).unwrap();
        assert!(legacy.hooks.pre_tool.is_empty());
        assert!(legacy.hooks.post_tool.is_empty());

        let parsed: Config = serde_json::from_str(
            r#"{
                "hooks": {
                    "pre_tool": [
                        { "matcher": "shell", "command": "echo pre", "timeout_ms": 1500 },
                        { "command": "echo all" }
                    ],
                    "post_tool": [
                        { "matcher": "mcp__*", "command": "echo post" }
                    ]
                }
            }"#,
        )
        .unwrap();
        assert_eq!(parsed.hooks.pre_tool.len(), 2);
        assert_eq!(parsed.hooks.pre_tool[0].matcher, "shell");
        assert_eq!(parsed.hooks.pre_tool[0].timeout_ms, 1500);
        assert_eq!(parsed.hooks.pre_tool[1].matcher, "*");
        assert_eq!(parsed.hooks.pre_tool[1].timeout_ms, 5_000);
        assert_eq!(parsed.hooks.post_tool[0].matcher, "mcp__*");
        let text = serde_json::to_string(&parsed).unwrap();
        let again: Config = serde_json::from_str(&text).unwrap();
        assert_eq!(again, parsed);
    }

    #[test]
    fn hook_matcher_supports_exact_wildcards_and_prefixes() {
        let hook = |matcher: &str| HookConfig {
            matcher: matcher.to_owned(),
            command: "echo hi".to_owned(),
            timeout_ms: 1_000,
        };
        assert!(hook("shell").matches("shell"));
        assert!(!hook("shell").matches("read"));
        assert!(hook("*").matches("read"));
        assert!(hook("").matches("read"));
        assert!(hook("mcp__*").matches("mcp__srv__tool"));
        assert!(!hook("mcp__*").matches("read"));
    }

    #[test]
    fn project_hash_is_stable_and_lowercase() {
        let a = sessions_dir(Path::new("C:\\Work\\Demo"));
        let b = sessions_dir(Path::new("c:\\work\\demo"));
        assert_eq!(a, b);
    }

    #[test]
    fn credential_targets_end_with_a_nul() {
        let target = credential_target_utf16("starimg");
        assert_eq!(
            target.last(),
            Some(&0),
            "CredWriteW and CredReadW need a C string"
        );
        let name = String::from_utf16(&target[..target.len() - 1]).expect("utf16");
        assert_eq!(name, "tking-agent:starimg");
    }
}
