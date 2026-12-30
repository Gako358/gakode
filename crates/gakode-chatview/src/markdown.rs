use gakode_core::sanitize;
use pulldown_cmark::{Event, Parser, Tag, TagEnd};

/// Flattens markdown assistant/user text to plain lines for the terminal transcript.
/// Control characters are removed first so nothing unsanitized reaches the screen.
pub fn flatten(src: &str) -> String {
    let clean = sanitize(src);
    let mut out = String::new();
    for event in Parser::new(&clean) {
        match event {
            Event::Text(t) | Event::Code(t) => out.push_str(&t),
            Event::SoftBreak => out.push(' '),
            Event::HardBreak => out.push('\n'),
            Event::Start(Tag::Paragraph) | Event::Start(Tag::Heading { .. }) => {
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
            }
            Event::End(TagEnd::Paragraph) | Event::End(TagEnd::Heading(_)) => out.push('\n'),
            Event::Start(Tag::Item) => out.push_str("- "),
            Event::End(TagEnd::Item) => out.push('\n'),
            _ => {}
        }
    }
    out.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_markup() {
        assert_eq!(flatten("**bold** `code`"), "bold code");
    }

    #[test]
    fn drops_control_characters() {
        assert_eq!(flatten("hi\u{7}there"), "hithere");
    }
}
