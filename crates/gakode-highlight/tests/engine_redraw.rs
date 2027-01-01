use gakode_highlight::{code, settle, test_support};

/// Isolated in its own process: reads the crate-wide redraw counter, which a
/// concurrently running test elsewhere in this crate (including diff.rs's and
/// render.rs's `settle()`-based tests) would otherwise inflate or race with.
#[test]
fn highlight_engine_redraw_issued_after_second_throttled_completion() {
    // Prime `last_redraw` so the completions below land inside the 50ms throttle
    // window instead of the always-due very first redraw of the process.
    let _warm = code("rust", "// redraw throttle marker warm\nfn w() {}").unwrap();
    settle();

    let before = test_support::redraw_calls();
    let _a = code("rust", "// redraw throttle marker a\nfn a() {}").unwrap();
    settle();
    let _b = code("rust", "// redraw throttle marker b\nfn b() {}").unwrap();
    settle();

    assert!(
        test_support::redraw_calls() > before,
        "a real redraw request must be issued, at the latest when the second \
         document's queue drains, even though its completion was throttled"
    );
}
