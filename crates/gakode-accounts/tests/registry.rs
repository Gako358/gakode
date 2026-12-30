mod common;

use common::{FakeServer, temp_dir, test_paths};
use gakode_accounts::{Accounts, CopilotEndpoints};
use gakode_contracts::testing::test_settings;
use gakode_contracts::{CheckStatus, EngineKind, ModelErrorKind, ModelRegistry, WireApi};
use gakode_core::Paths;
use gakode_core::config::ModelRef;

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
