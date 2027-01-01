use std::sync::Arc;

use gakode_contracts::{ChatKind, LogBody, ServiceError, ToolSpec};
use gakode_core::ChatId;
use gakode_policy::{PromptInput, system_prompt};

use crate::chat::{ChatCell, PromptCache, PromptSlot};
use crate::service::ChatService;

impl ChatService {
    pub(crate) async fn ensure_prompt(&self, cell: &Arc<ChatCell>) -> Result<(), ServiceError> {
        let stored = {
            let data = cell.data.lock().unwrap();
            match &data.prompt {
                PromptSlot::Ready(_) => return Ok(()),
                PromptSlot::Stored {
                    system_blob,
                    tools_blob,
                } => Some((data.id.clone(), system_blob.clone(), tools_blob.clone())),
                PromptSlot::Missing => None,
            }
        };
        if let Some((chat_id, system_blob, tools_blob)) = stored
            && let Some(cache) = self.load_stored_prompt(&chat_id, &system_blob, &tools_blob)
        {
            cell.data.lock().unwrap().prompt = PromptSlot::Ready(cache);
            return Ok(());
        }

        let (settings, agent_name, root, jailed, profile, date, chat_id, project, kind) = {
            let data = cell.data.lock().unwrap();
            (
                data.settings.clone(),
                data.agent.clone(),
                data.root.clone(),
                data.jailed,
                data.profile.clone(),
                data.date.clone(),
                data.id.clone(),
                data.project.clone(),
                if data.id == data.root_chat {
                    ChatKind::Primary
                } else {
                    ChatKind::Sub
                },
            )
        };

        let agent_def =
            settings
                .assets
                .agents
                .get(&agent_name)
                .ok_or_else(|| ServiceError::Invalid {
                    message: format!("unknown agent {agent_name}"),
                })?;

        let project_files = self
            .deps
            .projects
            .ready(&project)
            .await
            .map_err(|e| ServiceError::Failed {
                message: format!("project not ready: {e:?}"),
            })?
            .agents_md;

        let input = PromptInput {
            settings: &settings,
            agent: agent_def,
            jailed,
            root: &root,
            profile: &profile,
            date: &date,
            project_files: &project_files,
        };
        let system = system_prompt(&input).map_err(|e| ServiceError::Failed {
            message: e.to_string(),
        })?;
        let tools = self
            .deps
            .gateway
            .tools(&project, &settings, agent_def, kind)
            .await?;

        let system_blob = self
            .deps
            .store
            .put_blob(&chat_id, system.as_bytes())
            .map_err(crate::io_err)?;
        let tools_json = serde_json::to_vec(&*tools).map_err(|e| ServiceError::Failed {
            message: e.to_string(),
        })?;
        let tools_blob = self
            .deps
            .store
            .put_blob(&chat_id, &tools_json)
            .map_err(crate::io_err)?;

        self.append(
            &chat_id,
            LogBody::Prompt {
                system_blob,
                tools_blob,
            },
        )?;

        let mut data = cell.data.lock().unwrap();
        data.prompt = PromptSlot::Ready(PromptCache {
            system: Arc::from(system.as_str()),
            tools,
        });
        Ok(())
    }

    /// Reads back a prompt the log already named (via its last `Prompt` record), without
    /// rebuilding it. `None` on any failure so the caller falls back to rebuilding as today.
    fn load_stored_prompt(
        &self,
        chat_id: &ChatId,
        system_blob: &str,
        tools_blob: &str,
    ) -> Option<PromptCache> {
        let system = self.deps.store.get_blob(chat_id, system_blob).ok()?;
        let tools_json = self.deps.store.get_blob(chat_id, tools_blob).ok()?;
        let system = String::from_utf8(system).ok()?;
        let tools: Vec<ToolSpec> = serde_json::from_slice(&tools_json).ok()?;
        Some(PromptCache {
            system: Arc::from(system.as_str()),
            tools: Arc::from(tools),
        })
    }
}
