use std::collections::VecDeque;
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

pub struct Responses {
    http: Http,
    provider: String,
    auth: Arc<dyn RequestAuth>,
}

impl Responses {
    pub fn new(http: Http, provider: String, auth: Arc<dyn RequestAuth>) -> Self {
        Self {
            http,
            provider,
            auth,
        }
    }
}

#[async_trait]
impl ModelClient for Responses {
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
            "/responses",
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
    let mut input = Vec::new();
    for message in &req.messages {
        append_message(&mut input, message, provider, &req.model);
    }
    let mut body = Map::new();
    body.insert("model".into(), json!(req.model));
    body.insert("instructions".into(), json!(req.system.as_ref()));
    body.insert("input".into(), Value::Array(input));
    body.insert("max_output_tokens".into(), json!(req.max_output_tokens));
    body.insert("stream".into(), json!(true));
    body.insert("store".into(), json!(false));
    if !req.tools.is_empty() {
        let tools: Vec<Value> = req.tools.iter().map(tool_to_responses).collect();
        body.insert("tools".into(), Value::Array(tools));
    }
    if let Some(effort) = &req.effort {
        body.insert("reasoning".into(), json!({ "effort": effort }));
        body.insert("include".into(), json!(["reasoning.encrypted_content"]));
    }
    for (k, v) in &req.extra {
        body.insert(k.clone(), v.clone());
    }
    Value::Object(body)
}

fn tool_to_responses(spec: &ToolSpec) -> Value {
    json!({
        "type": "function",
        "name": spec.name,
        "description": spec.description,
        "parameters": spec.input_schema,
        "strict": false,
    })
}

fn append_message(input: &mut Vec<Value>, message: &Message, provider: &str, model: &str) {
    match &message.role {
        Role::User => append_user(input, message),
        Role::Assistant => append_assistant(input, message, provider, model),
    }
}

fn append_user(input: &mut Vec<Value>, message: &Message) {
    let mut content = Vec::new();
    for part in &message.parts {
        match part {
            Part::Text { text } => content.push(json!({ "type": "input_text", "text": text })),
            Part::Image { media_type, data } => content.push(json!({
                "type": "input_image",
                "image_url": format!("data:{media_type};base64,{data}"),
            })),
            Part::ToolOutput {
                provider_id,
                result,
                ..
            } => {
                flush_content(input, "user", &mut content);
                input.push(json!({
                    "type": "function_call_output",
                    "call_id": provider_id,
                    "output": tool_result_text(result),
                }));
            }
            Part::Reasoning { .. } | Part::ToolCall { .. } => {}
        }
    }
    flush_content(input, "user", &mut content);
}

fn append_assistant(input: &mut Vec<Value>, message: &Message, provider: &str, model: &str) {
    let mut content = Vec::new();
    for part in &message.parts {
        match part {
            Part::Text { text } => content.push(json!({ "type": "output_text", "text": text })),
            Part::Reasoning {
                opaque: Some(opaque),
                ..
            } if opaque_matches(opaque, provider, model)
                // With `store: false` the server cannot look the item up by id.
                && opaque.data["encrypted_content"].is_string() =>
            {
                flush_content(input, "assistant", &mut content);
                input.push(opaque.data.clone());
            }
            Part::Reasoning { .. } => {}
            Part::ToolCall { call } => {
                flush_content(input, "assistant", &mut content);
                input.push(json!({
                    "type": "function_call",
                    "call_id": call.provider_id,
                    "name": call.name,
                    "arguments": serde_json::to_string(&call.args).unwrap_or_default(),
                }));
            }
            Part::Image { .. } | Part::ToolOutput { .. } => {}
        }
    }
    flush_content(input, "assistant", &mut content);
}

fn flush_content(input: &mut Vec<Value>, role: &str, content: &mut Vec<Value>) {
    if content.is_empty() {
        return;
    }
    input.push(json!({ "role": role, "content": std::mem::take(content) }));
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

struct ParseState {
    provider: String,
    model: String,
    pending: VecDeque<ModelEvent>,
    finished: bool,
}

impl ParseState {
    fn new(provider: String, model: String) -> Self {
        Self {
            provider,
            model,
            pending: VecDeque::new(),
            finished: false,
        }
    }

    fn handle(&mut self, event: SseEvent) -> Result<(), ModelError> {
        if self.finished {
            return Ok(());
        }
        match event.event.as_deref() {
            Some("response.output_text.delta") => {
                let data: Value = parse(&event.data)?;
                self.pending.push_back(ModelEvent::TextDelta {
                    index: index_of(&data),
                    text: delta_of(&data),
                });
            }
            Some("response.reasoning_summary_text.delta") => {
                let data: Value = parse(&event.data)?;
                self.pending.push_back(ModelEvent::ReasoningDelta {
                    index: index_of(&data),
                    text: delta_of(&data),
                });
            }
            Some("response.function_call_arguments.delta") => {
                let data: Value = parse(&event.data)?;
                self.pending.push_back(ModelEvent::ToolCallDelta {
                    index: index_of(&data),
                    name: None,
                    json: delta_of(&data),
                });
            }
            Some("response.output_item.added") => {
                let data: Value = parse(&event.data)?;
                let item = &data["item"];
                if item["type"] == "function_call" {
                    let name = item["name"].as_str().map(str::to_string);
                    self.pending.push_back(ModelEvent::ToolCallDelta {
                        index: index_of(&data),
                        name,
                        json: String::new(),
                    });
                }
            }
            Some("response.output_item.done") => {
                let data: Value = parse(&event.data)?;
                let index = index_of(&data);
                let part = item_to_part(&data["item"], &self.provider, &self.model);
                self.pending.push_back(ModelEvent::PartDone { index, part });
            }
            Some("response.completed") => {
                let data: Value = parse(&event.data)?;
                self.push_usage(&data["response"]["usage"]);
                let tool_use = data["response"]["output"]
                    .as_array()
                    .is_some_and(|items| items.iter().any(|item| item["type"] == "function_call"));
                let reason = if tool_use {
                    StopReason::ToolUse
                } else {
                    StopReason::EndTurn
                };
                self.pending.push_back(ModelEvent::Stop { reason });
                self.finished = true;
            }
            Some("response.incomplete") => {
                let data: Value = parse(&event.data)?;
                self.push_usage(&data["response"]["usage"]);
                let reason = match data["response"]["incomplete_details"]["reason"].as_str() {
                    Some("max_output_tokens") => StopReason::MaxTokens,
                    Some(other) => StopReason::Other {
                        raw: other.to_string(),
                    },
                    None => StopReason::Other {
                        raw: "incomplete".into(),
                    },
                };
                self.pending.push_back(ModelEvent::Stop { reason });
                self.finished = true;
            }
            Some("response.failed") | Some("error") => {
                let data: Value = parse(&event.data)?;
                let error = if data.get("error").is_some() {
                    &data["error"]
                } else {
                    &data["response"]["error"]
                };
                self.finished = true;
                return Err(classify_api_error(
                    error["code"].as_str(),
                    error["message"]
                        .as_str()
                        .unwrap_or("request failed")
                        .to_string(),
                ));
            }
            _ => {}
        }
        Ok(())
    }

    fn push_usage(&mut self, usage: &Value) {
        let input_tokens = usage["input_tokens"].as_u64().unwrap_or(0);
        let output_tokens = usage["output_tokens"].as_u64().unwrap_or(0);
        let cache_read = usage["input_tokens_details"]["cached_tokens"]
            .as_u64()
            .unwrap_or(0);
        self.pending.push_back(ModelEvent::Usage {
            usage: Usage {
                input: input_tokens.saturating_sub(cache_read),
                output: output_tokens,
                cache_read,
                cache_write: 0,
            },
        });
    }
}

fn index_of(data: &Value) -> u32 {
    data["output_index"].as_u64().unwrap_or(0) as u32
}

fn delta_of(data: &Value) -> String {
    data["delta"].as_str().unwrap_or_default().to_string()
}

fn parse(data: &str) -> Result<Value, ModelError> {
    serde_json::from_str(data).map_err(|_| ModelError {
        kind: ModelErrorKind::Unsupported,
        status: None,
        message: "could not parse a response event".into(),
    })
}

fn item_to_part(item: &Value, provider: &str, model: &str) -> Part {
    match item["type"].as_str() {
        Some("function_call") => {
            let args_text = item["arguments"].as_str().unwrap_or_default();
            let args = serde_json::from_str::<Value>(args_text)
                .unwrap_or_else(|_| json!({ "_invalid": args_text }));
            Part::ToolCall {
                call: ToolCall {
                    id: CallId::new(),
                    provider_id: item["call_id"].as_str().unwrap_or_default().to_string(),
                    name: item["name"].as_str().unwrap_or_default().to_string(),
                    args,
                },
            }
        }
        Some("reasoning") => {
            let text = item["summary"]
                .as_array()
                .map(|parts| {
                    parts
                        .iter()
                        .filter_map(|p| p["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("")
                })
                .unwrap_or_default();
            Part::Reasoning {
                text,
                opaque: Some(Opaque {
                    provider: provider.to_string(),
                    model: model.to_string(),
                    data: item.clone(),
                }),
            }
        }
        _ => {
            let text = item["content"]
                .as_array()
                .map(|parts| {
                    parts
                        .iter()
                        .filter(|p| p["type"] == "output_text")
                        .filter_map(|p| p["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("")
                })
                .unwrap_or_default();
            Part::Text { text }
        }
    }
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
    fn effort_maps_to_reasoning_field() {
        let mut req = base_request();
        req.effort = Some("high".into());
        let body = build_body(&req, "openai");
        assert_eq!(body["reasoning"]["effort"], "high");
        assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
    }

    #[test]
    fn reasoning_item_without_encrypted_content_is_left_out() {
        let mut req = base_request();
        req.messages.push(Message {
            role: Role::Assistant,
            parts: vec![Part::Reasoning {
                text: String::new(),
                opaque: Some(Opaque {
                    provider: "openai".into(),
                    model: "gpt-5".into(),
                    data: json!({ "type": "reasoning", "id": "rs_1", "summary": [] }),
                }),
            }],
        });
        let body = build_body(&req, "openai");
        assert!(body["input"].as_array().unwrap().is_empty());
    }

    #[test]
    fn reasoning_item_replayed_for_same_model() {
        let item = json!({ "type": "reasoning", "id": "rs_1", "encrypted_content": "opaque", "summary": [] });
        let opaque = Opaque {
            provider: "openai".into(),
            model: "gpt-5".into(),
            data: item.clone(),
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
        assert_eq!(body["input"][0], item);
    }

    #[test]
    fn reasoning_item_left_out_for_another_model() {
        let item = json!({ "type": "reasoning", "id": "rs_1", "encrypted_content": "opaque", "summary": [] });
        let opaque = Opaque {
            provider: "openai".into(),
            model: "gpt-4".into(),
            data: item,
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
        assert!(body["input"].as_array().unwrap().is_empty());
    }

    #[test]
    fn reasoning_item_left_out_for_another_provider() {
        let item = json!({ "type": "reasoning", "id": "rs_1", "encrypted_content": "opaque", "summary": [] });
        let opaque = Opaque {
            provider: "copilot".into(),
            model: "gpt-5".into(),
            data: item,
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
        assert!(body["input"].as_array().unwrap().is_empty());
    }

    #[test]
    fn extra_is_merged_last() {
        let mut req = base_request();
        req.extra.insert("max_output_tokens".into(), json!(1));
        req.extra.insert("store".into(), json!(true));
        let body = build_body(&req, "openai");
        assert_eq!(body["max_output_tokens"], 1);
        assert_eq!(body["store"], true);
    }

    #[test]
    fn tool_output_becomes_function_call_output() {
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
        assert_eq!(body["input"][0]["type"], "function_call_output");
        assert_eq!(body["input"][0]["call_id"], "call_1");
        assert_eq!(body["input"][0]["output"], "42");
    }

    fn sse(event: &str, data: Value) -> SseEvent {
        SseEvent {
            event: Some(event.to_string()),
            data: data.to_string(),
        }
    }

    #[test]
    fn text_delta_then_stop() {
        let mut state = ParseState::new("openai".into(), "gpt-5".into());
        state
            .handle(sse(
                "response.output_text.delta",
                json!({ "output_index": 0, "delta": "Hi" }),
            ))
            .unwrap();
        state
            .handle(sse("response.completed", json!({ "response": { "usage": { "input_tokens": 10, "output_tokens": 2, "input_tokens_details": { "cached_tokens": 0 } }, "output": [] } })))
            .unwrap();
        assert!(matches!(state.pending[0], ModelEvent::TextDelta { .. }));
        assert!(matches!(state.pending[1], ModelEvent::Usage { .. }));
        assert!(matches!(
            state.pending[2],
            ModelEvent::Stop {
                reason: StopReason::EndTurn
            }
        ));
    }

    #[test]
    fn parallel_tool_calls_resolve_to_tool_use() {
        let mut state = ParseState::new("openai".into(), "gpt-5".into());
        state
            .handle(sse("response.output_item.done", json!({ "output_index": 0, "item": { "type": "function_call", "call_id": "call_1", "name": "a", "arguments": "{}" } })))
            .unwrap();
        state
            .handle(sse("response.output_item.done", json!({ "output_index": 1, "item": { "type": "function_call", "call_id": "call_2", "name": "b", "arguments": "{}" } })))
            .unwrap();
        state
            .handle(sse("response.completed", json!({ "response": { "usage": { "input_tokens": 1, "output_tokens": 1, "input_tokens_details": { "cached_tokens": 0 } }, "output": [{ "type": "function_call" }] } })))
            .unwrap();
        let stop_count = state
            .pending
            .iter()
            .filter(|e| matches!(e, ModelEvent::Stop { .. }))
            .count();
        assert_eq!(stop_count, 1, "Stop must be emitted exactly once");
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
            .handle(sse("response.completed", json!({ "response": { "usage": { "input_tokens": 100, "output_tokens": 5, "input_tokens_details": { "cached_tokens": 40 } }, "output": [] } })))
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
    fn stop_is_emitted_only_once_even_with_a_duplicate_completed_event() {
        let mut state = ParseState::new("openai".into(), "gpt-5".into());
        let done = json!({ "response": { "usage": { "input_tokens": 1, "output_tokens": 1, "input_tokens_details": { "cached_tokens": 0 } }, "output": [] } });
        state
            .handle(sse("response.completed", done.clone()))
            .unwrap();
        state.handle(sse("response.completed", done)).unwrap();
        let stop_count = state
            .pending
            .iter()
            .filter(|e| matches!(e, ModelEvent::Stop { .. }))
            .count();
        assert_eq!(stop_count, 1);
    }

    #[test]
    fn invalid_arguments_become_invalid_marker() {
        let item = json!({ "type": "function_call", "call_id": "call_1", "name": "a", "arguments": "not json" });
        let part = item_to_part(&item, "openai", "gpt-5");
        match part {
            Part::ToolCall { call } => assert_eq!(call.args, json!({ "_invalid": "not json" })),
            _ => panic!("expected a tool call"),
        }
    }

    #[test]
    fn error_event_classifies_context_too_long() {
        let mut state = ParseState::new("openai".into(), "gpt-5".into());
        let err = state
            .handle(sse("response.failed", json!({ "response": { "error": { "code": "context_length_exceeded", "message": "too long" } } })))
            .unwrap_err();
        assert!(matches!(err.kind, ModelErrorKind::ContextTooLong));
    }

    #[tokio::test]
    async fn stream_ending_without_stop_is_truncated() {
        let sse_items: Vec<Result<SseEvent, ModelError>> = vec![Ok(sse(
            "response.output_text.delta",
            json!({ "output_index": 0, "delta": "Hi" }),
        ))];
        let mut events = Box::pin(wrap(
            futures_util::stream::iter(sse_items),
            "openai".into(),
            "gpt-5".into(),
            CancellationToken::new(),
        ));
        let first = events.next().await.unwrap().unwrap();
        assert!(matches!(first, ModelEvent::TextDelta { .. }));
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
