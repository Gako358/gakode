use std::sync::Arc;

use gakode_contracts::{
    ChatChange, ChatKind, ChatPush, ChatState, Chats, EngineKind, FinishKind, HookInput, Initiator,
    LiveEvent, LogBody, Message, Part, Role, ServiceError, ToolCtx, TurnEvent, TurnInput,
    TurnOutcome,
};
use gakode_core::config::{HookKind, ModelChoice, Price};
use gakode_core::{CallId, ChatId, TurnId};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::chat::{
    ChatCell, History, PromptSlot, Queued, TurnDone, clone_outcome, prepare_history,
};
use crate::service::ChatService;
use crate::time::now_ms;

pub(crate) struct TurnMeta {
    pub(crate) price: Option<Price>,
    pub(crate) context_cap: Option<u32>,
}

/// `(parent chat and call, steps, context_used, context_limit)` for one `AgentProgress` push.
type AgentProgressUpdate = ((ChatId, CallId), u32, Option<u64>, Option<u64>);

pub(crate) async fn drive(
    svc: Arc<ChatService>,
    id: ChatId,
    mut slot: Option<crate::service::SubagentSlot>,
) {
    let mut completed: Option<(oneshot::Sender<TurnDone>, TurnDone)> = None;
    while let Some(cell) = svc.cell(&id) {
        // A message must be either queued or cancellable, including the first follow-up.
        let next = {
            let mut data = cell.data.lock().unwrap();
            let next = data.queue.pop_front();
            crate::chat::send_queue_if_changed(&cell, &mut data);
            // Only the first, reserved request has a waiter. Cancel can clear it before
            // we start, leaving an ordinary send at the front instead.
            if next.as_ref().is_none_or(|q| q.done.is_none()) {
                drop(slot.take());
            }
            // A follow-up turn belongs to the prompt that caused it: only close the clock
            // here when the next turn is not its continuation.
            if !next.as_ref().is_some_and(|q| q.follow_up) {
                data.finish_prompt_clock(now_ms());
            }
            if let Some(q) = next {
                let token = q
                    .parent_cancel
                    .as_ref()
                    .map(CancellationToken::child_token)
                    .unwrap_or_default();
                data.cancel = Some(token.clone());
                data.agent_run = q.run.clone();
                data.steps = 0;
                // Only a sub-agent run's own context is reset here; an ordinary prompt keeps
                // showing its chat's last known context bar until the next Usage event.
                if data.agent_run.is_some() {
                    data.context_tokens = None;
                    data.context_limit = None;
                }
                Some((q, token))
            } else {
                data.cancel = None;
                data.running = false;
                if !matches!(data.state, ChatState::Failed { .. }) {
                    data.state = ChatState::Idle;
                }
                None
            }
        };
        if let Some((sender, report)) = completed.take() {
            let _ = sender.send(report);
        }
        let Some((q, token)) = next else {
            svc.refresh_summaries();
            return;
        };
        let result = svc
            .run_one_turn(cell, &id, q.parts, q.follow_up, q.command, token)
            .await;
        completed = q.done.map(|sender| (sender, result));
    }
}

impl ChatService {
    async fn run_one_turn(
        self: &Arc<Self>,
        cell: Arc<ChatCell>,
        id: &ChatId,
        parts: Vec<Part>,
        follow_up: bool,
        command: Option<String>,
        token: CancellationToken,
    ) -> TurnDone {
        let turn = TurnId::new();

        let (model_choice, engine_kind, is_primary) = {
            let mut data = cell.data.lock().unwrap();
            data.state = ChatState::Starting;
            if !follow_up {
                data.turn_started = Some(now_ms());
                data.last_worked_ms = None;
            }
            data.running_calls.clear();
            (
                ModelChoice {
                    model: data.model.clone(),
                    variant: data.variant.clone(),
                },
                data.engine,
                data.id == data.root_chat,
            )
        };
        self.refresh_summaries();

        if engine_kind == EngineKind::Native {
            let should_compact = cell
                .data
                .lock()
                .unwrap()
                .context_percent
                .is_some_and(|p| p >= 80);
            if should_compact {
                let _ = self.run_compaction(&cell, id, token.clone()).await;
            }
        }

        let prepared = tokio::select! {
            biased;
            _ = token.cancelled() => None,
            result = async {
                self.ensure_history(&cell).await.map_err(|e| e.to_string())?;
                self.ensure_prompt(&cell).await.map_err(|e| e.to_string())?;
                self.deps.models.info(&model_choice.model).await.map_err(|e| e.message)
            } => Some(result),
        };
        let info = match prepared.filter(|_| !token.is_cancelled()) {
            Some(Ok(info)) => info,
            other => {
                let error = other.and_then(Result::err);
                return self.finish_without_turn(
                    &cell,
                    id,
                    turn,
                    parts,
                    &model_choice,
                    command,
                    error,
                );
            }
        };

        let (settings, system, tools, engine_state_in) = {
            let data = cell.data.lock().unwrap();
            let prompt = data.prompt.expect_ready();
            (
                data.settings.clone(),
                prompt.system.clone(),
                prompt.tools.clone(),
                data.engine_state.clone(),
            )
        };
        let resolved_model = gakode_policy::resolved(&settings.config, info, &model_choice);

        // TurnStarted must be logged before the turn's first Message, and a store failure here
        // must fail the turn visibly rather than silently dropping it.
        if self
            .append_or_fail(
                &cell,
                id,
                LogBody::TurnStarted {
                    turn: turn.clone(),
                    model: model_choice.model.clone(),
                    variant: model_choice.variant.clone(),
                    command,
                },
            )
            .is_none()
        {
            self.refresh_summaries();
            return TurnDone {
                turn,
                outcome: TurnOutcome::Failed {
                    message: "store append failed".into(),
                },
            };
        }

        if !parts.is_empty() {
            // Title of a new chat from the first message, when none was given: only for a
            // genuine first user send on a primary chat, not sub-agent chats (already titled
            // at creation) or follow-ups.
            let derive_title = {
                let data = cell.data.lock().unwrap();
                !follow_up
                    && is_primary
                    && data.history.expect_loaded().is_empty()
                    && data.title.is_empty()
            };
            if derive_title && let Some(title) = derive_title_from_parts(&parts) {
                cell.data.lock().unwrap().title = title.clone();
                let _ = self.append(
                    id,
                    LogBody::Changed {
                        change: ChatChange::Title { title },
                    },
                );
            }

            let message = Message {
                role: Role::User,
                parts,
            };
            cell.data
                .lock()
                .unwrap()
                .history
                .push_if_loaded(message.clone());
            if self
                .append_or_fail(
                    &cell,
                    id,
                    LogBody::Message {
                        turn: turn.clone(),
                        message,
                    },
                )
                .is_none()
            {
                let _ = self.append(
                    id,
                    LogBody::TurnFinished {
                        turn: turn.clone(),
                        outcome: FinishKind::Failed,
                        error: Some("store append failed".into()),
                    },
                );
                self.refresh_summaries();
                return TurnDone {
                    turn,
                    outcome: TurnOutcome::Failed {
                        message: "store append failed".into(),
                    },
                };
            }
        }

        let ctx = {
            let data = cell.data.lock().unwrap();
            let kind = if data.id == data.root_chat {
                ChatKind::Primary
            } else {
                ChatKind::Sub
            };
            ToolCtx {
                project: data.project.clone(),
                root: data.root.clone(),
                chat: data.id.clone(),
                root_chat: data.root_chat.clone(),
                turn: turn.clone(),
                kind,
                agent: data.agent.clone(),
                profile: data.profile.clone(),
                follow_up_active: follow_up,
                settings: data.settings.clone(),
            }
        };
        let history = {
            let data = cell.data.lock().unwrap();
            prepare_history(data.history.expect_loaded(), &settings)
        };
        let input = TurnInput {
            ctx,
            system,
            tools,
            history,
            model: resolved_model.clone(),
            // Only a user message in a primary, non-follow-up turn is User; sub-agent turns
            // and follow-ups are Agent-initiated (this affects billing).
            initiator: if !follow_up && is_primary {
                Initiator::User
            } else {
                Initiator::Agent
            },
            engine_state: engine_state_in,
        };
        let engine = match engine_kind {
            EngineKind::Native => self.deps.engines.native.clone(),
            EngineKind::ClaudeCode => self.deps.engines.claude.clone(),
        };
        let gateway = self.deps.gateway.clone();
        let (events_tx, mut events_rx) = mpsc::channel(256);
        let run_token = token.clone();
        let join = tokio::spawn(async move {
            if run_token.is_cancelled() {
                return TurnOutcome::Cancelled;
            }
            engine.run_turn(input, gateway, events_tx, run_token).await
        });

        let meta = TurnMeta {
            price: resolved_model.info.price.clone(),
            context_cap: resolved_model.info.context_tokens,
        };
        let mut store_failed = false;
        while let Some(ev) = events_rx.recv().await {
            let (store_ok, needs_refresh) = self.apply_event(&cell, id, &turn, &meta, ev);
            if !store_ok {
                store_failed = true;
                token.cancel();
            }
            if needs_refresh {
                self.refresh_summaries();
            }
        }
        let mut outcome = join.await.unwrap_or(TurnOutcome::Failed {
            message: "engine task panicked".into(),
        });
        if store_failed {
            outcome = TurnOutcome::Failed {
                message: "store append failed".into(),
            };
        }

        let mut follow_up_text: Option<String> = None;
        if matches!(outcome, TurnOutcome::Completed)
            && is_primary
            && !token.is_cancelled()
            && let Some(text) = self
                .run_post_request_hook(&cell, id, follow_up, token.clone())
                .await
            && !follow_up
            && !token.is_cancelled()
        {
            follow_up_text = Some(text);
        }

        let (finish, error) = match &outcome {
            TurnOutcome::Completed => (FinishKind::Completed, None),
            TurnOutcome::Cancelled => (FinishKind::Cancelled, None),
            TurnOutcome::Failed { message } => (FinishKind::Failed, Some(message.clone())),
        };
        let _ = self.append(
            id,
            LogBody::TurnFinished {
                turn: turn.clone(),
                outcome: finish,
                error: error.clone(),
            },
        );

        let pending_compaction = {
            let mut data = cell.data.lock().unwrap();
            Self::retire_turn(&mut data, follow_up_text);
            data.step = None;
            data.running_calls.clear();
            data.rate_limit_until = None;
            data.updated = now_ms();
            if let TurnOutcome::Failed { message } = &outcome {
                data.state = ChatState::Failed {
                    message: message.clone(),
                };
            }
            data.pending_compaction.take()
        };
        if let Some(summary) = pending_compaction {
            let _ = self.apply_compaction(id, summary);
        }

        self.refresh_summaries();
        TurnDone {
            turn,
            outcome: clone_outcome(&outcome),
        }
    }

    pub(crate) fn retire_turn(data: &mut crate::chat::ChatData, follow_up: Option<String>) {
        if let Some(token) = data.cancel.take()
            && !token.is_cancelled()
            && let Some(text) = follow_up
        {
            data.queue.push_front(Queued {
                id: crate::chat::next_queue_id(),
                parts: vec![Part::Text { text }],
                follow_up: true,
                command: None,
                parent_cancel: None,
                done: None,
                run: None,
            });
        }
    }

    /// Logs TurnStarted, the user's message (if any) and TurnFinished for a turn that never
    /// reached the engine (cancelled while waiting for the project, or ensure_prompt failed),
    /// so the message is never silently dropped.
    #[allow(clippy::too_many_arguments)]
    fn finish_without_turn(
        &self,
        cell: &Arc<ChatCell>,
        id: &ChatId,
        turn: TurnId,
        parts: Vec<Part>,
        model_choice: &ModelChoice,
        command: Option<String>,
        error: Option<String>,
    ) -> TurnDone {
        let finish = if error.is_some() {
            FinishKind::Failed
        } else {
            FinishKind::Cancelled
        };
        let _ = self.append(
            id,
            LogBody::TurnStarted {
                turn: turn.clone(),
                model: model_choice.model.clone(),
                variant: model_choice.variant.clone(),
                command,
            },
        );
        if !parts.is_empty() {
            let message = Message {
                role: Role::User,
                parts,
            };
            cell.data
                .lock()
                .unwrap()
                .history
                .push_if_loaded(message.clone());
            let _ = self.append(
                id,
                LogBody::Message {
                    turn: turn.clone(),
                    message,
                },
            );
        }
        let _ = self.append(
            id,
            LogBody::TurnFinished {
                turn: turn.clone(),
                outcome: finish,
                error: error.clone(),
            },
        );
        {
            let mut data = cell.data.lock().unwrap();
            data.cancel = None;
            data.running_calls.clear();
            if let Some(message) = &error {
                data.state = ChatState::Failed {
                    message: message.clone(),
                };
            }
        }
        self.refresh_summaries();
        let outcome = match error {
            Some(message) => TurnOutcome::Failed { message },
            None => TurnOutcome::Cancelled,
        };
        TurnDone { turn, outcome }
    }

    /// Shared by the public `compact()` and the proactive pre-turn compaction (native engine,
    /// 80% of a known context size): builds a TurnInput the same way a real turn would and
    /// calls `TurnEngine::compact`, showing `Compacting` meanwhile and restoring the previous
    /// state afterwards.
    pub(crate) async fn run_compaction(
        &self,
        cell: &Arc<ChatCell>,
        chat: &ChatId,
        cancel: CancellationToken,
    ) -> Result<(), ServiceError> {
        // Never between this and the `expect_ready()` below: ensure_history must finish before
        // ensure_prompt starts, with nothing else awaited in between.
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(ServiceError::Failed { message: "cancelled".into() }),
            r = self.ensure_history(cell) => r,
        }?;
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(ServiceError::Failed { message: "cancelled".into() }),
            r = self.ensure_prompt(cell) => r,
        }?;
        let (ctx, system, tools, history, model_choice, engine, settings) = {
            let data = cell.data.lock().unwrap();
            let prompt = data.prompt.expect_ready();
            let kind = if data.id == data.root_chat {
                ChatKind::Primary
            } else {
                ChatKind::Sub
            };
            let ctx = ToolCtx {
                project: data.project.clone(),
                root: data.root.clone(),
                chat: data.id.clone(),
                root_chat: data.root_chat.clone(),
                turn: TurnId::new(),
                kind,
                agent: data.agent.clone(),
                profile: data.profile.clone(),
                follow_up_active: false,
                settings: data.settings.clone(),
            };
            let engine = match data.engine {
                EngineKind::Native => self.deps.engines.native.clone(),
                EngineKind::ClaudeCode => self.deps.engines.claude.clone(),
            };
            (
                ctx,
                prompt.system.clone(),
                prompt.tools.clone(),
                data.history.expect_loaded().to_vec(),
                ModelChoice {
                    model: data.model.clone(),
                    variant: data.variant.clone(),
                },
                engine,
                data.settings.clone(),
            )
        };
        let info = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(ServiceError::Failed { message: "cancelled".into() }),
            r = self.deps.models.info(&model_choice.model) => {
                r.map_err(|e| ServiceError::Failed { message: e.message })
            }
        }?;
        let resolved_model = gakode_policy::resolved(&settings.config, info, &model_choice);
        let input = TurnInput {
            ctx,
            system,
            tools,
            history: prepare_history(&history, &settings),
            model: resolved_model,
            initiator: Initiator::User,
            engine_state: None,
        };
        let previous = {
            let mut d = cell.data.lock().unwrap();
            std::mem::replace(&mut d.state, ChatState::Compacting)
        };
        let result = engine.compact(input, cancel.clone()).await;
        let outcome = match result {
            _ if cancel.is_cancelled() => Err(ServiceError::Failed {
                message: "cancelled".into(),
            }),
            Ok(summary) => self.apply_compaction(chat, summary),
            Err(e) => {
                if matches!(e.kind, gakode_contracts::ModelErrorKind::Cancelled) {
                    cancel.cancel();
                }
                Err(ServiceError::Failed { message: e.message })
            }
        };
        cell.data.lock().unwrap().state = previous;
        outcome
    }

    /// Sends `AgentProgress` to the parent chat named by a sub-agent's `agent_run`, with no
    /// child lock held (the caller has already released it by the time this runs).
    fn publish_agent_progress(&self, progress: Option<AgentProgressUpdate>) {
        if let Some(((parent_chat, call), steps, context_used, context_limit)) = progress {
            self.publish(
                &parent_chat,
                LiveEvent::AgentProgress {
                    call,
                    steps,
                    context_used,
                    context_limit,
                },
            );
        }
    }

    /// Returns `(store_ok, needs_refresh)`. `needs_refresh` is false for the high-frequency
    /// delta events unless they change something `ChatSummary` actually exposes (a cleared
    /// stale rate limit, or the first delta that moves the state into Responding), so many
    /// consecutive text deltas do not flood `watch()` with unchanged summaries.
    fn apply_event(
        &self,
        cell: &Arc<ChatCell>,
        chat: &ChatId,
        turn: &TurnId,
        meta: &TurnMeta,
        ev: TurnEvent,
    ) -> (bool, bool) {
        match ev {
            TurnEvent::StepStarted { .. } => {
                let mut d = cell.data.lock().unwrap();
                d.state = ChatState::Thinking;
                d.rate_limit_until = None;
                (true, true)
            }
            TurnEvent::StepRestarted { .. } => {
                let had_rate_limit = {
                    let mut d = cell.data.lock().unwrap();
                    let had = d.rate_limit_until.is_some();
                    d.live_text.clear();
                    d.live_reasoning.clear();
                    d.rate_limit_until = None;
                    had
                };
                let _ = cell.push.send(ChatPush::Live {
                    event: LiveEvent::StepReset,
                });
                (true, had_rate_limit)
            }
            TurnEvent::TextDelta { text } => {
                let needs_refresh = {
                    let mut d = cell.data.lock().unwrap();
                    let was_responding = matches!(d.state, ChatState::Responding);
                    let had_rate_limit = d.rate_limit_until.is_some();
                    d.live_text.push_str(&text);
                    d.state = ChatState::Responding;
                    d.rate_limit_until = None;
                    !was_responding || had_rate_limit
                };
                let _ = cell.push.send(ChatPush::Live {
                    event: LiveEvent::TextDelta { text },
                });
                (true, needs_refresh)
            }
            TurnEvent::ReasoningDelta { text } => {
                let had_rate_limit = {
                    let mut d = cell.data.lock().unwrap();
                    let had = d.rate_limit_until.is_some();
                    d.live_reasoning.push_str(&text);
                    d.rate_limit_until = None;
                    had
                };
                let _ = cell.push.send(ChatPush::Live {
                    event: LiveEvent::ReasoningDelta { text },
                });
                (true, had_rate_limit)
            }
            TurnEvent::ToolCallDelta { name, json } => {
                let had_rate_limit = {
                    let mut d = cell.data.lock().unwrap();
                    let had = d.rate_limit_until.is_some();
                    d.rate_limit_until = None;
                    had
                };
                let _ = cell.push.send(ChatPush::Live {
                    event: LiveEvent::ToolCallDelta { name, json },
                });
                (true, had_rate_limit)
            }
            TurnEvent::Committed { message } => {
                let agent_progress = {
                    let mut d = cell.data.lock().unwrap();
                    d.history.push_if_loaded(message.clone());
                    d.live_text.clear();
                    d.live_reasoning.clear();
                    d.updated = now_ms();
                    d.rate_limit_until = None;
                    // A User message carrying ToolOutput parts resolves the matching
                    // ToolRunning calls; step/state fall back to Thinking only once every
                    // parallel call has a result (WaitingAgents ends the same way).
                    if matches!(message.role, Role::User) {
                        let resolved: Vec<_> = message
                            .parts
                            .iter()
                            .filter_map(|p| match p {
                                Part::ToolOutput { call_id, .. } => Some(call_id.clone()),
                                _ => None,
                            })
                            .collect();
                        if !resolved.is_empty() {
                            d.running_calls.retain(|(id, _, _)| !resolved.contains(id));
                            let last = d
                                .running_calls
                                .last()
                                .map(|(_, detail, spawn)| (detail.clone(), *spawn));
                            match last {
                                Some((detail, spawn)) => {
                                    d.step = Some(detail);
                                    d.state = if spawn {
                                        ChatState::WaitingAgents
                                    } else {
                                        ChatState::Tool
                                    };
                                }
                                None => {
                                    d.step = None;
                                    d.state = ChatState::Thinking;
                                }
                            }
                        }
                    }
                    // A step is one committed model message that contains a tool call.
                    if matches!(message.role, Role::Assistant)
                        && message
                            .parts
                            .iter()
                            .any(|p| matches!(p, Part::ToolCall { .. }))
                    {
                        d.steps += 1;
                        d.agent_run
                            .clone()
                            .map(|run| (run, d.steps, d.context_tokens, d.context_limit))
                    } else {
                        None
                    }
                };
                let store_ok = self
                    .append_or_fail(
                        cell,
                        chat,
                        LogBody::Message {
                            turn: turn.clone(),
                            message,
                        },
                    )
                    .is_some();
                self.publish_agent_progress(agent_progress);
                (store_ok, true)
            }
            TurnEvent::Usage {
                usage,
                cost_usd,
                context_tokens,
            } => {
                let computed_cost = cost_usd.or_else(|| {
                    meta.price
                        .as_ref()
                        .map(|p| gakode_contracts::cost(&usage, p))
                });
                let agent_progress = {
                    let mut d = cell.data.lock().unwrap();
                    d.usage.input += usage.input;
                    d.usage.output += usage.output;
                    d.usage.cache_read += usage.cache_read;
                    d.usage.cache_write += usage.cache_write;
                    if let Some(c) = computed_cost {
                        d.cost_usd = Some(d.cost_usd.unwrap_or(0.0) + c);
                        // R-8: the engine's own cost (e.g. Claude Code) is an estimate; a cost
                        // we computed from a configured price is not.
                        d.cost_estimated = cost_usd.is_some();
                    }
                    if let Some(tokens) = context_tokens {
                        d.context_tokens = Some(tokens);
                        d.context_limit = meta.context_cap.map(|cap| cap as u64);
                        if let Some(cap) = meta.context_cap
                            && cap > 0
                        {
                            let pct = ((tokens as f64 / cap as f64) * 100.0)
                                .round()
                                .clamp(0.0, 100.0) as u8;
                            d.context_percent = Some(pct);
                        }
                    }
                    d.updated = now_ms();
                    d.agent_run
                        .clone()
                        .map(|run| (run, d.steps, d.context_tokens, d.context_limit))
                };
                self.publish_agent_progress(agent_progress);
                // The log must hold the cost we actually used, not the engine's raw (often
                // None) field, or the cost is lost after a restart.
                let _ = self.append(
                    chat,
                    LogBody::Usage {
                        turn: turn.clone(),
                        usage,
                        cost_usd: computed_cost,
                        context_tokens,
                    },
                );
                (true, true)
            }
            TurnEvent::RateLimit { limit } => {
                if let Some(until) = limit.resets_at {
                    cell.data.lock().unwrap().rate_limit_until = Some(until);
                }
                let _ = cell.push.send(ChatPush::Live {
                    event: LiveEvent::RateLimit { limit },
                });
                (true, true)
            }
            TurnEvent::EngineState { state } => {
                cell.data.lock().unwrap().engine_state = Some(state.clone());
                let _ = self.append(chat, LogBody::EngineState { state });
                (true, false)
            }
            TurnEvent::Compacted { summary } => {
                {
                    let mut d = cell.data.lock().unwrap();
                    d.history = History::Loaded(vec![Message {
                        role: Role::User,
                        parts: vec![Part::Text {
                            text: summary.clone(),
                        }],
                    }]);
                    d.prompt = PromptSlot::Missing;
                    d.engine_state = None;
                }
                let _ = self.append(chat, LogBody::Compaction { summary });
                (true, true)
            }
            TurnEvent::Notice { text } => {
                let _ = self.append(chat, LogBody::Notice { text });
                (true, false)
            }
        }
    }

    async fn run_post_request_hook(
        &self,
        cell: &Arc<ChatCell>,
        chat: &ChatId,
        follow_up_active: bool,
        cancel: CancellationToken,
    ) -> Option<String> {
        let (project, agent, root_chat, parent) = {
            let d = cell.data.lock().unwrap();
            (
                d.project.clone(),
                d.agent.clone(),
                d.root_chat.clone(),
                d.parent.clone(),
            )
        };
        let input = HookInput {
            session_id: project.as_str().to_string(),
            chat_id: chat.as_str().to_string(),
            parent_chat_id: parent.map(|p| p.as_str().to_string()),
            agent,
            tool: None,
            tool_name: None,
            server: None,
            tool_call_id: None,
            tool_input: None,
            tool_response: None,
            follow_up_active,
        };
        let resp = self
            .deps
            .projects
            .worker(
                &project,
                gakode_contracts::WorkerRequest::Hooks {
                    kind: HookKind::PostRequest,
                    input,
                },
                None,
                cancel,
            )
            .await;
        let outcome = match resp {
            Ok(gakode_contracts::WorkerResponse::Hooks { outcome }) => outcome,
            _ => return None,
        };
        for text in outcome.notices.into_iter().chain(outcome.system_messages) {
            let _ = self.append(&root_chat, LogBody::Notice { text });
        }
        outcome.follow_up
    }
}

fn derive_title_from_parts(parts: &[Part]) -> Option<String> {
    let text = parts.iter().find_map(|p| match p {
        Part::Text { text } => Some(text.as_str()),
        _ => None,
    })?;
    let first_line = text.lines().next().unwrap_or("").trim();
    if first_line.is_empty() {
        return None;
    }
    Some(first_line.chars().take(60).collect())
}
