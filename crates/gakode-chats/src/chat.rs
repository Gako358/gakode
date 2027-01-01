use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use gakode_contracts::{
    ChatState, ChatSummary, Message, Part, Role, Settings, TaskBoard, TaskStatus, ToolCall,
    ToolResult, ToolSpec, ToolStatus, TurnOutcome, Usage,
};
use gakode_core::config::ModelRef;
use gakode_core::{ChatId, ProjectId, TurnId};
use serde_json::Value;
use tokio::sync::{broadcast, oneshot};
use tokio_util::sync::CancellationToken;

use crate::time::date_from_at;

pub(crate) struct PromptCache {
    pub(crate) system: Arc<str>,
    pub(crate) tools: Arc<[ToolSpec]>,
}

/// A chat's message history. Recovered chats start `OnDisk` (AC5: the full log is not held in
/// memory until something actually needs it) and only become `Loaded` through `ensure_history`,
/// a push from a running turn, or a compaction result.
pub(crate) enum History {
    OnDisk,
    Loaded(Vec<Message>),
}

impl History {
    /// Pushes onto an already loaded history; does nothing when `OnDisk`, since the log
    /// already has the message (see the per-call-site table in the T10 packet).
    pub(crate) fn push_if_loaded(&mut self, message: Message) {
        if let History::Loaded(h) = self {
            h.push(message);
        }
    }

    /// Panics when the history was not loaded first: every call site that needs it runs
    /// `ensure_history` beforehand, so reaching `OnDisk` here is a bug, not a recoverable case.
    pub(crate) fn expect_loaded(&self) -> &[Message] {
        match self {
            History::Loaded(h) => h,
            History::OnDisk => panic!("ensure_history ran"),
        }
    }
}

/// A chat's prompt cache, recovered lazily like `History`: `Stored` keeps only the blob names
/// from the log's last `Prompt` record until `ensure_prompt` loads them.
pub(crate) enum PromptSlot {
    Missing,
    Stored {
        system_blob: String,
        tools_blob: String,
    },
    Ready(PromptCache),
}

impl PromptSlot {
    pub(crate) fn expect_ready(&self) -> &PromptCache {
        match self {
            PromptSlot::Ready(p) => p,
            _ => panic!("ensure_prompt ran"),
        }
    }
}

pub(crate) struct TurnDone {
    pub(crate) turn: TurnId,
    pub(crate) outcome: TurnOutcome,
}

pub(crate) struct Queued {
    pub(crate) parts: Vec<Part>,
    pub(crate) follow_up: bool,
    pub(crate) command: Option<String>,
    pub(crate) parent_cancel: Option<CancellationToken>,
    pub(crate) done: Option<oneshot::Sender<TurnDone>>,
}

pub(crate) struct ChatData {
    pub(crate) id: ChatId,
    pub(crate) project: ProjectId,
    pub(crate) root: PathBuf,
    pub(crate) jailed: bool,
    pub(crate) parent: Option<ChatId>,
    pub(crate) root_chat: ChatId,
    pub(crate) agent: String,
    pub(crate) profile: String,
    pub(crate) engine: gakode_contracts::EngineKind,
    pub(crate) title: String,
    pub(crate) date: String,
    pub(crate) settings: Arc<Settings>,
    pub(crate) model: ModelRef,
    pub(crate) variant: Option<String>,
    pub(crate) history: History,
    pub(crate) prompt: PromptSlot,
    pub(crate) queue: VecDeque<Queued>,
    pub(crate) running: bool,
    pub(crate) cancel: Option<CancellationToken>,
    /// The last "normal" running state (Idle/Starting/Thinking/Responding/Tool/WaitingAgents/
    /// Compacting/Failed/Interrupted). WaitingApproval/WaitingQuestion/RateLimited are overlaid
    /// on top of this at summary time and fall back to it once they clear, so this field alone
    /// is "the previous running state" to return to.
    pub(crate) state: ChatState,
    pub(crate) step: Option<String>,
    /// Calls started by `ToolRunning` and not yet resolved by a matching `ToolOutput`, in
    /// start order: `(call_id, detail, is_spawn_agent)`. `step`/`state` track the last (most
    /// recently started) entry, and WaitingAgents/Tool only clear once this is empty.
    pub(crate) running_calls: Vec<(gakode_core::CallId, String, bool)>,
    pub(crate) tasks: TaskBoard,
    pub(crate) usage: Usage,
    pub(crate) context_percent: Option<u8>,
    pub(crate) cost_usd: Option<f64>,
    pub(crate) cost_estimated: bool,
    pub(crate) turn_started: Option<u64>,
    pub(crate) worked_ms: u64,
    pub(crate) last_worked_ms: Option<u64>,
    pub(crate) updated: u64,
    pub(crate) engine_state: Option<Value>,
    pub(crate) live_text: String,
    pub(crate) live_reasoning: String,
    /// The seq of the last record this chat successfully wrote (via `create()` or
    /// `append()`). Lets `subscribe()` do its (blocking) store read without holding this
    /// chat's lock, by filtering the read to `seq <= cached_seq` and relying on the broadcast
    /// receiver (subscribed to under the same brief lock that captured this) for anything
    /// appended afterwards.
    pub(crate) cached_seq: u64,
    /// A request_compaction() that arrived while a turn was running; applied once the turn
    /// finishes (never between a call and its result).
    pub(crate) pending_compaction: Option<String>,
    /// Set from a TurnEvent::RateLimit that blocks progress; cleared by the next event that
    /// shows the turn moving again.
    pub(crate) rate_limit_until: Option<u64>,
}

impl ChatData {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        id: ChatId,
        project: ProjectId,
        root: PathBuf,
        jailed: bool,
        parent: Option<ChatId>,
        root_chat: ChatId,
        agent: String,
        profile: String,
        engine: gakode_contracts::EngineKind,
        title: String,
        at: u64,
        seq: u64,
        settings: Arc<Settings>,
        model: ModelRef,
        variant: Option<String>,
    ) -> Self {
        ChatData {
            id,
            project,
            root,
            jailed,
            parent,
            root_chat,
            agent,
            profile,
            engine,
            title,
            date: date_from_at(at),
            settings,
            model,
            variant,
            history: History::Loaded(Vec::new()),
            prompt: PromptSlot::Missing,
            queue: VecDeque::new(),
            running: false,
            cancel: None,
            state: ChatState::Idle,
            step: None,
            running_calls: Vec::new(),
            tasks: empty_tasks(),
            usage: empty_usage(),
            context_percent: None,
            cost_usd: None,
            cost_estimated: false,
            turn_started: None,
            worked_ms: 0,
            last_worked_ms: None,
            updated: at,
            engine_state: None,
            live_text: String::new(),
            live_reasoning: String::new(),
            cached_seq: seq,
            pending_compaction: None,
            rate_limit_until: None,
        }
    }

    pub(crate) fn summary(&self, auto_edit: bool, allow_all: bool) -> ChatSummary {
        let state = match self.rate_limit_until {
            Some(until) => ChatState::RateLimited { until: Some(until) },
            None => self.state.clone(),
        };
        ChatSummary {
            id: self.id.clone(),
            project: self.project.clone(),
            parent: self.parent.clone(),
            agent: self.agent.clone(),
            profile: self.profile.clone(),
            model: self.model.clone(),
            variant: self.variant.clone(),
            // An empty title means none was given yet (see service::create); the display
            // fallback is substituted here, while the stored title stays empty until the
            // first user message derives a real one.
            title: if self.title.is_empty() {
                "New chat".to_string()
            } else {
                self.title.clone()
            },
            state,
            step: self
                .tasks
                .active_summary
                .clone()
                .or_else(|| self.step.clone()),
            tasks_done: self
                .tasks
                .tasks
                .iter()
                .filter(|t| matches!(t.status, TaskStatus::Done))
                .count() as u32,
            tasks_total: self.tasks.tasks.len() as u32,
            usage: self.usage.clone(),
            context_percent: self.context_percent,
            cost_usd: self.cost_usd,
            cost_estimated: self.cost_estimated,
            auto_edit,
            allow_all,
            queued: self.queue.len() as u32,
            turn_started: self.turn_started,
            worked_ms: self.worked_ms,
            last_worked_ms: self.last_worked_ms,
            updated: self.updated,
        }
    }

    pub(crate) fn finish_prompt_clock(&mut self, now: u64) {
        if let (Some(started), None) = (self.turn_started, self.last_worked_ms) {
            let worked = now.saturating_sub(started);
            self.last_worked_ms = Some(worked);
            self.worked_ms += worked;
        }
    }
}

pub(crate) struct ChatCell {
    pub(crate) data: Mutex<ChatData>,
    pub(crate) push: broadcast::Sender<gakode_contracts::ChatPush>,
}

pub(crate) fn new_cell(data: ChatData) -> Arc<ChatCell> {
    let (push, _) = broadcast::channel(1024);
    Arc::new(ChatCell {
        data: Mutex::new(data),
        push,
    })
}

pub(crate) fn empty_tasks() -> TaskBoard {
    TaskBoard {
        tasks: Vec::new(),
        active_summary: None,
    }
}

pub(crate) fn empty_usage() -> Usage {
    Usage {
        input: 0,
        output: 0,
        cache_read: 0,
        cache_write: 0,
    }
}

pub(crate) fn empty_model_ref() -> ModelRef {
    ModelRef {
        provider: String::new(),
        model: String::new(),
    }
}

pub(crate) fn clone_outcome(outcome: &TurnOutcome) -> TurnOutcome {
    match outcome {
        TurnOutcome::Completed => TurnOutcome::Completed,
        TurnOutcome::Cancelled => TurnOutcome::Cancelled,
        TurnOutcome::Failed { message } => TurnOutcome::Failed {
            message: message.clone(),
        },
    }
}

/// Repairs history for an engine: every `ToolCall` gets a matching `ToolOutput` (synthesizing
/// an `Interrupted` one when it never got a real result), and any user message that is a typed
/// slash command is re-expanded with the *current* command definitions (IF-07: the log keeps
/// the typed text, so this has to happen every time history is handed to an engine, not once
/// at send time).
pub(crate) fn prepare_history(history: &[Message], settings: &Settings) -> Vec<Message> {
    let mut pending: Vec<ToolCall> = Vec::new();
    let mut out = Vec::with_capacity(history.len());

    for message in history {
        for part in &message.parts {
            match part {
                Part::ToolCall { call } => pending.push(call.clone()),
                Part::ToolOutput { call_id, .. } => pending.retain(|c| &c.id != call_id),
                _ => {}
            }
        }

        if matches!(message.role, Role::User)
            && let Some(Part::Text { text }) = message.parts.first()
            && let Some((name, args)) = crate::slash::match_slash(text)
            && let Some(def) = settings.assets.commands.get(name)
        {
            let mut parts = message.parts.clone();
            parts[0] = Part::Text {
                text: gakode_policy::expand_command(def, args),
            };
            out.push(Message {
                role: message.role,
                parts,
            });
            continue;
        }
        out.push(message.clone());
    }

    if !pending.is_empty() {
        let parts = pending
            .into_iter()
            .map(|call| Part::ToolOutput {
                call_id: call.id,
                provider_id: call.provider_id,
                result: ToolResult {
                    status: ToolStatus::Interrupted,
                    content: Vec::new(),
                    display: None,
                },
            })
            .collect();
        out.push(Message {
            role: Role::User,
            parts,
        });
    }

    out
}
