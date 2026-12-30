use std::collections::BTreeMap;
use std::ops::Range;
use std::path::PathBuf;

use thiserror::Error;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileState {
    Untracked,
    Added,
    Modified,
    Deleted,
    Renamed { from: String },
    TypeChanged,
    Conflicted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileEntry {
    pub path: String,
    pub staged: Option<FileState>,
    pub unstaged: Option<FileState>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Status {
    pub branch: Option<String>,
    pub oid: Option<String>,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub files: Vec<FileEntry>,
}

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commit {
    pub oid: String,
    pub parents: Vec<String>,
    pub author: String,
    pub at: u64,
    pub subject: String,
    pub refs: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Branch {
    pub name: String,
    pub current: bool,
    pub upstream: Option<String>,
    pub worktree: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worktree {
    pub path: PathBuf,
    pub branch: Option<String>,
    pub main: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Stage,
    Unstage,
    Discard,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ParseError {
    #[error("invalid format: {0}")]
    InvalidFormat(String),
    #[error("missing field: {0}")]
    MissingField(&'static str),
    #[error("invalid number: {0}")]
    InvalidNumber(String),
    #[error("out of range")]
    OutOfRange,
    #[error("binary diff cannot be patched")]
    BinaryPatch,
}

pub fn status_argv() -> Vec<String> {
    [
        "status",
        "--porcelain=v2",
        "--branch",
        "--untracked-files=all",
        "-z",
    ]
    .into_iter()
    .map(String::from)
    .collect()
}

pub fn parse_status(out: &str) -> Result<Status, ParseError> {
    let mut status = Status::default();
    let mut files = Vec::new();
    let mut index_by_path = BTreeMap::new();
    let mut records = out.split('\0');

    while let Some(record) = records.next() {
        if record.is_empty() {
            continue;
        }
        if let Some(meta) = record.strip_prefix("# ") {
            parse_branch_meta(meta, &mut status)?;
            continue;
        }

        if let Some(path) = record.strip_prefix("? ") {
            let entry = upsert_file(path.to_string(), &mut files, &mut index_by_path);
            entry.unstaged = Some(FileState::Untracked);
            continue;
        }

        if record.starts_with("! ") {
            continue;
        }

        if record.starts_with("1 ") {
            let mut fields = record.splitn(9, ' ');
            let kind = fields.next().ok_or(ParseError::MissingField("kind"))?;
            if kind != "1" {
                return Err(ParseError::InvalidFormat(record.to_string()));
            }
            let xy = fields.next().ok_or(ParseError::MissingField("xy"))?;
            let _sub = fields.next().ok_or(ParseError::MissingField("sub"))?;
            let _m_h = fields.next().ok_or(ParseError::MissingField("mH"))?;
            let _m_i = fields.next().ok_or(ParseError::MissingField("mI"))?;
            let _m_w = fields.next().ok_or(ParseError::MissingField("mW"))?;
            let _h_h = fields.next().ok_or(ParseError::MissingField("hH"))?;
            let _h_i = fields.next().ok_or(ParseError::MissingField("hI"))?;
            let path = fields.next().ok_or(ParseError::MissingField("path"))?;
            update_file_status(path, xy, None, &mut files, &mut index_by_path)?;
            continue;
        }

        if record.starts_with("2 ") {
            let mut fields = record.splitn(10, ' ');
            let kind = fields.next().ok_or(ParseError::MissingField("kind"))?;
            if kind != "2" {
                return Err(ParseError::InvalidFormat(record.to_string()));
            }
            let xy = fields.next().ok_or(ParseError::MissingField("xy"))?;
            let _sub = fields.next().ok_or(ParseError::MissingField("sub"))?;
            let _m_h = fields.next().ok_or(ParseError::MissingField("mH"))?;
            let _m_i = fields.next().ok_or(ParseError::MissingField("mI"))?;
            let _m_w = fields.next().ok_or(ParseError::MissingField("mW"))?;
            let _h_h = fields.next().ok_or(ParseError::MissingField("hH"))?;
            let _h_i = fields.next().ok_or(ParseError::MissingField("hI"))?;
            let _score = fields.next().ok_or(ParseError::MissingField("score"))?;
            let path = fields.next().ok_or(ParseError::MissingField("path"))?;
            let from = records
                .next()
                .ok_or(ParseError::MissingField("rename from"))?;
            update_file_status(path, xy, Some(from), &mut files, &mut index_by_path)?;
            continue;
        }

        if record.starts_with("u ") {
            let mut fields = record.splitn(11, ' ');
            let kind = fields.next().ok_or(ParseError::MissingField("kind"))?;
            if kind != "u" {
                return Err(ParseError::InvalidFormat(record.to_string()));
            }
            let _xy = fields.next().ok_or(ParseError::MissingField("xy"))?;
            let _sub = fields.next().ok_or(ParseError::MissingField("sub"))?;
            let _m1 = fields.next().ok_or(ParseError::MissingField("m1"))?;
            let _m2 = fields.next().ok_or(ParseError::MissingField("m2"))?;
            let _m3 = fields.next().ok_or(ParseError::MissingField("m3"))?;
            let _m_w = fields.next().ok_or(ParseError::MissingField("mW"))?;
            let _h1 = fields.next().ok_or(ParseError::MissingField("h1"))?;
            let _h2 = fields.next().ok_or(ParseError::MissingField("h2"))?;
            let _h3 = fields.next().ok_or(ParseError::MissingField("h3"))?;
            let path = fields.next().ok_or(ParseError::MissingField("path"))?;
            let entry = upsert_file(path.to_string(), &mut files, &mut index_by_path);
            entry.staged = Some(FileState::Conflicted);
            entry.unstaged = Some(FileState::Conflicted);
            continue;
        }

        return Err(ParseError::InvalidFormat(record.to_string()));
    }

    status.files = files;
    Ok(status)
}

pub fn diff_argv(staged: bool, path: Option<&str>) -> Vec<String> {
    let mut argv = vec![
        "-c".to_string(),
        "core.quotepath=false".to_string(),
        "diff".to_string(),
        "--no-color".to_string(),
        "--no-ext-diff".to_string(),
        "--patch".to_string(),
        "--binary".to_string(),
    ];
    if staged {
        argv.push("--cached".to_string());
    }
    if let Some(path) = path {
        argv.push("--".to_string());
        argv.push(format!(":(literal){path}"));
    }
    argv
}

pub fn show_argv(oid: &str) -> Vec<String> {
    vec![
        "-c".to_string(),
        "core.quotepath=false".to_string(),
        "show".to_string(),
        "--no-color".to_string(),
        "--no-ext-diff".to_string(),
        "--patch".to_string(),
        "--binary".to_string(),
        "--diff-merges=first-parent".to_string(),
        "--format=format:".to_string(),
        oid.to_string(),
    ]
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

pub fn patch(
    file: &FileDiff,
    hunk: usize,
    lines: Option<Range<usize>>,
    dir: Direction,
) -> Result<String, ParseError> {
    if file.binary {
        return Err(ParseError::BinaryPatch);
    }
    let hunk = file.hunks.get(hunk).ok_or(ParseError::OutOfRange)?;

    let selected = lines.unwrap_or(0..hunk.lines.len());
    let changes = hunk
        .lines
        .get(selected.clone())
        .ok_or(ParseError::OutOfRange)?;
    if !changes
        .iter()
        .any(|line| matches!(line.kind, LineKind::Added | LineKind::Removed))
    {
        return Err(ParseError::OutOfRange);
    }

    // git apply --reverse reads the new side, so only that side's unselected lines exist.
    let forward = dir == Direction::Stage;
    let mut body = String::new();
    let mut emitted = false;
    let (mut old_count, mut new_count) = (0usize, 0usize);
    for (i, line) in hunk.lines.iter().enumerate() {
        let marker = match line.kind {
            LineKind::NoNewline => {
                if emitted {
                    body.push_str("\\ No newline at end of file\n");
                }
                continue;
            }
            LineKind::Added if selected.contains(&i) => '+',
            LineKind::Removed if selected.contains(&i) => '-',
            LineKind::Context => ' ',
            LineKind::Removed if forward => ' ',
            LineKind::Added if !forward => ' ',
            _ => {
                emitted = false;
                continue;
            }
        };
        emitted = true;
        old_count += usize::from(marker != '+');
        new_count += usize::from(marker != '-');
        body.push(marker);
        body.push_str(&line.text);
        body.push('\n');
    }

    let (old_start, new_start, suffix) = parse_hunk_header(&hunk.header)?;
    let start = if forward { old_start } else { new_start }.max(1);
    let old_start = start - u32::from(old_count == 0);
    let new_start = start - u32::from(new_count == 0);

    let old_path = file
        .old_path
        .as_ref()
        .or(file.new_path.as_ref())
        .ok_or(ParseError::MissingField("old path"))?;
    let new_path = file
        .new_path
        .as_ref()
        .or(file.old_path.as_ref())
        .ok_or(ParseError::MissingField("new path"))?;

    let old = quote_patch_path(format!("a/{old_path}"));
    let new = quote_patch_path(format!("b/{new_path}"));
    let patch_old = if file.old_path.is_none() && old_count == 0 {
        "/dev/null"
    } else {
        &old
    };
    let patch_new = if file.new_path.is_none() && new_count == 0 {
        "/dev/null"
    } else {
        &new
    };
    let mut out = format!("diff --git {old} {new}\n");
    if let Some(index) = file.header.iter().find(|line| line.starts_with("index ")) {
        out.push_str(index);
        out.push('\n');
    }
    out.push_str(&format!(
        "--- {patch_old}\n+++ {patch_new}\n@@ -{old_start},{old_count} +{new_start},{new_count} @@"
    ));
    if let Some(suffix) = suffix {
        out.push(' ');
        out.push_str(suffix);
    }
    out.push('\n');
    out.push_str(&body);
    Ok(out)
}

fn quote_patch_path(path: String) -> String {
    if !path.contains(|ch: char| matches!(ch, ' ' | '"' | '\\') || ch.is_ascii_control()) {
        return path;
    }
    let mut quoted = String::from("\"");
    for ch in path.chars() {
        match ch {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            ch if ch.is_ascii_control() => quoted.push_str(&format!("\\{:03o}", ch as u8)),
            _ => quoted.push(ch),
        }
    }
    quoted.push('"');
    quoted
}

pub fn apply_argv(dir: Direction) -> Vec<String> {
    let mut argv = vec!["apply".to_string()];
    match dir {
        Direction::Stage => {
            argv.push("--cached".to_string());
        }
        Direction::Unstage => {
            argv.push("--cached".to_string());
            argv.push("--reverse".to_string());
        }
        Direction::Discard => {
            argv.push("--reverse".to_string());
        }
    }
    argv.push("--recount".to_string());
    argv.push("-".to_string());
    argv
}

pub fn log_argv(skip: u32, count: u32) -> Vec<String> {
    vec![
        "log".to_string(),
        "--no-color".to_string(),
        "--decorate=short".to_string(),
        "--date-order".to_string(),
        format!("--skip={skip}"),
        format!("--max-count={count}"),
        "--pretty=format:%H%x1f%P%x1f%an%x1f%ct%x1f%D%x1f%s%x1e".to_string(),
    ]
}

pub fn parse_log(out: &str) -> Result<Vec<Commit>, ParseError> {
    let mut commits = Vec::new();

    for record in out.split('\x1e') {
        let record = record.trim();
        if record.is_empty() {
            continue;
        }

        let fields: Vec<&str> = record.split('\x1f').collect();
        if fields.len() != 6 {
            return Err(ParseError::InvalidFormat(record.to_string()));
        }

        let at_seconds: u64 = fields[3]
            .parse()
            .map_err(|_| ParseError::InvalidNumber(fields[3].to_string()))?;
        let refs = split_refs(fields[4]);

        commits.push(Commit {
            oid: fields[0].to_string(),
            parents: fields[1]
                .split_whitespace()
                .map(ToString::to_string)
                .collect(),
            author: fields[2].to_string(),
            at: at_seconds.saturating_mul(1000),
            subject: fields[5].to_string(),
            refs,
        });
    }

    Ok(commits)
}

pub fn branches_argv() -> Vec<String> {
    vec![
        "branch".to_string(),
        "--format=%(HEAD)%1f%(refname:short)%1f%(upstream:short)%1f%(worktreepath)".to_string(),
    ]
}

pub fn parse_branches(out: &str) -> Result<Vec<Branch>, ParseError> {
    let mut branches = Vec::new();

    for line in out.lines() {
        if line.is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split('\x1f').collect();
        if fields.len() != 4 {
            return Err(ParseError::InvalidFormat(line.to_string()));
        }
        let name = fields[1].trim();
        if name.is_empty() {
            continue;
        }
        let current = fields[0].trim() == "*";
        let upstream = empty_to_none(fields[2]);
        let worktree = empty_to_none(fields[3]).map(PathBuf::from);
        branches.push(Branch {
            name: name.to_string(),
            current,
            upstream,
            worktree,
        });
    }

    Ok(branches)
}

pub fn worktrees_argv() -> Vec<String> {
    vec![
        "worktree".to_string(),
        "list".to_string(),
        "--porcelain".to_string(),
    ]
}

pub fn parse_worktrees(out: &str) -> Result<Vec<Worktree>, ParseError> {
    let mut worktrees = Vec::new();
    let mut current_path: Option<PathBuf> = None;
    let mut current_branch: Option<String> = None;

    for line in out.lines() {
        if line.is_empty() {
            if let Some(path) = current_path.take() {
                worktrees.push(Worktree {
                    path,
                    branch: current_branch.take(),
                    main: worktrees.is_empty(),
                });
            }
            continue;
        }

        if let Some(path) = line.strip_prefix("worktree ") {
            current_path = Some(PathBuf::from(path));
            continue;
        }

        if let Some(branch) = line.strip_prefix("branch ") {
            current_branch = branch
                .strip_prefix("refs/heads/")
                .map(ToString::to_string)
                .or_else(|| Some(branch.to_string()));
            continue;
        }

        if line == "detached" {
            current_branch = None;
        }
    }

    if let Some(path) = current_path.take() {
        worktrees.push(Worktree {
            path,
            branch: current_branch.take(),
            main: worktrees.is_empty(),
        });
    }

    if worktrees.is_empty() {
        return Err(ParseError::InvalidFormat("no worktree entries".to_string()));
    }

    Ok(worktrees)
}

fn parse_branch_meta(meta: &str, status: &mut Status) -> Result<(), ParseError> {
    if let Some(oid) = meta.strip_prefix("branch.oid ") {
        if oid != "(initial)" {
            status.oid = Some(oid.to_string());
        }
        return Ok(());
    }

    if let Some(head) = meta.strip_prefix("branch.head ") {
        if head == "(detached)" {
            status.branch = None;
        } else {
            status.branch = Some(head.to_string());
        }
        return Ok(());
    }

    if let Some(upstream) = meta.strip_prefix("branch.upstream ") {
        status.upstream = Some(upstream.to_string());
        return Ok(());
    }

    if let Some(ab) = meta.strip_prefix("branch.ab ") {
        let mut parts = ab.split_whitespace();
        let ahead = parts.next().ok_or(ParseError::MissingField("ahead"))?;
        let behind = parts.next().ok_or(ParseError::MissingField("behind"))?;
        status.ahead = ahead
            .strip_prefix('+')
            .ok_or(ParseError::InvalidFormat(ahead.to_string()))?
            .parse()
            .map_err(|_| ParseError::InvalidNumber(ahead.to_string()))?;
        status.behind = behind
            .strip_prefix('-')
            .ok_or(ParseError::InvalidFormat(behind.to_string()))?
            .parse()
            .map_err(|_| ParseError::InvalidNumber(behind.to_string()))?;
        return Ok(());
    }

    Ok(())
}

fn update_file_status(
    path: &str,
    xy: &str,
    rename_from: Option<&str>,
    files: &mut Vec<FileEntry>,
    index_by_path: &mut BTreeMap<String, usize>,
) -> Result<(), ParseError> {
    let mut chars = xy.chars();
    let staged_code = chars
        .next()
        .ok_or(ParseError::MissingField("staged code"))?;
    let unstaged_code = chars
        .next()
        .ok_or(ParseError::MissingField("unstaged code"))?;

    let entry = upsert_file(path.to_string(), files, index_by_path);
    entry.staged = state_from_code(staged_code, rename_from);
    entry.unstaged = state_from_code(unstaged_code, rename_from);
    Ok(())
}

fn upsert_file<'a>(
    path: String,
    files: &'a mut Vec<FileEntry>,
    index_by_path: &mut BTreeMap<String, usize>,
) -> &'a mut FileEntry {
    let idx = if let Some(idx) = index_by_path.get(&path) {
        *idx
    } else {
        let idx = files.len();
        files.push(FileEntry {
            path: path.clone(),
            staged: None,
            unstaged: None,
        });
        index_by_path.insert(path, idx);
        idx
    };
    &mut files[idx]
}

fn state_from_code(code: char, rename_from: Option<&str>) -> Option<FileState> {
    match code {
        '.' => None,
        '?' => Some(FileState::Untracked),
        'A' => Some(FileState::Added),
        'M' => Some(FileState::Modified),
        'D' => Some(FileState::Deleted),
        'T' => Some(FileState::TypeChanged),
        'R' | 'C' => rename_from
            .map(|from| FileState::Renamed {
                from: from.to_string(),
            })
            .or(Some(FileState::Modified)),
        'U' => Some(FileState::Conflicted),
        _ => Some(FileState::Modified),
    }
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

fn split_refs(input: &str) -> Vec<String> {
    input
        .split(',')
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .map(ToString::to_string)
        .collect()
}

fn empty_to_none(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn strip_known_prefix<'a>(value: &'a str, prefix: &str) -> &'a str {
    value.strip_prefix(prefix).unwrap_or(value)
}
