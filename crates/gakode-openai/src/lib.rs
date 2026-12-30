//! Responses and Chat Completions wire clients (IF-04).

mod chat;
mod responses;
mod support;

pub use chat::ChatCompletions;
pub use responses::Responses;
