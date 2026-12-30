use gakode_tui::Registry;

#[test]
fn register_has_unique_bindings() {
    let mut registry = Registry::new();
    gakode_views_pr::register(&mut registry);
}
