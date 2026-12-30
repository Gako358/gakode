use std::collections::{HashMap, VecDeque};
use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use futures_util::{Stream, StreamExt};
use gakode_contracts::{
    Message, ModelClient, ModelError, ModelErrorKind, ModelEvent, ModelRequest, ModelStream,
    Opaque, Part, RequestAuth, Role, StopReason, ToolCall, ToolSpec, Usage,
};
use gakode_core::CallId;
use gakode_wire::SseEvent;
use gakode_wire::http::Http;
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use crate::support::{classify_api_error, opaque_matches, post_with_retry, tool_result_text};

const TEXT_INDEX: u32 = 0;
const REASONING_INDEX: u32 = 1;
const TOOL_INDEX_OFFSET: u32 = 2;

pub struct ChatCompletions {
    http: Http,
    provider: String,
    auth: Arc<dyn RequestAuth>,
}

impl ChatCompletions {
    pub fn new(http: Http, provider: String, auth: Arc<dyn RequestAuth>) -> Self {
        Self {
            http,
            provider,
            auth,
        }
    }
}

#[async_trait]
impl ModelClient for ChatCompletions {
    async fn stream(
        &self,
        req: ModelRequest,
        cancel: CancellationToken,
    ) -> Result<ModelStream, ModelError> {
        let has_images = req
            .messages
            .iter()
            .any(|m| m.parts.iter().any(|p| matches!(p, Part::Image { .. })));
        let body = build_body(&req, &self.provider);
        let sse = post_with_retry(
            &self.http,
            &self.auth,
            "/chat/completions",
            &body,
            req.initiator,
            has_images,
            cancel.clone(),
        )
        .await?;
        Ok(Box::pin(wrap(
            sse,
            self.provider.clone(),
            req.model.clone(),
            cancel,
        )))
    }
}

pub(crate) fn build_body(req: &ModelRequest, provider: &str) -> Value {
    let mut messages = vec![json!({ "role": "system", "content": req.system.as_ref() })];
    for message in &req.messages {
        append_message(&mut messages, message, provider, &req.model);
    }
    let mut body = Map::new();
    body.insert("model".into(), json!(req.model));
    body.insert("messages".into(), Value::Array(messages));
    body.insert("max_completion_tokens".into(), json!(req.max_output_tokens));
    body.insert("stream".into(), json!(true));
    body.insert("stream_options".into(), json!({ "include_usage": true }));
    if !req.tools.is_empty() {
        let tools: Vec<Value> = req.tools.iter().map(tool_to_chat).collect();
        body.insert("tools".into(), Value::Array(tools));
    }
    if let Some(effort) = &req.effort {
        body.insert("reasoning_effort".into(), json!(effort));
    }
    for (k, v) in &req.extra {
        body.insert(k.clone(), v.clone());
    }
    Value::Object(body)
}

fn tool_to_chat(spec: &ToolSpec) -> Value {
    json!({
        "type": "function",
        "function": { "name": spec.name, "description": spec.description, "parameters": spec.input_schema },
    })
}

fn append_message(messages: &mut Vec<Value>, message: &Message, provider: &str, model: &str) {
    match &message.role {
        Role::User => append_user(messages, message),
        Role::Assistant => append_assistant(messages, message, provider, model),
    }
}

fn append_user(messages: &mut Vec<Value>, message: &Message) {
    let mut content = Vec::new();
    for part in &message.parts {
        match part {
            Part::Text { text } => content.push(json!({ "type": "text", "text": text })),
            Part::Image { media_type, data } => content.push(json!({
                "type": "image_url",
                "image_url": { "url": format!("data:{media_type};base64,{data}") },
            })),
            Part::ToolOutput {
                provider_id,
                result,
                ..
            } => {
                flush_content(messages, &mut content);
                messages.push(json!({ "role": "tool", "tool_call_id": provider_id, "content": tool_result_text(result) }));
            }
            Part::Reasoning { .. } | Part::ToolCall { .. } => {}
        }
    }
    flush_content(messages, &mut content);
}

fn flush_content(messages: &mut Vec<Value>, content: &mut Vec<Value>) {
    if content.is_empty() {
        return;
    }
    messages.push(json!({ "role": "user", "content": std::mem::take(content) }));
}

fn append_assistant(messages: &mut Vec<Value>, message: &Message, provider: &str, model: &str) {
    let mut text = String::new();
    let mut reasoning: Option<Value> = None;
    let mut tool_calls = Vec::new();
    for part in &message.parts {
        match part {
            Part::Text { text: t } => text.push_str(t),
            Part::Reasoning { opaque: Some(opaque), .. } if opaque_matches(opaque, provider, model) => {
                reasoning = Some(opaque.data.clone());
            }
            Part::Reasoning { .. } => {}
            Part::ToolCall { call } => tool_calls.push(json!({
                "id": call.provider_id,
                "type": "function",
                "function": { "name": call.name, "arguments": serde_json::to_string(&call.args).unwrap_or_default() },
            })),
            Part::Image { .. } | Part::ToolOutput { .. } => {}
        }
    }
    let mut obj = Map::new();
    obj.insert("role".into(), json!("assistant"));
    obj.insert(
        "content".into(),
        if text.is_empty() {
            Value::Null
        } else {
            json!(text)
        },
    );
    if let Some(r) = reasoning {
        obj.insert("reasoning_content".into(), r);
    }
    if !tool_calls.is_empty() {
        obj.insert("tool_calls".into(), Value::Array(tool_calls));
    }
    messages.push(Value::Object(obj));
}

fn wrap<S>(
    sse: S,
    provider: String,
    model: String,
    cancel: CancellationToken,
) -> impl Stream<Item = Result<ModelEvent, ModelError>> + Send
where
    S: Stream<Item = Result<SseEvent, ModelError>> + Send + 'static,
{
    futures_util::stream::unfold(
        UnfoldState {
            sse: Box::pin(sse),
            state: ParseState::new(provider, model),
            cancel,
            done: false,
        },
        step,
    )
}

struct UnfoldState {
    sse: Pin<Box<dyn Stream<Item = Result<SseEvent, ModelError>> + Send>>,
    state: ParseState,
    cancel: CancellationToken,
    done: bool,
}

async fn step(mut u: UnfoldState) -> Option<(Result<ModelEvent, ModelError>, UnfoldState)> {
    loop {
        if let Some(event) = u.state.pending.pop_front() {
            return Some((Ok(event), u));
        }
        if u.done {
            return None;
        }
        // Races the next SSE event against cancellation so a hung connection
        // (server never sends another event) does not block a cancelled turn.
        let next = tokio::select! {
            biased;
            () = u.cancel.cancelled() => {
                u.done = true;
                return Some((Err(cancelled_error()), u));
            }
            item = u.sse.next() => item,
        };
        match next {
            Some(Ok(event)) => {
                if let Err(err) = u.state.handle(event) {
                    u.done = true;
                    return Some((Err(err), u));
                }
            }
            Some(Err(err)) => {
                u.done = true;
                return Some((Err(err), u));
            }
            None => {
                u.done = true;
                if !u.state.finished {
                    return Some((Err(truncated()), u));
                }
                return None;
            }
        }
    }
}

fn truncated() -> ModelError {
    ModelError {
        kind: ModelErrorKind::Truncated,
        status: None,
        message: "stream ended before a stop event".into(),
    }
}

fn cancelled_error() -> ModelError {
    ModelError {
        kind: ModelErrorKind::Cancelled,
        status: None,
        message: "cancelled".into(),
    }
}

#[derive(Default)]
struct ToolAccumulator {
    id: Option<String>,
    name: Option<String>,
    args: String,
}

struct ParseState {
    provider: String,
    model: String,
    pending: VecDeque<ModelEvent>,
    text: String,
    reasoning: String,
    tool_calls: HashMap<u32, ToolAccumulator>,
    stop_reason: Option<StopReason>,
    finished: bool,
}

impl ParseState {
    fn new(provider: String, model: String) -> Self {
        Self {
            provider,
            model,
            pending: VecDeque::new(),
            text: String::new(),
            reasoning: String::new(),
            tool_calls: HashMap::new(),
            stop_reason: None,
            finished: false,
        }
    }

    fn handle(&mut self, event: SseEvent) -> Result<(), ModelError> {
        if event.data == "[DONE]" {
            if !self.finished {
                self.finished = true;
                return Err(truncated());
            }
            return Ok(());
        }
        if self.finished {
            return Ok(());
        }
        let data: Value = parse(&event.data)?;
        if let Some(error) = data.get("error") {
            self.finished = true;
            return Err(classify_api_error(
                error["code"].as_str(),
                error["message"]
                    .as_str()
                    .unwrap_or("request failed")
                    .to_string(),
            ));
        }
        if let Some(usage) = data.get("usage").filter(|u| !u.is_null()) {
            self.push_usage(usage);
        }
        if let Some(choice) = data["choices"].as_array().and_then(|c| c.first()) {
            self.handle_delta(&choice["delta"]);
            if let Some(reason) = choice["finish_reason"].as_str() {
                self.finish(reason);
            }
        }
        Ok(())
    }

    fn handle_delta(&mut self, delta: &Value) {
        if let Some(text) = delta["content"].as_str() {
            self.text.push_str(text);
            self.pending.push_back(ModelEvent::TextDelta {
                index: TEXT_INDEX,
                text: text.to_string(),
            });
        }
        if let Some(text) = delta["reasoning_content"].as_str() {
            self.reasoning.push_str(text);
            self.pending.push_back(ModelEvent::ReasoningDelta {
                index: REASONING_INDEX,
                text: text.to_string(),
            });
        }
        if let Some(calls) = delta["tool_calls"].as_array() {
            for call in calls {
                let api_index = call["index"].as_u64().unwrap_or(0) as u32;
                let our_index = TOOL_INDEX_OFFSET + api_index;
                let entry = self.tool_calls.entry(api_index).or_default();
                let mut name = None;
                if let Some(id) = call["id"].as_str() {
                    entry.id = Some(id.to_string());
                }
                if let Some(n) = call["function"]["name"].as_str() {
                    entry.name = Some(n.to_string());
                    name = Some(n.to_string());
                }
                let args = call["function"]["arguments"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                entry.args.push_str(&args);
                self.pending.push_back(ModelEvent::ToolCallDelta {
                    index: our_index,
                    name,
                    json: args,
                });
            }
        }
    }

    fn finish(&mut self, reason: &str) {
        if !self.text.is_empty() {
            self.pending.push_back(ModelEvent::PartDone {
                index: TEXT_INDEX,
                part: Part::Text {
                    text: self.text.clone(),
                },
            });
        }
        if !self.reasoning.is_empty() {
            let opaque = Opaque {
                provider: self.provider.clone(),
                model: self.model.clone(),
                data: json!(self.reasoning),
            };
            self.pending.push_back(ModelEvent::PartDone {
                index: REASONING_INDEX,
                part: Part::Reasoning {
                    text: self.reasoning.clone(),
                    opaque: Some(opaque),
                },
            });
        }
        let mut indices: Vec<u32> = self.tool_calls.keys().copied().collect();
        indices.sort_unstable();
        for api_index in indices {
            let acc = self.tool_calls.remove(&api_index).unwrap_or_default();
            let args = serde_json::from_str::<Value>(&acc.args)
                .unwrap_or_else(|_| json!({ "_invalid": acc.args }));
            self.pending.push_back(ModelEvent::PartDone {
                index: TOOL_INDEX_OFFSET + api_index,
                part: Part::ToolCall {
                    call: ToolCall {
                        id: CallId::new(),
                        provider_id: acc.id.unwrap_or_default(),
                        name: acc.name.unwrap_or_default(),
                        args,
                    },
                },
            });
        }
        // The usage-only chunk that terminates a Chat Completions stream arrives
        // after this one; Stop is held back so it stays the last event overall.
        self.stop_reason = Some(map_finish_reason(reason));
    }

    fn push_usage(&mut self, usage: &Value) {
        let prompt_tokens = usage["prompt_tokens"].as_u64().unwrap_or(0);
        let completion_tokens = usage["completion_tokens"].as_u64().unwrap_or(0);
        let cache_read = usage["prompt_tokens_details"]["cached_tokens"]
            .as_u64()
            .unwrap_or(0);
        self.pending.push_back(ModelEvent::Usage {
            usage: Usage {
                input: prompt_tokens.saturating_sub(cache_read),
                output: completion_tokens,
                cache_read,
                cache_write: 0,
            },
        });
        if let Some(reason) = self.stop_reason.take() {
            self.pending.push_back(ModelEvent::Stop { reason });
            self.finished = true;
        }
    }
}

fn map_finish_reason(reason: &str) -> StopReason {
    match reason {
        "stop" => StopReason::EndTurn,
        "tool_calls" => StopReason::ToolUse,
        "length" => StopReason::MaxTokens,
        "content_filter" => StopReason::Refusal,
        other => StopReason::Other {
            raw: other.to_string(),
        },
    }
}

fn parse(data: &str) -> Result<Value, ModelError> {
    serde_json::from_str(data).map_err(|_| ModelError {
        kind: ModelErrorKind::Unsupported,
        status: None,
        message: "could not parse a response event".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gakode_contracts::{Initiator, ToolResult};

    fn base_request() -> ModelRequest {
        ModelRequest {
            model: "gpt-5".into(),
            system: std::sync::Arc::from("be helpful"),
            messages: vec![],
            tools: std::sync::Arc::from(vec![]),
            max_output_tokens: 1024,
            effort: None,
            extra: Map::new(),
            cache_key: "chat-1".into(),
            initiator: Initiator::User,
        }
    }

    #[test]
    fn effort_maps_to_reasoning_effort_field() {
        let mut req = base_request();
        req.effort = Some("high".into());
        let body = build_body(&req, "openai");
        assert_eq!(body["reasoning_effort"], "high");
    }

    #[test]
    fn reasoning_content_replayed_for_same_model() {
        let opaque = Opaque {
            provider: "openai".into(),
            model: "gpt-5".into(),
            data: json!("because"),
        };
        let mut req = base_request();
        req.messages.push(Message {
            role: Role::Assistant,
            parts: vec![Part::Reasoning {
                text: String::new(),
                opaque: Some(opaque),
            }],
        });
        let body = build_body(&req, "openai");
        assert_eq!(body["messages"][1]["reasoning_content"], "because");
    }

    #[test]
    fn reasoning_content_left_out_for_another_model() {
        let opaque = Opaque {
            provider: "openai".into(),
            model: "gpt-4".into(),
            data: json!("because"),
        };
        let mut req = base_request();
        req.messages.push(Message {
            role: Role::Assistant,
            parts: vec![Part::Reasoning {
                text: String::new(),
                opaque: Some(opaque),
            }],
        });
        let body = build_body(&req, "openai");
        assert!(body["messages"][1].get("reasoning_content").is_none());
    }

    #[test]
    fn reasoning_content_left_out_for_another_provider() {
        let opaque = Opaque {
            provider: "copilot".into(),
            model: "gpt-5".into(),
            data: json!("because"),
        };
        let mut req = base_request();
        req.messages.push(Message {
            role: Role::Assistant,
            parts: vec![Part::Reasoning {
                text: String::new(),
                opaque: Some(opaque),
            }],
        });
        let body = build_body(&req, "openai");
        assert!(body["messages"][1].get("reasoning_content").is_none());
    }

    #[test]
    fn extra_is_merged_last() {
        let mut req = base_request();
        req.extra.insert("max_completion_tokens".into(), json!(1));
        req.extra.insert("stream".into(), json!(false));
        let body = build_body(&req, "openai");
        assert_eq!(body["max_completion_tokens"], 1);
        assert_eq!(body["stream"], false);
    }

    #[test]
    fn tool_output_becomes_tool_message() {
        let mut req = base_request();
        req.messages.push(Message {
            role: Role::User,
            parts: vec![Part::ToolOutput {
                call_id: CallId::new(),
                provider_id: "call_1".into(),
                result: ToolResult::text("42"),
            }],
        });
        let body = build_body(&req, "openai");
        assert_eq!(body["messages"][1]["role"], "tool");
        assert_eq!(body["messages"][1]["tool_call_id"], "call_1");
        assert_eq!(body["messages"][1]["content"], "42");
    }

    fn sse(data: Value) -> SseEvent {
        SseEvent {
            event: None,
            data: data.to_string(),
        }
    }

    #[test]
    fn text_delta_then_stop() {
        let mut state = ParseState::new("openai".into(), "gpt-5".into());
        state.handle(sse(json!({ "choices": [{ "index": 0, "delta": { "content": "Hi" }, "finish_reason": null }] }))).unwrap();
        state
            .handle(sse(
                json!({ "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }] }),
            ))
            .unwrap();
        state.handle(sse(json!({ "choices": [], "usage": { "prompt_tokens": 10, "completion_tokens": 2, "prompt_tokens_details": { "cached_tokens": 0 } } }))).unwrap();
        assert!(matches!(state.pending[0], ModelEvent::TextDelta { .. }));
        assert!(matches!(
            state.pending[1],
            ModelEvent::PartDone {
                part: Part::Text { .. },
                ..
            }
        ));
        assert!(matches!(state.pending[2], ModelEvent::Usage { .. }));
        assert!(matches!(
            state.pending[3],
            ModelEvent::Stop {
                reason: StopReason::EndTurn
            }
        ));
    }

    #[test]
    fn parallel_tool_calls_resolve_to_tool_use() {
        let mut state = ParseState::new("openai".into(), "gpt-5".into());
        state
            .handle(sse(json!({ "choices": [{ "index": 0, "delta": { "tool_calls": [
                { "index": 0, "id": "call_1", "type": "function", "function": { "name": "a", "arguments": "{}" } },
                { "index": 1, "id": "call_2", "type": "function", "function": { "name": "b", "arguments": "{}" } },
            ] }, "finish_reason": null }] })))
            .unwrap();
        state
            .handle(sse(
                json!({ "choices": [{ "index": 0, "delta": {}, "finish_reason": "tool_calls" }] }),
            ))
            .unwrap();
        state
            .handle(sse(json!({ "choices": [], "usage": { "prompt_tokens": 1, "completion_tokens": 1, "prompt_tokens_details": { "cached_tokens": 0 } } })))
            .unwrap();
        let stop = state
            .pending
            .iter()
            .find(|e| matches!(e, ModelEvent::Stop { .. }))
            .unwrap();
        assert!(matches!(
            stop,
            ModelEvent::Stop {
                reason: StopReason::ToolUse
            }
        ));
        let done_count = state
            .pending
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    ModelEvent::PartDone {
                        part: Part::ToolCall { .. },
                        ..
                    }
                )
            })
            .count();
        assert_eq!(done_count, 2);
        let stop_count = state
            .pending
            .iter()
            .filter(|e| matches!(e, ModelEvent::Stop { .. }))
            .count();
        assert_eq!(stop_count, 1, "Stop must be emitted exactly once");
        assert!(
            matches!(state.pending.back(), Some(ModelEvent::Stop { .. })),
            "Stop must be the last event"
        );
        let part_done_indices: Vec<u32> = state
            .pending
            .iter()
            .filter_map(|e| match e {
                ModelEvent::PartDone { index, .. } => Some(*index),
                _ => None,
            })
            .collect();
        let mut sorted = part_done_indices.clone();
        sorted.sort_unstable();
        assert_eq!(
            part_done_indices, sorted,
            "PartDone events must be in index order"
        );
    }

    #[test]
    fn usage_excludes_cached_tokens() {
        let mut state = ParseState::new("openai".into(), "gpt-5".into());
        state
            .handle(sse(
                json!({ "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }] }),
            ))
            .unwrap();
        state
            .handle(sse(json!({ "choices": [], "usage": { "prompt_tokens": 100, "completion_tokens": 5, "prompt_tokens_details": { "cached_tokens": 40 } } })))
            .unwrap();
        let usage = state
            .pending
            .iter()
            .find_map(|e| match e {
                ModelEvent::Usage { usage } => Some(usage.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(usage.input, 60);
        assert_eq!(usage.cache_read, 40);
        assert_eq!(usage.output, 5);
    }

    #[test]
    fn stop_is_emitted_only_once_even_with_a_duplicate_trailing_usage_chunk() {
        let mut state = ParseState::new("openai".into(), "gpt-5".into());
        state
            .handle(sse(
                json!({ "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }] }),
            ))
            .unwrap();
        let usage_chunk = json!({ "choices": [], "usage": { "prompt_tokens": 1, "completion_tokens": 1, "prompt_tokens_details": { "cached_tokens": 0 } } });
        state.handle(sse(usage_chunk.clone())).unwrap();
        state.handle(sse(usage_chunk)).unwrap();
        let stop_count = state
            .pending
            .iter()
            .filter(|e| matches!(e, ModelEvent::Stop { .. }))
            .count();
        assert_eq!(stop_count, 1);
    }

    #[test]
    fn invalid_arguments_become_invalid_marker() {
        let mut state = ParseState::new("openai".into(), "gpt-5".into());
        state
            .handle(sse(json!({ "choices": [{ "index": 0, "delta": { "tool_calls": [
                { "index": 0, "id": "call_1", "type": "function", "function": { "name": "a", "arguments": "not json" } },
            ] }, "finish_reason": null }] })))
            .unwrap();
        state
            .handle(sse(
                json!({ "choices": [{ "index": 0, "delta": {}, "finish_reason": "tool_calls" }] }),
            ))
            .unwrap();
        let part_done = state
            .pending
            .iter()
            .find_map(|e| match e {
                ModelEvent::PartDone {
                    part: Part::ToolCall { call },
                    ..
                } => Some(call.args.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(part_done, json!({ "_invalid": "not json" }));
    }

    #[test]
    fn error_event_classifies_context_too_long() {
        let mut state = ParseState::new("openai".into(), "gpt-5".into());
        let err = state
            .handle(sse(
                json!({ "error": { "code": "context_length_exceeded", "message": "too long" } }),
            ))
            .unwrap_err();
        assert!(matches!(err.kind, ModelErrorKind::ContextTooLong));
    }

    #[test]
    fn done_without_stop_is_truncated() {
        let mut state = ParseState::new("openai".into(), "gpt-5".into());
        let err = state
            .handle(SseEvent {
                event: None,
                data: "[DONE]".into(),
            })
            .unwrap_err();
        assert!(matches!(err.kind, ModelErrorKind::Truncated));
    }

    #[tokio::test]
    async fn end_to_end_stream_emits_in_order() {
        let items: Vec<Result<SseEvent, ModelError>> = vec![
            Ok(sse(
                json!({ "choices": [{ "index": 0, "delta": { "content": "Hi" }, "finish_reason": null }] }),
            )),
            Ok(sse(
                json!({ "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }] }),
            )),
            Ok(sse(
                json!({ "choices": [], "usage": { "prompt_tokens": 1, "completion_tokens": 1, "prompt_tokens_details": { "cached_tokens": 0 } } }),
            )),
            Ok(SseEvent {
                event: None,
                data: "[DONE]".into(),
            }),
        ];
        let mut events = Box::pin(wrap(
            futures_util::stream::iter(items),
            "openai".into(),
            "gpt-5".into(),
            CancellationToken::new(),
        ));
        assert!(matches!(
            events.next().await.unwrap().unwrap(),
            ModelEvent::TextDelta { .. }
        ));
        assert!(matches!(
            events.next().await.unwrap().unwrap(),
            ModelEvent::PartDone { .. }
        ));
        assert!(matches!(
            events.next().await.unwrap().unwrap(),
            ModelEvent::Usage { .. }
        ));
        assert!(matches!(
            events.next().await.unwrap().unwrap(),
            ModelEvent::Stop { .. }
        ));
        assert!(events.next().await.is_none());
    }

    #[tokio::test]
    async fn cut_stream_without_done_is_truncated() {
        let items: Vec<Result<SseEvent, ModelError>> = vec![Ok(sse(
            json!({ "choices": [{ "index": 0, "delta": { "content": "Hi" }, "finish_reason": null }] }),
        ))];
        let mut events = Box::pin(wrap(
            futures_util::stream::iter(items),
            "openai".into(),
            "gpt-5".into(),
            CancellationToken::new(),
        ));
        assert!(matches!(
            events.next().await.unwrap().unwrap(),
            ModelEvent::TextDelta { .. }
        ));
        let last = events.next().await.unwrap();
        assert!(matches!(
            last,
            Err(ModelError {
                kind: ModelErrorKind::Truncated,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn cancelling_while_waiting_for_the_next_event_does_not_wait_for_the_stream() {
        let cancel = CancellationToken::new();
        // A stream that never produces another item, like a connection to a
        // server that never sends the next SSE event.
        let never = futures_util::stream::pending::<Result<SseEvent, ModelError>>();
        let mut events = Box::pin(wrap(never, "openai".into(), "gpt-5".into(), cancel.clone()));
        cancel.cancel();
        let result = tokio::time::timeout(std::time::Duration::from_millis(200), events.next())
            .await
            .expect("cancellation must not wait for the stream");
        assert!(matches!(
            result,
            Some(Err(ModelError {
                kind: ModelErrorKind::Cancelled,
                ..
            }))
        ));
    }
}
