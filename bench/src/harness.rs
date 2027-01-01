use std::hint::black_box;
use std::time::Instant;

use serde::Serialize;

#[derive(Serialize)]
pub struct Measurement {
    pub unit: &'static str,
    pub value: u64,
}

/// Runs `f`, discourages the optimizer from eliding its result, and returns the elapsed
/// time in nanoseconds alongside it.
pub fn timed_ns<T>(f: impl FnOnce() -> T) -> (T, u64) {
    let start = Instant::now();
    let result = black_box(f());
    let elapsed = start.elapsed().as_nanos();
    (result, elapsed.min(u128::from(u64::MAX)) as u64)
}

pub fn ns(value: u64) -> Measurement {
    Measurement { unit: "ns", value }
}

pub fn draws(value: u64) -> Measurement {
    Measurement {
        unit: "draws",
        value,
    }
}

pub fn kib(value: u64) -> Measurement {
    Measurement { unit: "KiB", value }
}

/// Parses the `VmRSS:` line (in KiB) out of `/proc/<pid>/status`.
pub fn read_vm_rss_kib(pid: u32) -> u64 {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status"))
        .unwrap_or_else(|e| panic!("read /proc/{pid}/status: {e}"));
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            return rest
                .split_whitespace()
                .next()
                .expect("VmRSS value")
                .parse()
                .expect("VmRSS is a number");
        }
    }
    panic!("VmRSS not found in /proc/{pid}/status");
}
