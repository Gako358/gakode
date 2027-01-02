use thiserror::Error;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    Context,
    Added,
    Removed,
    NoNewline,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: LineKind,
    pub old: Option<u32>,
    pub new: Option<u32>,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
    pub header: String,
    pub lines: Vec<DiffLine>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileDiff {
    pub old_path: Option<String>,
    pub new_path: Option<String>,
    pub header: Vec<String>,
    pub binary: bool,
    pub hunks: Vec<Hunk>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ParseError {
    #[error("invalid format: {0}")]
    InvalidFormat(String),
    #[error("missing field: {0}")]
    MissingField(&'static str),
    #[error("invalid number: {0}")]
    InvalidNumber(String),
}

pub fn parse_diff(out: &str) -> Result<Vec<FileDiff>, ParseError> {
    let mut files = Vec::new();
    let mut current: Option<FileDiff> = None;
    let mut current_hunk: Option<Hunk> = None;
    let mut old_line = 0u32;
    let mut new_line = 0u32;

    for line in out.split('\n') {
        if line.is_empty() {
            continue;
        }
        let control = line.strip_suffix('\r').unwrap_or(line);

        if let Some(rest) = control.strip_prefix("diff --git ") {
            if let Some(hunk) = current_hunk.take()
                && let Some(file) = &mut current
            {
                file.hunks.push(hunk);
            }
            if let Some(file) = current.take() {
                files.push(file);
            }
            let (old_path, new_path) = parse_diff_paths(rest)?;
            current = Some(FileDiff {
                old_path: Some(old_path),
                new_path: Some(new_path),
                header: Vec::new(),
                binary: false,
                hunks: Vec::new(),
            });
            continue;
        }

        let file = current
            .as_mut()
            .ok_or_else(|| ParseError::InvalidFormat("missing diff --git header".to_string()))?;

        if control.starts_with("@@ ") {
            if let Some(hunk) = current_hunk.take() {
                file.hunks.push(hunk);
            }
            let (old_start, new_start) = parse_hunk_start(control)?;
            old_line = old_start;
            new_line = new_start;
            current_hunk = Some(Hunk {
                header: line.to_string(),
                lines: Vec::new(),
            });
            continue;
        }

        if control == "\\ No newline at end of file" {
            let hunk = current_hunk.as_mut().ok_or_else(|| {
                ParseError::InvalidFormat("no newline marker outside hunk".to_string())
            })?;
            hunk.lines.push(DiffLine {
                kind: LineKind::NoNewline,
                old: None,
                new: None,
                text: control.to_string(),
            });
            continue;
        }

        if let Some(hunk) = current_hunk.as_mut() {
            let mut chars = line.chars();
            let marker = chars
                .next()
                .ok_or_else(|| ParseError::InvalidFormat("empty diff line".to_string()))?;
            let text = chars.as_str().to_string();
            match marker {
                ' ' => {
                    hunk.lines.push(DiffLine {
                        kind: LineKind::Context,
                        old: Some(old_line),
                        new: Some(new_line),
                        text,
                    });
                    old_line += 1;
                    new_line += 1;
                }
                '+' => {
                    hunk.lines.push(DiffLine {
                        kind: LineKind::Added,
                        old: None,
                        new: Some(new_line),
                        text,
                    });
                    new_line += 1;
                }
                '-' => {
                    hunk.lines.push(DiffLine {
                        kind: LineKind::Removed,
                        old: Some(old_line),
                        new: None,
                        text,
                    });
                    old_line += 1;
                }
                _ => {
                    return Err(ParseError::InvalidFormat(format!(
                        "invalid hunk marker: {marker}"
                    )));
                }
            }
            continue;
        }

        if let Some(path) = control.strip_prefix("--- ") {
            file.old_path = parse_patch_path(path)?;
            file.header.push(line.to_string());
            continue;
        }

        if let Some(path) = control.strip_prefix("+++ ") {
            file.new_path = parse_patch_path(path)?;
            file.header.push(line.to_string());
            continue;
        }

        if control.starts_with("GIT binary patch") || control.starts_with("Binary files ") {
            file.binary = true;
        }

        file.header.push(line.to_string());
    }

    if let Some(hunk) = current_hunk.take()
        && let Some(file) = &mut current
    {
        file.hunks.push(hunk);
    }

    if let Some(file) = current.take() {
        files.push(file);
    }

    Ok(files)
}

fn parse_diff_paths(rest: &str) -> Result<(String, String), ParseError> {
    let (a, b) = parse_two_paths(rest)?;
    Ok((
        strip_known_prefix(&a, "a/").to_string(),
        strip_known_prefix(&b, "b/").to_string(),
    ))
}

fn parse_patch_path(path: &str) -> Result<Option<String>, ParseError> {
    let path = path.strip_suffix('\t').unwrap_or(path);
    if path == "/dev/null" {
        return Ok(None);
    }

    let decoded = if path.starts_with('"') {
        decode_quoted(path)?
    } else {
        path.to_string()
    };

    let path = decoded
        .strip_prefix("a/")
        .or_else(|| decoded.strip_prefix("b/"))
        .unwrap_or(&decoded);
    Ok(Some(path.to_string()))
}

fn parse_hunk_start(line: &str) -> Result<(u32, u32), ParseError> {
    let (old_start, new_start, _) = parse_hunk_header(line)?;
    Ok((old_start, new_start))
}

fn parse_hunk_header(line: &str) -> Result<(u32, u32, Option<&str>), ParseError> {
    if !line.starts_with("@@ -") {
        return Err(ParseError::InvalidFormat(line.to_string()));
    }
    let close = line[4..]
        .find(" @@")
        .ok_or_else(|| ParseError::InvalidFormat(line.to_string()))?
        + 4;
    let range = &line[4..close];
    let mut parts = range.split(" +");
    let old_part = parts.next().ok_or(ParseError::MissingField("old hunk"))?;
    let new_part = parts.next().ok_or(ParseError::MissingField("new hunk"))?;
    let old_start = parse_hunk_pos(old_part.trim_start_matches('-'))?;
    let new_start = parse_hunk_pos(new_part)?;
    let suffix = line[(close + 3)..].trim();
    let suffix = if suffix.is_empty() {
        None
    } else {
        Some(suffix)
    };
    Ok((old_start, new_start, suffix))
}

fn parse_hunk_pos(range: &str) -> Result<u32, ParseError> {
    let pos = range
        .split(',')
        .next()
        .ok_or(ParseError::MissingField("hunk position"))?;
    pos.parse()
        .map_err(|_| ParseError::InvalidNumber(range.to_string()))
}

fn parse_two_paths(input: &str) -> Result<(String, String), ParseError> {
    // Git leaves spaces unquoted. Prefer equal paths if the name itself contains " b/".
    let (first, rest) = if input.starts_with("a/") {
        let split = input
            .find(" \"b/")
            .or_else(|| {
                input
                    .match_indices(" b/")
                    .find_map(|(i, _)| (input[2..i] == input[i + 3..]).then_some(i))
            })
            .or_else(|| input.find(" b/"))
            .ok_or_else(|| ParseError::InvalidFormat(input.to_string()))?;
        (input[..split].to_string(), &input[split..])
    } else {
        parse_one_path(input)?
    };
    let rest = rest.trim_start();
    if rest.starts_with("b/") {
        return Ok((first, rest.to_string()));
    }
    let (second, tail) = parse_one_path(rest)?;
    if !tail.trim().is_empty() {
        return Err(ParseError::InvalidFormat(input.to_string()));
    }
    Ok((first, second))
}

fn parse_one_path(input: &str) -> Result<(String, &str), ParseError> {
    if let Some(stripped) = input.strip_prefix('"') {
        let mut escaped = false;
        let mut raw = String::new();
        for (idx, ch) in stripped.char_indices() {
            if escaped {
                raw.push('\\');
                raw.push(ch);
                escaped = false;
                continue;
            }
            if ch == '\\' {
                escaped = true;
                continue;
            }
            if ch == '"' {
                let decoded = decode_quoted(&format!("\"{raw}\""))?;
                let tail = &stripped[(idx + 1)..];
                return Ok((decoded, tail));
            }
            raw.push(ch);
        }
        return Err(ParseError::InvalidFormat(input.to_string()));
    }

    let split = input.find(char::is_whitespace).unwrap_or(input.len());
    if split == 0 {
        return Err(ParseError::InvalidFormat(input.to_string()));
    }
    Ok((input[..split].to_string(), &input[split..]))
}

fn decode_quoted(input: &str) -> Result<String, ParseError> {
    let inner = input
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .ok_or_else(|| ParseError::InvalidFormat(input.to_string()))?;

    let mut out = Vec::new();
    let mut chars = inner.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            let mut utf8 = [0_u8; 4];
            out.extend_from_slice(ch.encode_utf8(&mut utf8).as_bytes());
            continue;
        }
        let esc = chars
            .next()
            .ok_or_else(|| ParseError::InvalidFormat(input.to_string()))?;
        match esc {
            '\\' => out.push(b'\\'),
            '"' => out.push(b'"'),
            'n' => out.push(b'\n'),
            't' => out.push(b'\t'),
            'r' => out.push(b'\r'),
            c if c.is_ascii_digit() && c < '8' => {
                let mut oct = String::new();
                oct.push(c);
                for _ in 0..2 {
                    if let Some(next) = chars.peek().copied()
                        && next.is_ascii_digit()
                        && next < '8'
                    {
                        oct.push(next);
                        chars.next();
                    }
                }
                let byte = u8::from_str_radix(&oct, 8)
                    .map_err(|_| ParseError::InvalidFormat(input.to_string()))?;
                out.push(byte);
            }
            other => {
                let mut utf8 = [0_u8; 4];
                out.extend_from_slice(other.encode_utf8(&mut utf8).as_bytes());
            }
        }
    }

    String::from_utf8(out).map_err(|_| ParseError::InvalidFormat(input.to_string()))
}

fn strip_known_prefix<'a>(value: &'a str, prefix: &str) -> &'a str {
    value.strip_prefix(prefix).unwrap_or(value)
}
