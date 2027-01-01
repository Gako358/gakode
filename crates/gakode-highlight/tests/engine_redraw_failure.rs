use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use gakode_highlight::{settle, test_support};

/// Isolated in its own process for the same reason as `engine_redraw.rs`, and
/// because it deliberately triggers a supervised failure.
#[test]
fn highlight_engine_redraw_issued_after_first_failure() {
    test_support::set_line_limit(Duration::from_millis(50));

    static PARK_COUNT: AtomicUsize = AtomicUsize::new(0);
    test_support::set_injected_work(|| {
        PARK_COUNT.fetch_add(1, Ordering::SeqCst);
        thread::park();
    });

    let before = test_support::redraw_calls();
    test_support::push_dummy_work();
    settle();

    assert_eq!(
        PARK_COUNT.load(Ordering::SeqCst),
        1,
        "expected exactly one abandoned worker"
    );

    // The supervisor clears `busy` and releases the lock before calling redraw(),
    // so settle() can return slightly before the counter increases. Poll instead
    // of asserting immediately.
    let deadline = Instant::now() + Duration::from_secs(5);
    while test_support::redraw_calls() <= before && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        test_support::redraw_calls() > before,
        "a redraw must be issued after the first failure, so lines finished \
         before it appear"
    );
}
