use std::hint::black_box;
use std::time::Instant;

use crate::harness::{Measurement, ns, timed_ns};

const ITERATIONS: usize = 20_000;

/// A mix of clean ASCII and strings with C0/C1 control bytes, so `sanitize` cannot skip its
/// scan on every call (gakode-core's `text.rs`).
fn sample_lines() -> Vec<String> {
    let mut lines = Vec::with_capacity(200);
    for i in 0..200 {
        if i % 4 == 0 {
            lines.push(format!("line {i} with a \x07 bell and a \x1b[31m escape\n"));
        } else {
            lines.push(format!(
                "a perfectly ordinary chat line number {i}, nothing odd here\n"
            ));
        }
    }
    lines
}

pub fn sanitize() -> Measurement {
    let lines = sample_lines();
    let (_, elapsed) = timed_ns(|| {
        let mut total = 0usize;
        for _ in 0..ITERATIONS {
            for line in &lines {
                total += black_box(gakode_core::sanitize(line)).len();
            }
        }
        total
    });
    ns(elapsed)
}

/// `write_frame`/`read_frame` (gakode-core's `codec.rs`) round-tripped over an in-memory
/// pipe, which exercises the same two-write encode and length-prefixed decode path used by
/// the real client/daemon/worker wire protocol.
pub fn codec(runtime: &tokio::runtime::Runtime) -> Measurement {
    let payload = serde_json::json!({
        "type": "message",
        "text": "a moderately sized frame, about as long as a streamed chat delta batch",
        "items": (0..16).collect::<Vec<u32>>(),
    });
    let start = Instant::now();
    runtime.block_on(async {
        for _ in 0..ITERATIONS {
            let (mut read, mut write) = tokio::io::duplex(64 * 1024);
            gakode_core::write_frame(&mut write, &payload)
                .await
                .expect("write_frame");
            let decoded: Option<serde_json::Value> = gakode_core::read_frame(&mut read)
                .await
                .expect("read_frame");
            black_box(decoded.expect("frame present"));
        }
    });
    let elapsed = start.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
    ns(elapsed)
}
