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
    pub notes: Option<NotesConfig>,
    pub mugge: Option<MuggeConfig>,
    pub theme: Option<ThemeConfig>,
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
    #[serde(rename = "openai", rename_all = "camelCase")]
    OpenAi {
        base_url: String,
        api: OpenAiApi,
        api_key_file: Option<PathBuf>,
    },
    #[serde(rename_all = "camelCase")]
    Azure {
        base_url: String,
        api: OpenAiApi,
        api_version: Option<String>,
        api_key_file: Option<PathBuf>,
    },
    ClaudeCode {
        program: String,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OpenAiApi {
    Chat,
    Responses,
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NotesConfig {
    pub enable: bool,
    pub directory: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MuggeConfig {
    pub enable: bool,
}

/// An "#rrggbb" colour: '#' plus 6 ASCII hex digits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HexColor(pub u8, pub u8, pub u8);

#[derive(Debug, Error)]
#[error("invalid hex color: {0}")]
pub struct ParseHexColorError(pub String);

impl fmt::Display for HexColor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{:02x}{:02x}{:02x}", self.0, self.1, self.2)
    }
}

impl FromStr for HexColor {
    type Err = ParseHexColorError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bytes = s.as_bytes();
        if bytes.len() != 7 || bytes[0] != b'#' || !bytes[1..7].iter().all(u8::is_ascii_hexdigit) {
            return Err(ParseHexColorError(s.to_string()));
        }
        let hex = &s[1..7];
        let invalid = || ParseHexColorError(s.to_string());
        let r = u8::from_str_radix(&hex[0..2], 16).map_err(|_| invalid())?;
        let g = u8::from_str_radix(&hex[2..4], 16).map_err(|_| invalid())?;
        let b = u8::from_str_radix(&hex[4..6], 16).map_err(|_| invalid())?;
        Ok(HexColor(r, g, b))
    }
}

impl Serialize for HexColor {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for HexColor {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// The theme options, 41 of them: base colours, code roles and chat roles (IF-THEME-01).
/// A role left unset follows its base colour until it is set itself.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct ThemeConfig {
    pub background: Option<HexColor>,
    pub background_alt: Option<HexColor>,
    pub line: Option<HexColor>,
    pub gray: Option<HexColor>,
    pub muted: Option<HexColor>,
    pub foreground: Option<HexColor>,
    pub white: Option<HexColor>,
    pub cyan: Option<HexColor>,
    pub blue: Option<HexColor>,
    pub light_blue: Option<HexColor>,
    pub red: Option<HexColor>,
    pub coral: Option<HexColor>,
    pub yellow: Option<HexColor>,
    pub green: Option<HexColor>,
    pub purple: Option<HexColor>,
    pub diff_added_background: Option<HexColor>,
    pub diff_removed_background: Option<HexColor>,
    pub keyword: Option<HexColor>,
    pub string: Option<HexColor>,
    pub comment: Option<HexColor>,
    pub number: Option<HexColor>,
    pub constant: Option<HexColor>,
    pub function: Option<HexColor>,
    #[serde(rename = "type")]
    pub type_: Option<HexColor>,
    pub operator: Option<HexColor>,
    pub escape: Option<HexColor>,
    pub regexp: Option<HexColor>,
    pub tag: Option<HexColor>,
    pub attribute: Option<HexColor>,
    pub annotation: Option<HexColor>,
    pub heading: Option<HexColor>,
    pub strong: Option<HexColor>,
    pub emphasis: Option<HexColor>,
    pub link: Option<HexColor>,
    pub inline_code: Option<HexColor>,
    pub quote: Option<HexColor>,
    pub list_marker: Option<HexColor>,
    pub quoted_string: Option<HexColor>,
    pub path: Option<HexColor>,
    pub prose_number: Option<HexColor>,
    pub command: Option<HexColor>,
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
    #[error("notes.directory must be absolute when notes.enable is true: {0}")]
    InvalidNotesDirectory(PathBuf),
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
        if let Some(notes) = &self.notes
            && notes.enable
            && !notes.directory.is_absolute()
        {
            return Err(ConfigError::InvalidNotesDirectory(notes.directory.clone()));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_config_parses_openai_and_azure_variants() {
        let openai: ProviderConfig = serde_json::from_value(serde_json::json!({
            "kind": "openai",
            "baseUrl": "https://example.org/v1",
            "api": "chat",
            "apiKeyFile": "/run/secrets/openai"
        }))
        .expect("openai provider parses");
        assert_eq!(
            openai,
            ProviderConfig::OpenAi {
                base_url: "https://example.org/v1".to_string(),
                api: OpenAiApi::Chat,
                api_key_file: Some(PathBuf::from("/run/secrets/openai")),
            }
        );

        let azure: ProviderConfig = serde_json::from_value(serde_json::json!({
            "kind": "azure",
            "baseUrl": "https://name.openai.azure.com/openai/v1",
            "api": "responses",
            "apiVersion": null,
            "apiKeyFile": "/run/secrets/azure"
        }))
        .expect("azure provider parses");
        assert_eq!(
            azure,
            ProviderConfig::Azure {
                base_url: "https://name.openai.azure.com/openai/v1".to_string(),
                api: OpenAiApi::Responses,
                api_version: None,
                api_key_file: Some(PathBuf::from("/run/secrets/azure")),
            }
        );
    }

    #[test]
    fn notes_and_mugge_config_parse_as_optional_fields() {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct M3Config {
            notes: Option<NotesConfig>,
            mugge: Option<MuggeConfig>,
        }

        let parsed: M3Config = serde_json::from_value(serde_json::json!({
            "notes": { "enable": true, "directory": "/tmp/notes" },
            "mugge": { "enable": true }
        }))
        .expect("m3 options parse");
        assert_eq!(
            parsed.notes,
            Some(NotesConfig {
                enable: true,
                directory: PathBuf::from("/tmp/notes"),
            })
        );
        assert_eq!(parsed.mugge, Some(MuggeConfig { enable: true }));
    }

    fn base_config() -> Config {
        let mut providers = BTreeMap::new();
        providers.insert(
            "anthropic".to_string(),
            ProviderConfig::Anthropic {
                base_url: "https://api.anthropic.com".to_string(),
                api_key_file: None,
            },
        );

        let mut profiles = BTreeMap::new();
        profiles.insert(
            "default".to_string(),
            Profile {
                default: ModelChoice {
                    model: ModelRef {
                        provider: "anthropic".to_string(),
                        model: "claude-3-7-sonnet-latest".to_string(),
                    },
                    variant: None,
                },
                agents: BTreeMap::new(),
                extra_models: Vec::new(),
            },
        );

        Config {
            schema_version: 1,
            default_agent: "lead".to_string(),
            default_profile: "default".to_string(),
            agents_file: PathBuf::from("/tmp/agents.md"),
            agents_file_jailed: PathBuf::from("/tmp/agents-jailed.md"),
            agents_file_unjailed: PathBuf::from("/tmp/agents-unjailed.md"),
            agents_dirs: Vec::new(),
            skills_dirs: Vec::new(),
            commands_dirs: Vec::new(),
            review_standards_file: None,
            worker: None,
            jail: JailConfig {
                enable: false,
                launcher: PathBuf::from("/bin/true"),
            },
            providers,
            models: BTreeMap::new(),
            profiles,
            approval: ApprovalConfig {
                by_default: ApprovalMode::Ask,
                deny: BTreeMap::new(),
                ask: BTreeMap::new(),
                allow: BTreeMap::new(),
            },
            hooks: BTreeMap::new(),
            mcp: BTreeMap::new(),
            projects: ProjectsConfig {
                discover: Vec::new(),
                settings: BTreeMap::new(),
            },
            notifications: NotificationsConfig {
                approval: true,
                question: true,
                finished: true,
                failed: true,
                min_turn_seconds: 0,
            },
            keys: KeysConfig {
                terminal_leader: "SPC".parse().expect("valid key"),
            },
            limits: LimitsConfig {
                max_parallel_agents: 1,
                tool_output_bytes: 4096,
            },
            notes: None,
            mugge: None,
            theme: None,
        }
    }

    #[test]
    fn validate_allows_relative_notes_directory_when_notes_disabled() {
        let mut config = base_config();
        config.notes = Some(NotesConfig {
            enable: false,
            directory: PathBuf::from("relative-notes"),
        });

        assert!(config.validate().is_ok());
    }

    #[test]
    fn validate_rejects_relative_notes_directory_when_notes_enabled() {
        let mut config = base_config();
        config.notes = Some(NotesConfig {
            enable: true,
            directory: PathBuf::from("relative-notes"),
        });

        let err = config
            .validate()
            .expect_err("relative enabled notes dir rejected");
        assert!(matches!(
            err,
            ConfigError::InvalidNotesDirectory(path) if path == Path::new("relative-notes")
        ));
    }
}
