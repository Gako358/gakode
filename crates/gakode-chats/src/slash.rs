/// Matches `^/[a-z0-9-]+(\s|$)` without pulling in a regex dependency, since
/// gakode-chats has none. Returns (name, trimmed-rest).
pub(crate) fn match_slash(text: &str) -> Option<(&str, &str)> {
    let rest = text.strip_prefix('/')?;
    let end = rest
        .find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'))
        .unwrap_or(rest.len());
    if end == 0 {
        return None;
    }
    let name = &rest[..end];
    match rest[end..].chars().next() {
        None => Some((name, "")),
        Some(c) if c.is_whitespace() => Some((name, rest[end..].trim_start())),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::match_slash;

    #[test]
    fn matches_name_and_args() {
        assert_eq!(match_slash("/fix the bug"), Some(("fix", "the bug")));
        assert_eq!(match_slash("/fix"), Some(("fix", "")));
        assert_eq!(match_slash("/fix "), Some(("fix", "")));
    }

    #[test]
    fn rejects_non_commands() {
        assert_eq!(match_slash("not a command"), None);
        assert_eq!(match_slash("/Fix bug"), None);
        assert_eq!(match_slash("/"), None);
        assert_eq!(match_slash("/fix-it:now"), None);
    }
}
