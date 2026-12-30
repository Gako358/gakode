//! Encode pasted text, wrapping it in bracketed-paste markers only when the
//! program running in the terminal asked for them.

use alacritty_terminal::term::TermMode;

pub fn encode(text: &str, mode: TermMode) -> Vec<u8> {
    let normalized = text.replace('\n', "\r");
    if mode.contains(TermMode::BRACKETED_PASTE) {
        let mut out = b"\x1b[200~".to_vec();
        out.extend(normalized.as_bytes());
        out.extend(b"\x1b[201~");
        out
    } else {
        normalized.into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_paste_normalizes_newlines_to_carriage_returns() {
        assert_eq!(encode("ab\ncd", TermMode::empty()), b"ab\rcd");
    }

    #[test]
    fn bracketed_paste_wraps_when_the_program_asked_for_it() {
        assert_eq!(
            encode("ab\ncd", TermMode::BRACKETED_PASTE),
            b"\x1b[200~ab\rcd\x1b[201~"
        );
    }
}
