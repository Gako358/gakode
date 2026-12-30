use gakode_tui::Registry;

#[test]
fn register_does_not_panic() {
    let mut r = Registry::new();
    gakode_views_review::register(&mut r);
}
