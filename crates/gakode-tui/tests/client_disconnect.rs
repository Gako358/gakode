use gakode_contracts::{ClientFrame, PROTOCOL, ServerFrame};
use gakode_core::{Paths, read_frame, write_frame};
use gakode_tui::Client;
use tokio::net::UnixListener;

/// `run`'s loop turns a closed `pushes()` channel into `Exit::Disconnected`; this proves
/// the channel really does close when the daemon connection closes (IF-13, required
/// behaviour row "home-manager switch" / general "lost daemon" handling).
#[tokio::test]
async fn a_closed_daemon_connection_ends_the_push_stream() {
    let dir = std::env::temp_dir().join(format!(
        "gakode-tui-client-disconnect-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let socket_path = dir.join("daemon.sock");
    let _ = std::fs::remove_file(&socket_path);
    let listener = UnixListener::bind(&socket_path).expect("bind test socket");

    let server = tokio::spawn(async move {
        let (mut stream, _addr) = listener.accept().await.expect("accept");
        let (mut read_half, mut write_half) = stream.split();
        let _hello: Option<ClientFrame> = read_frame(&mut read_half).await.expect("read hello");
        let welcome = ServerFrame::Welcome {
            protocol: PROTOCOL,
            build: "test".to_string(),
            exe: std::path::PathBuf::from("/bin/true"),
            pid: 1,
        };
        write_frame(&mut write_half, &welcome)
            .await
            .expect("write welcome");
        // Dropping `stream` here closes the connection, simulating a lost daemon.
    });

    let paths = Paths {
        config_file: dir.join("config.json"),
        state_dir: dir.clone(),
        runtime_dir: dir.clone(),
    };
    let mut client = Client::connect(&paths)
        .await
        .expect("handshake should succeed");
    server.await.expect("server task");

    let mut pushes = client.pushes();
    let received = tokio::time::timeout(std::time::Duration::from_secs(5), pushes.recv())
        .await
        .expect("recv should not hang once the connection is closed");
    assert!(
        received.is_none(),
        "a closed daemon connection must end the push stream"
    );
}
