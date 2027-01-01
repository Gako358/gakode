use gakode_highlight::test_support;

/// Isolated in its own process: directly inspects and mutates the raw queue and
/// calls the worker loop with an explicit generation, which must not share a
/// process with any other test that starts the real supervisor (including
/// diff.rs's and render.rs's `settle()`-based tests elsewhere in this crate).
#[test]
fn highlight_engine_stale_worker_generation_takes_no_more_work() {
    test_support::queue_push_dummy_silently();
    assert_eq!(test_support::queue_len(), 1);

    // No real `enqueue()` call has happened in this process, so the engine's
    // generation is still its initial value (0); any other value is stale.
    test_support::run_worker_with_generation(1);

    assert_eq!(
        test_support::queue_len(),
        1,
        "a stale worker must not pop work meant for the current generation"
    );
}
