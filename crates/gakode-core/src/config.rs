use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};
use thiserror::Error;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Config {
    pub schema_version: u32,
    pub default_agent: String,
    pub default_profile: String,
    pub agents_file: PathBuf,
    pub agents_file_jailed: PathBuf,
    pub agents_file_unjailed: PathBuf,
    pub agents_dirs: Vec<PathBuf>,
    pub skills_dirs: Vec<PathBuf>,
    pub commands_dirs: Vec<PathBuf>,
    pub review_standards_file: Option<PathBuf>,
    pub worker: Option<PathBuf>,
    pub jail: JailConfig,
    pub providers: BTreeMap<String, ProviderConfig>,
    pub models: BTreeMap<String, ModelConfig>,
    pub profiles: BTreeMap<String, Profile>,
    pub approval: ApprovalConfig,
    pub hooks: BTreeMap<String, HookDef>,
    pub mcp: BTreeMap<String, McpServerDef>,
    pub projects: ProjectsConfig,
    pub notifications: NotificationsConfig,
    pub keys: KeysConfig,
    pub limits: LimitsConfig,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JailConfig {
    pub enable: bool,
    pub launcher: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum ProviderConfig {
    Copilot,
    #[serde(rename_all = "camelCase")]
    Anthropic {
        base_url: String,
        api_key_file: Option<PathBuf>,
    },
    ClaudeCode {
        program: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelConfig {
    pub context_tokens: Option<u32>,
    pub max_output_tokens: Option<u32>,
    pub price: Option<Price>,
    pub variants: BTreeMap<String, VariantConfig>,
}

/// USD per million tokens.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VariantConfig {
    pub effort: Option<String>,
    #[serde(default)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Profile {
    pub default: ModelChoice,
    #[serde(default)]
    pub agents: BTreeMap<String, ModelChoice>,
    #[serde(default)]
    pub extra_models: Vec<ModelRef>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelChoice {
    pub model: ModelRef,
    pub variant: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApprovalConfig {
    pub by_default: ApprovalMode,
    #[serde(default)]
    pub deny: BTreeMap<String, ToolRule>,
    #[serde(default)]
    pub ask: BTreeMap<String, ToolRule>,
    #[serde(default)]
    pub allow: BTreeMap<String, ToolRule>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToolRule {
    #[serde(default)]
    pub args_matchers: BTreeMap<String, Vec<String>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalMode {
    Allow,
    Ask,
    Deny,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HookDef {
    #[serde(rename = "type")]
    pub kind: HookKind,
    pub matcher: Option<String>,
    pub command: Vec<String>,
    pub timeout_ms: u64,
    pub fail_closed: bool,
    pub when: HookWhen,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HookKind {
    PreToolCall,
    PostToolCall,
    PostRequest,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookWhen {
    Always,
    Jailed,
    Unjailed,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerDef {
    pub command: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectsConfig {
    #[serde(default)]
    pub discover: Vec<PathBuf>,
    #[serde(default)]
    pub settings: BTreeMap<PathBuf, ProjectSettings>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectSettings {
    pub profile: Option<String>,
    pub agent: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NotificationsConfig {
    pub approval: bool,
    pub question: bool,
    pub finished: bool,
    pub failed: bool,
    pub min_turn_seconds: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KeysConfig {
    pub terminal_leader: crate::Key,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LimitsConfig {
    pub max_parallel_agents: u32,
    pub tool_output_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ModelRef {
    pub provider: String,
    pub model: String,
}

#[derive(Debug, Error)]
#[error("invalid model reference: {0}")]
pub struct ParseModelRefError(pub String);

impl fmt::Display for ModelRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.provider, self.model)
    }
}

impl FromStr for ModelRef {
    type Err = ParseModelRefError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (provider, model) = s
            .split_once('/')
            .ok_or_else(|| ParseModelRefError(s.to_string()))?;
        Ok(Self {
            provider: provider.to_string(),
            model: model.to_string(),
        })
    }
}

impl Serialize for ModelRef {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for ModelRef {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid config json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unknown default profile: {0}")]
    UnknownProfile(String),
    #[error("unknown provider: {0}")]
    UnknownProvider(String),
}

impl Config {
    pub fn load(path: &Path) -> Result<Config, ConfigError> {
        let data = fs::read(path)?;
        let config: Config = serde_json::from_slice(&data)?;
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<(), ConfigError> {
        if !self.profiles.contains_key(&self.default_profile) {
            return Err(ConfigError::UnknownProfile(self.default_profile.clone()));
        }
        for profile in self.profiles.values() {
            self.check_choice(&profile.default)?;
            for choice in profile.agents.values() {
                self.check_choice(choice)?;
            }
            for model_ref in &profile.extra_models {
                self.check_provider(&model_ref.provider)?;
            }
        }
        Ok(())
    }

    fn check_choice(&self, choice: &ModelChoice) -> Result<(), ConfigError> {
        self.check_provider(&choice.model.provider)
    }

    fn check_provider(&self, provider: &str) -> Result<(), ConfigError> {
        if self.providers.contains_key(provider) {
            Ok(())
        } else {
            Err(ConfigError::UnknownProvider(provider.to_string()))
        }
    }
}
