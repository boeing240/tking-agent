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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct CostEntry {
    pub input: f64,
    pub output: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Config {
    #[serde(default)]
    pub providers: Vec<ProviderConfig>,
    #[serde(default = "default_provider_name")]
    pub default_provider: String,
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
    pub compact_at: Option<f64>,
    #[serde(default = "default_shell_timeout_ms")]
    pub shell_timeout_ms: u64,
    #[serde(default)]
    pub allow_local: bool,
}

fn default_shell_timeout_ms() -> u64 {
    30_000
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
            default_provider: default_provider_name(),
            permissions: HashMap::new(),
            mcp_servers: Vec::new(),
            lsp_servers: Vec::new(),
            cost: HashMap::new(),
            max_tokens: None,
            compact_at: None,
            shell_timeout_ms: default_shell_timeout_ms(),
            allow_local: false,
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
        serde_json::from_str(&text).map_err(|err| format!("{}: {err}", path.display()))
    }

    pub fn load_stamped(path: &Path) -> Result<(Config, Stamp), String> {
        let stamp = stamp(path);
        let config = Config::load(path)?;
        Ok((config, stamp))
    }

    pub fn provider(&self, name: &str) -> Option<&ProviderConfig> {
        self.providers.iter().find(|item| item.name == name)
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
        if matches!(tool, "mcp_list_resources" | "mcp_read_resource")
            && let Some(policy) = self.permissions.get("mcp")
        {
            return *policy;
        }
        if matches!(
            tool,
            "lsp_diagnostics" | "lsp_definition" | "lsp_references" | "lsp_hover"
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
            "read" | "glob" | "grep" | "todo" | "skill" | "memory" | "bash_output"
            | "task_output" | "lsp_diagnostics" | "lsp_definition" | "lsp_references"
            | "lsp_hover" | "ask_user" | "mcp_list_resources" | "mcp_read_resource" => {
                Policy::Allow
            }
            "write" | "edit" | "shell" | "task" | "task_send" | "task_cancel" | "bash_kill"
            | "mcp" | "lsp" | "webfetch" => Policy::Ask,
            _ => Policy::Ask,
        }
    }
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
        assert_eq!(config.policy("lsp_diagnostics"), Policy::Allow);
        assert_eq!(config.policy("lsp_definition"), Policy::Allow);
        assert_eq!(config.policy("lsp_references"), Policy::Allow);
        assert_eq!(config.policy("lsp_hover"), Policy::Allow);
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
        assert_eq!(config.policy("webfetch"), Policy::Allow);
        config.permissions.insert("lsp".to_owned(), Policy::Deny);
        assert_eq!(config.policy("lsp_diagnostics"), Policy::Deny);
        assert_eq!(config.policy("lsp_definition"), Policy::Deny);
        assert_eq!(config.policy("lsp_hover"), Policy::Deny);
        config
            .permissions
            .insert("lsp_definition".to_owned(), Policy::Allow);
        assert_eq!(config.policy("lsp_definition"), Policy::Allow);
        assert_eq!(config.policy("lsp_references"), Policy::Deny);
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
    fn config_round_trips_json() {
        let mut config = Config::default();
        config.permissions.insert("write".to_owned(), Policy::Allow);
        config.mcp_servers.push(McpServerConfig {
            name: "demo".to_owned(),
            command: "node".to_owned(),
            args: vec!["server.js".to_owned()],
            env: HashMap::new(),
        });
        let text = serde_json::to_string(&config).unwrap();
        let parsed: Config = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed, config);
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
