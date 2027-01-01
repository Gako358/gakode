use std::borrow::Cow;

use gakode_kernels::clean_text_len;

fn is_control(c: char) -> bool {
    let code = c as u32;
    (code <= 0x1f && c != '\n' && c != '\t') || code == 0x7f || (0x80..=0x9f).contains(&code)
}

/// Removes C0 and C1 control characters, keeping `\n` and `\t`.
pub fn sanitize(s: &str) -> Cow<'_, str> {
    let clean = clean_text_len(s.as_bytes());
    if clean == s.len() {
        return Cow::Borrowed(s);
    }
    let rest = &s[clean..];
    if !rest.chars().any(is_control) {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    out.push_str(&s[..clean]);
    out.extend(rest.chars().filter(|c| !is_control(*c)));
    Cow::Owned(out)
}
