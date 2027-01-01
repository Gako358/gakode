use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use gakode_highlight::test_support;
use gakode_highlight::{code, settle};

/// Isolated in its own process (a `tests/` binary) because it permanently turns
/// highlighting off for the rest of the process, unlike the other `highlight_engine`
/// tests in `src/service.rs`.
#[test]
fn highlight_engine_second_parked_worker_turns_highlighting_off() {
    let live = code("rust", "// off-exact-match-marker\nfn a() {}").unwrap();
    settle();
    let before_failures = test_support::redraw_calls();

    test_support::set_line_limit(Duration::from_millis(50));

    static PARK_COUNT: AtomicUsize = AtomicUsize::new(0);
    test_support::set_injected_work(|| {
        PARK_COUNT.fetch_add(1, Ordering::SeqCst);
        thread::park();
    });

    test_support::push_dummy_work();
    test_support::push_dummy_work();

    settle();

    assert!(
        PARK_COUNT.load(Ordering::SeqCst) >= 2,
        "expected two abandoned workers"
    );

    // Both the first failure and turning off on the second one must redraw,
    // regardless of whether anything was throttled-pending at that exact moment
    // (the first failure's own unconditional redraw already clears the pending
    // flag, so the old, conditional turn_off would skip the second). settle() can
    // return slightly before the last redraw() call completes, so poll instead of
    // asserting immediately.
    let deadline = Instant::now() + Duration::from_secs(5);
    while test_support::redraw_calls() < before_failures + 2 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        test_support::redraw_calls() >= before_failures + 2,
        "both the first failure and turning off on the second must redraw"
    );

    // After the second failure, new work must not hang the engine: settle() must
    // still return promptly even though highlighting is permanently off.
    let _ = code("rust", "// never highlighted again");
    settle();

    // A disabled service gives None, except that a still-live exact match may
    // still be returned.
    assert!(
        code("rust", "// off-exact-match-marker\nfn a() {}").is_some(),
        "a live exact match must still be returned when off"
    );
    assert!(
        code("rust", "// a brand new text requiring new work").is_none(),
        "off must give None for anything requiring new background work"
    );
    drop(live);
}
