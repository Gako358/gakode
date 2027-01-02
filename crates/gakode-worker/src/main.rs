use gakode_worker::config::Args;

fn main() -> std::io::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("GAKODE_LOG").unwrap_or_default(),
        )
        .with_writer(std::io::stderr)
        .init();
    let args = Args::parse(std::env::args());
    let worker_threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .clamp(2, 4);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(worker_threads)
        .enable_all()
        .build()?;
    runtime.block_on(gakode_worker::serve(
        tokio::io::stdin(),
        tokio::io::stdout(),
        args,
    ))
}
