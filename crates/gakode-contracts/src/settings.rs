use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use gakode_core::config::{Config, ModelRef, ProviderConfig};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::EngineKind;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentMode {
    Primary,
    Subagent,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AgentDef {
    pub name: String,
    pub mode: AgentMode,
    pub description: String,
    pub disabled_tools: Vec<String>,
    pub spawnable_by: Vec<String>,
    pub prompt: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SkillDef {
    pub name: String,
    pub description: String,
    pub body: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CommandDef {
    pub name: String,
    pub description: String,
    pub body: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Assets {
    pub agents: BTreeMap<String, AgentDef>,
    pub skills: BTreeMap<String, SkillDef>,
    pub commands: BTreeMap<String, CommandDef>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub config: Config,
    pub assets: Assets,
}

impl Settings {
    pub fn catalog(&self) -> Catalog {
        let mut agents: Vec<AgentInfo> = self
            .assets
            .agents
            .values()
            .map(|a| AgentInfo {
                name: a.name.clone(),
                mode: a.mode,
                description: a.description.clone(),
            })
            .collect();
        agents.sort_by(|a, b| a.name.cmp(&b.name));
        let mut commands: Vec<CommandInfo> = self
            .assets
            .commands
            .values()
            .map(|c| CommandInfo {
                name: c.name.clone(),
                description: c.description.clone(),
            })
            .collect();
        commands.sort_by(|a, b| a.name.cmp(&b.name));
        let profiles = self.config.profiles.keys().cloned().collect();
        Catalog {
            agents,
            commands,
            profiles,
            default_agent: self.config.default_agent.clone(),
            default_profile: self.config.default_profile.clone(),
        }
    }

    pub fn engine_kind(&self, m: &ModelRef) -> Option<EngineKind> {
        self.config.providers.get(&m.provider).map(|provider| {
            if matches!(provider, ProviderConfig::ClaudeCode { .. }) {
                EngineKind::ClaudeCode
            } else {
                EngineKind::Native
            }
        })
    }

    pub fn project(&self, root: &Path) -> (String, String) {
        let over = self.config.projects.settings.get(root);
        let agent = over
            .and_then(|o| o.agent.clone())
            .unwrap_or_else(|| self.config.default_agent.clone());
        let profile = over
            .and_then(|o| o.profile.clone())
            .unwrap_or_else(|| self.config.default_profile.clone());
        (agent, profile)
    }
}

pub type LoadSettings = Box<dyn Fn() -> Result<Settings, String> + Send + Sync>;

pub struct SettingsHandle {
    load: LoadSettings,
    tx: watch::Sender<Arc<Settings>>,
}

impl SettingsHandle {
    pub fn new(load: LoadSettings) -> Result<Arc<Self>, String> {
        let initial = load()?;
        let (tx, _rx) = watch::channel(Arc::new(initial));
        Ok(Arc::new(Self { load, tx }))
    }

    pub fn current(&self) -> Arc<Settings> {
        self.tx.borrow().clone()
    }

    pub fn reload(&self) -> Result<(), String> {
        let settings = (self.load)()?;
        self.tx.send_replace(Arc::new(settings));
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentInfo {
    pub name: String,
    pub mode: AgentMode,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CommandInfo {
    pub name: String,
    pub description: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Catalog {
    pub agents: Vec<AgentInfo>,
    pub commands: Vec<CommandInfo>,
    pub profiles: Vec<String>,
    pub default_agent: String,
    pub default_profile: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CheckStatus {
    Ok,
    Warn,
    Fail,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Check {
    pub name: String,
    pub status: CheckStatus,
    pub detail: String,
}
