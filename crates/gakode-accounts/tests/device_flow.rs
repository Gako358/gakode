mod common;

use std::sync::{Arc, Mutex};

use common::{FakeServer, temp_dir, test_paths};
use gakode_accounts::{AccountError, CopilotEndpoints, DeviceCode, login_copilot_with_endpoints};
use tokio_util::sync::CancellationToken;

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

fn device_code_response(device_code: &str, user_code: &str) -> serde_json::Value {
    serde_json::json!({
        "device_code": device_code,
        "user_code": user_code,
        "verification_uri": "https://github.com/login/device",
        "expires_in": 60,
        "interval": 1,
    })
}

fn token_response(server: &FakeServer, token: &str) -> serde_json::Value {
    serde_json::json!({
        "token": token,
        "expires_at": now() + 3600,
        "endpoints": { "api": server.base_url() },
    })
}

#[tokio::test]
async fn device_flow_success_stores_credentials_0600() {
    let server = FakeServer::start().await;
    server
        .push_json(200, device_code_response("dev-1", "ABCD-1234"))
        .await;
    server
        .push_json(200, serde_json::json!({ "access_token": "ghu_success" }))
        .await;
    server
        .push_json(200, token_response(&server, "copilot-token-1"))
        .await;

    let tmp = temp_dir("device-success");
    let paths = test_paths(&tmp.0);
    let shown: Arc<Mutex<Option<DeviceCode>>> = Arc::new(Mutex::new(None));
    let shown_clone = shown.clone();

    login_copilot_with_endpoints(
        &paths,
        endpoints(&server),
        move |code| {
            *shown_clone.lock().unwrap() = Some(code.clone());
        },
        CancellationToken::new(),
    )
    .await
    .expect("login succeeds");

    let shown = shown
        .lock()
        .unwrap()
        .clone()
        .expect("device code was shown");
    assert_eq!(shown.user_code, "ABCD-1234");

    let requests = server.captured_requests().await;
    assert_eq!(requests.len(), 3);
    for request in &requests {
        assert!(
            request
                .headers
                .iter()
                .any(|(name, value)| name == "user-agent" && value.starts_with("gakode/")),
            "GitHub rejects requests without a user-agent: {}",
            request.path
        );
    }

    let creds_path = paths.credentials();
    let body = std::fs::read_to_string(&creds_path).expect("credentials.json written");
    assert!(body.contains("ghu_success"));
    assert!(
        !body.contains("copilot-token-1"),
        "the short-lived copilot token must stay in memory only: {body}"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let file_mode = std::fs::metadata(&creds_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600, "credentials.json must be 0600");
        let dir_mode = std::fs::metadata(creds_path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700, "state dir must be 0700");
    }
}

#[tokio::test]
async fn device_flow_pending_then_success() {
    let server = FakeServer::start().await;
    server
        .push_json(200, device_code_response("dev-2", "WXYZ-5678"))
        .await;
    server
        .push_json(200, serde_json::json!({ "error": "authorization_pending" }))
        .await;
    server
        .push_json(200, serde_json::json!({ "access_token": "ghu_pending" }))
        .await;
    server
        .push_json(200, token_response(&server, "copilot-token-2"))
        .await;

    let tmp = temp_dir("device-pending");
    let paths = test_paths(&tmp.0);
    login_copilot_with_endpoints(&paths, endpoints(&server), |_| {}, CancellationToken::new())
        .await
        .expect("login succeeds after pending");

    let polls = server
        .requests()
        .await
        .into_iter()
        .filter(|r| r.contains("/login/oauth/access_token"))
        .count();
    assert_eq!(polls, 2, "one pending poll, then one successful poll");
}

#[tokio::test]
async fn device_flow_slow_down_then_success() {
    let server = FakeServer::start().await;
    server
        .push_json(200, device_code_response("dev-3", "SLOW-0001"))
        .await;
    server
        .push_json(200, serde_json::json!({ "error": "slow_down" }))
        .await;
    server
        .push_json(200, serde_json::json!({ "access_token": "ghu_slow" }))
        .await;
    server
        .push_json(200, token_response(&server, "copilot-token-3"))
        .await;

    let tmp = temp_dir("device-slow-down");
    let paths = test_paths(&tmp.0);
    login_copilot_with_endpoints(&paths, endpoints(&server), |_| {}, CancellationToken::new())
        .await
        .expect("login succeeds after slow_down");
}

#[tokio::test]
async fn device_flow_denied() {
    let server = FakeServer::start().await;
    server
        .push_json(200, device_code_response("dev-4", "DENY-0001"))
        .await;
    server
        .push_json(200, serde_json::json!({ "error": "access_denied" }))
        .await;

    let tmp = temp_dir("device-denied");
    let paths = test_paths(&tmp.0);
    let result =
        login_copilot_with_endpoints(&paths, endpoints(&server), |_| {}, CancellationToken::new())
            .await;
    assert!(matches!(result, Err(AccountError::Denied)));
    assert!(!paths.credentials().exists());
}

/// Cancelling during the device flow (while it is waiting between polls)
/// must return promptly, not wait out the poll interval.
#[tokio::test]
async fn cancel_during_device_flow_returns_promptly() {
    let server = FakeServer::start().await;
    server
        .push_json(
            200,
            serde_json::json!({
                "device_code": "dev-cancel",
                "user_code": "CANCEL-01",
                "verification_uri": "https://github.com/login/device",
                "expires_in": 600,
                "interval": 30,
            }),
        )
        .await;

    let tmp = temp_dir("device-cancel");
    let paths = test_paths(&tmp.0);
    let cancel = CancellationToken::new();
    let cancel_clone = cancel.clone();
    let endpoints = endpoints(&server);

    let handle = tokio::spawn(async move {
        login_copilot_with_endpoints(&paths, endpoints, |_| {}, cancel_clone).await
    });

    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    cancel.cancel();

    let result = tokio::time::timeout(std::time::Duration::from_secs(5), handle)
        .await
        .expect("cancel must return well before the 30s poll interval")
        .expect("task does not panic");
    assert!(matches!(result, Err(AccountError::Cancelled)));
}

/// The device flow must end exactly at `expires_in`, not after one more
/// full poll interval past it.
#[tokio::test]
async fn device_flow_ends_at_expires_in_not_a_full_interval_later() {
    let server = FakeServer::start().await;
    server
        .push_json(
            200,
            serde_json::json!({
                "device_code": "dev-expiry",
                "user_code": "EXPIRE-01",
                "verification_uri": "https://github.com/login/device",
                "expires_in": 1,
                "interval": 10,
            }),
        )
        .await;

    let tmp = temp_dir("device-expiry");
    let paths = test_paths(&tmp.0);
    let started = std::time::Instant::now();
    let result =
        login_copilot_with_endpoints(&paths, endpoints(&server), |_| {}, CancellationToken::new())
            .await;
    let elapsed = started.elapsed();

    assert!(matches!(result, Err(AccountError::Expired)));
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "must end at expires_in (1s), not after the 10s poll interval; took {elapsed:?}"
    );
}
