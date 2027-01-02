use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};
use std::time::Duration;

use async_trait::async_trait;
use gakode_contracts::{
    Attention, AttentionBody, ChatChange, ChatPush, ChatSnapshot, ChatState, ChatStore,
    ChatSummary, Chats, ClientResponse, ClientResult, Decision, EngineKind, Engines, LiveEvent,
    LogBody, LogRecord, Message, ModelRegistry, NewChat, Part, Projects, Push, Role, ServerFrame,
    ServiceError, SettingsHandle, SpawnAgent, SubagentReport, TaskBoard, ToolCtx, ToolGateway,
    ToolStatus, TurnOutcome, WorkerRequest, WorkerResponse,
};
use gakode_core::{AttentionId, ChatId, MAX_FRAME, ProjectId};
use serde::Serialize;
use tokio::sync::{broadcast, oneshot, watch};
use tokio_util::sync::CancellationToken;

use crate::chat::{ChatCell, ChatData, History, PromptSlot, Queued, TurnDone, new_cell};
use crate::recovery;

/// The longest contiguous newest suffix of a watch/history page must fit this many bytes as
/// a serialized JSON array - brackets, separating commas and all - before the full response
/// (that array plus everything else actually sent) is checked against `MAX_FRAME`.
const RECORDS_BUDGET: usize = 8 * 1024 * 1024;
/// Bytes reserved for the response outside the records array itself (snapshot metadata plus
/// the protocol envelope), so a page is only ever allowed to use `MAX_FRAME - ENVELOPE_RESERVE`.
const ENVELOPE_RESERVE: usize = 64 * 1024;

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
    /// Root chats whose tool calls run without asking.
    pub(crate) allow_all: Mutex<HashSet<ChatId>>,
    pub(crate) running_subagents: Mutex<HashSet<ChatId>>,
    pub(crate) summaries_tx: watch::Sender<Vec<ChatSummary>>,
    // Keeping one receiver alive is not required by tokio::sync::watch, but costs nothing
    // and removes any doubt about send() on a sender with zero subscribers.
    _summaries_rx: watch::Receiver<Vec<ChatSummary>>,
    pub(crate) self_weak: OnceLock<Weak<ChatService>>,
}

pub(crate) struct SubagentSlot {
    service: Arc<ChatService>,
    id: ChatId,
}

impl Drop for SubagentSlot {
    fn drop(&mut self) {
        self.service
            .running_subagents
            .lock()
            .unwrap()
            .remove(&self.id);
    }
}

struct CompactGuard<'a> {
    service: &'a ChatService,
    cell: Arc<ChatCell>,
}

impl Drop for CompactGuard<'_> {
    fn drop(&mut self) {
        let next = {
            let mut data = self.cell.data.lock().unwrap();
            data.cancel = None;
            data.running = !data.queue.is_empty();
            if !matches!(data.state, ChatState::Failed { .. }) {
                data.state = ChatState::Idle;
            }
            data.running.then(|| data.id.clone())
        };
        if let Some(id) = next {
            tokio::spawn(crate::turn::drive(self.service.arc(), id, None));
        }
        self.service.refresh_summaries();
    }
}

impl ChatService {
    pub fn new(deps: ChatDeps) -> Result<Arc<Self>, ServiceError> {
        let (tx, rx) = watch::channel(Vec::new());
        let svc = Arc::new(ChatService {
            deps,
            chats: RwLock::new(HashMap::new()),
            auto_edit: Mutex::new(HashMap::new()),
            allow_all: Mutex::new(HashSet::new()),
            running_subagents: Mutex::new(HashSet::new()),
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
        let _ = cell.push.send(ChatPush::Record {
            record: record.clone(),
        });
        drop(guard);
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

    /// Runs the store's blocking file read, and `page` on what it returned, on a blocking-pool
    /// thread, so neither a long log nor measuring large records ever stalls the async runtime.
    pub(crate) async fn read_blocking<T: Send + 'static>(
        &self,
        chat: &ChatId,
        page: impl FnOnce(Vec<LogRecord>) -> Result<T, ServiceError> + Send + 'static,
    ) -> Result<T, ServiceError> {
        let store = self.deps.store.clone();
        let chat = chat.clone();
        tokio::task::spawn_blocking(move || page(store.read(&chat).map_err(crate::io_err)?))
            .await
            .map_err(|e| ServiceError::Failed {
                message: format!("store read task panicked: {e}"),
            })?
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

    pub(crate) fn set_allow_all(&self, root_chat: &ChatId, on: bool) {
        let mut allow_all = self.allow_all.lock().unwrap();
        if on {
            allow_all.insert(root_chat.clone());
        } else {
            allow_all.remove(root_chat);
        }
    }

    pub(crate) fn refresh_summaries(&self) {
        let mut list: Vec<ChatSummary> = {
            let chats = self.chats.read().unwrap();
            let auto_edit = self.auto_edit.lock().unwrap();
            let allow_all = self.allow_all.lock().unwrap();
            chats
                .values()
                .map(|cell| {
                    let data = cell.data.lock().unwrap();
                    let ae = *auto_edit.get(&data.root_chat).unwrap_or(&false);
                    data.summary(ae, allow_all.contains(&data.root_chat))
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
            let should_spawn = if !data.running {
                data.running = true;
                true
            } else {
                false
            };
            // The prompt that starts an idle chat is not announced: it never sits waiting.
            if !should_spawn {
                crate::chat::send_queue_if_changed(cell, &mut data);
            }
            should_spawn
        };
        self.refresh_summaries();
        if should_spawn {
            tokio::spawn(crate::turn::drive(self.arc(), id.clone(), None));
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
        data.history = History::Loaded(vec![Message {
            role: Role::User,
            parts: vec![Part::Text { text: summary }],
        }]);
        data.prompt = PromptSlot::Missing;
        data.engine_state = None;
        Ok(())
    }

    fn reserve_subagent_slot(&self, id: &ChatId, limit: u32) -> Result<SubagentSlot, ServiceError> {
        let mut running = self.running_subagents.lock().unwrap();
        if running.len() >= limit as usize || !running.insert(id.clone()) {
            return Err(ServiceError::Busy);
        }
        Ok(SubagentSlot {
            service: self.arc(),
            id: id.clone(),
        })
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
                id: crate::chat::next_queue_id(),
                parts: input,
                follow_up: false,
                command,
                parent_cancel: None,
                done: None,
                run: None,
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
        {
            let mut data = cell.data.lock().unwrap();
            data.queue.clear();
            if let Some(token) = &data.cancel {
                token.cancel();
            }
            crate::chat::send_queue_if_changed(&cell, &mut data);
        }
        self.refresh_summaries();
        Ok(())
    }

    async fn stop(&self, chat: &ChatId) -> Result<(), ServiceError> {
        let cell = self.cell(chat).ok_or(ServiceError::NotFound)?;
        // Stop rule: only the current turn ends. A pending follow-up (the engine's own
        // continuation) and a reserved sub-agent slot (its `done` sender dropped here reports
        // back as cancelled) are dropped, but every visible waiting prompt is kept and the
        // next one starts once this turn's bookkeeping finishes.
        {
            let mut data = cell.data.lock().unwrap();
            data.queue.retain(|q| !q.follow_up && q.done.is_none());
            if let Some(token) = &data.cancel {
                token.cancel();
            }
            crate::chat::send_queue_if_changed(&cell, &mut data);
        }
        self.refresh_summaries();
        Ok(())
    }

    async fn take_queued(&self, chat: &ChatId, id: u64) -> Result<Vec<Part>, ServiceError> {
        let cell = self.cell(chat).ok_or(ServiceError::NotFound)?;
        let parts = {
            let mut data = cell.data.lock().unwrap();
            let pos = data
                .queue
                .iter()
                .position(|q| q.id == id && !q.follow_up && q.done.is_none())
                .ok_or(ServiceError::NotFound)?;
            let removed = data.queue.remove(pos).expect("position() just found it");
            crate::chat::send_queue_if_changed(&cell, &mut data);
            removed.parts
        };
        self.refresh_summaries();
        Ok(parts)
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
                    data.prompt = PromptSlot::Missing;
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
                    data.prompt = PromptSlot::Missing;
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
            ChatChange::AllowAll { on } => {
                let on = *on;
                let root_chat = cell.data.lock().unwrap().root_chat.clone();
                // Logged before it takes effect, so a failed write never leaves approvals off.
                self.append(&root_chat, LogBody::Changed { change })?;
                self.set_allow_all(&root_chat, on);
                self.deps.attention.reevaluate(&root_chat);
            }
        }
        self.refresh_summaries();
        Ok(())
    }

    async fn compact(&self, chat: &ChatId) -> Result<(), ServiceError> {
        let cell = self.cell(chat).ok_or(ServiceError::NotFound)?;
        let token = {
            let mut data = cell.data.lock().unwrap();
            if data.running {
                return Err(ServiceError::Busy);
            }
            let token = CancellationToken::new();
            data.running = true;
            data.cancel = Some(token.clone());
            token
        };
        let guard = CompactGuard {
            service: self,
            cell,
        };
        self.refresh_summaries();
        self.run_compaction(&guard.cell, chat, token).await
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

        // A stop ticket for each affected project (only those that actually lose a chat here)
        // is captured now, before any EndChat call below.
        let mut tickets: HashMap<ProjectId, Option<(u64, u64)>> = HashMap::new();
        for (_, project, _) in &targets {
            tickets
                .entry(project.clone())
                .or_insert_with(|| self.deps.projects.idle_ticket(project));
        }

        for (id, _, _) in &targets {
            self.chats.write().unwrap().remove(id);
            self.auto_edit.lock().unwrap().remove(id);
            self.allow_all.lock().unwrap().remove(id);
        }

        let mut cleanup_confirmed: HashMap<ProjectId, bool> =
            tickets.keys().cloned().map(|p| (p, true)).collect();
        for (id, project, _) in &targets {
            let persisted = self.deps.store.delete(id).is_ok();
            let response = self
                .deps
                .projects
                .worker(
                    project,
                    WorkerRequest::EndChat { chat: id.clone() },
                    None,
                    CancellationToken::new(),
                )
                .await;
            // An ambiguous (non-`Done`) or failed reply means this chat's cleanup is not
            // confirmed, so its project must not be offered for an idle stop below.
            let confirmed = persisted && matches!(response, Ok(WorkerResponse::Done));
            if !confirmed {
                cleanup_confirmed.insert(project.clone(), false);
            }
        }
        self.refresh_summaries();

        // Only once every removed chat's own cleanup for a project is confirmed, and only
        // while holding the chats map's read guard (never across an await), claim an idle stop
        // for a project that now has no surviving chat left at all - idle or recovered.
        for (project, ticket) in tickets {
            let Some(ticket) = ticket else { continue };
            if !cleanup_confirmed.get(&project).copied().unwrap_or(false) {
                continue;
            }
            let chats = self.chats.read().unwrap();
            let survives = chats
                .values()
                .any(|cell| cell.data.lock().unwrap().project == project);
            if !survives {
                let _ = self.deps.projects.stop_if_idle(&project, ticket);
            }
        }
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

        let allow_all = self.allow_all(&root_chat);

        // Captured under one brief lock, released before the (blocking) store read: append()
        // takes the same lock to write, update cached_seq and broadcast, in that order, so a
        // record appended concurrently either lands at seq <= cached_seq (and so is covered by
        // the read below) or is only ever delivered through `rx`, subscribed to here while
        // still holding the lock. Never both, never neither.
        let (mut summary, live_text, live_reasoning, cached_seq, rx) = {
            let mut data = cell.data.lock().unwrap();
            let rx = cell.push.subscribe();
            // Primed into the broadcast itself, not the snapshot, so every other current
            // subscriber's view stays consistent too; the session loop writes the snapshot
            // before it starts forwarding `rx`, so this always arrives after it.
            let visible = crate::chat::visible_queue(&data);
            if !visible.is_empty() {
                data.last_queue_ids = visible.iter().map(|p| p.id).collect();
                let _ = cell.push.send(ChatPush::Live {
                    event: LiveEvent::Queue { items: visible },
                });
            }
            for entry in data.agents.clone() {
                let _ = cell.push.send(ChatPush::Live {
                    event: LiveEvent::AgentStarted {
                        call: entry.call.clone(),
                        chat: entry.chat,
                    },
                });
                let _ = cell.push.send(ChatPush::Live {
                    event: LiveEvent::AgentProgress {
                        call: entry.call,
                        steps: entry.steps,
                        context_used: entry.context_used,
                        context_limit: entry.context_limit,
                    },
                });
            }
            (
                data.summary(ae, allow_all),
                data.live_text.clone(),
                data.live_reasoning.clone(),
                data.cached_seq,
                rx,
            )
        };

        let svc = self.arc();
        let id = chat.clone();
        let snapshot = self
            .read_blocking(chat, move |mut records| {
                records.retain(|r| r.seq <= cached_seq);
                let total = records.len();
                let capped = records.split_off(total.saturating_sub(limit));

                svc.overlay_attention(&mut summary);
                // Measured with an empty records array first, so the real snapshot metadata
                // (summary, live strings, more_before) and the real protocol envelope this
                // page is actually sent in both count towards the frame budget, on every page,
                // not just an oversized one.
                let mut snapshot = ChatSnapshot {
                    summary,
                    records: Vec::new(),
                    more_before: None,
                    live_text,
                    live_reasoning,
                };
                let empty_envelope = serialized_len(&ServerFrame::Push {
                    push: Push::Chat {
                        chat: id,
                        item: ChatPush::Reset {
                            snapshot: snapshot.clone(),
                        },
                    },
                })?;

                let bounded = bound_page(capped, empty_envelope)?;
                snapshot.more_before = if bounded.len() < total {
                    bounded.first().map(|r| r.seq)
                } else {
                    None
                };
                snapshot.records = bounded;
                Ok(snapshot)
            })
            .await?;
        Ok((snapshot, rx))
    }

    async fn history(
        &self,
        chat: &ChatId,
        before: u64,
        limit: usize,
    ) -> Result<Vec<LogRecord>, ServiceError> {
        self.cell(chat).ok_or(ServiceError::NotFound)?;
        self.read_blocking(chat, move |mut records| {
            records.retain(|r| r.seq < before);
            let capped = records.split_off(records.len().saturating_sub(limit));
            // The same frame-bounded trimming as subscribe(), measured against the real
            // `ChatHistory` wire response (just the outer envelope here; no snapshot metadata).
            let empty_envelope = serialized_len(&ServerFrame::Response {
                id: 0,
                result: ClientResult::Ok {
                    value: ClientResponse::Records {
                        records: Vec::new(),
                    },
                },
            })?;
            bound_page(capped, empty_envelope)
        })
        .await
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
        let sub_id = spawn.chat_id.clone().unwrap_or_default();

        let limit = settings.config.limits.max_parallel_agents;
        let slot = self.reserve_subagent_slot(&sub_id, limit)?;
        let (done_tx, done_rx) = oneshot::channel();
        let run = spawn
            .call
            .as_ref()
            .map(|call| (parent.chat.clone(), call.clone()));
        let first = Queued {
            id: crate::chat::next_queue_id(),
            parts: vec![Part::Text {
                text: spawn.task.clone(),
            }],
            follow_up: false,
            command: None,
            parent_cancel: Some(cancel),
            done: Some(done_tx),
            run: run.clone(),
        };

        if spawn.chat_id.is_some() {
            let cell = self.cell(&sub_id).ok_or(ServiceError::NotFound)?;
            let mut data = cell.data.lock().unwrap();
            if data.running {
                return Err(ServiceError::Busy);
            }
            if data.root_chat != parent.root_chat || data.agent != spawn.agent {
                return Err(ServiceError::Invalid {
                    message: "resumed chat must share root chat and agent".into(),
                });
            }
            if data.profile != parent.profile || data.engine != engine {
                return Err(ServiceError::Invalid {
                    message: "resumed chat must match profile and engine".into(),
                });
            }
            // A resumed sub-agent follows the same model rules as a new one.
            data.settings = settings.clone();
            data.model = choice.model.clone();
            data.variant = choice.variant.clone();
            data.prompt = PromptSlot::Missing;
            data.running = true;
            data.queue.push_back(first);
        } else {
            let (root, jailed) = self
                .project_info(&parent.project)
                .ok_or(ServiceError::NotFound)?;
            let title = spawn.activity.clone().unwrap_or_else(|| spawn.task.clone());
            let record = self
                .deps
                .store
                .create(
                    &sub_id,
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
            let mut data = ChatData::new(
                sub_id.clone(),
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
            data.running = true;
            data.queue.push_back(first);
            self.chats
                .write()
                .unwrap()
                .insert(sub_id.clone(), new_cell(data));
        }

        if let Some((parent_chat, call)) = run {
            self.publish(
                &parent_chat,
                LiveEvent::AgentStarted {
                    call,
                    chat: sub_id.clone(),
                },
            );
        }
        tokio::spawn(crate::turn::drive(self.arc(), sub_id.clone(), Some(slot)));
        self.refresh_summaries();

        let TurnDone { turn, outcome } = done_rx.await.unwrap_or(TurnDone {
            turn: gakode_core::TurnId::new(),
            outcome: TurnOutcome::Cancelled,
        });

        // A failed sub-agent reports its error text to the parent, not whatever partial
        // assistant text (if any) happened to be committed before it failed.
        let text = match &outcome {
            TurnOutcome::Failed { message } => message.clone(),
            _ => self
                .read_blocking(&sub_id, Ok)
                .await
                .ok()
                .and_then(|records| {
                    records.into_iter().rev().find_map(|r| match r.body {
                        LogBody::Message { turn: t, message } if t == turn => {
                            if matches!(message.role, Role::Assistant) {
                                Some(
                                    message
                                        .parts
                                        .into_iter()
                                        .filter_map(|p| {
                                            if let Part::Text { text } = p {
                                                Some(text)
                                            } else {
                                                None
                                            }
                                        })
                                        .collect::<Vec<_>>()
                                        .join(""),
                                )
                            } else {
                                None
                            }
                        }
                        _ => None,
                    })
                })
                .unwrap_or_default(),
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

    fn allow_all(&self, root_chat: &ChatId) -> bool {
        self.allow_all.lock().unwrap().contains(root_chat)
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
        if let LiveEvent::AgentStarted {
            ref call,
            chat: ref agent_chat,
        } = event
        {
            let mut data = cell.data.lock().unwrap();
            data.agents.retain(|a| &a.call != call);
            data.agents.push(crate::chat::AgentEntry {
                call: call.clone(),
                chat: agent_chat.clone(),
                steps: 0,
                context_used: None,
                context_limit: None,
            });
            // Newest 100 calls: the oldest beyond that limit is dropped.
            let len = data.agents.len();
            if len > 100 {
                data.agents.drain(0..len - 100);
            }
        }
        if let LiveEvent::AgentProgress {
            ref call,
            steps,
            context_used,
            context_limit,
        } = event
        {
            let mut data = cell.data.lock().unwrap();
            // Progress for a call that is not in the list (already evicted, or never
            // announced) is dropped.
            if let Some(entry) = data.agents.iter_mut().find(|a| &a.call == call) {
                entry.steps = steps;
                entry.context_used = context_used;
                entry.context_limit = context_limit;
            }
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

/// The length of `value` as JSON, without holding a serialized copy of it in memory.
fn serialized_len(value: &impl Serialize) -> Result<usize, ServiceError> {
    struct Counter(usize);

    impl std::io::Write for Counter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len();
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let mut counter = Counter(0);
    serde_json::to_writer(&mut counter, value).map_err(|e| ServiceError::Failed {
        message: format!("failed to measure a chat page: {e}"),
    })?;
    Ok(counter.0)
}

/// Trims `records` (already filtered by seq and capped by count, chronological ascending,
/// newest last) to the newest ones that `page_len` allows in one response.
fn bound_page(
    mut records: Vec<LogRecord>,
    empty_envelope: usize,
) -> Result<Vec<LogRecord>, ServiceError> {
    let kept = page_len(empty_envelope, records.iter().rev().map(serialized_len))?;
    Ok(records.split_off(records.len() - kept))
}

/// How many of the newest records, given their serialized `sizes` newest first, make up the
/// longest suffix whose own JSON array bytes - "[r1,r2,...]", punctuation included - fit in
/// `RECORDS_BUDGET`, while keeping the real response (that suffix embedded in the actual wire
/// structure, which takes `empty_envelope` bytes with an empty records array) within
/// `MAX_FRAME - ENVELOPE_RESERVE`. When not even the single newest record clears the ordinary
/// budget, it is still sent alone if the real response fits the frame; otherwise this returns
/// `ServiceError::Invalid` rather than an empty page that would disguise the overflow.
///
/// `sizes` is consumed lazily and never past the first record that does not fit, because
/// measuring a record costs as much as serializing it.
fn page_len(
    empty_envelope: usize,
    sizes: impl Iterator<Item = Result<usize, ServiceError>>,
) -> Result<usize, ServiceError> {
    let frame_budget = MAX_FRAME.saturating_sub(ENVELOPE_RESERVE);
    if empty_envelope > frame_budget {
        return Err(ServiceError::Invalid {
            message: "chat page metadata alone exceeds the maximum frame size".into(),
        });
    }

    let mut array_bytes = 2usize; // "[" + "]"
    let mut kept = 0;
    for size in sizes {
        let candidate_array = array_bytes + size? + usize::from(kept > 0);
        let fits_frame = empty_envelope - 2 + candidate_array <= frame_budget;
        if fits_frame && candidate_array <= RECORDS_BUDGET {
            array_bytes = candidate_array;
            kept += 1;
            continue;
        }
        if kept > 0 {
            break;
        }
        if fits_frame {
            return Ok(1);
        }
        return Err(ServiceError::Invalid {
            message: "chat record too large to deliver in one page".into(),
        });
    }
    Ok(kept)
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

#[cfg(test)]
mod tests {
    use super::*;
    use gakode_contracts::testing::*;
    use gakode_contracts::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::{Notify, mpsc};
    use tokio::time::timeout;

    const LIMIT: Duration = Duration::from_secs(3);

    #[derive(Default)]
    struct Engine {
        calls: AtomicUsize,
        entered: Notify,
        resume: Notify,
    }

    #[async_trait]
    impl TurnEngine for Engine {
        async fn run_turn(
            &self,
            _: TurnInput,
            _: Arc<dyn ToolGateway>,
            _: mpsc::Sender<TurnEvent>,
            _: CancellationToken,
        ) -> TurnOutcome {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.entered.notify_one();
            self.resume.notified().await;
            TurnOutcome::Completed
        }

        async fn compact(
            &self,
            _: TurnInput,
            cancel: CancellationToken,
        ) -> Result<String, ModelError> {
            self.entered.notify_one();
            tokio::select! {
                _ = self.resume.notified() => Ok("summary".into()),
                _ = cancel.cancelled() => Err(ModelError {
                    kind: ModelErrorKind::Cancelled,
                    status: None,
                    message: "cancelled".into(),
                }),
            }
        }
    }

    async fn fixture() -> (Arc<ChatService>, ToolCtx, Arc<Engine>) {
        let agent = |name: &str, mode| AgentDef {
            name: name.into(),
            mode,
            description: String::new(),
            disabled_tools: vec![],
            spawnable_by: vec![],
            prompt: name.into(),
        };
        let settings = test_settings(
            serde_json::json!({
                "agentsFile": "/dev/null", "agentsFileJailed": "/dev/null",
                "agentsFileUnjailed": "/dev/null", "limits": {"maxParallelAgents": 1}
            }),
            vec![
                agent("lead", AgentMode::Primary),
                agent("sub", AgentMode::Subagent),
            ],
        );
        let mut ctx = test_ctx(settings.current(), "lead");
        let project = project_summary("handoff", ProjectState::Ready);
        ctx.project = project.id.clone();
        let projects = FakeProjects::new(
            WorkerReady {
                protocol: 1,
                tools: vec![],
                mcp: vec![],
                agents_md: vec![],
            },
            |_| {
                Ok(WorkerResponse::Hooks {
                    outcome: HookOutcome {
                        approval: None,
                        reject: None,
                        follow_up: None,
                        system_messages: vec![],
                        additional_context: vec![],
                        notices: vec![],
                    },
                })
            },
        );
        projects.set_projects(vec![project]);
        let info = ModelInfo {
            model: gakode_core::config::ModelRef {
                provider: "default".into(),
                model: "test-model".into(),
            },
            engine: EngineKind::Native,
            context_tokens: None,
            max_output_tokens: 4096,
            price: None,
            images: false,
        };
        let engine = Arc::new(Engine::default());
        let svc = ChatService::new(ChatDeps {
            settings,
            store: MemoryStore::new(),
            projects,
            gateway: FakeGateway::new(vec![], |_| unreachable!()),
            attention: FakeAttention::new(),
            engines: Engines {
                native: engine.clone(),
                claude: FakeEngine::new(vec![]),
            },
            models: FakeRegistry::new(info, FakeModel::new(vec![])),
        })
        .unwrap();
        ctx.chat = svc
            .create(NewChat {
                project: ctx.project.clone(),
                agent: None,
                profile: None,
                title: None,
            })
            .await
            .unwrap();
        ctx.root_chat = ctx.chat.clone();
        (svc, ctx, engine)
    }

    #[tokio::test]
    async fn explicit_compact_hands_off_queued_send() {
        let (svc, ctx, engine) = fixture().await;
        let mut compact = svc.compact(&ctx.chat);
        tokio::select! {
            result = &mut compact => panic!("unexpected result: {result:?}"),
            result = timeout(LIMIT, engine.entered.notified()) => result.unwrap(),
        }
        svc.send(
            &ctx.chat,
            vec![Part::Text {
                text: "next".into(),
            }],
        )
        .await
        .unwrap();
        engine.resume.notify_one();
        timeout(LIMIT, compact).await.unwrap().unwrap();
        timeout(LIMIT, engine.entered.notified()).await.unwrap();
        assert_eq!(engine.calls.load(Ordering::SeqCst), 1);
        engine.resume.notify_one();
    }

    #[tokio::test]
    async fn cancelled_preturn_compaction_never_dispatches() {
        let (svc, ctx, engine) = fixture().await;
        svc.cell(&ctx.chat)
            .unwrap()
            .data
            .lock()
            .unwrap()
            .context_percent = Some(90);
        let (_, mut rx) = svc.subscribe(&ctx.chat, 1).await.unwrap();
        svc.send(&ctx.chat, vec![]).await.unwrap();
        timeout(LIMIT, engine.entered.notified()).await.unwrap();
        svc.cancel(&ctx.chat).await.unwrap();
        timeout(LIMIT, async {
            loop {
                if let ChatPush::Record { record } = rx.recv().await.unwrap()
                    && let LogBody::TurnFinished { outcome, .. } = record.body
                {
                    assert!(matches!(outcome, FinishKind::Cancelled));
                    break;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(engine.calls.load(Ordering::SeqCst), 0);
    }

    fn child(chat_id: Option<ChatId>) -> SpawnAgent {
        SpawnAgent {
            agent: "sub".into(),
            task: "work".into(),
            activity: None,
            chat_id,
            model: None,
            variant: None,
            call: None,
        }
    }

    async fn finish_child(svc: &ChatService, engine: &Engine, id: &ChatId) {
        let mut updates = svc.watch();
        engine.resume.notify_one();
        timeout(LIMIT, async {
            updates.changed().await.unwrap();
            updates
                .wait_for(|list| {
                    list.iter()
                        .any(|s| &s.id == id && matches!(s.state, ChatState::Idle))
                })
                .await
                .unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn setup_slot_is_exclusive_before_publication_and_released_on_error() {
        let (svc, ctx, _) = fixture().await;
        let id = ChatId::new();
        let slot = svc.reserve_subagent_slot(&id, 1).unwrap();
        assert!(matches!(
            svc.reserve_subagent_slot(&id, 2),
            Err(ServiceError::Busy)
        ));
        assert!(matches!(
            svc.reserve_subagent_slot(&ChatId::new(), 1),
            Err(ServiceError::Busy)
        ));
        drop(slot);
        assert!(matches!(
            svc.run_subagent(&ctx, child(Some(id)), CancellationToken::new())
                .await,
            Err(ServiceError::NotFound)
        ));
        assert!(svc.running_subagents.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn cancel_either_side_of_retirement_suppresses_follow_up() {
        let (svc, ctx, _) = fixture().await;
        let cell = svc.cell(&ctx.chat).unwrap();
        for before in [true, false] {
            cell.data.lock().unwrap().cancel = Some(CancellationToken::new());
            if before {
                svc.cancel(&ctx.chat).await.unwrap();
            }
            {
                let mut data = cell.data.lock().unwrap();
                ChatService::retire_turn(&mut data, Some("follow-up".into()));
                assert!(data.cancel.is_none());
                assert_eq!(data.queue.len(), usize::from(!before));
            }
            if !before {
                svc.cancel(&ctx.chat).await.unwrap();
            }
            assert!(cell.data.lock().unwrap().queue.is_empty());
        }
    }

    #[tokio::test]
    async fn stop_drops_a_pending_follow_up() {
        let (svc, ctx, _) = fixture().await;
        let cell = svc.cell(&ctx.chat).unwrap();
        {
            let mut data = cell.data.lock().unwrap();
            data.cancel = Some(CancellationToken::new());
            ChatService::retire_turn(&mut data, Some("follow-up".into()));
            assert_eq!(
                data.queue.len(),
                1,
                "retire_turn must have queued the follow-up"
            );
        }
        svc.stop(&ctx.chat).await.unwrap();
        assert!(
            cell.data.lock().unwrap().queue.is_empty(),
            "stop must drop a pending follow-up, not run it"
        );
    }

    #[tokio::test]
    async fn stop_during_compaction_starts_the_next_prompt() {
        let (svc, ctx, engine) = fixture().await;
        let mut compact = svc.compact(&ctx.chat);
        tokio::select! {
            result = &mut compact => panic!("unexpected result: {result:?}"),
            result = timeout(LIMIT, engine.entered.notified()) => result.unwrap(),
        }
        svc.send(
            &ctx.chat,
            vec![Part::Text {
                text: "next".into(),
            }],
        )
        .await
        .unwrap();
        svc.stop(&ctx.chat).await.unwrap();
        assert!(
            timeout(LIMIT, compact).await.unwrap().is_err(),
            "stop must cancel the running compaction"
        );
        // The queued send must now run as the chat's next turn.
        timeout(LIMIT, engine.entered.notified()).await.unwrap();
        assert_eq!(engine.calls.load(Ordering::SeqCst), 1);
        engine.resume.notify_one();
    }

    #[tokio::test]
    async fn stop_on_a_reserved_subagent_reports_cancelled() {
        let (svc, ctx, _) = fixture().await;
        let sub_id = ChatId::new();
        let (done_tx, done_rx) = oneshot::channel();
        let mut data = ChatData::new(
            sub_id.clone(),
            ctx.project.clone(),
            ctx.root.clone(),
            false,
            Some(ctx.chat.clone()),
            ctx.root_chat.clone(),
            "sub".into(),
            ctx.profile.clone(),
            EngineKind::Native,
            "sub".into(),
            0,
            0,
            ctx.settings.clone(),
            crate::chat::empty_model_ref(),
            None,
        );
        data.running = true;
        data.queue.push_back(Queued {
            id: crate::chat::next_queue_id(),
            parts: vec![Part::Text {
                text: "work".into(),
            }],
            follow_up: false,
            command: None,
            parent_cancel: None,
            done: Some(done_tx),
            run: None,
        });
        svc.chats
            .write()
            .unwrap()
            .insert(sub_id.clone(), new_cell(data));

        svc.stop(&sub_id).await.unwrap();

        // `run_subagent` maps a dropped `done` sender to `TurnOutcome::Cancelled`; dropping it
        // here is exactly what reports the reservation as cancelled.
        assert!(
            done_rx.await.is_err(),
            "stop must drop the reserved slot's done sender"
        );
    }

    #[tokio::test]
    async fn take_queued_refuses_a_follow_up_or_reserved_entry() {
        let (svc, ctx, _) = fixture().await;
        let cell = svc.cell(&ctx.chat).unwrap();
        let follow_up_id = {
            let mut data = cell.data.lock().unwrap();
            data.cancel = Some(CancellationToken::new());
            ChatService::retire_turn(&mut data, Some("follow-up".into()));
            data.queue.front().unwrap().id
        };
        assert!(
            matches!(
                svc.take_queued(&ctx.chat, follow_up_id).await,
                Err(ServiceError::NotFound)
            ),
            "a pending follow-up is not a visible prompt and must not be takeable"
        );

        let sub_id = ChatId::new();
        let (done_tx, _done_rx) = oneshot::channel();
        let reserved_id = crate::chat::next_queue_id();
        let mut data = ChatData::new(
            sub_id.clone(),
            ctx.project.clone(),
            ctx.root.clone(),
            false,
            Some(ctx.chat.clone()),
            ctx.root_chat.clone(),
            "sub".into(),
            ctx.profile.clone(),
            EngineKind::Native,
            "sub".into(),
            0,
            0,
            ctx.settings.clone(),
            crate::chat::empty_model_ref(),
            None,
        );
        data.running = true;
        data.queue.push_back(Queued {
            id: reserved_id,
            parts: vec![Part::Text {
                text: "work".into(),
            }],
            follow_up: false,
            command: None,
            parent_cancel: None,
            done: Some(done_tx),
            run: None,
        });
        svc.chats
            .write()
            .unwrap()
            .insert(sub_id.clone(), new_cell(data));

        assert!(
            matches!(
                svc.take_queued(&sub_id, reserved_id).await,
                Err(ServiceError::NotFound)
            ),
            "a reserved sub-agent slot is not a visible prompt and must not be takeable"
        );
    }

    #[tokio::test]
    async fn late_report_cannot_release_resumed_execution() {
        let (svc, ctx, engine) = fixture().await;
        let mut first = svc.run_subagent(&ctx, child(None), CancellationToken::new());
        tokio::select! {
            result = &mut first => panic!("unexpected result: {result:?}"),
            result = timeout(LIMIT, engine.entered.notified()) => result.unwrap(),
        }
        let id = svc
            .watch()
            .borrow()
            .iter()
            .find(|s| s.parent.is_some())
            .unwrap()
            .id
            .clone();
        finish_child(&svc, &engine, &id).await;
        let mut second = svc.run_subagent(&ctx, child(Some(id.clone())), CancellationToken::new());
        tokio::select! {
            result = &mut second => panic!("unexpected result: {result:?}"),
            result = timeout(LIMIT, engine.entered.notified()) => result.unwrap(),
        }
        drop(second);
        assert_eq!(
            timeout(LIMIT, first).await.unwrap().unwrap().status,
            ToolStatus::Ok
        );
        for request in [child(Some(id.clone())), child(None)] {
            tokio::select! {
                biased;
                result = svc.run_subagent(&ctx, request, CancellationToken::new()) => assert!(matches!(result, Err(ServiceError::Busy))),
                _ = std::future::ready(()) => panic!("admission waited for capacity"),
            }
        }
        finish_child(&svc, &engine, &id).await;
        assert!(svc.running_subagents.lock().unwrap().is_empty());
    }

    // Yields the given sizes, then fails the test if one more is asked for.
    fn no_more_than(sizes: Vec<usize>) -> impl Iterator<Item = Result<usize, ServiceError>> {
        sizes.into_iter().map(Ok).chain(std::iter::from_fn(|| {
            panic!("measured a record past the one that ended the page")
        }))
    }

    #[test]
    fn page_len_stops_measuring_at_the_first_record_that_does_not_fit() {
        const MIB: usize = 1024 * 1024;

        assert_eq!(page_len(100, no_more_than(vec![3 * MIB; 3])).unwrap(), 2);
        assert_eq!(page_len(100, no_more_than(vec![9 * MIB])).unwrap(), 1);
        assert!(matches!(
            page_len(100, no_more_than(vec![17 * MIB])),
            Err(ServiceError::Invalid { .. })
        ));
        assert!(matches!(
            page_len(17 * MIB, no_more_than(vec![])),
            Err(ServiceError::Invalid { .. })
        ));
    }

    #[test]
    fn page_len_honours_both_budgets_to_the_byte() {
        // "[" + 4 MiB + "," + rest + "]" is exactly 8 MiB, then one byte more.
        let half = 4 * 1024 * 1024;
        let sizes = |rest| [half, rest].into_iter().map(Ok);
        assert_eq!(page_len(100, sizes(half - 3)).unwrap(), 2);
        assert_eq!(page_len(100, sizes(half - 2)).unwrap(), 1);

        // 16 MiB minus the 64 KiB reserve leaves 16_711_680 bytes for the whole response.
        let single = |size| std::iter::once(Ok(size));
        assert_eq!(page_len(100, single(16_711_580)).unwrap(), 1);
        assert!(page_len(100, single(16_711_581)).is_err());
        assert_eq!(page_len(16_711_680, std::iter::empty()).unwrap(), 0);
        assert!(page_len(16_711_681, std::iter::empty()).is_err());
    }

    #[test]
    fn serialized_len_counts_escaped_json_bytes() {
        assert_eq!(serialized_len(&"a\"\n\u{e9}").unwrap(), 9);
    }
}
