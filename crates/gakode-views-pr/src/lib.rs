mod commands;
mod gh;
pub mod inbox;
pub mod pr;

use gakode_tui::Registry;

pub fn register(r: &mut Registry) {
    r.view("pr-inbox", inbox::create);
    r.view("pr", pr::create);
    commands::register(r);
}
