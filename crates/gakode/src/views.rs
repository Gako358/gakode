pub fn registry() -> gakode_tui::Registry {
    let mut registry = gakode_tui::Registry::new();
    gakode_views::register(&mut registry);
    gakode_chatview::register(&mut registry);
    registry
}

#[cfg(test)]
mod tests {
    // The Keys table assigns every chord to exactly one owner; Registry::bind panics on a
    // collision, so assembling the real registry is the first point all owners meet.
    #[test]
    fn full_registry_has_no_duplicate_bindings() {
        let _ = super::registry();
    }
}
