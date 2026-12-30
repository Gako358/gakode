use std::io;
use std::path::Path;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

/// Runs `gakode mcp-bridge SOCKET`: connects to the engine's MCP server and
/// copies stdin and stdout, nothing else (IF-05).
pub async fn run(socket: &Path) -> io::Result<()> {
    let stream = UnixStream::connect(socket).await?;
    let (mut sock_rd, mut sock_wr) = stream.into_split();
    let mut stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();

    let to_socket = async {
        let mut buf = [0u8; 8192];
        loop {
            let n = stdin.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            sock_wr.write_all(&buf[..n]).await?;
        }
        sock_wr.shutdown().await
    };
    let to_stdout = async {
        let mut buf = [0u8; 8192];
        loop {
            let n = sock_rd.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            stdout.write_all(&buf[..n]).await?;
            stdout.flush().await?;
        }
        Ok::<(), io::Error>(())
    };
    tokio::try_join!(to_socket, to_stdout)?;
    Ok(())
}
