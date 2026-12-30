use std::borrow::Cow;

fn is_control(c: char) -> bool {
    let code = c as u32;
    (code <= 0x1f && c != '\n' && c != '\t') || code == 0x7f || (0x80..=0x9f).contains(&code)
}

/// Removes C0 and C1 control characters, keeping `\n` and `\t`.
pub fn sanitize(s: &str) -> Cow<'_, str> {
    if !s.chars().any(is_control) {
        return Cow::Borrowed(s);
    }
    Cow::Owned(s.chars().filter(|c| !is_control(*c)).collect())
}
