mod common;

use common::{CaptureSubscriber, FakeServer, temp_dir, test_paths};
use gakode_accounts::CopilotEndpoints;
use gakode_accounts::login_copilot_with_endpoints;
use tokio_util::sync::CancellationToken;

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// IF-04/M1-AC-16: even at trace level, the long-lived GitHub token and the
/// short-lived Copilot token never appear in anything logged.
#[tokio::test]
async fn copilot_login_never_logs_the_token() {
    let server = FakeServer::start().await;
    let github_token = "ghu_do_not_log_me";
    let copilot_token = "copilot-token-do-not-log-me";
    server
        .push_json(
            200,
            serde_json::json!({
                "device_code": "dev-log",
                "user_code": "LOG-0001",
                "verification_uri": "https://github.com/login/device",
                "expires_in": 60,
                "interval": 1,
            }),
        )
        .await;
    server
        .push_json(200, serde_json::json!({ "access_token": github_token }))
        .await;
    server
        .push_json(
            200,
            serde_json::json!({
                "token": copilot_token,
                "expires_at": now() + 3600,
                "endpoints": { "api": server.base_url() },
            }),
        )
        .await;

    let (subscriber, buffer) = CaptureSubscriber::new();
    let guard = tracing::subscriber::set_default(subscriber);

    let tmp = temp_dir("no-token-in-logs");
    let paths = test_paths(&tmp.0);
    login_copilot_with_endpoints(
        &paths,
        CopilotEndpoints {
            oauth_base: server.base_url(),
            token_base: server.base_url(),
        },
        |_| {},
        CancellationToken::new(),
    )
    .await
    .expect("login succeeds");

    drop(guard);

    let logged = buffer.lock().unwrap().clone();
    assert!(
        !logged.contains(github_token),
        "github token leaked into logs: {logged}"
    );
    assert!(
        !logged.contains(copilot_token),
        "copilot token leaked into logs: {logged}"
    );
}
