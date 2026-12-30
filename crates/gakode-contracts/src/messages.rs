use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use futures_core::Stream;
use gakode_core::config::Price;
use gakode_core::{CallId, ChatId, Secret};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::ToolCtx;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub parts: Vec<Part>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum Part {
    Text {
        text: String,
    },
    Image {
        media_type: String,
        data: String,
    },
    Reasoning {
        text: String,
        opaque: Option<Opaque>,
    },
    ToolCall {
        call: ToolCall,
    },
    ToolOutput {
        call_id: CallId,
        provider_id: String,
        result: ToolResult,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Opaque {
    pub provider: String,
    pub model: String,
    pub data: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: CallId,
    pub provider_id: String,
    pub name: String,
    pub args: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Ok,
    Error,
    Denied,
    Cancelled,
    Interrupted,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToolContent {
    Text { text: String },
    Image { media_type: String, data: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToolDisplay {
    Diff {
        path: String,
        unified: String,
    },
    Exec {
        exit_code: Option<i32>,
        duration_ms: u64,
    },
    Agent {
        chat: ChatId,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolResult {
    pub status: ToolStatus,
    pub content: Vec<ToolContent>,
    pub display: Option<ToolDisplay>,
}

impl ToolResult {
    pub fn text(s: impl Into<String>) -> Self {
        Self {
            status: ToolStatus::Ok,
            content: vec![ToolContent::Text { text: s.into() }],
            display: None,
        }
    }

    pub fn error(s: impl Into<String>) -> Self {
        Self {
            status: ToolStatus::Error,
            content: vec![ToolContent::Text { text: s.into() }],
            display: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Initiator {
    User,
    Agent,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelRequest {
    pub model: String,
    pub system: Arc<str>,
    pub messages: Vec<Message>,
    pub tools: Arc<[ToolSpec]>,
    pub max_output_tokens: u32,
    pub effort: Option<String>,
    pub extra: Map<String, Value>,
    pub cache_key: String,
    pub initiator: Initiator,
}

#[derive(Clone, Debug, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum ModelEvent {
    TextDelta {
        index: u32,
        text: String,
    },
    ReasoningDelta {
        index: u32,
        text: String,
    },
    ToolCallDelta {
        index: u32,
        name: Option<String>,
        json: String,
    },
    PartDone {
        index: u32,
        part: Part,
    },
    Usage {
        usage: Usage,
    },
    RateLimit {
        limit: RateLimit,
    },
    Stop {
        reason: StopReason,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum StopReason {
    EndTurn,
    ToolUse,
    MaxTokens,
    Refusal,
    Other { raw: String },
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RateLimit {
    pub label: String,
    pub used_percent: Option<f32>,
    pub resets_at: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ModelErrorKind {
    Auth,
    RateLimited { retry_after_ms: Option<u64> },
    Overloaded,
    ContextTooLong,
    InvalidRequest,
    Network,
    Truncated,
    Cancelled,
    Unsupported,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelError {
    pub kind: ModelErrorKind,
    pub status: Option<u16>,
    pub message: String,
}

pub type ModelStream = Pin<Box<dyn Stream<Item = Result<ModelEvent, ModelError>> + Send>>;

#[async_trait]
pub trait ModelClient: Send + Sync {
    async fn stream(
        &self,
        req: ModelRequest,
        cancel: CancellationToken,
    ) -> Result<ModelStream, ModelError>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WireApi {
    Messages,
    Responses,
    Chat,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineKind {
    Native,
    ClaudeCode,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelInfo {
    pub model: gakode_core::config::ModelRef,
    pub engine: EngineKind,
    pub context_tokens: Option<u32>,
    pub max_output_tokens: u32,
    pub price: Option<Price>,
    pub images: bool,
}

#[async_trait]
pub trait ModelRegistry: Send + Sync {
    async fn info(&self, model: &gakode_core::config::ModelRef) -> Result<ModelInfo, ModelError>;
    async fn client(
        &self,
        model: &gakode_core::config::ModelRef,
    ) -> Result<Arc<dyn ModelClient>, ModelError>;
    fn refresh(&self);
}

#[derive(Clone, Debug)]
pub struct Prepared {
    pub base_url: String,
    pub headers: Vec<(String, Secret)>,
}

#[async_trait]
pub trait RequestAuth: Send + Sync {
    async fn prepare(&self, initiator: Initiator, has_images: bool)
    -> Result<Prepared, ModelError>;
    async fn invalidate(&self);
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedModel {
    pub info: ModelInfo,
    pub variant: Option<String>,
    pub effort: Option<String>,
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug)]
pub struct TurnInput {
    pub ctx: ToolCtx,
    pub system: Arc<str>,
    pub tools: Arc<[ToolSpec]>,
    pub history: Vec<Message>,
    pub model: ResolvedModel,
    pub initiator: Initiator,
    pub engine_state: Option<Value>,
}

#[derive(Clone, Debug, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum TurnEvent {
    StepStarted {
        step: u32,
    },
    StepRestarted {
        step: u32,
    },
    TextDelta {
        text: String,
    },
    ReasoningDelta {
        text: String,
    },
    ToolCallDelta {
        name: String,
        json: String,
    },
    Committed {
        message: Message,
    },
    Usage {
        usage: Usage,
        cost_usd: Option<f64>,
        context_tokens: Option<u64>,
    },
    RateLimit {
        limit: RateLimit,
    },
    EngineState {
        state: Value,
    },
    Compacted {
        summary: String,
    },
    Notice {
        text: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum TurnOutcome {
    Completed,
    Cancelled,
    Failed { message: String },
}

#[async_trait]
pub trait TurnEngine: Send + Sync {
    async fn run_turn(
        &self,
        input: TurnInput,
        gateway: Arc<dyn crate::ToolGateway>,
        events: mpsc::Sender<TurnEvent>,
        cancel: CancellationToken,
    ) -> TurnOutcome;
    async fn compact(
        &self,
        input: TurnInput,
        cancel: CancellationToken,
    ) -> Result<String, ModelError>;
}

/// `TurnEngine` trait objects are neither `Debug` nor `PartialEq`; `Engines` only derives `Clone`.
#[derive(Clone)]
pub struct Engines {
    pub native: Arc<dyn TurnEngine>,
    pub claude: Arc<dyn TurnEngine>,
}

pub const COMPACT_PROMPT: &str = "Summarize this conversation so far, in enough detail that work can continue \
without the original messages. Keep file paths, decisions and open items.";

pub fn cost(usage: &Usage, price: &Price) -> f64 {
    let million = 1_000_000.0;
    (usage.input as f64 / million) * price.input
        + (usage.output as f64 / million) * price.output
        + (usage.cache_read as f64 / million) * price.cache_read
        + (usage.cache_write as f64 / million) * price.cache_write
}

pub fn describe(call: &ToolCall) -> String {
    const KEYS: &[&str] = &[
        "path", "command", "query", "pattern", "name", "source", "url",
    ];
    let name = call.name.rsplit("__").next().unwrap_or(call.name.as_str());
    let detail = KEYS
        .iter()
        .find_map(|key| call.args.get(*key))
        .and_then(Value::as_str);
    match detail {
        Some(detail) => format!("{name} {detail}"),
        None => name.to_string(),
    }
}
