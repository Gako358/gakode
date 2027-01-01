#![forbid(unsafe_code)]

//! `gakode-bench --gakode PATH --worker PATH --assets PATH` (plan contract C5): runs every
//! scenario once against the crate sources it is linked against, and prints one JSON object
//! with every scenario's measurement to stdout. The nix derivation building this binary
//! copies it into both the baseline and the current source tree, so the same code here
//! measures both.

mod args;
mod harness;
mod scenario_chat;
mod scenario_proc;
mod scenario_sse;
mod scenario_store;
mod scenario_term;
mod scenario_text;

use harness::Measurement;

fn main() {
    let args = args::Args::parse(std::env::args());
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime");

    let sanitize = scenario_text::sanitize();
    let codec = scenario_text::codec(&runtime);
    let store_append = scenario_store::append();
    let store_read = scenario_store::read();
    let sse = scenario_sse::run(&runtime);
    let (chat_stream, chat_redraw) = scenario_chat::run(&runtime);
    let term_unwatched = scenario_term::unwatched(&runtime);
    let term_watched = scenario_term::watched(&runtime);
    let daemon_start = scenario_proc::daemon_start(&runtime, &args);
    let daemon_many_chats = scenario_proc::daemon_many_chats(&runtime, &args);
    let worker_start = scenario_proc::worker_start(&runtime, &args);

    let scenarios: [(&'static str, Measurement); 12] = [
        ("sanitize", sanitize),
        ("codec", codec),
        ("store_append", store_append),
        ("store_read", store_read),
        ("sse", sse),
        ("chat_stream", chat_stream),
        ("chat_redraw", chat_redraw),
        ("term_unwatched", term_unwatched),
        ("term_watched", term_watched),
        ("daemon_start", daemon_start),
        ("daemon_many_chats", daemon_many_chats),
        ("worker_start", worker_start),
    ];

    let mut map = serde_json::Map::new();
    for (name, measurement) in scenarios {
        map.insert(
            name.to_string(),
            serde_json::to_value(measurement).expect("serialize measurement"),
        );
    }
    let output = serde_json::Value::Object(
        [("scenarios".to_string(), serde_json::Value::Object(map))]
            .into_iter()
            .collect(),
    );
    println!("{output}");
}
