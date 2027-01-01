mod attachment;
mod attention;
mod commands;
mod completion;
mod keys;
mod markdown;
mod paint;
mod prompt;
mod slash;
mod transcript;
mod view;
mod wrap;

pub use view::ChatView;

use gakode_tui::{Binding, Registry};

pub fn register(r: &mut Registry) {
    r.view("chat", commands::chat_factory);
    for (keys, label, command) in commands::BINDINGS.iter().copied() {
        r.bind(Binding {
            keys,
            label,
            command,
        });
    }
    r.global("chat.open-last-or-new", commands::open_last_or_new);
    r.global("chat.new", commands::new_chat);
    r.global("chat.new-lead-github", commands::new_lead_github);
    r.global("chat.pick-agent-private", commands::pick_agent_private);
    r.global("chat.find", commands::find_chat);
}
