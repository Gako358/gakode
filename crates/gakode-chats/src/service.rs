use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};
use std::time::Duration;

use async_trait::async_trait;
use gakode_contracts::{
    Attention, AttentionBody, ChatChange, ChatPush, ChatSnapshot, ChatState, ChatStore,
    ChatSummary, Chats, Decision, EngineKind, Engines, LiveEvent, LogBody, LogRecord, Message,
    ModelRegistry, NewChat, Part, Projects, Role, ServiceError, SettingsHandle, SpawnAgent,
    SubagentReport, TaskBoard, ToolCtx, ToolGateway, ToolStatus, TurnOutcome, WorkerRequest,
};
use gakode_core::{AttentionId, ChatId, ProjectId};
use tokio::sync::{broadcast, oneshot, watch};
use tokio_util::sync::CancellationToken;

use crate::chat::{ChatCell, ChatData, Queued, new_cell};
use crate::recovery;

pub struct ChatDeps {
    pub settings: Arc<SettingsHandle>,
    pub store: Arc<dyn ChatStore>,
    pub projects: Arc<dyn Projects>,
    pub gateway: Arc<dyn ToolGateway>,
    pub attention: Arc<dyn Attention>,
    pub engines: Engines,
    pub models: Arc<dyn ModelRegistry>,
}

pub struct ChatService {
    pub(crate) deps: ChatDeps,
    pub(crate) chats: RwLock<HashMap<ChatId, Arc<ChatCell>>>,
    pub(crate) auto_edit: Mutex<HashMap<ChatId, bool>>,
    pub(crate) summaries_tx: watch::Sender<Vec<ChatSummary>>,
    // Keeping one receiver alive is not required by tokio::sync::watch, but costs nothing
    // and removes any doubt about send() on a sender with zero subscribers.
    _summaries_rx: watch::Receiver<Vec<ChatSummary>>,
    pub(crate) self_weak: OnceLock<Weak<ChatService>>,
}

impl ChatService {
    pub fn new(deps: ChatDeps) -> Result<Arc<Self>, ServiceError> {
        let (tx, rx) = watch::channel(Vec::new());
        let svc = Arc::new(ChatService {
            deps,
            chats: RwLock::new(HashMap::new()),
            auto_edit: Mutex::new(HashMap::new()),
            summaries_tx: tx,
            _summaries_rx: rx,
            self_weak: OnceLock::new(),
        });
        let _ = svc.self_weak.set(Arc::downgrade(&svc));
        recovery::load(&svc)?;
        svc.refresh_summaries();
        Ok(svc)
    }

    pub(crate) fn arc(&self) -> Arc<ChatService> {
        self.self_weak
            .get()
            .and_then(|w| w.upgrade())
            .expect("service is alive")
    }

    pub(crate) fn cell(&self, id: &ChatId) -> Option<Arc<ChatCell>> {
        self.chats.read().unwrap().get(id).cloned()
    }

    pub(crate) fn project_info(&self, id: &ProjectId) -> Option<(PathBuf, bool)> {
        self.deps
            .projects
            .watch()
            .borrow()
            .iter()
            .find(|p| &p.id == id)
            .map(|p| (p.root.clone(), p.jailed))
    }

    /// Persists and broadcasts one record. Returns `NotFound` without touching the store when
    /// the chat has already been deleted, so an in-flight turn can never recreate its files.
    pub(crate) fn append(&self, chat: &ChatId, body: LogBody) -> Result<LogRecord, ServiceError> {
        let cell = self.cell(chat).ok_or(ServiceError::NotFound)?;
        // Held across the store write, the cached_seq update and the broadcast: a concurrent
        // subscribe() captures cached_seq and subscribes to the broadcast under the same brief
        // lock, so a record is either already reflected there (seq <= cached_seq, covered by
        // subscribe()'s own store read) or only ever delivered through the broadcast receiver.
        let mut guard = cell.data.lock().unwrap();
        let record = self.deps.store.append(chat, body).map_err(crate::io_err)?;
        guard.cached_seq = record.seq;
        drop(guard);
        let _ = cell.push.send(ChatPush::Record {
            record: record.clone(),
        });
        Ok(record)
    }

    /// Like `append`, but on a store error also marks the chat `Failed` so the error is visible
    /// instead of silently dropped.
    pub(crate) fn append_or_fail(
        &self,
        cell: &Arc<ChatCell>,
        chat: &ChatId,
        body: LogBody,
    ) -> Option<LogRecord> {
        match self.append(chat, body) {
            Ok(r) => Some(r),
            Err(e) => {
                cell.data.lock().unwrap().state = ChatState::Failed {
                    message: e.to_string(),
                };
                None
            }
        }
    }

    /// Runs the store's blocking file read on a blocking-pool thread, so a long log never
    /// stalls the async runtime.
    async fn read_blocking(&self, chat: &ChatId) -> Result<Vec<LogRecord>, ServiceError> {
        let store = self.deps.store.clone();
        let chat = chat.clone();
        tokio::task::spawn_blocking(move || store.read(&chat))
            .await
            .map_err(|e| ServiceError::Failed {
                message: format!("store read task panicked: {e}"),
            })?
            .map_err(crate::io_err)
    }

    fn overlay_attention(&self, summary: &mut ChatSummary) {
        let items = self.deps.attention.watch().borrow().clone();
        if let Some(item) = items.iter().find(|i| i.chat == summary.id) {
            summary.state = match &item.body {
                AttentionBody::Approval { .. } => ChatState::WaitingApproval,
                AttentionBody::Question { .. } => ChatState::WaitingQuestion,
            };
        }
    }

    pub(crate) fn refresh_summaries(&self) {
        let mut list: Vec<ChatSummary> = {
            let chats = self.chats.read().unwrap();
            let auto_edit = self.auto_edit.lock().unwrap();
            chats
                .values()
                .map(|cell| {
                    let data = cell.data.lock().unwrap();
                    let ae = *auto_edit.get(&data.root_chat).unwrap_or(&false);
                    data.summary(ae)
                })
                .collect()
        };
        for summary in &mut list {
            self.overlay_attention(summary);
        }
        // IF-12: waiting for the user, failed, running, idle; newest first in each group.
        // Sorted after overlay_attention, since the overlay can move a summary into group 0.
        list.sort_by(|a, b| {
            state_group(&a.state)
                .cmp(&state_group(&b.state))
                .then(b.updated.cmp(&a.updated))
        });
        let _ = self.summaries_tx.send(list);
    }

    /// Validates a slash command without expanding it: IF-07 keeps the typed text in the log,
    /// so expansion happens lazily (see `chat::prepare_history`) every time history is handed
    /// to an engine, using whatever command definitions are current at that point.
    fn validate_slash(
        &self,
        cell: &Arc<ChatCell>,
        input: &[Part],
    ) -> Result<Option<String>, ServiceError> {
        let Some(Part::Text { text }) = input.first() else {
            return Ok(None);
        };
        let Some((name, _args)) = crate::slash::match_slash(text) else {
            return Ok(None);
        };
        let settings = cell.data.lock().unwrap().settings.clone();
        if settings.assets.commands.contains_key(name) {
            Ok(Some(name.to_string()))
        } else {
            Err(ServiceError::Invalid {
                message: format!("unknown command /{name}"),
            })
        }
    }

    pub(crate) fn enqueue(&self, cell: &Arc<ChatCell>, id: &ChatId, queued: Queued) {
        let should_spawn = {
            let mut data = cell.data.lock().unwrap();
            let follow_up = queued.follow_up;
            if follow_up {
                data.queue.push_front(queued);
            } else {
                data.queue.push_back(queued);
            }
            if !data.running {
                data.running = true;
                true
            } else {
                false
            }
        };
        self.refresh_summaries();
        if should_spawn {
            let svc = self.arc();
            let id = id.clone();
            tokio::spawn(async move { crate::turn::drive(svc, id).await });
        }
    }

    pub(crate) fn apply_compaction(
        &self,
        chat: &ChatId,
        summary: String,
    ) -> Result<(), ServiceError> {
        let cell = self.cell(chat).ok_or(ServiceError::NotFound)?;
        self.append(
            chat,
            LogBody::Compaction {
                summary: summary.clone(),
            },
        )?;
        let mut data = cell.data.lock().unwrap();
        data.history = vec![Message {
            role: Role::User,
            parts: vec![Part::Text { text: summary }],
        }];
        data.prompt = None;
        data.engine_state = None;
        Ok(())
    }
}

#[async_trait]
impl Chats for ChatService {
    fn watch(&self) -> watch::Receiver<Vec<ChatSummary>> {
        self.summaries_tx.subscribe()
    }

    async fn create(&self, new: NewChat) -> Result<ChatId, ServiceError> {
        let settings = self.deps.settings.current();
        let (root, jailed) = self
            .project_info(&new.project)
            .ok_or(ServiceError::NotFound)?;
        let (default_agent, default_profile) = settings.project(&root);
        let agent = new.agent.unwrap_or(default_agent);
        let profile = new.profile.unwrap_or(default_profile);
        settings
            .assets
            .agents
            .get(&agent)
            .ok_or_else(|| ServiceError::Invalid {
                message: format!("unknown agent {agent}"),
            })?;
        let choice = gakode_policy::resolve_model(&settings.config, &profile, &agent, None, None)
            .map_err(|e| ServiceError::Denied {
            message: e.to_string(),
        })?;
        let engine = settings
            .engine_kind(&choice.model)
            .unwrap_or(EngineKind::Native);
        let id = ChatId::new();
        // Empty means "no title given": the real title is derived from the first user message
        // once it is sent (see ChatData::summary for the display fallback, and turn::run_one_turn
        // for the derivation).
        let title = new.title.unwrap_or_default();
        let record = self
            .deps
            .store
            .create(
                &id,
                LogBody::ChatCreated {
                    project: new.project.clone(),
                    root: root.clone(),
                    agent: agent.clone(),
                    profile: profile.clone(),
                    engine,
                    parent: None,
                    title: title.clone(),
                },
            )
            .map_err(crate::io_err)?;
        let data = ChatData::new(
            id.clone(),
            new.project,
            root,
            jailed,
            None,
            id.clone(),
            agent,
            profile,
            engine,
            title,
            record.at,
            record.seq,
            settings.clone(),
            choice.model,
            choice.variant,
        );
        let cell = new_cell(data);
        self.chats.write().unwrap().insert(id.clone(), cell);
        self.auto_edit.lock().unwrap().insert(id.clone(), false);
        self.refresh_summaries();
        Ok(id)
    }

    async fn send(&self, chat: &ChatId, input: Vec<Part>) -> Result<(), ServiceError> {
        let cell = self.cell(chat).ok_or(ServiceError::NotFound)?;
        let command = self.validate_slash(&cell, &input)?;
        self.enqueue(
            &cell,
            chat,
            Queued {
                parts: input,
                follow_up: false,
                command,
                parent_cancel: None,
                done: None,
            },
        );
        Ok(())
    }

    async fn cancel(&self, chat: &ChatId) -> Result<(), ServiceError> {
        let cell = self.cell(chat).ok_or(ServiceError::NotFound)?;
        // Cancel rule: the current turn stops and every message still waiting in the queue at
        // this moment is dropped (it was part of the flow being stopped). Anything the user
        // sends after cancel() returns queues normally and runs once the cancelled turn's
        // bookkeeping finishes.
        let token = {
            let mut data = cell.data.lock().unwrap();
            data.queue.clear();
            data.cancel.clone()
        };
        if let Some(t) = token {
            t.cancel();
        }
        self.refresh_summaries();
        Ok(())
    }

    async fn update(&self, chat: &ChatId, change: ChatChange) -> Result<(), ServiceError> {
        let cell = self.cell(chat).ok_or(ServiceError::NotFound)?;
        match &change {
            ChatChange::Profile { profile } => {
                let (settings, agent, current_engine) = {
                    let data = cell.data.lock().unwrap();
                    (data.settings.clone(), data.agent.clone(), data.engine)
                };
                let choice =
                    gakode_policy::resolve_model(&settings.config, profile, &agent, None, None)
                        .map_err(|e| ServiceError::Denied {
                            message: e.to_string(),
                        })?;
                let new_engine = settings
                    .engine_kind(&choice.model)
                    .unwrap_or(EngineKind::Native);
                if new_engine != current_engine {
                    return Err(ServiceError::EngineChange);
                }
                {
                    let mut data = cell.data.lock().unwrap();
                    data.profile = profile.clone();
                    data.model = choice.model;
                    data.variant = choice.variant;
                    data.prompt = None;
                }
                self.append(chat, LogBody::Changed { change })?;
            }
            ChatChange::Agent { agent } => {
                let (settings, profile, current_engine) = {
                    let data = cell.data.lock().unwrap();
                    (data.settings.clone(), data.profile.clone(), data.engine)
                };
                settings
                    .assets
                    .agents
                    .get(agent)
                    .ok_or_else(|| ServiceError::Invalid {
                        message: format!("unknown agent {agent}"),
                    })?;
                // Changing the agent can change the resolved model (and so the engine): the
                // same EngineChange rule as a profile switch applies.
                let choice =
                    gakode_policy::resolve_model(&settings.config, &profile, agent, None, None)
                        .map_err(|e| ServiceError::Denied {
                            message: e.to_string(),
                        })?;
                let new_engine = settings
                    .engine_kind(&choice.model)
                    .unwrap_or(EngineKind::Native);
                if new_engine != current_engine {
                    return Err(ServiceError::EngineChange);
                }
                {
                    let mut data = cell.data.lock().unwrap();
                    data.agent = agent.clone();
                    data.model = choice.model;
                    data.variant = choice.variant;
                    data.prompt = None;
                }
                self.append(chat, LogBody::Changed { change })?;
            }
            ChatChange::Title { title } => {
                cell.data.lock().unwrap().title = title.clone();
                self.append(chat, LogBody::Changed { change })?;
            }
            ChatChange::AutoEdit { on } => {
                let root_chat = cell.data.lock().unwrap().root_chat.clone();
                self.auto_edit
                    .lock()
                    .unwrap()
                    .insert(root_chat.clone(), *on);
                self.append(&root_chat, LogBody::Changed { change })?;
                self.deps.attention.reevaluate(&root_chat);
            }
        }
        self.refresh_summaries();
        Ok(())
    }

    async fn compact(&self, chat: &ChatId) -> Result<(), ServiceError> {
        let cell = self.cell(chat).ok_or(ServiceError::NotFound)?;
        if cell.data.lock().unwrap().running {
            return Err(ServiceError::Busy);
        }
        self.run_compaction(&cell, chat).await
    }

    async fn request_compaction(&self, chat: &ChatId, summary: String) -> Result<(), ServiceError> {
        let cell = self.cell(chat).ok_or(ServiceError::NotFound)?;
        // Never between a call and its result: if a turn is running, apply once it finishes.
        let deferred = {
            let mut data = cell.data.lock().unwrap();
            if data.running {
                data.pending_compaction = Some(summary.clone());
                true
            } else {
                false
            }
        };
        if deferred {
            return Ok(());
        }
        self.apply_compaction(chat, summary)
    }

    async fn delete(&self, chat: &ChatId) -> Result<(), ServiceError> {
        // Collect this chat and its sub-agent chats before removing any of them: once a chat
        // is gone from `self.chats`, append() refuses to touch the store for it, so a turn
        // still mid-flight cannot recreate its files.
        let targets: Vec<(ChatId, ProjectId, Option<CancellationToken>)> = self
            .chats
            .read()
            .unwrap()
            .values()
            .filter_map(|cell| {
                let data = cell.data.lock().unwrap();
                if &data.id == chat || &data.root_chat == chat {
                    Some((data.id.clone(), data.project.clone(), data.cancel.clone()))
                } else {
                    None
                }
            })
            .collect();

        for (_, _, cancel) in &targets {
            if let Some(t) = cancel {
                t.cancel();
            }
        }
        for (id, _, _) in &targets {
            self.chats.write().unwrap().remove(id);
            self.auto_edit.lock().unwrap().remove(id);
        }
        for (id, project, _) in &targets {
            let _ = self.deps.store.delete(id);
            let _ = self
                .deps
                .projects
                .worker(
                    project,
                    WorkerRequest::EndChat { chat: id.clone() },
                    None,
                    CancellationToken::new(),
                )
                .await;
        }
        self.refresh_summaries();
        Ok(())
    }

    async fn subscribe(
        &self,
        chat: &ChatId,
        limit: usize,
    ) -> Result<(ChatSnapshot, broadcast::Receiver<ChatPush>), ServiceError> {
        let cell = self.cell(chat).ok_or(ServiceError::NotFound)?;
        let root_chat = cell.data.lock().unwrap().root_chat.clone();
        let ae = *self
            .auto_edit
            .lock()
            .unwrap()
            .get(&root_chat)
            .unwrap_or(&false);

        // Captured under one brief lock, released before the (blocking) store read: append()
        // takes the same lock to write, update cached_seq and broadcast, in that order, so a
        // record appended concurrently either lands at seq <= cached_seq (and so is covered by
        // the read below) or is only ever delivered through `rx`, subscribed to here while
        // still holding the lock. Never both, never neither.
        let (mut summary, live_text, live_reasoning, cached_seq, rx) = {
            let data = cell.data.lock().unwrap();
            (
                data.summary(ae),
                data.live_text.clone(),
                data.live_reasoning.clone(),
                data.cached_seq,
                cell.push.subscribe(),
            )
        };

        let records = self.read_blocking(chat).await?;
        let records: Vec<_> = records
            .into_iter()
            .filter(|r| r.seq <= cached_seq)
            .collect();
        let total = records.len();
        let start = total.saturating_sub(limit);
        let slice = records[start..].to_vec();
        let more_before = if start > 0 {
            slice.first().map(|r| r.seq)
        } else {
            None
        };

        self.overlay_attention(&mut summary);
        let snapshot = ChatSnapshot {
            summary,
            records: slice,
            more_before,
            live_text,
            live_reasoning,
        };
        Ok((snapshot, rx))
    }

    async fn history(
        &self,
        chat: &ChatId,
        before: u64,
        limit: usize,
    ) -> Result<Vec<LogRecord>, ServiceError> {
        self.cell(chat).ok_or(ServiceError::NotFound)?;
        let records = self.read_blocking(chat).await?;
        let mut out: Vec<LogRecord> = records.into_iter().filter(|r| r.seq < before).collect();
        if out.len() > limit {
            let start = out.len() - limit;
            out = out.split_off(start);
        }
        Ok(out)
    }

    async fn run_subagent(
        &self,
        parent: &ToolCtx,
        spawn: SpawnAgent,
        cancel: CancellationToken,
    ) -> Result<SubagentReport, ServiceError> {
        let settings = parent.settings.clone();
        settings
            .assets
            .agents
            .get(&spawn.agent)
            .ok_or_else(|| ServiceError::Invalid {
                message: format!("unknown agent {}", spawn.agent),
            })?;
        let choice = gakode_policy::resolve_model(
            &settings.config,
            &parent.profile,
            &spawn.agent,
            spawn.model.as_ref(),
            spawn.variant.as_deref(),
        )
        .map_err(|e| ServiceError::Denied {
            message: e.to_string(),
        })?;
        let engine = settings
            .engine_kind(&choice.model)
            .unwrap_or(EngineKind::Native);

        // Above the limit, fail at once; it never queues, because a waiting verifier could
        // deadlock.
        let limit = settings.config.limits.max_parallel_agents;
        let running = self
            .chats
            .read()
            .unwrap()
            .values()
            .filter(|c| c.data.lock().unwrap().running)
            .count() as u32;
        if running >= limit {
            return Err(ServiceError::Busy);
        }

        let cell = if let Some(existing_id) = spawn.chat_id.clone() {
            let cell = self.cell(&existing_id).ok_or(ServiceError::NotFound)?;
            {
                let mut data = cell.data.lock().unwrap();
                if data.root_chat != parent.root_chat || data.agent != spawn.agent {
                    return Err(ServiceError::Invalid {
                        message: "resumed chat must share root chat and agent".into(),
                    });
                }
                // A resumed sub-agent follows the same model rules as a new one.
                data.model = choice.model.clone();
                data.variant = choice.variant.clone();
            }
            cell
        } else {
            let id = ChatId::new();
            let (root, jailed) = self
                .project_info(&parent.project)
                .ok_or(ServiceError::NotFound)?;
            let title = spawn.activity.clone().unwrap_or_else(|| spawn.task.clone());
            let record = self
                .deps
                .store
                .create(
                    &id,
                    LogBody::ChatCreated {
                        project: parent.project.clone(),
                        root: root.clone(),
                        agent: spawn.agent.clone(),
                        profile: parent.profile.clone(),
                        engine,
                        parent: Some(parent.chat.clone()),
                        title: title.clone(),
                    },
                )
                .map_err(crate::io_err)?;
            let data = ChatData::new(
                id.clone(),
                parent.project.clone(),
                root,
                jailed,
                Some(parent.chat.clone()),
                parent.root_chat.clone(),
                spawn.agent.clone(),
                parent.profile.clone(),
                engine,
                title,
                record.at,
                record.seq,
                settings.clone(),
                choice.model.clone(),
                choice.variant.clone(),
            );
            let cell = new_cell(data);
            self.chats.write().unwrap().insert(id.clone(), cell.clone());
            cell
        };

        let sub_id = cell.data.lock().unwrap().id.clone();
        let (done_tx, done_rx) = oneshot::channel();
        let parts = vec![Part::Text {
            text: spawn.task.clone(),
        }];
        self.enqueue(
            &cell,
            &sub_id,
            Queued {
                parts,
                follow_up: false,
                command: None,
                parent_cancel: Some(cancel),
                done: Some(done_tx),
            },
        );
        self.refresh_summaries();

        let outcome = done_rx.await.unwrap_or(TurnOutcome::Cancelled);

        // A failed sub-agent reports its error text to the parent, not whatever partial
        // assistant text (if any) happened to be committed before it failed.
        let text = match &outcome {
            TurnOutcome::Failed { message } => message.clone(),
            _ => {
                let data = cell.data.lock().unwrap();
                data.history
                    .iter()
                    .rev()
                    .find(|m| matches!(m.role, Role::Assistant))
                    .map(|m| {
                        m.parts
                            .iter()
                            .filter_map(|p| {
                                if let Part::Text { text } = p {
                                    Some(text.clone())
                                } else {
                                    None
                                }
                            })
                            .collect::<Vec<_>>()
                            .join("")
                    })
                    .unwrap_or_default()
            }
        };
        let status = match outcome {
            TurnOutcome::Completed => ToolStatus::Ok,
            TurnOutcome::Cancelled => ToolStatus::Cancelled,
            TurnOutcome::Failed { .. } => ToolStatus::Error,
        };
        Ok(SubagentReport {
            chat: sub_id,
            text,
            status,
        })
    }

    async fn set_tasks(&self, chat: &ChatId, board: TaskBoard) -> Result<(), ServiceError> {
        let cell = self.cell(chat).ok_or(ServiceError::NotFound)?;
        cell.data.lock().unwrap().tasks = board.clone();
        self.append(chat, LogBody::Tasks { board })?;
        self.refresh_summaries();
        Ok(())
    }

    async fn tasks(&self, chat: &ChatId) -> Result<TaskBoard, ServiceError> {
        let cell = self.cell(chat).ok_or(ServiceError::NotFound)?;
        Ok(cell.data.lock().unwrap().tasks.clone())
    }

    fn auto_edit(&self, root_chat: &ChatId) -> bool {
        *self
            .auto_edit
            .lock()
            .unwrap()
            .get(root_chat)
            .unwrap_or(&false)
    }

    fn notice(&self, chat: &ChatId, text: String) {
        let _ = self.append(chat, LogBody::Notice { text });
        self.refresh_summaries();
    }

    fn attention_resolved(
        &self,
        chat: &ChatId,
        id: AttentionId,
        tool: Option<String>,
        decision: Decision,
    ) {
        let _ = self.append(chat, LogBody::AttentionResolved { id, tool, decision });
        self.refresh_summaries();
    }

    fn publish(&self, chat: &ChatId, event: LiveEvent) {
        let Some(cell) = self.cell(chat) else { return };
        let mut touched = false;
        if let LiveEvent::ToolRunning {
            ref call,
            ref name,
            ref detail,
        } = event
        {
            let mut data = cell.data.lock().unwrap();
            // Parallel calls: step/state track the latest still running; the same call_id
            // seen twice replaces its entry rather than duplicating it.
            data.running_calls.retain(|(id, _, _)| id != call);
            data.running_calls
                .push((call.clone(), detail.clone(), is_spawn_agent(name)));
            let last = data
                .running_calls
                .last()
                .map(|(_, detail, spawn)| (detail.clone(), *spawn));
            if let Some((detail, spawn)) = last {
                data.step = Some(detail);
                data.state = if spawn {
                    ChatState::WaitingAgents
                } else {
                    ChatState::Tool
                };
            }
            touched = true;
        }
        let _ = cell.push.send(ChatPush::Live { event });
        if touched {
            self.refresh_summaries();
        }
    }

    async fn shutdown(&self) {
        let ids: Vec<ChatId> = self.chats.read().unwrap().keys().cloned().collect();
        for id in &ids {
            if let Some(cell) = self.cell(id) {
                let token = cell.data.lock().unwrap().cancel.clone();
                if let Some(t) = token {
                    t.cancel();
                }
            }
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let still_running = ids.iter().any(|id| {
                self.cell(id)
                    .is_some_and(|cell| cell.data.lock().unwrap().running)
            });
            if !still_running || tokio::time::Instant::now() >= deadline {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

fn is_spawn_agent(name: &str) -> bool {
    name.rsplit("__").next() == Some("spawn_agent")
}

fn state_group(state: &ChatState) -> u8 {
    match state {
        ChatState::WaitingApproval | ChatState::WaitingQuestion => 0,
        ChatState::Failed { .. } => 1,
        ChatState::Starting
        | ChatState::Thinking
        | ChatState::Responding
        | ChatState::Tool
        | ChatState::WaitingAgents
        | ChatState::RateLimited { .. }
        | ChatState::Compacting => 2,
        ChatState::Idle | ChatState::Interrupted => 3,
    }
}
