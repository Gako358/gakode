mod common;

use common::FakeServer;
use gakode_accounts::{CopilotEndpoints, CopilotSession};
use gakode_contracts::ModelErrorKind;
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
async fn caches_token_until_near_expiry() {
    let server = FakeServer::start().await;
    server
        .push_json(
            200,
            serde_json::json!({
                "token": "tok-far",
                "expires_at": now() + 3600,
                "endpoints": { "api": server.base_url() },
            }),
        )
        .await;

    let session = CopilotSession::new(endpoints(&server), Secret::new("ghu_test".to_string()));
    let (first, _) = session.access_token().await.expect("first renewal");
    let (second, _) = session.access_token().await.expect("cached token");
    assert_eq!(first.expose(), second.expose());
    assert_eq!(
        server.requests().await.len(),
        1,
        "no second renewal request"
    );
    assert!(
        server.captured_requests().await[0]
            .headers
            .iter()
            .any(|(name, value)| name == "user-agent" && value.starts_with("gakode/")),
        "GitHub rejects renewals without a user-agent"
    );
}

#[tokio::test]
async fn renews_before_expiry() {
    let server = FakeServer::start().await;
    server
        .push_json(
            200,
            serde_json::json!({
                "token": "tok-soon",
                "expires_at": now() + 30,
                "endpoints": { "api": server.base_url() },
            }),
        )
        .await;
    server
        .push_json(
            200,
            serde_json::json!({
                "token": "tok-renewed",
                "expires_at": now() + 3600,
                "endpoints": { "api": server.base_url() },
            }),
        )
        .await;

    let session = CopilotSession::new(endpoints(&server), Secret::new("ghu_test".to_string()));
    let (first, _) = session.access_token().await.expect("first renewal");
    let (second, _) = session
        .access_token()
        .await
        .expect("renewed ahead of expiry");
    assert_eq!(first.expose(), "tok-soon");
    assert_eq!(second.expose(), "tok-renewed");
    assert_eq!(
        server.requests().await.len(),
        2,
        "renewed ahead of the 60s margin"
    );
}

#[tokio::test]
async fn a_401_triggers_exactly_one_renewal() {
    let server = FakeServer::start().await;
    server
        .push_json(
            200,
            serde_json::json!({
                "token": "tok-before-401",
                "expires_at": now() + 3600,
                "endpoints": { "api": server.base_url() },
            }),
        )
        .await;
    server
        .push_json(
            200,
            serde_json::json!({
                "token": "tok-after-401",
                "expires_at": now() + 3600,
                "endpoints": { "api": server.base_url() },
            }),
        )
        .await;

    let session = CopilotSession::new(endpoints(&server), Secret::new("ghu_test".to_string()));
    let (before, _) = session.access_token().await.expect("initial token");
    assert_eq!(before.expose(), "tok-before-401");

    // Simulate the caller reacting to a 401 from the wire client.
    session.invalidate().await;

    let (after, _) = session
        .access_token()
        .await
        .expect("renewed after invalidate");
    assert_eq!(after.expose(), "tok-after-401");

    let (again, _) = session.access_token().await.expect("still cached");
    assert_eq!(again.expose(), "tok-after-401");
    assert_eq!(
        server.requests().await.len(),
        2,
        "exactly one renewal for the one invalidate"
    );
}

/// IF-04/IF-03: several calls at the same time after the cached token's
/// expiry margin has passed must still lead to exactly one renewal.
#[tokio::test]
async fn concurrent_calls_after_expiry_trigger_one_renewal() {
    let server = FakeServer::start().await;
    server
        .push_json(
            200,
            serde_json::json!({
                "token": "tok-soon",
                "expires_at": now() + 30,
                "endpoints": { "api": server.base_url() },
            }),
        )
        .await;
    server
        .push_json(
            200,
            serde_json::json!({
                "token": "tok-renewed-concurrently",
                "expires_at": now() + 3600,
                "endpoints": { "api": server.base_url() },
            }),
        )
        .await;

    let session = std::sync::Arc::new(CopilotSession::new(
        endpoints(&server),
        Secret::new("ghu_test".to_string()),
    ));
    session.access_token().await.expect("first renewal");

    let mut handles = Vec::new();
    for _ in 0..8 {
        let session = session.clone();
        handles.push(tokio::spawn(async move {
            session
                .access_token()
                .await
                .map(|(t, _)| t.expose().to_string())
        }));
    }
    let mut results = Vec::new();
    for handle in handles {
        results.push(handle.await.unwrap().expect("renews"));
    }

    assert!(
        results.iter().all(|t| t == "tok-renewed-concurrently"),
        "every concurrent caller must see the same, single renewal"
    );
    assert_eq!(
        server.requests().await.len(),
        2,
        "the first renewal plus exactly one more for all 8 concurrent callers past the margin"
    );
}

/// IF-04: a revoked GitHub token looks like any other failed renewal (the
/// token endpoint answers 401) and must give `ModelErrorKind::Auth` telling
/// the user to log in again, never a leftover token value.
#[tokio::test]
async fn revoked_github_token_gives_auth_error_telling_to_relogin() {
    let server = FakeServer::start().await;
    server
        .push_json(401, serde_json::json!({ "error": "Bad credentials" }))
        .await;

    let session = CopilotSession::new(
        endpoints(&server),
        Secret::new("ghu_revoked_token_value".to_string()),
    );
    let err = session
        .access_token()
        .await
        .expect_err("a revoked token cannot renew");

    let model_err: gakode_contracts::ModelError = err.into();
    assert_eq!(model_err.kind, ModelErrorKind::Auth);
    assert!(
        model_err.message.contains("gakode login copilot"),
        "message should tell the user to log in again: {}",
        model_err.message
    );
    assert!(
        !model_err.message.contains("ghu_revoked_token_value"),
        "message must never contain the token: {}",
        model_err.message
    );
}

/// IF-04/IF-03: several calls at the same time after a 401 (`invalidate`)
/// must still lead to exactly one renewal, not one per caller.
#[tokio::test]
async fn concurrent_calls_after_invalidate_trigger_one_renewal() {
    let server = FakeServer::start().await;
    server
        .push_json(
            200,
            serde_json::json!({
                "token": "tok-initial",
                "expires_at": now() + 3600,
                "endpoints": { "api": server.base_url() },
            }),
        )
        .await;
    server
        .push_json(
            200,
            serde_json::json!({
                "token": "tok-after-concurrent-renewal",
                "expires_at": now() + 3600,
                "endpoints": { "api": server.base_url() },
            }),
        )
        .await;

    let session = std::sync::Arc::new(CopilotSession::new(
        endpoints(&server),
        Secret::new("ghu_test".to_string()),
    ));
    session.access_token().await.expect("initial renewal");
    session.invalidate().await;

    let mut handles = Vec::new();
    for _ in 0..8 {
        let session = session.clone();
        handles.push(tokio::spawn(async move {
            session
                .access_token()
                .await
                .map(|(t, _)| t.expose().to_string())
        }));
    }
    let mut results = Vec::new();
    for handle in handles {
        results.push(handle.await.unwrap().expect("renews"));
    }

    assert!(
        results.iter().all(|t| t == "tok-after-concurrent-renewal"),
        "every concurrent caller must see the same, single renewal"
    );
    assert_eq!(
        server.requests().await.len(),
        2,
        "the initial renewal plus exactly one more for all 8 concurrent callers"
    );
}
