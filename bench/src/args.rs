use std::path::PathBuf;

/// `gakode-bench --gakode PATH --worker PATH --assets PATH` (C5).
pub struct Args {
    pub gakode: PathBuf,
    pub worker: PathBuf,
    pub assets: PathBuf,
}

impl Args {
    pub fn parse(argv: impl Iterator<Item = String>) -> Self {
        let mut gakode = None;
        let mut worker = None;
        let mut assets = None;
        let mut argv = argv.skip(1);
        while let Some(arg) = argv.next() {
            match arg.as_str() {
                "--gakode" => gakode = argv.next(),
                "--worker" => worker = argv.next(),
                "--assets" => assets = argv.next(),
                other => panic!("unknown argument: {other}"),
            }
        }
        Args {
            gakode: PathBuf::from(gakode.expect("--gakode PATH is required")),
            worker: PathBuf::from(worker.expect("--worker PATH is required")),
            assets: PathBuf::from(assets.expect("--assets PATH is required")),
        }
    }
}
