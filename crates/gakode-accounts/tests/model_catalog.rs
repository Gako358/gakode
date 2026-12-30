mod common;

use std::collections::BTreeMap;

use common::FakeServer;
use gakode_accounts::{CopilotEndpoints, CopilotSession};
use gakode_contracts::WireApi;
use gakode_core::Secret;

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

#[tokio::test]
async fn model_list_picks_the_wire_api() {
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
                "data": [
                    { "id": "claude-sonnet", "supported_endpoints": ["/v1/messages"] },
                    { "id": "gpt-5-codex", "supported_endpoints": ["/responses"] },
                    { "id": "gpt-4o", "supported_endpoints": ["/chat/completions"] },
                    { "id": "mystery-model", "supported_endpoints": ["/unknown"] },
                ]
            }),
        )
        .await;

    let session = CopilotSession::new(endpoints(&server), Secret::new("ghu_test".to_string()));
    let models: BTreeMap<_, _> = session
        .models()
        .await
        .expect("fetch models")
        .into_iter()
        .collect();

    assert_eq!(
        models.get("claude-sonnet").unwrap().wire_api,
        Some(WireApi::Messages)
    );
    assert_eq!(
        models.get("gpt-5-codex").unwrap().wire_api,
        Some(WireApi::Responses)
    );
    assert_eq!(models.get("gpt-4o").unwrap().wire_api, Some(WireApi::Chat));
    assert_eq!(models.get("mystery-model").unwrap().wire_api, None);
}
