mod common;

use common::*;
use gakode_contracts::{
    ClientFrame, ClientRequest, ClientResult, PROTOCOL, ServerFrame, ServiceError,
};
use gakode_core::write_frame;
use gakode_daemon::{Notification, Notifier};
use std::sync::Arc;

struct NoopNotifier;
impl Notifier for NoopNotifier {
    fn notify(&self, _note: Notification) {}
}

#[tokio::test]
async fn mismatched_protocol_gets_a_mismatch_frame() {
    let daemon = spawn_daemon("handshake-mismatch", Arc::new(NoopNotifier)).await;
    let mut stream = connect(&daemon.paths).await;
    let frame = hello(&mut stream, PROTOCOL + 1).await;
    match frame {
        ServerFrame::Mismatch { protocol, .. } => assert_eq!(protocol, PROTOCOL),
        _ => panic!("expected a Mismatch frame for a different protocol version"),
    }
}

#[tokio::test]
async fn matching_protocol_gets_a_welcome_frame() {
    let daemon = spawn_daemon("handshake-welcome", Arc::new(NoopNotifier)).await;
    let mut stream = connect(&daemon.paths).await;
    let frame = hello(&mut stream, PROTOCOL).await;
    match frame {
        ServerFrame::Welcome { protocol, pid, .. } => {
            assert_eq!(protocol, PROTOCOL);
            assert!(pid > 0);
        }
        _ => panic!("expected a Welcome frame for a matching protocol version"),
    }
}

#[tokio::test]
async fn a_request_sent_before_hello_still_gets_answered() {
    let daemon = spawn_daemon("handshake-early-request", Arc::new(NoopNotifier)).await;
    let mut stream = connect(&daemon.paths).await;
    // Skip the handshake entirely and send a request straight away.
    write_frame(
        &mut stream,
        &ClientFrame::Request {
            id: 7,
            req: ClientRequest::Status,
        },
    )
    .await
    .unwrap();
    let frame = read_one(&mut stream).await;
    match frame {
        ServerFrame::Response {
            id,
            result:
                ClientResult::Err {
                    error: ServiceError::Invalid { .. },
                },
        } => {
            assert_eq!(id, 7);
        }
        other => panic!("expected an error Response answering request 7, got {other:?}"),
    }
}
