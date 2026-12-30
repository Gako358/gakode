use std::sync::Arc;

use gakode_contracts::{
    Initiator, ModelError, ModelErrorKind, Opaque, RequestAuth, ToolContent, ToolResult,
};
use gakode_wire::http::Http;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

/// A reasoning item is only safe to replay when it was produced by the exact
/// model it is being sent back to; encrypted/opaque reasoning content is not
/// portable across models or providers.
pub(crate) fn opaque_matches(opaque: &Opaque, provider: &str, model: &str) -> bool {
    opaque.provider == provider && opaque.model == model
}

pub(crate) fn tool_result_text(result: &ToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|c| match c {
            ToolContent::Text { text } => Some(text.as_str()),
            ToolContent::Image { .. } => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Classifies an inline API error payload (`{"code"/"type", "message"}`) into
/// a `ModelErrorKind`. Only the server's own error description is used as the
/// message; request bodies and headers are never included.
pub(crate) fn classify_api_error(code: Option<&str>, message: String) -> ModelError {
    let kind = match code {
        Some("context_length_exceeded") => ModelErrorKind::ContextTooLong,
        Some("rate_limit_exceeded") => ModelErrorKind::RateLimited {
            retry_after_ms: None,
        },
        Some("invalid_api_key") | Some("authentication_error") => ModelErrorKind::Auth,
        Some("content_filter") => ModelErrorKind::Unsupported,
        _ => ModelErrorKind::InvalidRequest,
    };
    ModelError {
        kind,
        status: None,
        message,
    }
}

/// Sends the request, retrying once after calling `auth.invalidate()` if the
/// first attempt fails with `ModelErrorKind::Auth` (IF-04: "called once after
/// a 401, then one retry").
pub(crate) async fn post_with_retry(
    http: &Http,
    auth: &Arc<dyn RequestAuth>,
    path: &str,
    body: &Value,
    initiator: Initiator,
    has_images: bool,
    cancel: CancellationToken,
) -> Result<gakode_wire::SseStream, ModelError> {
    let mut retried = false;
    loop {
        let prepared = auth.prepare(initiator, has_images).await?;
        let headers = prepared.headers;
        let base = &prepared.base_url;
        let (prefix, suffix) = base.split_at(base.find(['?', '#']).unwrap_or(base.len()));
        let url = format!("{}{path}{suffix}", prefix.trim_end_matches('/'));
        match http.post_sse(&url, &headers, body, cancel.clone()).await {
            Ok(stream) => return Ok(stream),
            Err(err) if matches!(err.kind, ModelErrorKind::Auth) && !retried => {
                retried = true;
                auth.invalidate().await;
            }
            Err(err) => return Err(err),
        }
    }
}
