use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{FutureExt, StreamExt};
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use gakode_contracts::{
    COMPACT_PROMPT, Initiator, Message, ModelClient, ModelError, ModelErrorKind, ModelEvent,
    ModelRegistry, ModelRequest, Part, ResolvedModel, Role, StopReason, ToolCall, ToolCtx,
    ToolGateway, ToolResult, ToolSpec, ToolStatus, TurnEngine, TurnEvent, TurnInput, TurnOutcome,
};

const MAX_ATTEMPTS: u32 = 4;
const DEFAULT_RETRY_DELAY_MS: u64 = 20;
/// How long a cancelled turn waits for a tool call before giving up on a gateway that
/// ignores its cancellation token and synthesising a Cancelled result instead.
const CANCEL_GRACE: Duration = Duration::from_millis(500);
/// A slow or closed events receiver must never block the turn forever; events are
/// best-effort beyond this bound.
const EVENTS_SEND_TIMEOUT: Duration = Duration::from_millis(300);

async fn send_event(events: &mpsc::Sender<TurnEvent>, event: TurnEvent) {
    let _ = tokio::time::timeout(EVENTS_SEND_TIMEOUT, events.send(event)).await;
}

pub struct NativeEngine {
    models: Arc<dyn ModelRegistry>,
}

impl NativeEngine {
    pub fn new(models: Arc<dyn ModelRegistry>) -> Self {
        Self { models }
    }

    async fn classify_retry(
        &self,
        err: ModelError,
        attempt: u32,
        streamed_text: bool,
        events: &mpsc::Sender<TurnEvent>,
        step: u32,
        cancel: &CancellationToken,
    ) -> Result<(), StepFailure> {
        let retry_after_ms = match &err.kind {
            ModelErrorKind::RateLimited { retry_after_ms } => *retry_after_ms,
            _ => None,
        };
        match err.kind {
            ModelErrorKind::Cancelled => return Err(StepFailure::Cancelled),
            ModelErrorKind::ContextTooLong => return Err(StepFailure::ContextTooLong),
            ModelErrorKind::Overloaded
            | ModelErrorKind::RateLimited { .. }
            | ModelErrorKind::Network
            | ModelErrorKind::Truncated => {}
            ModelErrorKind::Auth | ModelErrorKind::InvalidRequest | ModelErrorKind::Unsupported => {
                return Err(StepFailure::Failed(err.message));
            }
        }
        if attempt >= MAX_ATTEMPTS {
            return Err(StepFailure::Failed(err.message));
        }
        if streamed_text {
            send_event(events, TurnEvent::StepRestarted { step }).await;
        }
        let delay = Duration::from_millis(
            retry_after_ms.unwrap_or(DEFAULT_RETRY_DELAY_MS * attempt as u64),
        );
        tokio::select! {
            _ = tokio::time::sleep(delay) => Ok(()),
            _ = cancel.cancelled() => Err(StepFailure::Cancelled),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_model_step(
        &self,
        client: &Arc<dyn ModelClient>,
        system: &Arc<str>,
        tools: &Arc<[ToolSpec]>,
        history: &[Message],
        model: &ResolvedModel,
        initiator: Initiator,
        cache_key: &str,
        events: &mpsc::Sender<TurnEvent>,
        cancel: &CancellationToken,
        step: u32,
    ) -> Result<StepResult, StepFailure> {
        let mut attempt: u32 = 0;
        loop {
            attempt += 1;
            if cancel.is_cancelled() {
                return Err(StepFailure::Cancelled);
            }
            let req = ModelRequest {
                model: model.info.model.model.clone(),
                system: system.clone(),
                messages: history.to_vec(),
                tools: tools.clone(),
                max_output_tokens: model.info.max_output_tokens,
                effort: model.effort.clone(),
                extra: model.extra.clone(),
                cache_key: cache_key.to_string(),
                initiator,
            };
            let stream_result = tokio::select! {
                res = client.stream(req, cancel.clone()) => res,
                _ = cancel.cancelled() => return Err(StepFailure::Cancelled),
            };
            let mut stream = match stream_result {
                Ok(s) => s,
                Err(err) => {
                    self.classify_retry(err, attempt, false, events, step, cancel)
                        .await?;
                    continue;
                }
            };

            let mut parts = Vec::new();
            let mut streamed_text = false;
            let mut context_tokens = None;
            let mut stop: Option<StopReason> = None;
            let mut failure = None;
            // An OpenAI-compatible server may repeat a tool call's name on every delta for
            // its index; only the first one for an index is forwarded, so the preparing line
            // is shown once per call rather than once per chunk.
            let mut named_tool_indices = std::collections::HashSet::new();

            loop {
                let item = tokio::select! {
                    item = stream.next() => item,
                    _ = cancel.cancelled() => return Err(StepFailure::Cancelled),
                };
                let Some(item) = item else { break };
                match item {
                    Ok(ModelEvent::TextDelta { text, .. }) => {
                        streamed_text = true;
                        send_event(events, TurnEvent::TextDelta { text }).await;
                    }
                    Ok(ModelEvent::ReasoningDelta { text, .. }) => {
                        streamed_text = true;
                        send_event(events, TurnEvent::ReasoningDelta { text }).await;
                    }
                    Ok(ModelEvent::ToolCallDelta { index, name, json }) => {
                        streamed_text = true;
                        let name = if named_tool_indices.insert(index) {
                            name.unwrap_or_default()
                        } else {
                            String::new()
                        };
                        send_event(events, TurnEvent::ToolCallDelta { name, json }).await;
                    }
                    Ok(ModelEvent::PartDone { part, .. }) => parts.push(part),
                    Ok(ModelEvent::Usage { usage }) => {
                        let total =
                            usage.input + usage.cache_read + usage.cache_write + usage.output;
                        context_tokens = Some(total);
                        send_event(
                            events,
                            TurnEvent::Usage {
                                usage,
                                cost_usd: None,
                                context_tokens: Some(total),
                            },
                        )
                        .await;
                    }
                    Ok(ModelEvent::RateLimit { limit }) => {
                        send_event(events, TurnEvent::RateLimit { limit }).await;
                    }
                    Ok(ModelEvent::Stop { reason }) => {
                        stop = Some(reason);
                        break;
                    }
                    Err(err) => {
                        failure = Some(err);
                        break;
                    }
                }
            }

            if let Some(err) = failure {
                self.classify_retry(err, attempt, streamed_text, events, step, cancel)
                    .await?;
                continue;
            }

            let stop = match stop {
                Some(s) => s,
                None => {
                    return Err(StepFailure::Failed(
                        "model stream ended without a stop event".into(),
                    ));
                }
            };

            return Ok(StepResult {
                parts,
                context_tokens,
                stop,
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn summarize(
        &self,
        client: &Arc<dyn ModelClient>,
        system: Arc<str>,
        tools: Arc<[ToolSpec]>,
        model: &ResolvedModel,
        cache_key: String,
        mut history: Vec<Message>,
        cancel: CancellationToken,
        events: Option<&mpsc::Sender<TurnEvent>>,
    ) -> Result<String, ModelError> {
        history.push(Message {
            role: Role::User,
            parts: vec![Part::Text {
                text: COMPACT_PROMPT.to_string(),
            }],
        });
        let req = ModelRequest {
            model: model.info.model.model.clone(),
            system,
            messages: history,
            tools,
            max_output_tokens: model.info.max_output_tokens,
            effort: model.effort.clone(),
            extra: model.extra.clone(),
            cache_key,
            initiator: Initiator::Agent,
        };
        let mut stream = tokio::select! {
            res = client.stream(req, cancel.clone()) => res?,
            _ = cancel.cancelled() => return Err(cancelled_error()),
        };
        let mut summary = String::new();
        loop {
            let item = tokio::select! {
                item = stream.next() => item,
                _ = cancel.cancelled() => return Err(cancelled_error()),
            };
            let Some(item) = item else { break };
            match item? {
                ModelEvent::TextDelta { text, .. } => summary.push_str(&text),
                ModelEvent::PartDone {
                    part: Part::Text { text },
                    ..
                } => summary = text,
                ModelEvent::Usage { usage } => {
                    if let Some(events) = events {
                        let total =
                            usage.input + usage.cache_read + usage.cache_write + usage.output;
                        send_event(
                            events,
                            TurnEvent::Usage {
                                usage,
                                cost_usd: None,
                                context_tokens: Some(total),
                            },
                        )
                        .await;
                    }
                }
                ModelEvent::Stop { .. } => break,
                _ => {}
            }
        }
        Ok(summary)
    }
}

fn cancelled_error() -> ModelError {
    ModelError {
        kind: ModelErrorKind::Cancelled,
        status: None,
        message: "the turn was cancelled".into(),
    }
}

fn cancelled_tool_result() -> ToolResult {
    ToolResult {
        status: ToolStatus::Cancelled,
        content: Vec::new(),
        display: None,
    }
}

struct StepResult {
    parts: Vec<Part>,
    context_tokens: Option<u64>,
    stop: StopReason,
}

enum StepFailure {
    Cancelled,
    ContextTooLong,
    Failed(String),
}

async fn run_tool_calls(
    gateway: &Arc<dyn ToolGateway>,
    ctx: &Arc<ToolCtx>,
    calls: Vec<ToolCall>,
    cancel: &CancellationToken,
) -> Vec<Part> {
    struct PendingCall {
        call_id: gakode_core::CallId,
        provider_id: String,
    }

    let mut pending = Vec::with_capacity(calls.len());
    let mut tasks = tokio::task::JoinSet::new();
    for (index, call) in calls.into_iter().enumerate() {
        let gateway = Arc::clone(gateway);
        let ctx = Arc::clone(ctx);
        let cancel_for_call = cancel.clone();
        pending.push(PendingCall {
            call_id: call.id.clone(),
            provider_id: call.provider_id.clone(),
        });
        tasks.spawn(async move {
            let result = std::panic::AssertUnwindSafe(gateway.call(&ctx, call, cancel_for_call))
                .catch_unwind()
                .await;
            (index, result)
        });
    }

    let mut results: Vec<Option<ToolResult>> = vec![None; pending.len()];
    let mut remaining = pending.len();
    let mut cancel_deadline: Option<Instant> = None;

    while remaining > 0 {
        if let Some(deadline) = cancel_deadline {
            if Instant::now() >= deadline {
                break;
            }
            let sleep = tokio::time::sleep_until(deadline);
            tokio::pin!(sleep);
            tokio::select! {
                joined = tasks.join_next() => {
                    let Some(joined) = joined else { break; };
                    if let Ok((index, call_result)) = joined
                        && results[index].is_none()
                    {
                        let result = match call_result {
                            Ok(result) => result,
                            Err(_) => ToolResult::error("the tool call panicked"),
                        };
                        results[index] = Some(result);
                        remaining -= 1;
                    }
                }
                _ = &mut sleep => break,
            }
        } else {
            tokio::select! {
                joined = tasks.join_next() => {
                    let Some(joined) = joined else { break; };
                    if let Ok((index, call_result)) = joined
                        && results[index].is_none()
                    {
                        let result = match call_result {
                            Ok(result) => result,
                            Err(_) => ToolResult::error("the tool call panicked"),
                        };
                        results[index] = Some(result);
                        remaining -= 1;
                    }
                }
                _ = cancel.cancelled() => {
                    cancel_deadline = Some(Instant::now() + CANCEL_GRACE);
                }
            }
        }
    }

    if remaining > 0 {
        tasks.abort_all();
    }

    pending
        .into_iter()
        .zip(results)
        .map(|(call, result)| Part::ToolOutput {
            call_id: call.call_id,
            provider_id: call.provider_id,
            result: result.unwrap_or_else(cancelled_tool_result),
        })
        .collect()
}

#[async_trait]
impl TurnEngine for NativeEngine {
    async fn run_turn(
        &self,
        input: TurnInput,
        gateway: Arc<dyn ToolGateway>,
        events: mpsc::Sender<TurnEvent>,
        cancel: CancellationToken,
    ) -> TurnOutcome {
        let TurnInput {
            ctx,
            system,
            tools,
            history,
            model,
            initiator,
            engine_state: _,
        } = input;
        let ctx = Arc::new(ctx);
        let cache_key = ctx.chat.as_str().to_string();

        let client = match self.models.client(&model.info.model).await {
            Ok(c) => c,
            Err(e) => return TurnOutcome::Failed { message: e.message },
        };

        let mut history = history;
        let mut compacted_this_turn = false;
        let mut step_no: u32 = 0;

        loop {
            if cancel.is_cancelled() {
                return TurnOutcome::Cancelled;
            }
            step_no += 1;
            send_event(&events, TurnEvent::StepStarted { step: step_no }).await;
            let step_initiator = if step_no == 1 {
                initiator
            } else {
                Initiator::Agent
            };

            let step = loop {
                match self
                    .run_model_step(
                        &client,
                        &system,
                        &tools,
                        &history,
                        &model,
                        step_initiator,
                        &cache_key,
                        &events,
                        &cancel,
                        step_no,
                    )
                    .await
                {
                    Ok(s) => break s,
                    Err(StepFailure::Cancelled) => return TurnOutcome::Cancelled,
                    Err(StepFailure::Failed(message)) => return TurnOutcome::Failed { message },
                    Err(StepFailure::ContextTooLong) => {
                        if compacted_this_turn {
                            return TurnOutcome::Failed {
                                message: "context too long after compaction".into(),
                            };
                        }
                        compacted_this_turn = true;
                        match self
                            .summarize(
                                &client,
                                system.clone(),
                                tools.clone(),
                                &model,
                                cache_key.clone(),
                                history.clone(),
                                cancel.clone(),
                                Some(&events),
                            )
                            .await
                        {
                            Ok(summary) => {
                                send_event(
                                    &events,
                                    TurnEvent::Compacted {
                                        summary: summary.clone(),
                                    },
                                )
                                .await;
                                history = vec![Message {
                                    role: Role::User,
                                    parts: vec![Part::Text { text: summary }],
                                }];
                                continue;
                            }
                            Err(e) => {
                                if cancel.is_cancelled() {
                                    return TurnOutcome::Cancelled;
                                }
                                return TurnOutcome::Failed { message: e.message };
                            }
                        }
                    }
                }
            };

            let calls: Vec<ToolCall> = step
                .parts
                .iter()
                .filter_map(|p| match p {
                    Part::ToolCall { call } => Some(call.clone()),
                    _ => None,
                })
                .collect();

            let notice: Option<&'static str> = match step.stop {
                StopReason::MaxTokens => {
                    Some("the model's response was cut off at the output limit")
                }
                StopReason::Refusal => Some("the model refused to continue"),
                _ if calls.is_empty() && step.parts.is_empty() => {
                    Some("the model returned an empty response")
                }
                _ => None,
            };

            // An incomplete or refused step never commits a tool call that was never run,
            // so history never holds a ToolCall without a matching output.
            let committable_parts: Vec<Part> = if notice.is_some() {
                step.parts
                    .into_iter()
                    .filter(|p| !matches!(p, Part::ToolCall { .. }))
                    .collect()
            } else {
                step.parts
            };

            if !committable_parts.is_empty() {
                let assistant_message = Message {
                    role: Role::Assistant,
                    parts: committable_parts,
                };
                send_event(
                    &events,
                    TurnEvent::Committed {
                        message: assistant_message.clone(),
                    },
                )
                .await;
                history.push(assistant_message);
            }

            if let Some(text) = notice {
                send_event(&events, TurnEvent::Notice { text: text.into() }).await;
                return TurnOutcome::Completed;
            }

            if calls.is_empty() {
                return TurnOutcome::Completed;
            }

            let outputs = run_tool_calls(&gateway, &ctx, calls, &cancel).await;
            let user_message = Message {
                role: Role::User,
                parts: outputs,
            };
            send_event(
                &events,
                TurnEvent::Committed {
                    message: user_message.clone(),
                },
            )
            .await;
            history.push(user_message);

            if cancel.is_cancelled() {
                return TurnOutcome::Cancelled;
            }

            if !compacted_this_turn
                && let (Some(limit), Some(used)) = (model.info.context_tokens, step.context_tokens)
                && used as f64 >= 0.8 * limit as f64
            {
                compacted_this_turn = true;
                if let Ok(summary) = self
                    .summarize(
                        &client,
                        system.clone(),
                        tools.clone(),
                        &model,
                        cache_key.clone(),
                        history.clone(),
                        cancel.clone(),
                        Some(&events),
                    )
                    .await
                {
                    send_event(
                        &events,
                        TurnEvent::Compacted {
                            summary: summary.clone(),
                        },
                    )
                    .await;
                    history = vec![Message {
                        role: Role::User,
                        parts: vec![Part::Text { text: summary }],
                    }];
                }
            }
        }
    }

    async fn compact(
        &self,
        input: TurnInput,
        cancel: CancellationToken,
    ) -> Result<String, ModelError> {
        let client = self.models.client(&input.model.info.model).await?;
        let cache_key = input.ctx.chat.as_str().to_string();
        self.summarize(
            &client,
            input.system,
            input.tools,
            &input.model,
            cache_key,
            input.history,
            cancel,
            None,
        )
        .await
    }
}
