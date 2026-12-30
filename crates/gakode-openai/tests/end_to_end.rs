mod common;

use std::time::Duration;

use common::{
    Action, CancelOnInvalidateAuth, FakeAuth, FixtureResponse, spawn_server,
    spawn_server_with_hangs,
};
use futures_util::StreamExt;
use gakode_contracts::{
    Initiator, Message, ModelClient, ModelErrorKind, ModelEvent, ModelRequest, Part, Role,
};
use gakode_openai::{ChatCompletions, Responses};
use gakode_wire::http::Http;
use serde_json::Map;
use tokio_util::sync::CancellationToken;

fn request() -> ModelRequest {
    ModelRequest {
        model: "gpt-5".into(),
        system: std::sync::Arc::from("be helpful"),
        messages: vec![Message {
            role: Role::User,
            parts: vec![Part::Text { text: "hi".into() }],
        }],
        tools: std::sync::Arc::from(vec![]),
        max_output_tokens: 128,
        effort: None,
        extra: Map::new(),
        cache_key: "chat-1".into(),
        initiator: Initiator::User,
    }
}

const TEXT_SSE: &str = concat!(
    "event: response.output_text.delta\ndata: {\"output_index\":0,\"delta\":\"Hi\"}\n\n",
    "event: response.completed\ndata: {\"response\":{\"usage\":{\"input_tokens\":1,\"output_tokens\":1,\"",
    "input_tokens_details\":{\"cached_tokens\":0}},\"output\":[]}}\n\n",
);

const CHAT_SSE: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hi\"},\"finish_reason\":null}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":1,\"",
    "prompt_tokens_details\":{\"cached_tokens\":0}}}\n\n",
    "data: [DONE]\n\n",
);

#[tokio::test]
async fn responses_text_case_end_to_end() {
    let (base, _headers) = spawn_server(vec![FixtureResponse::sse(TEXT_SSE)]);
    let http = Http::new().expect("http client");
    let auth = FakeAuth::new(base);
    let client = Responses::new(http, "test".into(), auth);

    let mut stream = client
        .stream(request(), CancellationToken::new())
        .await
        .expect("stream starts");
    let events: Vec<_> = stream
        .by_ref()
        .map(|e| e.expect("no error"))
        .collect()
        .await;

    assert!(matches!(events[0], ModelEvent::TextDelta { .. }));
    assert!(matches!(events.last().unwrap(), ModelEvent::Stop { .. }));
}

#[tokio::test]
async fn chat_retries_once_after_401() {
    let unauthorized = FixtureResponse::error(
        401,
        "Unauthorized",
        r#"{"error":{"message":"bad token"}}"#,
        vec![],
    );
    let (base, _headers) = spawn_server(vec![unauthorized, FixtureResponse::sse(CHAT_SSE)]);
    let http = Http::new().expect("http client");
    let auth = FakeAuth::new(base);
    let client = ChatCompletions::new(http, "test".into(), auth.clone());

    let mut stream = client
        .stream(request(), CancellationToken::new())
        .await
        .expect("retry then succeed");
    let events: Vec<_> = stream
        .by_ref()
        .map(|e| e.expect("no error"))
        .collect()
        .await;

    assert_eq!(auth.invalidated_count(), 1);
    assert!(events.iter().any(|e| matches!(e, ModelEvent::Stop { .. })));
}

#[tokio::test]
async fn responses_retries_once_after_401() {
    let unauthorized = FixtureResponse::error(
        401,
        "Unauthorized",
        r#"{"error":{"message":"bad token"}}"#,
        vec![],
    );
    let (base, _headers) = spawn_server(vec![unauthorized, FixtureResponse::sse(TEXT_SSE)]);
    let http = Http::new().expect("http client");
    let auth = FakeAuth::new(base);
    let client = Responses::new(http, "test".into(), auth.clone());

    let mut stream = client
        .stream(request(), CancellationToken::new())
        .await
        .expect("retry then succeed");
    let events: Vec<_> = stream
        .by_ref()
        .map(|e| e.expect("no error"))
        .collect()
        .await;

    assert_eq!(auth.invalidated_count(), 1);
    assert!(events.iter().any(|e| matches!(e, ModelEvent::Stop { .. })));
}

#[tokio::test]
async fn a_second_401_after_the_one_retry_still_fails() {
    let unauthorized = || {
        FixtureResponse::error(
            401,
            "Unauthorized",
            r#"{"error":{"message":"bad token"}}"#,
            vec![],
        )
    };
    let (base, headers) = spawn_server(vec![unauthorized(), unauthorized()]);
    let http = Http::new().expect("http client");
    let auth = FakeAuth::new(base);
    let client = ChatCompletions::new(http, "test".into(), auth.clone());

    let err = match client.stream(request(), CancellationToken::new()).await {
        Ok(_) => panic!("expected an auth error after the one retry"),
        Err(err) => err,
    };
    assert!(matches!(err.kind, gakode_contracts::ModelErrorKind::Auth));
    assert_eq!(auth.invalidated_count(), 1, "invalidate is called once");
    assert_eq!(
        headers.lock().unwrap().len(),
        2,
        "exactly two attempts: the first request and the one retry"
    );
}

#[tokio::test]
async fn rate_limited_error_propagates() {
    let too_many = FixtureResponse::error(
        429,
        "Too Many Requests",
        r#"{"error":{"message":"slow down"}}"#,
        vec![("Retry-After", "2")],
    );
    let (base, _headers) = spawn_server(vec![too_many]);
    let http = Http::new().expect("http client");
    let auth = FakeAuth::new(base);
    let client = ChatCompletions::new(http, "test".into(), auth);

    let err = match client.stream(request(), CancellationToken::new()).await {
        Ok(_) => panic!("expected a rate-limited error"),
        Err(err) => err,
    };
    assert!(matches!(
        err.kind,
        gakode_contracts::ModelErrorKind::RateLimited { .. }
    ));
}

#[tokio::test]
async fn prompt_too_long_is_context_too_long() {
    let too_long = FixtureResponse::error(
        400,
        "Bad Request",
        r#"{"error":{"message":"This model's maximum context length is 8192 tokens.","type":"invalid_request_error"}}"#,
        vec![],
    );
    let (base, _headers) = spawn_server(vec![too_long]);
    let http = Http::new().expect("http client");
    let auth = FakeAuth::new(base);
    let client = Responses::new(http, "test".into(), auth);

    let err = match client.stream(request(), CancellationToken::new()).await {
        Ok(_) => panic!("expected a context-too-long error"),
        Err(err) => err,
    };
    assert!(matches!(
        err.kind,
        gakode_contracts::ModelErrorKind::ContextTooLong
    ));
}

/// Reproduces the bug: support.rs used to add its own `x-initiator` header,
/// so a direct API key auth (whose `prepare` never returns `x-initiator`)
/// would still get it sent to the wire. The request must hold exactly the
/// headers `prepare` returned, nothing added by gakode-openai itself.
#[tokio::test]
async fn request_headers_come_only_from_prepare() {
    let (base, headers) = spawn_server(vec![FixtureResponse::sse(CHAT_SSE)]);
    let http = Http::new().expect("http client");
    let auth = FakeAuth::new(base);
    let client = ChatCompletions::new(http, "test".into(), auth);

    let mut stream = client
        .stream(request(), CancellationToken::new())
        .await
        .expect("stream starts");
    let _events: Vec<_> = stream
        .by_ref()
        .map(|e| e.expect("no error"))
        .collect()
        .await;

    let received = headers.lock().unwrap();
    let sent = &received[0];
    assert!(
        sent.iter()
            .any(|(k, v)| k == "authorization" && v == "token"),
        "the header prepare returned must reach the wire: {sent:?}"
    );
    assert!(
        !sent.iter().any(|(k, _)| k == "x-initiator"),
        "gakode-openai must not add its own x-initiator header: {sent:?}"
    );
}

/// When `prepare` itself returns `x-initiator` (as Copilot's auth does), it
/// must reach the wire exactly once, not duplicated by gakode-openai.
#[tokio::test]
async fn an_initiator_header_from_prepare_is_not_duplicated() {
    let (base, headers) = spawn_server(vec![FixtureResponse::sse(TEXT_SSE)]);
    let http = Http::new().expect("http client");
    let auth = FakeAuth::with_headers(
        base,
        vec![
            ("authorization".into(), "token".into()),
            ("x-initiator".into(), "user".into()),
        ],
    );
    let client = Responses::new(http, "test".into(), auth);

    let mut stream = client
        .stream(request(), CancellationToken::new())
        .await
        .expect("stream starts");
    let _events: Vec<_> = stream
        .by_ref()
        .map(|e| e.expect("no error"))
        .collect()
        .await;

    let received = headers.lock().unwrap();
    let sent = &received[0];
    let initiator_count = sent.iter().filter(|(k, _)| k == "x-initiator").count();
    assert_eq!(
        initiator_count, 1,
        "x-initiator from prepare must appear exactly once: {sent:?}"
    );
    assert!(sent.iter().any(|(k, v)| k == "x-initiator" && v == "user"));
}

/// Cancels `cancel` shortly after this is spawned, while the caller is still
/// awaiting a connection that will otherwise hang for `HANG_DURATION`.
fn cancel_shortly(cancel: CancellationToken) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        cancel.cancel();
    });
}

#[tokio::test]
async fn responses_cancel_while_waiting_for_response_headers() {
    let (base, _headers) = spawn_server_with_hangs(vec![Action::HangBeforeHeaders]);
    let http = Http::new().expect("http client");
    let auth = FakeAuth::new(base);
    let client = Responses::new(http, "test".into(), auth);
    let cancel = CancellationToken::new();
    cancel_shortly(cancel.clone());

    let result = tokio::time::timeout(Duration::from_secs(1), client.stream(request(), cancel))
        .await
        .expect("cancellation must not wait for the server's response headers");
    let err = match result {
        Ok(_) => panic!("expected a cancelled error"),
        Err(err) => err,
    };
    assert!(matches!(err.kind, ModelErrorKind::Cancelled));
}

#[tokio::test]
async fn chat_cancel_while_waiting_for_response_headers() {
    let (base, _headers) = spawn_server_with_hangs(vec![Action::HangBeforeHeaders]);
    let http = Http::new().expect("http client");
    let auth = FakeAuth::new(base);
    let client = ChatCompletions::new(http, "test".into(), auth);
    let cancel = CancellationToken::new();
    cancel_shortly(cancel.clone());

    let result = tokio::time::timeout(Duration::from_secs(1), client.stream(request(), cancel))
        .await
        .expect("cancellation must not wait for the server's response headers");
    let err = match result {
        Ok(_) => panic!("expected a cancelled error"),
        Err(err) => err,
    };
    assert!(matches!(err.kind, ModelErrorKind::Cancelled));
}

#[tokio::test]
async fn responses_cancel_while_waiting_for_the_next_stream_event() {
    let (base, _headers) = spawn_server_with_hangs(vec![Action::HangAfterHeaders]);
    let http = Http::new().expect("http client");
    let auth = FakeAuth::new(base);
    let client = Responses::new(http, "test".into(), auth);
    let cancel = CancellationToken::new();
    let mut stream = client
        .stream(request(), cancel.clone())
        .await
        .expect("the response headers arrive before the body hangs");
    cancel_shortly(cancel);

    let next = tokio::time::timeout(Duration::from_secs(1), stream.next())
        .await
        .expect("cancellation must not wait for the next stream event");
    let err = match next {
        Some(Err(err)) => err,
        other => panic!("expected a cancelled error, got {other:?}"),
    };
    assert!(matches!(err.kind, ModelErrorKind::Cancelled));
}

#[tokio::test]
async fn chat_cancel_while_waiting_for_the_next_stream_event() {
    let (base, _headers) = spawn_server_with_hangs(vec![Action::HangAfterHeaders]);
    let http = Http::new().expect("http client");
    let auth = FakeAuth::new(base);
    let client = ChatCompletions::new(http, "test".into(), auth);
    let cancel = CancellationToken::new();
    let mut stream = client
        .stream(request(), cancel.clone())
        .await
        .expect("the response headers arrive before the body hangs");
    cancel_shortly(cancel);

    let next = tokio::time::timeout(Duration::from_secs(1), stream.next())
        .await
        .expect("cancellation must not wait for the next stream event");
    let err = match next {
        Some(Err(err)) => err,
        other => panic!("expected a cancelled error, got {other:?}"),
    };
    assert!(matches!(err.kind, ModelErrorKind::Cancelled));
}

fn unauthorized_once() -> Action {
    Action::Respond(FixtureResponse::error(
        401,
        "Unauthorized",
        r#"{"error":{"message":"bad token"}}"#,
        vec![],
    ))
}

#[tokio::test]
async fn responses_cancel_between_the_401_and_its_retry() {
    let (base, headers) =
        spawn_server_with_hangs(vec![unauthorized_once(), Action::HangBeforeHeaders]);
    let http = Http::new().expect("http client");
    let cancel = CancellationToken::new();
    let auth = CancelOnInvalidateAuth::new(base, cancel.clone());
    let client = Responses::new(http, "test".into(), auth);

    let result = tokio::time::timeout(Duration::from_secs(1), client.stream(request(), cancel))
        .await
        .expect("cancellation must not wait for the retry's server");
    let err = match result {
        Ok(_) => panic!("expected a cancelled error"),
        Err(err) => err,
    };
    assert!(matches!(err.kind, ModelErrorKind::Cancelled));
    assert_eq!(
        headers.lock().unwrap().len(),
        1,
        "the retry must never reach the hanging server"
    );
}

#[tokio::test]
async fn chat_cancel_between_the_401_and_its_retry() {
    let (base, headers) =
        spawn_server_with_hangs(vec![unauthorized_once(), Action::HangBeforeHeaders]);
    let http = Http::new().expect("http client");
    let cancel = CancellationToken::new();
    let auth = CancelOnInvalidateAuth::new(base, cancel.clone());
    let client = ChatCompletions::new(http, "test".into(), auth);

    let result = tokio::time::timeout(Duration::from_secs(1), client.stream(request(), cancel))
        .await
        .expect("cancellation must not wait for the retry's server");
    let err = match result {
        Ok(_) => panic!("expected a cancelled error"),
        Err(err) => err,
    };
    assert!(matches!(err.kind, ModelErrorKind::Cancelled));
    assert_eq!(
        headers.lock().unwrap().len(),
        1,
        "the retry must never reach the hanging server"
    );
}
