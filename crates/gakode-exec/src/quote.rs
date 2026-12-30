/// POSIX single-quote escaping: safe for embedding an arbitrary string as one
/// shell word, including quotes, newlines and `$()` command substitution.
pub(crate) fn quote_shell(s: &str) -> String {
    if !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/' | b':'))
    {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Splits a command line into argv words, honouring single quotes (literal)
/// and double quotes (backslash escapes `"`, `\`, `$` and `` ` ``), so a
/// command can be run directly without a shell.
pub(crate) fn split_words(input: &str) -> Result<Vec<String>, String> {
    #[derive(PartialEq)]
    enum Quote {
        None,
        Single,
        Double,
    }
    let mut words = Vec::new();
    let mut current = String::new();
    let mut quote = Quote::None;
    let mut has_token = false;
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Quote::Single => {
                if c == '\'' {
                    quote = Quote::None;
                } else {
                    current.push(c);
                }
            }
            Quote::Double => {
                if c == '"' {
                    quote = Quote::None;
                } else if c == '\\'
                    && matches!(chars.peek(), Some('"') | Some('\\') | Some('$') | Some('`'))
                {
                    current.push(chars.next().expect("peeked"));
                } else {
                    current.push(c);
                }
            }
            Quote::None => {
                if c.is_whitespace() {
                    if has_token {
                        words.push(std::mem::take(&mut current));
                        has_token = false;
                    }
                } else {
                    match c {
                        '\'' => {
                            quote = Quote::Single;
                            has_token = true;
                        }
                        '"' => {
                            quote = Quote::Double;
                            has_token = true;
                        }
                        '\\' => {
                            if let Some(next) = chars.next() {
                                current.push(next);
                                has_token = true;
                            }
                        }
                        _ => {
                            current.push(c);
                            has_token = true;
                        }
                    }
                }
            }
        }
    }
    if quote != Quote::None {
        return Err("unterminated quote in command".to_string());
    }
    if has_token {
        words.push(current);
    }
    Ok(words)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn round_trip(input: &str) -> String {
        let script = format!("printf '%s' {}", quote_shell(input));
        let output = Command::new("/bin/sh")
            .arg("-c")
            .arg(script)
            .output()
            .expect("sh runs");
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    #[test]
    fn round_trips_quotes_newlines_and_command_substitution() {
        for input in [
            "plain",
            "it's a test",
            "line1\nline2",
            "$(echo hacked)",
            "a'b\"c`d",
            "",
        ] {
            assert_eq!(round_trip(input), input, "round trip failed for {input:?}");
        }
    }

    #[test]
    fn split_words_handles_quotes_and_escapes() {
        assert_eq!(
            split_words("commit -m \"a b\" 'c d' e\\ f").unwrap(),
            vec!["commit", "-m", "a b", "c d", "e f"]
        );
        assert_eq!(split_words("git status").unwrap(), vec!["git", "status"]);
        assert_eq!(split_words("   ").unwrap(), Vec::<String>::new());
        assert!(split_words("git 'unterminated").is_err());
    }
}
