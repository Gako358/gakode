pub mod discover;
pub mod find;
pub mod overview;
pub mod project;
pub mod status;
pub mod term;

mod actions;
mod commands;
mod rows;

use gakode_tui::Registry;

pub fn register(r: &mut Registry) {
    r.view("overview", overview::create);
    r.view("project", project::create);
    r.view("term", term::create);
    r.view("find", find::create);
    r.view("discover", discover::create);
    r.view("status", status::create);
    commands::register(r);
}
