use gakode_tui::Registry;

#[test]
fn register_does_not_panic_on_duplicate_bindings() {
    let mut r = Registry::new();
    gakode_views::register(&mut r);
}
