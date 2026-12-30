use std::collections::{BTreeMap, VecDeque};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use async_trait::async_trait;
use futures_util::Stream;
use gakode_contracts::{
    Message, ModelClient, ModelError, ModelErrorKind, ModelEvent, ModelRequest, ModelStream,
    Opaque, Part, RateLimit, RequestAuth, Role, StopReason, ToolCall, ToolContent, ToolResult,
    ToolSpec, ToolStatus, Usage,
};
use gakode_core::CallId;
use reqwest::header::HeaderMap;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::http::Http;
use crate::sse::{SseEvent, SseStream};

pub struct AnthropicMessages {
    http: Http,
    provider: String,
    auth: Arc<dyn RequestAuth>,
}

impl AnthropicMessages {
    pub fn new(http: Http, provider: String, auth: Arc<dyn RequestAuth>) -> Self {
        Self {
            http,
            provider,
            auth,
        }
    }
}

#[async_trait]
impl ModelClient for AnthropicMessages {
    async fn stream(
        &self,
        req: ModelRequest,
        cancel: CancellationToken,
    ) -> Result<ModelStream, ModelError> {
        let has_images = req
            .messages
            .iter()
            .any(|m| m.parts.iter().any(|p| matches!(p, Part::Image { .. })));
        let body = build_body(&req, &self.provider, &req.model);

        let mut retried = false;
        loop {
            let prepared = self.auth.prepare(req.initiator, has_images).await?;
            let url = format!("{}/v1/messages", prepared.base_url);
            match self
                .http
                .post_sse(&url, &prepared.headers, &body, cancel.clone())
                .await
            {
                Ok(sse) => {
                    let stream =
                        AnthropicStream::new(sse, self.provider.clone(), req.model.clone());
                    return Ok(Box::pin(stream));
                }
                Err(err) if err.status == Some(401) && !retried => {
                    retried = true;
                    self.auth.invalidate().await;
                }
                Err(err) => return Err(err),
            }
        }
    }
}

fn build_body(req: &ModelRequest, provider: &str, model: &str) -> Value {
    let mut messages: Vec<Value> = req
        .messages
        .iter()
        .map(|m| message_to_json(m, provider, model))
        .collect();
    tag_cache_breakpoints(&mut messages, &req.messages);

    let mut tools: Vec<Value> = req.tools.iter().map(tool_spec_to_json).collect();
    if let Some(last) = tools.last_mut() {
        add_cache_control(last);
    }

    let mut body = json!({
        "model": req.model,
        "system": [{
            "type": "text",
            "text": &*req.system,
            "cache_control": { "type": "ephemeral" },
        }],
        "messages": messages,
        "max_tokens": req.max_output_tokens,
        "stream": true,
    });

    if !tools.is_empty() {
        body["tools"] = Value::Array(tools);
    }
    if let Some(effort) = &req.effort {
        body["thinking"] = json!({ "type": "adaptive" });
        body["output_config"] = json!({ "effort": effort });
    }

    if let Value::Object(map) = &mut body {
        for (key, value) in req.extra.iter() {
            map.insert(key.clone(), value.clone());
        }
    }
    body
}

fn tag_cache_breakpoints(blocks: &mut [Value], messages: &[Message]) {
    let user_indices = messages
        .iter()
        .enumerate()
        .filter(|(_, m)| m.role == Role::User)
        .map(|(i, _)| i);
    let last_two: Vec<usize> = user_indices.rev().take(2).collect();
    for idx in last_two {
        let last_block = blocks[idx]
            .get_mut("content")
            .and_then(Value::as_array_mut)
            .and_then(|c| c.last_mut());
        if let Some(last_block) = last_block {
            add_cache_control(last_block);
        }
    }
}

fn add_cache_control(block: &mut Value) {
    if let Value::Object(map) = block {
        map.insert("cache_control".to_string(), json!({ "type": "ephemeral" }));
    }
}

fn message_to_json(message: &Message, provider: &str, model: &str) -> Value {
    let role = match message.role {
        Role::User => "user",
        Role::Assistant => "assistant",
    };
    let mut content: Vec<Value> = message
        .parts
        .iter()
        .map(|p| part_to_block(p, provider, model))
        .collect();
    // Anthropic rejects an empty "text" content block.
    content.retain(|block| !is_empty_text_block(block));
    json!({ "role": role, "content": content })
}

fn is_empty_text_block(block: &Value) -> bool {
    block.get("type").and_then(Value::as_str) == Some("text")
        && block.get("text").and_then(Value::as_str) == Some("")
}

fn part_to_block(part: &Part, provider: &str, model: &str) -> Value {
    match part {
        Part::Text { text } => json!({ "type": "text", "text": text }),
        Part::Image { media_type, data } => {
            json!({ "type": "image", "source": { "type": "base64", "media_type": media_type, "data": data } })
        }
        Part::Reasoning { text, opaque } => {
            let mut block = json!({ "type": "thinking", "thinking": text });
            let signature = opaque
                .as_ref()
                .filter(|o| o.provider == provider && o.model == model)
                .and_then(|o| o.data.get("signature"))
                .and_then(Value::as_str);
            if let Some(signature) = signature {
                block["signature"] = json!(signature);
            }
            block
        }
        Part::ToolCall { call } => {
            json!({ "type": "tool_use", "id": call.provider_id, "name": call.name, "input": call.args })
        }
        Part::ToolOutput {
            provider_id,
            result,
            ..
        } => json!({
            "type": "tool_result",
            "tool_use_id": provider_id,
            "content": tool_result_content(result),
            "is_error": matches!(result.status, ToolStatus::Error),
        }),
    }
}

fn tool_result_content(result: &ToolResult) -> Vec<Value> {
    let mut content: Vec<Value> = result
        .content
        .iter()
        .map(|c| match c {
            ToolContent::Text { text } => json!({ "type": "text", "text": text }),
            ToolContent::Image { media_type, data } => {
                json!({ "type": "image", "source": { "type": "base64", "media_type": media_type, "data": data } })
            }
        })
        .collect();
    content.retain(|block| !is_empty_text_block(block));
    content
}

fn tool_spec_to_json(spec: &ToolSpec) -> Value {
    json!({ "name": spec.name, "description": spec.description, "input_schema": spec.input_schema })
}

struct AnthropicStream {
    inner: SseStream,
    provider: String,
    model: String,
    pending: VecDeque<Result<ModelEvent, ModelError>>,
    blocks: BTreeMap<u32, BlockState>,
    usage_input: u64,
    usage_cache_read: u64,
    usage_cache_write: u64,
    usage_output: u64,
    stop_reason: Option<StopReason>,
    rate_limit_emitted: bool,
    stop_emitted: bool,
    done: bool,
}

enum BlockKind {
    Text,
    Thinking,
    ToolUse { provider_id: String, name: String },
    Other,
}

struct BlockState {
    kind: BlockKind,
    text: String,
    signature: String,
}

const RATE_LIMIT_LABELS: [&str; 4] = ["requests", "tokens", "input-tokens", "output-tokens"];

impl AnthropicStream {
    fn new(inner: SseStream, provider: String, model: String) -> Self {
        Self {
            inner,
            provider,
            model,
            pending: VecDeque::new(),
            blocks: BTreeMap::new(),
            usage_input: 0,
            usage_cache_read: 0,
            usage_cache_write: 0,
            usage_output: 0,
            stop_reason: None,
            rate_limit_emitted: false,
            stop_emitted: false,
            done: false,
        }
    }

    fn emit_rate_limits(&mut self) {
        if self.rate_limit_emitted {
            return;
        }
        self.rate_limit_emitted = true;
        for label in RATE_LIMIT_LABELS {
            if let Some(limit) = rate_limit_from_headers(self.inner.headers(), label) {
                self.pending.push_back(Ok(ModelEvent::RateLimit { limit }));
            }
        }
    }

    fn handle_event(&mut self, event: SseEvent) {
        let Ok(data) = serde_json::from_str::<Value>(&event.data) else {
            return;
        };
        match data.get("type").and_then(Value::as_str).unwrap_or("") {
            "message_start" => self.handle_message_start(&data),
            "content_block_start" => self.handle_block_start(&data),
            "content_block_delta" => self.handle_block_delta(&data),
            "content_block_stop" => self.handle_block_stop(&data),
            "message_delta" => self.handle_message_delta(&data),
            "message_stop" => self.handle_message_stop(),
            "error" => self.handle_error(&data),
            _ => {}
        }
    }

    fn handle_message_start(&mut self, data: &Value) {
        let usage = data.pointer("/message/usage");
        self.usage_input = usage_field(usage, "input_tokens");
        self.usage_cache_read = usage_field(usage, "cache_read_input_tokens");
        self.usage_cache_write = usage_field(usage, "cache_creation_input_tokens");
        self.usage_output = usage_field(usage, "output_tokens");
    }

    fn handle_block_start(&mut self, data: &Value) {
        let index = index_of(data);
        let block = data.get("content_block");
        let block_type = block
            .and_then(|b| b.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let kind = match block_type {
            "text" => BlockKind::Text,
            "thinking" => BlockKind::Thinking,
            "tool_use" => {
                let provider_id = block
                    .and_then(|b| b.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let name = block
                    .and_then(|b| b.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                self.pending.push_back(Ok(ModelEvent::ToolCallDelta {
                    index,
                    name: Some(name.clone()),
                    json: String::new(),
                }));
                BlockKind::ToolUse { provider_id, name }
            }
            _ => BlockKind::Other,
        };
        self.blocks.insert(
            index,
            BlockState {
                kind,
                text: String::new(),
                signature: String::new(),
            },
        );
    }

    fn handle_block_delta(&mut self, data: &Value) {
        let index = index_of(data);
        let Some(delta) = data.get("delta") else {
            return;
        };
        let delta_type = delta.get("type").and_then(Value::as_str).unwrap_or("");
        let Some(block) = self.blocks.get_mut(&index) else {
            return;
        };
        match delta_type {
            "text_delta" => {
                let text = delta
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                block.text.push_str(&text);
                self.pending
                    .push_back(Ok(ModelEvent::TextDelta { index, text }));
            }
            "thinking_delta" => {
                let text = delta
                    .get("thinking")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                block.text.push_str(&text);
                self.pending
                    .push_back(Ok(ModelEvent::ReasoningDelta { index, text }));
            }
            "signature_delta" => {
                let sig = delta.get("signature").and_then(Value::as_str).unwrap_or("");
                block.signature.push_str(sig);
            }
            "input_json_delta" => {
                let fragment = delta
                    .get("partial_json")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                block.text.push_str(&fragment);
                self.pending.push_back(Ok(ModelEvent::ToolCallDelta {
                    index,
                    name: None,
                    json: fragment,
                }));
            }
            _ => {}
        }
    }

    fn handle_block_stop(&mut self, data: &Value) {
        let index = index_of(data);
        let Some(block) = self.blocks.remove(&index) else {
            return;
        };
        let part = match block.kind {
            BlockKind::Text => Part::Text { text: block.text },
            BlockKind::Thinking => {
                let opaque = if block.signature.is_empty() {
                    None
                } else {
                    Some(Opaque {
                        provider: self.provider.clone(),
                        model: self.model.clone(),
                        data: json!({ "signature": block.signature }),
                    })
                };
                Part::Reasoning {
                    text: block.text,
                    opaque,
                }
            }
            BlockKind::ToolUse { provider_id, name } => {
                let args = if block.text.is_empty() {
                    json!({})
                } else {
                    serde_json::from_str(&block.text)
                        .unwrap_or_else(|_| json!({ "_invalid": block.text }))
                };
                Part::ToolCall {
                    call: ToolCall {
                        id: CallId::new(),
                        provider_id,
                        name,
                        args,
                    },
                }
            }
            BlockKind::Other => return,
        };
        self.pending
            .push_back(Ok(ModelEvent::PartDone { index, part }));
    }

    fn handle_message_delta(&mut self, data: &Value) {
        if let Some(output) = data.pointer("/usage/output_tokens").and_then(Value::as_u64) {
            self.usage_output = output;
        }
        if let Some(reason) = data.pointer("/delta/stop_reason").and_then(Value::as_str) {
            self.stop_reason = Some(stop_reason_from(reason));
        }
    }

    fn handle_message_stop(&mut self) {
        let usage = Usage {
            input: self.usage_input,
            output: self.usage_output,
            cache_read: self.usage_cache_read,
            cache_write: self.usage_cache_write,
        };
        self.pending.push_back(Ok(ModelEvent::Usage { usage }));
        let reason = self.stop_reason.take().unwrap_or(StopReason::Other {
            raw: "unknown".to_string(),
        });
        self.pending.push_back(Ok(ModelEvent::Stop { reason }));
        self.stop_emitted = true;
    }

    fn handle_error(&mut self, data: &Value) {
        let error_type = data
            .pointer("/error/type")
            .and_then(Value::as_str)
            .unwrap_or("");
        let message = data
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("");
        let too_long = message.to_ascii_lowercase().contains("too long")
            || message.to_ascii_lowercase().contains("maximum context");
        let kind = if error_type == "overloaded_error" {
            ModelErrorKind::Overloaded
        } else if error_type == "rate_limit_error" {
            ModelErrorKind::RateLimited {
                retry_after_ms: None,
            }
        } else if error_type == "authentication_error" || error_type == "permission_error" {
            ModelErrorKind::Auth
        } else if too_long {
            ModelErrorKind::ContextTooLong
        } else {
            ModelErrorKind::InvalidRequest
        };
        let message = match kind {
            ModelErrorKind::Overloaded => "provider reported overload during the stream",
            ModelErrorKind::RateLimited { .. } => "provider rate limited the stream",
            ModelErrorKind::Auth => "provider reported an authentication error during the stream",
            ModelErrorKind::ContextTooLong => "the request exceeded the model's context",
            _ => "provider reported a stream error",
        };
        self.pending.push_back(Err(ModelError {
            kind,
            status: None,
            message: message.to_string(),
        }));
        self.stop_emitted = true;
        self.done = true;
    }
}

fn usage_field(usage: Option<&Value>, field: &str) -> u64 {
    usage
        .and_then(|u| u.get(field))
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

fn index_of(data: &Value) -> u32 {
    data.get("index").and_then(Value::as_u64).unwrap_or(0) as u32
}

fn stop_reason_from(raw: &str) -> StopReason {
    match raw {
        "end_turn" => StopReason::EndTurn,
        "tool_use" => StopReason::ToolUse,
        "max_tokens" => StopReason::MaxTokens,
        "refusal" => StopReason::Refusal,
        other => StopReason::Other {
            raw: other.to_string(),
        },
    }
}

fn rate_limit_from_headers(headers: &HeaderMap, label: &str) -> Option<RateLimit> {
    let remaining = header_u64(headers, &format!("anthropic-ratelimit-{label}-remaining"))?;
    let limit = header_u64(headers, &format!("anthropic-ratelimit-{label}-limit"))?;
    let used_percent = if limit == 0 {
        None
    } else {
        Some((limit.saturating_sub(remaining) as f32 / limit as f32) * 100.0)
    };
    let resets_at = header_value(headers, &format!("anthropic-ratelimit-{label}-reset"))
        .and_then(|v| parse_reset(&v));
    Some(RateLimit {
        label: label.to_string(),
        used_percent,
        resets_at,
    })
}

fn header_u64(headers: &HeaderMap, name: &str) -> Option<u64> {
    header_value(headers, name)?.parse().ok()
}

fn header_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get(name)?.to_str().ok().map(str::to_string)
}

fn parse_reset(raw: &str) -> Option<u64> {
    raw.trim().parse::<u64>().ok().map(|secs| secs * 1_000)
}

fn truncated_error() -> ModelError {
    ModelError {
        kind: ModelErrorKind::Truncated,
        status: None,
        message: "the stream ended before its stop event".to_string(),
    }
}

impl Stream for AnthropicStream {
    type Item = Result<ModelEvent, ModelError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        this.emit_rate_limits();
        loop {
            if let Some(item) = this.pending.pop_front() {
                return Poll::Ready(Some(item));
            }
            if this.done {
                return Poll::Ready(None);
            }
            match Pin::new(&mut this.inner).poll_next(cx) {
                Poll::Ready(Some(Ok(event))) => this.handle_event(event),
                Poll::Ready(Some(Err(err))) => {
                    this.done = true;
                    return Poll::Ready(Some(Err(err)));
                }
                Poll::Ready(None) => {
                    this.done = true;
                    if !this.stop_emitted {
                        return Poll::Ready(Some(Err(truncated_error())));
                    }
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}
