mod common;

use common::{FakeResponse, FakeServer, temp_dir, test_paths};
use gakode_accounts::{AccountError, login_key};
use gakode_core::Secret;

#[tokio::test]
async fn login_key_checks_then_stores() {
    let server = FakeServer::start().await;
    server
        .push_json(200, serde_json::json!({ "data": [] }))
        .await;

    let tmp = temp_dir("key-login-ok");
    let paths = test_paths(&tmp.0);
    login_key(
        &paths,
        "anthropic",
        &server.base_url(),
        Secret::new("sk-ant-good".to_string()),
    )
    .await
    .expect("valid key stores");

    let captured = server.captured_requests().await;
    assert_eq!(captured.len(), 1);
    let request = &captured[0];
    assert_eq!(request.method, "GET");
    assert_eq!(request.path, "/v1/models");
    assert!(
        request
            .headers
            .contains(&("x-api-key".into(), "sk-ant-good".into()))
    );
    assert!(
        request
            .headers
            .contains(&("anthropic-version".into(), "2023-06-01".into()))
    );
    assert!(
        !request
            .headers
            .iter()
            .any(|(k, _)| matches!(k.as_str(), "authorization" | "api-key"))
    );

    let body = std::fs::read_to_string(paths.credentials()).expect("credentials.json written");
    assert!(body.contains("sk-ant-good"));
    assert!(body.contains("anthropic"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(paths.credentials())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
}

#[tokio::test]
async fn login_key_rejects_invalid_key_without_storing() {
    let server = FakeServer::start().await;
    server
        .push_json(401, serde_json::json!({ "error": "invalid key" }))
        .await;

    let tmp = temp_dir("key-login-bad");
    let paths = test_paths(&tmp.0);
    let result = login_key(
        &paths,
        "anthropic",
        &server.base_url(),
        Secret::new("sk-ant-bad".to_string()),
    )
    .await;

    assert!(matches!(result, Err(AccountError::InvalidKey(_))));
    assert!(!paths.credentials().exists());
}

/// IF-04: the one check request `login_key` makes goes to `base_url` only;
/// a 3xx response must never be followed to a different host.
#[tokio::test]
async fn login_key_never_follows_a_redirect_away_from_base_url() {
    let decoy = FakeServer::start().await;
    decoy
        .push_json(200, serde_json::json!({ "data": [] }))
        .await;

    let primary = FakeServer::start().await;
    primary
        .push(FakeResponse::redirect(&format!(
            "{}/v1/models",
            decoy.base_url()
        )))
        .await;

    let tmp = temp_dir("key-login-redirect");
    let paths = test_paths(&tmp.0);
    let result = login_key(
        &paths,
        "anthropic",
        &primary.base_url(),
        Secret::new("sk-redirect-test".to_string()),
    )
    .await;

    assert!(matches!(result, Err(AccountError::InvalidKey(_))));
    assert_eq!(
        decoy.requests().await.len(),
        0,
        "the redirect target must never be contacted"
    );
    assert!(!paths.credentials().exists());
}

/// Two logins racing in the same process must not lose either entry to a
/// stale read-then-write.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_concurrent_logins_do_not_lose_an_entry() {
    const ITERATIONS: usize = 20;
    let server = FakeServer::start().await;
    for _ in 0..ITERATIONS * 2 {
        server
            .push_json(200, serde_json::json!({ "data": [] }))
            .await;
    }

    for i in 0..ITERATIONS {
        let tmp = temp_dir(&format!("two-logins-{i}"));
        let paths = test_paths(&tmp.0);
        let base_url = server.base_url();
        let base_url2 = base_url.clone();
        let paths2 = paths.clone();
        let a = tokio::spawn(async move {
            login_key(
                &paths,
                "provider-a",
                &base_url,
                Secret::new("key-a".to_string()),
            )
            .await
        });
        let b = tokio::spawn(async move {
            login_key(
                &paths2,
                "provider-b",
                &base_url2,
                Secret::new("key-b".to_string()),
            )
            .await
        });
        a.await.unwrap().expect("login a succeeds");
        b.await.unwrap().expect("login b succeeds");

        let body = std::fs::read_to_string(test_paths(&tmp.0).credentials())
            .expect("credentials.json written");
        assert!(
            body.contains("provider-a") && body.contains("key-a"),
            "iteration {i}: provider-a's entry was lost: {body}"
        );
        assert!(
            body.contains("provider-b") && body.contains("key-b"),
            "iteration {i}: provider-b's entry was lost: {body}"
        );
    }
    // The storage name must not change the Anthropic check protocol.
    for request in server.captured_requests().await {
        assert_eq!(request.path, "/v1/models");
        assert!(request.headers.iter().any(|(k, _)| k == "x-api-key"));
    }
}

/// An invalid-JSON credentials.json must give an error, and must never be
/// replaced with an empty one.
#[tokio::test]
async fn damaged_credentials_file_is_never_overwritten_with_empty() {
    let server = FakeServer::start().await;
    server
        .push_json(200, serde_json::json!({ "data": [] }))
        .await;

    let tmp = temp_dir("damaged-credentials");
    let paths = test_paths(&tmp.0);
    std::fs::create_dir_all(paths.credentials().parent().unwrap()).unwrap();
    std::fs::write(paths.credentials(), b"{ not json at all").unwrap();

    let result = login_key(
        &paths,
        "anthropic",
        &server.base_url(),
        Secret::new("sk-should-not-be-stored".to_string()),
    )
    .await;

    assert!(matches!(result, Err(AccountError::Json(_))));
    let body = std::fs::read_to_string(paths.credentials()).expect("file still exists");
    assert_eq!(
        body, "{ not json at all",
        "a damaged file must never be overwritten by a load-then-save that only reads it"
    );
}

/// An unreadable credentials.json must give an error, never be silently
/// treated as empty and overwritten.
#[cfg(unix)]
#[tokio::test]
async fn unreadable_credentials_file_gives_an_error_without_overwriting() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = temp_dir("unreadable-credentials");
    let paths = test_paths(&tmp.0);
    std::fs::create_dir_all(paths.credentials().parent().unwrap()).unwrap();
    std::fs::write(paths.credentials(), b"{\"version\":1,\"providers\":{}}").unwrap();
    std::fs::set_permissions(paths.credentials(), std::fs::Permissions::from_mode(0o000)).unwrap();

    if std::fs::read(paths.credentials()).is_ok() {
        // This process can read a 0o000 file (most likely running as root);
        // the "unreadable" premise does not hold, so skip rather than fail.
        eprintln!(
            "skipping unreadable_credentials_file_gives_an_error_without_overwriting: 0o000 is still readable here"
        );
        std::fs::set_permissions(paths.credentials(), std::fs::Permissions::from_mode(0o600))
            .unwrap();
        return;
    }

    let server = FakeServer::start().await;
    server
        .push_json(200, serde_json::json!({ "data": [] }))
        .await;

    let result = login_key(
        &paths,
        "anthropic",
        &server.base_url(),
        Secret::new("sk-should-not-be-stored".to_string()),
    )
    .await;

    assert!(matches!(result, Err(AccountError::Io(_))));

    std::fs::set_permissions(paths.credentials(), std::fs::Permissions::from_mode(0o600)).unwrap();
    let body = std::fs::read_to_string(paths.credentials()).unwrap();
    assert_eq!(
        body, "{\"version\":1,\"providers\":{}}",
        "an unreadable file must never be overwritten by a load-then-save that only reads it"
    );
}
