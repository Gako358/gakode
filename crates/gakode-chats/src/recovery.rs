use std::sync::Arc;

use gakode_contracts::{
    ChatChange, ChatState, FinishKind, LogBody, LogRecord, Message, Part, Role, ServiceError,
    ToolCall, ToolResult, ToolStatus,
};
use gakode_core::{ChatId, TurnId};

use crate::chat::{ChatCell, ChatData, History, PromptSlot, new_cell};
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
    let mut turn_start: Option<u64> = None;
    let mut last_real_activity: u64 = 0;

    for r in &records {
        let synthetic_interrupted_message = matches!(&r.body, LogBody::Message { message, .. }
        if !message.parts.is_empty()
            && message.parts.iter().all(|p| matches!(
                p,
                Part::ToolOutput { result, .. } if result.status == ToolStatus::Interrupted
            )));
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
                let mut d = ChatData::new(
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
                );
                // AC5: a recovered chat holds neither history nor prompt until first needed.
                d.history = History::OnDisk;
                data = Some(d);
            }
            LogBody::Changed { change } => {
                if let Some(d) = &mut data {
                    match change {
                        ChatChange::Title { title } => d.title = title.clone(),
                        ChatChange::Agent { agent } => {
                            d.agent = agent.clone();
                            d.prompt = PromptSlot::Missing;
                            apply_default_model_or_empty(d);
                        }
                        ChatChange::Profile { profile } => {
                            d.profile = profile.clone();
                            d.prompt = PromptSlot::Missing;
                            apply_default_model_or_empty(d);
                        }
                        ChatChange::AutoEdit { on } => {
                            svc.auto_edit
                                .lock()
                                .unwrap()
                                .insert(d.root_chat.clone(), *on);
                        }
                        ChatChange::AllowAll { on } => svc.set_allow_all(&d.root_chat, *on),
                    }
                }
            }
            LogBody::Prompt {
                system_blob,
                tools_blob,
            } => {
                if let Some(d) = &mut data {
                    d.prompt = PromptSlot::Stored {
                        system_blob: system_blob.clone(),
                        tools_blob: tools_blob.clone(),
                    };
                }
            }
            LogBody::TurnStarted {
                turn,
                model,
                variant,
                ..
            } => {
                open_turn = Some(turn.clone());
                turn_start = Some(r.at);
                pending_calls.clear();
                if let Some(d) = &mut data {
                    apply_turn_model_or_default_or_empty(d, model, variant.as_deref());
                    d.last_worked_ms = None;
                }
            }
            LogBody::Message { message, .. } => {
                if data.is_some() {
                    for p in &message.parts {
                        match p {
                            Part::ToolCall { call } => pending_calls.push(call.clone()),
                            Part::ToolOutput { call_id, .. } => {
                                pending_calls.retain(|c| &c.id != call_id)
                            }
                            _ => {}
                        }
                    }
                    // AC5: history stays `OnDisk`; `ensure_history` replays the log lazily.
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
                    if let Some(tokens) = context_tokens {
                        d.context_tokens = Some(*tokens);
                        d.context_limit = cap.map(|cap| cap as u64);
                        if let Some(cap) = cap
                            && cap > 0
                        {
                            let pct = ((*tokens as f64 / cap as f64) * 100.0)
                                .round()
                                .clamp(0.0, 100.0) as u8;
                            d.context_percent = Some(pct);
                        }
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
            LogBody::Compaction { .. } => {
                if let Some(d) = &mut data {
                    // AC5: history stays `OnDisk`; `replay_history` reproduces this reset.
                    d.prompt = PromptSlot::Missing;
                    d.engine_state = None;
                }
            }
            LogBody::Notice { .. } => {}
            LogBody::TurnFinished { outcome, error, .. } => {
                open_turn = None;
                pending_calls.clear();
                if let Some(start) = turn_start.take() {
                    let end = if matches!(outcome, FinishKind::Interrupted) {
                        last_real_activity
                    } else {
                        r.at
                    };
                    if let Some(d) = &mut data {
                        let worked = end.saturating_sub(start);
                        d.worked_ms += worked;
                        d.last_worked_ms = Some(worked);
                    }
                }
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
        if !synthetic_interrupted_message {
            last_real_activity = r.at;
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
        if let Some(start) = turn_start.take() {
            let worked = last_real_activity.saturating_sub(start);
            data.worked_ms += worked;
            data.last_worked_ms = Some(worked);
        }
        let mut append_failed = false;
        let mut synthesized: Vec<Message> = Vec::new();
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
            match svc.deps.store.append(
                id,
                LogBody::Message {
                    turn: turn.clone(),
                    message: out.clone(),
                },
            ) {
                Ok(record) => data.cached_seq = record.seq,
                Err(_) => append_failed = true,
            }
            synthesized.push(out);
        }
        match svc.deps.store.append(
            id,
            LogBody::TurnFinished {
                turn,
                outcome: FinishKind::Interrupted,
                error: None,
            },
        ) {
            Ok(record) => data.cached_seq = record.seq,
            Err(_) => append_failed = true,
        }
        data.state = ChatState::Interrupted;
        // Exception: when the synthesized outputs (or the TurnFinished they belong to) could
        // not be appended, the log alone no longer matches reality; keep this chat `Loaded`
        // instead of `OnDisk` so it is never mistaken for a chat whose log already has them.
        if append_failed {
            let mut full = replay_history(records);
            full.extend(synthesized);
            data.history = History::Loaded(full);
        }
    }

    svc.auto_edit
        .lock()
        .unwrap()
        .entry(data.root_chat.clone())
        .or_insert(false);

    Ok(Some(new_cell(data)))
}

/// Replays a chat's log into its message history: `ChatCreated` clears it, `Message` adds to
/// it, `Compaction` resets it to one user message, and everything else is ignored.
pub(crate) fn replay_history(records: Vec<LogRecord>) -> Vec<Message> {
    let mut history: Vec<Message> = Vec::new();
    for r in records {
        match r.body {
            LogBody::ChatCreated { .. } => history.clear(),
            LogBody::Message { message, .. } => history.push(message),
            LogBody::Compaction { summary } => {
                history = vec![Message {
                    role: Role::User,
                    parts: vec![Part::Text { text: summary }],
                }];
            }
            _ => {}
        }
    }
    history
}

impl ChatService {
    /// Loads a chat's history from the log when it is still `OnDisk` (AC5: nothing is loaded
    /// until it is first needed). The blocking read and replay run on `read_blocking`, and the
    /// result is only installed while the slot is still `OnDisk`, so a load that raced with a
    /// compaction or an already-loaded chat can never clobber newer data.
    pub(crate) async fn ensure_history(&self, cell: &Arc<ChatCell>) -> Result<(), ServiceError> {
        let (chat_id, cached_seq) = {
            let data = cell.data.lock().unwrap();
            match data.history {
                History::Loaded(_) => return Ok(()),
                History::OnDisk => (data.id.clone(), data.cached_seq),
            }
        };
        let history = self
            .read_blocking(&chat_id, move |records| {
                // A missing or truncated log file can read back as an empty (or short) list;
                // without this check that would look exactly like a genuinely empty chat.
                let last_seq = records.last().map(|r| r.seq).unwrap_or(0);
                if last_seq < cached_seq {
                    return Err(ServiceError::Failed {
                        message: "chat log is missing records already recorded".into(),
                    });
                }
                Ok(replay_history(records))
            })
            .await?;
        let mut data = cell.data.lock().unwrap();
        if matches!(data.history, History::OnDisk) {
            data.history = History::Loaded(history);
        }
        Ok(())
    }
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
