use gakode_worker::config::Args;

#[tokio::main]
async fn main() -> std::io::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("GAKODE_LOG").unwrap_or_default(),
        )
        .with_writer(std::io::stderr)
        .init();
    let args = Args::parse(std::env::args());
    gakode_worker::serve(tokio::io::stdin(), tokio::io::stdout(), args).await
}
