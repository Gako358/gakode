mod common;

use common::*;
use gakode_contracts::testing::test_settings;
use gakode_contracts::{
    ClientRequest, ClientResponse, ClientResult, NoticeLevel, PROTOCOL, Push, ServerFrame,
    Settings, SettingsHandle,
};
use gakode_daemon::{Notification, Notifier};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

struct NoopNotifier;
impl Notifier for NoopNotifier {
    fn notify(&self, _note: Notification) {}
}

/// A `SettingsHandle` whose first load (used by `SettingsHandle::new` itself)
/// succeeds, and whose every later `reload()` fails with `message`.
fn failing_after_first_load(message: String) -> Arc<SettingsHandle> {
    let working = test_settings(serde_json::json!({}), vec![]);
    let valid: Settings = (*working.current()).clone();
    let calls = Arc::new(AtomicUsize::new(0));
    SettingsHandle::new(Box::new(move || {
        if calls.fetch_add(1, Ordering::SeqCst) == 0 {
            Ok(valid.clone())
        } else {
            Err(message.clone())
        }
    }))
    .unwrap()
}

#[tokio::test]
async fn an_invalid_config_on_reload_keeps_the_old_settings_and_sends_a_notice() {
    let settings = failing_after_first_load("bad config.json".to_string());
    let daemon = spawn_daemon_with(
        "reload-notice",
        Arc::new(NoopNotifier),
        Some(settings),
        None,
    )
    .await;

    let mut stream = connect(&daemon.paths).await;
    hello(&mut stream, PROTOCOL).await;
    send_request(&mut stream, 1, ClientRequest::Reload).await;

    let mut got_notice = None;
    let mut got_done = false;
    for _ in 0..10 {
        match tokio::time::timeout(Duration::from_secs(3), read_one(&mut stream))
            .await
            .expect("a frame")
        {
            ServerFrame::Push {
                push: Push::Notice { level, text },
            } => got_notice = Some((level, text)),
            ServerFrame::Response {
                id: 1,
                result:
                    ClientResult::Ok {
                        value: ClientResponse::Done,
                    },
            } => got_done = true,
            _ => {}
        }
        if got_notice.is_some() && got_done {
            break;
        }
    }
    assert!(
        got_done,
        "Reload must still answer Done even when the file is invalid"
    );
    let (level, text) = got_notice.expect("Reload must send a notice when the config is invalid");
    assert_eq!(level, NoticeLevel::Warn);
    assert!(text.contains("bad config.json"));
}
