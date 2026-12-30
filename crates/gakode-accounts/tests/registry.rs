mod common;

use common::{FakeResponse, FakeServer, temp_dir, test_paths};
use gakode_accounts::{Accounts, CopilotEndpoints};
use gakode_contracts::testing::test_settings;
use gakode_contracts::{
    CheckStatus, EngineKind, Initiator, Message, ModelClient, ModelErrorKind, ModelEvent,
    ModelRegistry, ModelRequest, Part, Role, StopReason, ToolResult, ToolSpec, WireApi,
};
use gakode_core::Paths;
use gakode_core::config::{ModelRef, OpenAiApi};
use serde_json::{Value, json};

fn endpoints(server: &FakeServer) -> CopilotEndpoints {
    CopilotEndpoints {
        oauth_base: server.base_url(),
        token_base: server.base_url(),
    }
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn model_ref(provider: &str, model: &str) -> ModelRef {
    ModelRef {
        provider: provider.to_string(),
        model: model.to_string(),
    }
}

/// `Arc<dyn ModelClient>` isn't `Debug`, so `Result::expect_err` can't be
/// used on `client()`'s return value directly.
fn expect_client_err(
    result: Result<std::sync::Arc<dyn gakode_contracts::ModelClient>, gakode_contracts::ModelError>,
) -> gakode_contracts::ModelError {
    match result {
        Ok(_) => panic!("expected an error, got a client"),
        Err(e) => e,
    }
}

/// Builds `Settings` with the given providers/models and a "default"
/// profile pointed at `default_model`.
fn settings_with(
    providers: serde_json::Value,
    models: serde_json::Value,
    default_model: &str,
) -> std::sync::Arc<gakode_contracts::SettingsHandle> {
    test_settings(
        serde_json::json!({
            "providers": providers,
            "models": models,
            "profiles": {
                "default": {
                    "default": { "model": default_model, "variant": null },
                    "agents": {},
                    "extraModels": [],
                }
            },
        }),
        vec![],
    )
}

fn seed_credentials(paths: &Paths, github_token: Option<&str>, anthropic_key: Option<&str>) {
    let mut providers = serde_json::Map::new();
    if let Some(token) = github_token {
        providers.insert(
            "github-copilot".to_string(),
            serde_json::json!({ "githubToken": token }),
        );
    }
    if let Some(key) = anthropic_key {
        providers.insert(
            "anthropic".to_string(),
            serde_json::json!({ "apiKey": key }),
        );
    }
    std::fs::create_dir_all(paths.credentials().parent().unwrap()).unwrap();
    std::fs::write(
        paths.credentials(),
        serde_json::json!({ "version": 1, "providers": providers }).to_string(),
    )
    .unwrap();
}

fn seed_api_key(paths: &Paths, provider: &str, key: &str) {
    let mut providers = serde_json::Map::new();
    providers.insert(provider.to_string(), serde_json::json!({ "apiKey": key }));
    std::fs::create_dir_all(paths.credentials().parent().unwrap()).unwrap();
    std::fs::write(
        paths.credentials(),
        serde_json::json!({ "version": 1, "providers": providers }).to_string(),
    )
    .unwrap();
}

fn check_by_name<'a>(
    checks: &'a [gakode_contracts::Check],
    name: &str,
) -> &'a gakode_contracts::Check {
    checks
        .iter()
        .find(|check| check.name == name)
        .unwrap_or_else(|| panic!("missing check for {name}; got {checks:?}"))
}

fn request_with_tool(model: &str) -> ModelRequest {
    ModelRequest {
        model: model.to_string(),
        system: std::sync::Arc::from("be useful"),
        messages: vec![Message {
            role: Role::User,
            parts: vec![Part::Text {
                text: "Echo hello".into(),
            }],
        }],
        tools: std::sync::Arc::from(vec![ToolSpec {
            name: "echo".to_string(),
            description: "Echo input".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {"text": {"type": "string"}},
                "required": ["text"],
                "additionalProperties": false,
            }),
        }]),
        max_output_tokens: 32,
        effort: None,
        extra: serde_json::Map::new(),
        cache_key: "registry-test".to_string(),
        initiator: Initiator::User,
    }
}

fn sse(body: String) -> FakeResponse {
    FakeResponse {
        status: 200,
        headers: vec![("Content-Type".to_string(), "text/event-stream".to_string())],
        body,
    }
}

fn chat_sse(delta: Value, finish: &str) -> FakeResponse {
    let chunk = json!({"choices":[{"index":0,"delta":delta,"finish_reason":null}]});
    let end = json!({"choices":[{"index":0,"delta":{},"finish_reason":finish}]});
    let usage = json!({"choices":[],"usage":{"prompt_tokens":1,"completion_tokens":1}});
    sse(format!(
        "data: {chunk}\n\ndata: {end}\n\ndata: {usage}\n\ndata: [DONE]\n\n"
    ))
}

fn responses_sse(item: Value) -> FakeResponse {
    let done = json!({"type":"response.output_item.done","output_index":0,"item":item});
    let completed = json!({
        "type":"response.completed",
        "response":{"status":"completed","output":[item],"usage":{"input_tokens":1,"output_tokens":1}}
    });
    sse(format!(
        "event: response.output_item.done\ndata: {done}\n\nevent: response.completed\ndata: {completed}\n\n"
    ))
}

#[tokio::test]
async fn claude_code_info_is_claude_code_and_client_is_unsupported() {
    let tmp = temp_dir("claude-code");
    let paths = test_paths(&tmp.0);
    let settings = settings_with(
        serde_json::json!({
            "claude": { "kind": "claude-code", "program": "claude" }
        }),
        serde_json::json!({}),
        "claude/claude-opus",
    );
    let accounts = Accounts::new(settings, &paths).expect("accounts constructs");

    let model = model_ref("claude", "claude-opus");
    let info = accounts.info(&model).await.expect("info resolves");
    assert_eq!(info.engine, EngineKind::ClaudeCode);

    let err = expect_client_err(accounts.client(&model).await);
    assert_eq!(err.kind, ModelErrorKind::Unsupported);
}

#[tokio::test]
async fn model_missing_from_copilot_list_gives_invalid_request() {
    let server = FakeServer::start().await;
    server
        .push_json(
            200,
            serde_json::json!({
                "token": "tok",
                "expires_at": now() + 3600,
                "endpoints": { "api": server.base_url() },
            }),
        )
        .await;
    server
        .push_json(
            200,
            serde_json::json!({
                "data": [{ "id": "some-other-model", "supported_endpoints": ["/v1/messages"] }]
            }),
        )
        .await;

    let tmp = temp_dir("model-missing");
    let paths = test_paths(&tmp.0);
    seed_credentials(&paths, Some("ghu_test"), None);
    let settings = settings_with(
        serde_json::json!({ "github-copilot": { "kind": "copilot" } }),
        serde_json::json!({}),
        "github-copilot/some-other-model",
    );
    let accounts =
        Accounts::new_with_endpoints(settings, &paths, endpoints(&server)).expect("constructs");

    let err = expect_client_err(
        accounts
            .client(&model_ref("github-copilot", "not-in-the-list"))
            .await,
    );
    assert_eq!(err.kind, ModelErrorKind::InvalidRequest);
    assert!(err.message.contains("not-in-the-list"));
}

#[tokio::test]
async fn model_with_only_an_unknown_endpoint_gives_unsupported() {
    let server = FakeServer::start().await;
    server
        .push_json(
            200,
            serde_json::json!({
                "token": "tok",
                "expires_at": now() + 3600,
                "endpoints": { "api": server.base_url() },
            }),
        )
        .await;
    server
        .push_json(
            200,
            serde_json::json!({
                "data": [{ "id": "exotic-model", "supported_endpoints": ["/v99/exotic"] }]
            }),
        )
        .await;

    let tmp = temp_dir("model-unsupported");
    let paths = test_paths(&tmp.0);
    seed_credentials(&paths, Some("ghu_test"), None);
    let settings = settings_with(
        serde_json::json!({ "github-copilot": { "kind": "copilot" } }),
        serde_json::json!({}),
        "github-copilot/exotic-model",
    );
    let accounts =
        Accounts::new_with_endpoints(settings, &paths, endpoints(&server)).expect("constructs");

    let err = expect_client_err(
        accounts
            .client(&model_ref("github-copilot", "exotic-model"))
            .await,
    );
    assert_eq!(err.kind, ModelErrorKind::Unsupported);
}

#[tokio::test]
async fn context_and_output_limits_prefer_config_over_catalog_over_defaults() {
    let server = FakeServer::start().await;
    let catalog_response = serde_json::json!({
        "data": [{
            "id": "catalog-model",
            "supported_endpoints": ["/v1/messages"],
            "capabilities": { "limits": {
                "max_context_window_tokens": 128000,
                "max_output_tokens": 4096
            }}
        }]
    });
    let token_response = serde_json::json!({
        "token": "tok",
        "expires_at": now() + 3600,
        "endpoints": { "api": server.base_url() },
    });
    // Two separate `Accounts` below, each with its own fresh session and
    // catalog cache, so each needs its own token renewal + catalog fetch.
    server.push_json(200, token_response.clone()).await;
    server.push_json(200, catalog_response.clone()).await;
    server.push_json(200, token_response).await;
    server.push_json(200, catalog_response).await;

    let tmp = temp_dir("limits-catalog");
    let paths = test_paths(&tmp.0);
    seed_credentials(&paths, Some("ghu_test"), None);
    let settings = settings_with(
        serde_json::json!({ "github-copilot": { "kind": "copilot" } }),
        serde_json::json!({}),
        "github-copilot/catalog-model",
    );
    let accounts =
        Accounts::new_with_endpoints(settings, &paths, endpoints(&server)).expect("constructs");

    // No config entry at all: falls back to the catalog's numbers.
    let info = accounts
        .info(&model_ref("github-copilot", "catalog-model"))
        .await
        .expect("info resolves");
    assert_eq!(info.context_tokens, Some(128000));
    assert_eq!(info.max_output_tokens, 4096);

    // A config entry wins over the catalog.
    let settings_with_config = settings_with(
        serde_json::json!({ "github-copilot": { "kind": "copilot" } }),
        serde_json::json!({
            "github-copilot/catalog-model": {
                "contextTokens": null,
                "maxOutputTokens": 8000,
                "price": null,
                "variants": {}
            }
        }),
        "github-copilot/catalog-model",
    );
    let accounts_with_config =
        Accounts::new_with_endpoints(settings_with_config, &paths, endpoints(&server))
            .expect("constructs");
    let info2 = accounts_with_config
        .info(&model_ref("github-copilot", "catalog-model"))
        .await
        .expect("info resolves");
    assert_eq!(
        info2.max_output_tokens, 8000,
        "config.json's maxOutputTokens must win over the catalog's"
    );
    assert_eq!(
        info2.context_tokens,
        Some(128000),
        "contextTokens is unset in config, so the catalog's still applies"
    );
}

#[tokio::test]
async fn context_and_output_limits_fall_back_to_hardcoded_defaults() {
    let tmp = temp_dir("limits-default");
    let paths = test_paths(&tmp.0);
    let settings = settings_with(
        serde_json::json!({
            "anthropic": { "kind": "anthropic", "baseUrl": "https://example.invalid", "apiKeyFile": null }
        }),
        serde_json::json!({}),
        "anthropic/claude",
    );
    let accounts = Accounts::new(settings, &paths).expect("constructs");

    let info = accounts
        .info(&model_ref("anthropic", "claude"))
        .await
        .expect("info resolves");
    assert_eq!(info.context_tokens, None);
    assert_eq!(info.max_output_tokens, 32_000);
}

#[tokio::test]
async fn model_catalog_is_single_flighted_under_concurrent_calls() {
    let server = FakeServer::start().await;
    server
        .push_json(
            200,
            serde_json::json!({
                "token": "tok",
                "expires_at": now() + 3600,
                "endpoints": { "api": server.base_url() },
            }),
        )
        .await;
    server
        .push_json(
            200,
            serde_json::json!({
                "data": [{ "id": "shared-model", "supported_endpoints": ["/chat/completions"] }]
            }),
        )
        .await;

    let tmp = temp_dir("catalog-single-flight");
    let paths = test_paths(&tmp.0);
    seed_credentials(&paths, Some("ghu_test"), None);
    let settings = settings_with(
        serde_json::json!({ "github-copilot": { "kind": "copilot" } }),
        serde_json::json!({}),
        "github-copilot/shared-model",
    );
    let accounts = std::sync::Arc::new(
        Accounts::new_with_endpoints(settings, &paths, endpoints(&server)).expect("constructs"),
    );

    let mut handles = Vec::new();
    for _ in 0..8 {
        let accounts = accounts.clone();
        handles.push(tokio::spawn(async move {
            accounts.copilot_wire_api("shared-model").await
        }));
    }
    for handle in handles {
        handle.await.unwrap().expect("resolves");
    }

    assert_eq!(
        server.requests().await.len(),
        2,
        "one token renewal and one models fetch, regardless of how many callers raced"
    );
}

#[tokio::test]
async fn model_catalog_is_cached_only_up_to_its_ttl() {
    let server = FakeServer::start().await;
    server
        .push_json(
            200,
            serde_json::json!({
                "token": "tok",
                "expires_at": now() + 3600,
                "endpoints": { "api": server.base_url() },
            }),
        )
        .await;
    server
        .push_json(
            200,
            serde_json::json!({
                "data": [{ "id": "flip-model", "supported_endpoints": ["/v1/messages"] }]
            }),
        )
        .await;
    server
        .push_json(
            200,
            serde_json::json!({
                "data": [{ "id": "flip-model", "supported_endpoints": ["/chat/completions"] }]
            }),
        )
        .await;

    let tmp = temp_dir("catalog-ttl");
    let paths = test_paths(&tmp.0);
    seed_credentials(&paths, Some("ghu_test"), None);
    let settings = settings_with(
        serde_json::json!({ "github-copilot": { "kind": "copilot" } }),
        serde_json::json!({}),
        "github-copilot/flip-model",
    );
    let accounts = Accounts::new_with_endpoints_and_catalog_ttl(
        settings,
        &paths,
        endpoints(&server),
        std::time::Duration::from_millis(10),
    )
    .expect("constructs");

    let first = accounts
        .copilot_wire_api("flip-model")
        .await
        .expect("resolves");
    assert_eq!(first, WireApi::Messages);

    // Immediately again: still within the 10ms TTL, so the cache is used
    // and no extra /models request happens.
    let cached = accounts
        .copilot_wire_api("flip-model")
        .await
        .expect("resolves from cache");
    assert_eq!(cached, WireApi::Messages);

    tokio::time::sleep(std::time::Duration::from_millis(60)).await;
    let refetched = accounts
        .copilot_wire_api("flip-model")
        .await
        .expect("refetches past the ttl");
    assert_eq!(
        refetched,
        WireApi::Chat,
        "a refetch past the ttl must see the server's second, different answer"
    );
}

#[tokio::test]
async fn refresh_picks_up_a_login_done_by_another_process() {
    let server = FakeServer::start().await;
    server
        .push_json(
            200,
            serde_json::json!({
                "token": "tok",
                "expires_at": now() + 3600,
                "endpoints": { "api": server.base_url() },
            }),
        )
        .await;

    let tmp = temp_dir("refresh-other-process");
    let paths = test_paths(&tmp.0);
    let settings = settings_with(
        serde_json::json!({ "github-copilot": { "kind": "copilot" } }),
        serde_json::json!({}),
        "github-copilot/some-model",
    );
    // Not logged in yet: credentials.json does not exist at construction time.
    let accounts =
        Accounts::new_with_endpoints(settings, &paths, endpoints(&server)).expect("constructs");

    let before = accounts.check().await;
    assert!(
        before.iter().any(|c| c.status == CheckStatus::Warn),
        "not logged in yet: {before:?}"
    );

    // Simulate a separate `gakode login copilot` process writing the file.
    seed_credentials(&paths, Some("ghu_test"), None);
    accounts.refresh();

    let after = accounts.check().await;
    assert!(
        after.iter().any(|c| c.status == CheckStatus::Ok),
        "refresh() must pick up the login written by another process: {after:?}"
    );
}

#[tokio::test]
async fn check_never_prints_a_secret() {
    let server = FakeServer::start().await;
    server
        .push_json(
            200,
            serde_json::json!({
                "token": "tok",
                "expires_at": now() + 3600,
                "endpoints": { "api": server.base_url() },
            }),
        )
        .await;

    let tmp = temp_dir("check-no-secret");
    let paths = test_paths(&tmp.0);
    let github_token = "ghu_doctor_must_not_print_me";
    let anthropic_key = "sk-doctor-must-not-print-me";
    seed_credentials(&paths, Some(github_token), Some(anthropic_key));

    let settings = settings_with(
        serde_json::json!({
            "github-copilot": { "kind": "copilot" },
            "anthropic": { "kind": "anthropic", "baseUrl": "https://example.invalid", "apiKeyFile": null }
        }),
        serde_json::json!({}),
        "anthropic/claude",
    );
    let accounts =
        Accounts::new_with_endpoints(settings, &paths, endpoints(&server)).expect("constructs");

    let checks = accounts.check().await;
    assert!(!checks.is_empty());
    for check in &checks {
        assert!(
            !check.detail.contains(github_token),
            "check for {} leaked the github token: {}",
            check.name,
            check.detail
        );
        assert!(
            !check.detail.contains(anthropic_key),
            "check for {} leaked the anthropic key: {}",
            check.name,
            check.detail
        );
    }

    // Also exercise the failure path (a revoked token): still no secret.
    let server2 = FakeServer::start().await;
    server2
        .push_json(401, serde_json::json!({ "error": "revoked" }))
        .await;
    let settings2 = settings_with(
        serde_json::json!({ "github-copilot": { "kind": "copilot" } }),
        serde_json::json!({}),
        "github-copilot/some-model",
    );
    let tmp2 = temp_dir("check-no-secret-revoked");
    let paths2 = test_paths(&tmp2.0);
    seed_credentials(&paths2, Some(github_token), None);
    let accounts2 =
        Accounts::new_with_endpoints(settings2, &paths2, endpoints(&server2)).expect("constructs");
    let checks2 = accounts2.check().await;
    for check in &checks2 {
        assert!(
            !check.detail.contains(github_token),
            "failed check for {} leaked the github token: {}",
            check.name,
            check.detail
        );
        if check.status == CheckStatus::Fail {
            assert!(
                check.detail.contains("gakode login copilot"),
                "a failed copilot check should still guide the user: {}",
                check.detail
            );
        }
    }
}

async fn stream_part(client: &dyn ModelClient, req: ModelRequest, stop: StopReason) -> Part {
    let mut stream = client
        .stream(req, tokio_util::sync::CancellationToken::new())
        .await
        .expect("stream starts");
    let mut parts = Vec::new();
    let mut stopped = false;
    while let Some(event) = std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
        assert!(!stopped, "event after stop");
        match event.expect("valid stream") {
            ModelEvent::PartDone { part, .. } => parts.push(part),
            ModelEvent::Stop { reason } => {
                assert_eq!(reason, stop);
                stopped = true;
            }
            _ => {}
        }
    }
    assert!(stopped);
    assert_eq!(parts.len(), 1);
    parts.pop().unwrap()
}

async fn tool_turn(client: &dyn ModelClient, model: &str) {
    let mut req = request_with_tool(model);
    let part = stream_part(client, req.clone(), StopReason::ToolUse).await;
    let Part::ToolCall { call } = &part else {
        panic!("expected a tool call");
    };
    assert_eq!(call.provider_id, "call_42");
    assert_eq!(call.name, "echo");
    assert_eq!(call.args, serde_json::json!({"text": "hello"}));
    let output = Part::ToolOutput {
        call_id: call.id.clone(),
        provider_id: call.provider_id.clone(),
        result: ToolResult::text("echoed: hello"),
    };
    req.messages.push(Message {
        role: Role::Assistant,
        parts: vec![part],
    });
    req.messages.push(Message {
        role: Role::User,
        parts: vec![output],
    });
    req.initiator = Initiator::Agent;
    assert_eq!(
        stream_part(client, req, StopReason::EndTurn).await,
        Part::Text { text: "ok".into() }
    );
}

async fn tool_round_trip(
    name: &str,
    kind: &str,
    api: OpenAiApi,
    version: Option<&str>,
    path: &str,
) {
    let server = FakeServer::start().await;
    match api {
        OpenAiApi::Chat => {
            server
                .push(chat_sse(
                    json!({
                        "role":"assistant", "tool_calls":[{
                            "index":0, "id":"call_42", "type":"function",
                            "function":{"name":"echo","arguments":r#"{"text":"hello"}"#}
                        }]
                    }),
                    "tool_calls",
                ))
                .await;
            server.push(chat_sse(json!({"content":"ok"}), "stop")).await;
        }
        OpenAiApi::Responses => {
            server
                .push(responses_sse(json!({
                    "type":"function_call", "id":"fc_7", "call_id":"call_42",
                    "name":"echo", "arguments":r#"{"text":"hello"}"#
                })))
                .await;
            server
                .push(responses_sse(json!({
                    "type":"message", "role":"assistant",
                    "content":[{"type":"output_text", "text":"ok"}]
                })))
                .await;
        }
    }

    let tmp = temp_dir(name);
    let paths = test_paths(&tmp.0);
    seed_api_key(&paths, name, "stored-not-file");
    let key_file = tmp.0.join("key");
    std::fs::write(&key_file, "fixture-key\n").unwrap();
    let mut provider = json!({
        "kind":kind, "api":api, "apiKeyFile":key_file,
        "baseUrl":format!("{}/openai/v1", server.base_url())
    });
    let (model, header, value, absent) = if kind == "azure" {
        provider["apiVersion"] = json!(version);
        (
            "gpt-4.1-mini-deployment",
            "api-key",
            "fixture-key",
            "authorization",
        )
    } else {
        (
            "gpt-4o-mini",
            "authorization",
            "Bearer fixture-key",
            "api-key",
        )
    };
    let settings = settings_with(
        json!({(name):provider}),
        json!({}),
        &format!("{name}/{model}"),
    );
    let accounts = Accounts::new(settings, &paths).unwrap();
    let client = accounts.client(&model_ref(name, model)).await.unwrap();
    tool_turn(client.as_ref(), model).await;

    let captured = server.captured_requests().await;
    assert_eq!(captured.len(), 2);
    for request in &captured {
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, path);
        assert!(
            request
                .headers
                .iter()
                .any(|(k, v)| k == header && v == value)
        );
        assert!(
            !request
                .headers
                .iter()
                .any(|(k, _)| k == absent || k == "x-api-key")
        );
        let body: Value = serde_json::from_str(&request.body).unwrap();
        assert_eq!(body["model"], model);
        assert_eq!(body["stream"], true);
        let tool = &body["tools"][0];
        assert_eq!(tool["type"], "function");
        match api {
            OpenAiApi::Chat => assert_eq!(tool["function"]["name"], "echo"),
            OpenAiApi::Responses => assert_eq!(tool["name"], "echo"),
        }
    }
    let follow_up: Value = serde_json::from_str(&captured[1].body).unwrap();
    match api {
        OpenAiApi::Chat => {
            let messages = &follow_up["messages"];
            assert_eq!(messages[2]["tool_calls"][0]["id"], "call_42");
            assert_eq!(
                messages[3],
                json!({
                    "role":"tool", "tool_call_id":"call_42", "content":"echoed: hello"
                })
            );
        }
        OpenAiApi::Responses => {
            let input = &follow_up["input"];
            assert_eq!(input[1]["type"], "function_call");
            assert_eq!(input[1]["call_id"], "call_42");
            assert_eq!(
                input[2],
                json!({
                    "type":"function_call_output", "call_id":"call_42", "output":"echoed: hello"
                })
            );
        }
    }
}

#[tokio::test]
async fn openai_chat_client_uses_bearer_auth_and_chat_endpoint() {
    tool_round_trip(
        "local",
        "openai",
        OpenAiApi::Chat,
        None,
        "/openai/v1/chat/completions",
    )
    .await;
}

#[tokio::test]
async fn openai_responses_tool_round_trip() {
    tool_round_trip(
        "office",
        "openai",
        OpenAiApi::Responses,
        None,
        "/openai/v1/responses",
    )
    .await;
}

#[tokio::test]
async fn azure_responses_client_uses_api_key_header_and_responses_endpoint() {
    tool_round_trip(
        "east",
        "azure",
        OpenAiApi::Responses,
        None,
        "/openai/v1/responses",
    )
    .await;
}

#[tokio::test]
async fn azure_preview_tool_round_trips() {
    tool_round_trip(
        "west",
        "azure",
        OpenAiApi::Chat,
        Some("preview"),
        "/openai/v1/chat/completions?api-version=preview",
    )
    .await;
    tool_round_trip(
        "east",
        "azure",
        OpenAiApi::Responses,
        Some("preview"),
        "/openai/v1/responses?api-version=preview",
    )
    .await;
}

#[tokio::test]
async fn azure_invalid_version_rejected_before_request() {
    let server = FakeServer::start().await;
    let tmp = temp_dir("bad-version");
    let paths = test_paths(&tmp.0);
    seed_api_key(&paths, "west", "fixture-key");
    for version in ["", "preview&extra=true", "preview#fragment", "bad version"] {
        let settings = settings_with(
            json!({"west":{
                "kind":"azure", "baseUrl":format!("{}/openai/v1", server.base_url()),
                "api":"responses", "apiVersion":version, "apiKeyFile":null
            }}),
            json!({}),
            "west/deployment",
        );
        let accounts = Accounts::new(settings, &paths).unwrap();
        let err = expect_client_err(accounts.client(&model_ref("west", "deployment")).await);
        assert_eq!(err.kind, ModelErrorKind::InvalidRequest);
    }
    assert!(server.requests().await.is_empty());
}

#[tokio::test]
async fn key_file_errors_do_not_disclose_secrets_or_use_stored_credentials() {
    let server = FakeServer::start().await;
    for kind in ["openai", "azure"] {
        let tmp = temp_dir(kind);
        let paths = test_paths(&tmp.0);
        let file = tmp.0.join("key");
        seed_api_key(&paths, "work", "stored-private");
        let settings = settings_with(
            json!({"work":{
                "kind":kind, "baseUrl":server.base_url(), "api":"chat", "apiKeyFile":file
            }}),
            json!({}),
            "work/deployment",
        );
        let accounts = Accounts::new(settings, &paths).unwrap();
        for contents in [None, Some(b"file-private\xff".as_slice())] {
            if let Some(bytes) = contents {
                std::fs::write(&file, bytes).unwrap();
            }
            let err = expect_client_err(accounts.client(&model_ref("work", "deployment")).await);
            let checks = accounts.check().await;
            let diagnostics = format!("{err:?} {checks:?}");
            assert!(!diagnostics.contains("file-private"));
            assert!(!diagnostics.contains("stored-private"));
        }
    }
    assert!(server.requests().await.is_empty());
}

#[tokio::test]
async fn empty_key_file_counts_as_failure_for_doctor() {
    let tmp = temp_dir("doctor-empty-file");
    let paths = test_paths(&tmp.0);
    let file = tmp.0.join("key");

    let settings = settings_with(
        json!({"east":{
            "kind":"azure", "baseUrl":"https://example.invalid/openai/v1", "api":"responses", "apiKeyFile":file
        }}),
        json!({}),
        "east/deployment",
    );
    let accounts = Accounts::new(settings, &paths).unwrap();

    std::fs::write(&file, "").unwrap();
    let checks = accounts.check().await;
    let east = check_by_name(&checks, "east");
    assert_eq!(east.status, CheckStatus::Fail);
    assert!(east.detail.contains("blank key file"));

    std::fs::write(&file, "  \n\t ").unwrap();
    let checks = accounts.check().await;
    let east = check_by_name(&checks, "east");
    assert_eq!(east.status, CheckStatus::Fail);
    assert!(east.detail.contains("blank key file"));

    std::fs::write(&file, "fixture-key\n").unwrap();
    let checks = accounts.check().await;
    let east = check_by_name(&checks, "east");
    assert_eq!(east.status, CheckStatus::Ok);
    assert_eq!(east.detail, "key file present");
}

#[tokio::test]
async fn custom_provider_missing_key_points_to_api_key_file() {
    let server = FakeServer::start().await;
    let tmp = temp_dir("custom-missing-key");
    let paths = test_paths(&tmp.0);
    let settings = settings_with(
        json!({"office":{
            "kind":"openai", "baseUrl":server.base_url(), "api":"responses", "apiKeyFile":null
        }}),
        json!({}),
        "office/deployment",
    );
    let accounts = Accounts::new(settings, &paths).unwrap();

    let checks = accounts.check().await;
    let office = check_by_name(&checks, "office");
    assert_eq!(office.status, CheckStatus::Warn);
    assert!(office.detail.contains("providers.office.apiKeyFile"));
    assert!(office.detail.contains("do not support `gakode login`"));

    let err = expect_client_err(accounts.client(&model_ref("office", "deployment")).await);
    assert_eq!(err.kind, ModelErrorKind::Auth);
    assert!(err.message.contains("providers.office.apiKeyFile"));
    assert!(err.message.contains("do not support `gakode login`"));
    assert!(server.requests().await.is_empty());
}

#[tokio::test]
async fn blank_stored_key_is_rejected_without_fallback_or_request() {
    let server = FakeServer::start().await;
    let tmp = temp_dir("blank-stored-key");
    let paths = test_paths(&tmp.0);
    seed_api_key(&paths, "east", "  \n\t ");
    let settings = settings_with(
        json!({"east":{
            "kind":"azure", "baseUrl":server.base_url(), "api":"chat", "apiKeyFile":null
        }}),
        json!({}),
        "east/deployment",
    );
    let accounts = Accounts::new(settings, &paths).unwrap();

    let checks = accounts.check().await;
    let east = check_by_name(&checks, "east");
    assert_eq!(east.status, CheckStatus::Fail);
    assert!(east.detail.contains("blank"));
    assert!(east.detail.contains("providers.east.apiKeyFile"));

    let err = expect_client_err(accounts.client(&model_ref("east", "deployment")).await);
    assert_eq!(err.kind, ModelErrorKind::Auth);
    assert!(err.message.contains("blank"));
    assert!(err.message.contains("apiKeyFile"));
    assert!(server.requests().await.is_empty());
}

#[tokio::test]
async fn anthropic_missing_key_keeps_login_advice() {
    let tmp = temp_dir("anthropic-login-advice");
    let paths = test_paths(&tmp.0);
    let settings = settings_with(
        json!({"anthropic":{
            "kind":"anthropic", "baseUrl":"https://api.anthropic.com", "apiKeyFile":null
        }}),
        json!({}),
        "anthropic/claude-3-7-sonnet-latest",
    );
    let accounts = Accounts::new(settings, &paths).unwrap();

    let checks = accounts.check().await;
    let anthropic = check_by_name(&checks, "anthropic");
    assert_eq!(anthropic.status, CheckStatus::Warn);
    assert!(anthropic.detail.contains("gakode login anthropic"));

    let err = expect_client_err(
        accounts
            .client(&model_ref("anthropic", "claude-3-7-sonnet-latest"))
            .await,
    );
    assert_eq!(err.kind, ModelErrorKind::Auth);
    assert!(err.message.contains("gakode login anthropic"));
}
