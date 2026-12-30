use std::sync::Arc;

use gakode_contracts::{
    ChatChange, ChatState, FinishKind, LogBody, LogRecord, Message, Part, Role, ServiceError,
    ToolCall, ToolResult, ToolSpec, ToolStatus,
};
use gakode_core::{ChatId, TurnId};

use crate::chat::{ChatCell, ChatData, PromptCache, new_cell};
use crate::service::ChatService;

pub(crate) fn load(svc: &Arc<ChatService>) -> Result<(), ServiceError> {
    let ids = svc.deps.store.list().map_err(crate::io_err)?;
    // One damaged chat log must not stop the daemon from starting: the others still load, and
    // the damaged one is only reported.
    let mut cells: Vec<Arc<ChatCell>> = Vec::new();
    for id in ids {
        let records = match svc.deps.store.read(&id) {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(chat = %id, error = %e, "skipping a chat log that failed to read");
                continue;
            }
        };
        match rebuild(svc, &id, records) {
            Ok(Some(cell)) => cells.push(cell),
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(chat = %id, error = %e, "skipping a chat log that failed to rebuild");
            }
        }
    }

    // A sub-agent chat whose log names a parent that did not load (or never existed) is
    // self-rooted instead of left pointing at a chat that is not there.
    let loaded: std::collections::HashSet<ChatId> = cells
        .iter()
        .map(|c| c.data.lock().unwrap().id.clone())
        .collect();
    for cell in &cells {
        let mut data = cell.data.lock().unwrap();
        if data.parent.is_some() && !loaded.contains(&data.root_chat) {
            data.parent = None;
            data.root_chat = data.id.clone();
        }
    }

    let mut chats = svc.chats.write().unwrap();
    for cell in cells {
        let id = cell.data.lock().unwrap().id.clone();
        chats.insert(id, cell);
    }
    Ok(())
}

fn rebuild(
    svc: &Arc<ChatService>,
    id: &ChatId,
    records: Vec<LogRecord>,
) -> Result<Option<Arc<ChatCell>>, ServiceError> {
    let mut data: Option<ChatData> = None;
    let mut open_turn: Option<TurnId> = None;
    let mut pending_calls: Vec<ToolCall> = Vec::new();

    for r in &records {
        match &r.body {
            LogBody::ChatCreated {
                project,
                root,
                agent,
                profile,
                engine,
                parent,
                title,
            } => {
                let settings = svc.deps.settings.current();
                let jailed = svc.project_info(project).map(|(_, j)| j).unwrap_or(false);
                data = Some(ChatData::new(
                    id.clone(),
                    project.clone(),
                    root.clone(),
                    jailed,
                    parent.clone(),
                    parent.clone().unwrap_or_else(|| id.clone()),
                    agent.clone(),
                    profile.clone(),
                    *engine,
                    title.clone(),
                    r.at,
                    r.seq,
                    settings,
                    crate::chat::empty_model_ref(),
                    None,
                ));
            }
            LogBody::Changed { change } => {
                if let Some(d) = &mut data {
                    match change {
                        ChatChange::Title { title } => d.title = title.clone(),
                        ChatChange::Agent { agent } => {
                            d.agent = agent.clone();
                            d.prompt = None;
                            apply_default_model_or_empty(d);
                        }
                        ChatChange::Profile { profile } => {
                            d.profile = profile.clone();
                            d.prompt = None;
                            apply_default_model_or_empty(d);
                        }
                        ChatChange::AutoEdit { on } => {
                            svc.auto_edit
                                .lock()
                                .unwrap()
                                .insert(d.root_chat.clone(), *on);
                        }
                    }
                }
            }
            LogBody::Prompt {
                system_blob,
                tools_blob,
            } => {
                if let Some(d) = &mut data {
                    d.prompt = load_prompt(svc, id, system_blob, tools_blob);
                }
            }
            LogBody::TurnStarted {
                turn,
                model,
                variant,
                ..
            } => {
                open_turn = Some(turn.clone());
                pending_calls.clear();
                if let Some(d) = &mut data {
                    apply_turn_model_or_default_or_empty(d, model, variant.as_deref());
                }
            }
            LogBody::Message { message, .. } => {
                if let Some(d) = &mut data {
                    for p in &message.parts {
                        match p {
                            Part::ToolCall { call } => pending_calls.push(call.clone()),
                            Part::ToolOutput { call_id, .. } => {
                                pending_calls.retain(|c| &c.id != call_id)
                            }
                            _ => {}
                        }
                    }
                    d.history.push(message.clone());
                }
            }
            LogBody::AttentionResolved { .. } => {}
            LogBody::Usage {
                usage,
                cost_usd,
                context_tokens,
                ..
            } => {
                if let Some(d) = &mut data {
                    d.usage.input += usage.input;
                    d.usage.output += usage.output;
                    d.usage.cache_read += usage.cache_read;
                    d.usage.cache_write += usage.cache_write;
                    if let Some(c) = cost_usd {
                        d.cost_usd = Some(d.cost_usd.unwrap_or(0.0) + *c);
                    }
                    let cap = d
                        .settings
                        .config
                        .models
                        .get(&d.model.to_string())
                        .and_then(|m| m.context_tokens);
                    if let (Some(tokens), Some(cap)) = (context_tokens, cap)
                        && cap > 0
                    {
                        let pct = ((*tokens as f64 / cap as f64) * 100.0)
                            .round()
                            .clamp(0.0, 100.0) as u8;
                        d.context_percent = Some(pct);
                    }
                }
            }
            LogBody::Tasks { board } => {
                if let Some(d) = &mut data {
                    d.tasks = board.clone();
                }
            }
            LogBody::EngineState { state } => {
                if let Some(d) = &mut data {
                    d.engine_state = Some(state.clone());
                }
            }
            LogBody::Compaction { summary } => {
                if let Some(d) = &mut data {
                    d.history = vec![Message {
                        role: Role::User,
                        parts: vec![Part::Text {
                            text: summary.clone(),
                        }],
                    }];
                    d.prompt = None;
                    d.engine_state = None;
                }
            }
            LogBody::Notice { .. } => {}
            LogBody::TurnFinished { outcome, error, .. } => {
                open_turn = None;
                pending_calls.clear();
                // Failed/Interrupted are kept until the next message starts a new turn; a
                // later record in the log (a new TurnStarted/TurnFinished) naturally overrides
                // this as the replay continues.
                if let Some(d) = &mut data {
                    d.state = match outcome {
                        FinishKind::Failed => ChatState::Failed {
                            message: error.clone().unwrap_or_default(),
                        },
                        FinishKind::Interrupted => ChatState::Interrupted,
                        FinishKind::Completed | FinishKind::Cancelled => ChatState::Idle,
                    };
                }
            }
        }
        if let Some(d) = &mut data {
            d.updated = r.at;
            d.cached_seq = r.seq;
        }
    }

    let Some(mut data) = data else {
        return Ok(None);
    };

    if data.model.provider.is_empty() && data.model.model.is_empty() {
        apply_default_model_or_empty(&mut data);
    }

    if let Some(turn) = open_turn.take() {
        for call in pending_calls.drain(..) {
            let out = Message {
                role: Role::User,
                parts: vec![Part::ToolOutput {
                    call_id: call.id.clone(),
                    provider_id: call.provider_id.clone(),
                    result: ToolResult {
                        status: ToolStatus::Interrupted,
                        content: Vec::new(),
                        display: None,
                    },
                }],
            };
            data.history.push(out.clone());
            if let Ok(record) = svc.deps.store.append(
                id,
                LogBody::Message {
                    turn: turn.clone(),
                    message: out,
                },
            ) {
                data.cached_seq = record.seq;
            }
        }
        if let Ok(record) = svc.deps.store.append(
            id,
            LogBody::TurnFinished {
                turn,
                outcome: FinishKind::Interrupted,
                error: None,
            },
        ) {
            data.cached_seq = record.seq;
        }
        data.state = ChatState::Interrupted;
    }

    svc.auto_edit
        .lock()
        .unwrap()
        .entry(data.root_chat.clone())
        .or_insert(false);

    Ok(Some(new_cell(data)))
}

fn apply_default_model_or_empty(data: &mut ChatData) {
    match gakode_policy::resolve_model(
        &data.settings.config,
        &data.profile,
        &data.agent,
        None,
        None,
    ) {
        Ok(choice) => {
            data.model = choice.model;
            data.variant = choice.variant;
        }
        Err(_) => {
            data.model = crate::chat::empty_model_ref();
            data.variant = None;
        }
    }
}

fn apply_turn_model_or_default_or_empty(
    data: &mut ChatData,
    model: &gakode_core::config::ModelRef,
    variant: Option<&str>,
) {
    match gakode_policy::resolve_model(
        &data.settings.config,
        &data.profile,
        &data.agent,
        Some(model),
        variant,
    ) {
        Ok(choice) => {
            data.model = choice.model;
            data.variant = choice.variant;
        }
        Err(_) => apply_default_model_or_empty(data),
    }
}

fn load_prompt(
    svc: &Arc<ChatService>,
    id: &ChatId,
    system_blob: &str,
    tools_blob: &str,
) -> Option<PromptCache> {
    let system = svc.deps.store.get_blob(id, system_blob).ok()?;
    let tools_json = svc.deps.store.get_blob(id, tools_blob).ok()?;
    let system = String::from_utf8(system).ok()?;
    let tools: Vec<ToolSpec> = serde_json::from_slice(&tools_json).ok()?;
    Some(PromptCache {
        system: Arc::from(system.as_str()),
        tools: Arc::from(tools),
    })
}
