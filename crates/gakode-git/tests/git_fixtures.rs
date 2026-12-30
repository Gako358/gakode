use std::ffi::OsStr;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use gakode_git::{
    Direction, FileState, apply_argv, branches_argv, diff_argv, log_argv, parse_branches,
    parse_diff, parse_log, parse_status, patch, show_argv, status_argv,
};

struct TempRepo {
    path: PathBuf,
}

impl TempRepo {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time")
            .as_nanos();
        let path = std::env::temp_dir().join(format!("gakode-git-{nonce}-{}", std::process::id()));
        fs::create_dir_all(&path).expect("create temp repo");
        run_git(&path, ["init", "-b", "main"]);
        run_git(&path, ["config", "user.name", "Gakode Tester"]);
        run_git(&path, ["config", "user.email", "gakode@example.test"]);
        Self { path }
    }

    fn write(&self, path: &str, content: &[u8]) {
        let full = self.path.join(path);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(full, content).expect("write file");
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.path.join(path)).expect("read file")
    }

    fn git_capture<I, S>(&self, args: I) -> String
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        capture_git(&self.path, args)
    }

    fn apply_patch(&self, dir: Direction, patch_text: &str) {
        let mut child = Command::new("git")
            .args(apply_argv(dir))
            .current_dir(&self.path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn git apply");
        child
            .stdin
            .as_mut()
            .expect("stdin")
            .write_all(patch_text.as_bytes())
            .expect("write patch");
        let output = child.wait_with_output().expect("wait git apply");
        if !output.status.success() {
            panic!(
                "git apply failed\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    fn commit_all(&self, message: &str) {
        run_git(&self.path, ["add", "-A"]);
        run_git(&self.path, ["commit", "-m", message]);
    }
}

impl Drop for TempRepo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn parses_status_for_empty_repo_and_detached_head() {
    let repo = TempRepo::new();

    let empty_status_out = repo.git_capture(status_argv());
    let empty_status = parse_status(&empty_status_out).expect("parse empty status");
    assert!(empty_status.files.is_empty());
    assert_eq!(empty_status.branch.as_deref(), Some("main"));

    repo.write("tracked.txt", b"base\n");
    repo.commit_all("base");
    run_git(&repo.path, ["checkout", "--detach"]);

    let detached_out = repo.git_capture(status_argv());
    let detached = parse_status(&detached_out).expect("parse detached status");
    assert_eq!(detached.branch, None);
    assert!(detached.oid.is_some());
}

#[test]
fn parses_status_for_rename_spaces_quotes_and_untracked() {
    let repo = TempRepo::new();

    repo.write("old \"quoted\" name.txt", b"line\n");
    repo.commit_all("base");

    fs::rename(
        repo.path.join("old \"quoted\" name.txt"),
        repo.path.join("new path with spaces \"quoted\".txt"),
    )
    .expect("rename file");
    run_git(&repo.path, ["add", "-A"]);

    repo.write("new path with spaces \"quoted\".txt", b"line\nunstaged\n");
    repo.write("untracked path.txt", b"x\n");

    let status_out = repo.git_capture(status_argv());
    let status = parse_status(&status_out).expect("parse status");

    let renamed = status
        .files
        .iter()
        .find(|f| f.path == "new path with spaces \"quoted\".txt")
        .expect("renamed entry");
    assert_eq!(
        renamed.staged,
        Some(FileState::Renamed {
            from: "old \"quoted\" name.txt".to_string()
        })
    );
    assert_eq!(renamed.unstaged, Some(FileState::Modified));

    let untracked = status
        .files
        .iter()
        .find(|f| f.path == "untracked path.txt")
        .expect("untracked entry");
    assert_eq!(untracked.unstaged, Some(FileState::Untracked));
}

#[test]
fn parses_status_for_conflicts() {
    let repo = TempRepo::new();

    repo.write("conflict.txt", b"base\n");
    repo.commit_all("base");

    run_git(&repo.path, ["switch", "-c", "side"]);
    repo.write("conflict.txt", b"side\n");
    repo.commit_all("side");
    run_git(&repo.path, ["switch", "main"]);

    repo.write("conflict.txt", b"main\n");
    repo.commit_all("main change");
    let merge = Command::new("git")
        .args(["merge", "side"])
        .current_dir(&repo.path)
        .output()
        .expect("merge command");
    assert!(!merge.status.success(), "merge should conflict");

    let status_out = repo.git_capture(status_argv());
    let status = parse_status(&status_out).expect("parse status");

    let conflicted = status
        .files
        .iter()
        .find(|f| f.path == "conflict.txt")
        .expect("conflicted entry");
    assert_eq!(conflicted.staged, Some(FileState::Conflicted));
    assert_eq!(conflicted.unstaged, Some(FileState::Conflicted));
}

#[test]
fn parses_branch_fields_from_git() {
    let repo = TempRepo::new();
    repo.write("tracked.txt", b"base\n");
    repo.commit_all("base");
    run_git(&repo.path, ["branch", "--track", "topic", "main"]);

    let branches = parse_branches(&repo.git_capture(branches_argv())).expect("parse git branch");
    assert_eq!(branches.len(), 2);
    let main = branches.iter().find(|b| b.current).expect("current branch");
    assert_eq!(main.name, "main");
    assert_eq!(main.worktree.as_ref(), Some(&repo.path));
    assert_eq!(main.upstream, None);
    let topic = branches.iter().find(|b| !b.current).expect("other branch");
    assert_eq!(topic.name, "topic");
    assert_eq!(topic.upstream.as_deref(), Some("main"));
    assert_eq!(topic.worktree, None);
}

#[test]
fn parses_diff_for_no_newline_and_binary_changes() {
    let repo = TempRepo::new();

    repo.write("no-newline.txt", b"before");
    repo.write("bin.dat", &[0, 1, 2, 3, 4, 5]);
    repo.commit_all("base");

    repo.write("no-newline.txt", b"after");
    repo.write("bin.dat", &[5, 4, 3, 2, 1, 0]);

    let diff_out = repo.git_capture(diff_argv(false, None));
    let files = parse_diff(&diff_out).expect("parse diff");

    let no_newline = files
        .iter()
        .find(|file| file.new_path.as_deref() == Some("no-newline.txt"))
        .expect("no-newline diff");
    assert!(
        no_newline
            .hunks
            .iter()
            .flat_map(|hunk| hunk.lines.iter())
            .any(|line| matches!(line.kind, gakode_git::LineKind::NoNewline))
    );

    let binary = files
        .iter()
        .find(|file| file.new_path.as_deref() == Some("bin.dat"))
        .expect("binary diff");
    assert!(binary.binary);
}

#[test]
fn round_trips_full_hunks_with_spaced_and_quoted_paths() {
    let repo = TempRepo::new();
    let paths = ["b/a spaced name.txt", "a \"quoted\" \\name.txt"];
    for path in paths {
        repo.write(path, b"before");
    }
    repo.commit_all("base");
    for path in paths {
        repo.write(path, b"after");
    }

    for (dir, expected) in [(Direction::Stage, "after"), (Direction::Unstage, "before")] {
        let diff = repo.git_capture(diff_argv(dir == Direction::Unstage, None));
        let files = parse_diff(&diff).expect("parse paths");
        assert_eq!(files.len(), paths.len());
        for path in paths {
            let file = files
                .iter()
                .find(|f| f.old_path.as_deref() == Some(path))
                .expect("old path");
            assert_eq!(file.new_path.as_deref(), Some(path));
            repo.apply_patch(dir, &patch(file, 0, None, dir).expect("full hunk"));
            assert_eq!(repo.git_capture(["show", &format!(":{path}")]), expected);
            assert_eq!(repo.read(path), "after");
        }
    }
}

#[test]
fn parses_utf8_octal_quoted_paths_in_multifile_diff() {
    let repo = TempRepo::new();
    let unicode_path = "résumé notes.txt";
    let comment_path = "comment path.txt";

    repo.write(unicode_path, b"before\n");
    repo.write(comment_path, b"before\n");
    repo.commit_all("base");

    repo.write(unicode_path, b"after\n");
    repo.write(comment_path, b"after\n");

    let diff_out = repo.git_capture([
        "-c",
        "core.quotepath=true",
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--patch",
        "--binary",
    ]);
    assert!(diff_out.contains("\\303\\251"));

    let files = parse_diff(&diff_out).expect("parse utf8 quoted paths");
    assert!(
        files
            .iter()
            .any(|file| file.new_path.as_deref() == Some(unicode_path))
    );
    assert!(
        files
            .iter()
            .any(|file| file.new_path.as_deref() == Some(comment_path))
    );
}

#[test]
fn applies_ranges_inside_two_replacements_in_both_directions() {
    let repo = TempRepo::new();
    let base = "a\nold1\nold2\nc\nold3\nold4\ne";
    let edited = "a\nnew1\nnew2\nc\nnew3\nnew4\ne";
    repo.write("notes", base.as_bytes());
    repo.commit_all("base");
    repo.write("notes", edited.as_bytes());

    for (dir, expected) in [
        (Direction::Stage, "a\nold1\nnew1\nnew2\nc\nold4\ne"),
        (Direction::Unstage, "a\nold2\nc\nold3\nnew3\nnew4\ne"),
    ] {
        if dir == Direction::Unstage {
            run_git(&repo.path, ["add", "notes"]);
        }
        let diff = repo.git_capture(diff_argv(dir == Direction::Unstage, Some("notes")));
        let files = parse_diff(&diff).expect("parse replacements");
        let lines = &files[0].hunks[0].lines;
        assert_eq!(lines[2].text, "old2");
        assert_eq!(lines[6].text, "old3");
        repo.apply_patch(dir, &patch(&files[0], 0, Some(2..7), dir).expect("range"));
        assert_eq!(repo.git_capture(["show", ":notes"]), expected);
        assert_eq!(repo.read("notes"), edited);
    }
}

#[test]
fn applies_stage_unstage_and_discard_patches_by_range_without_worktree_changes() {
    let repo = TempRepo::new();

    repo.write("notes.txt", b"a\nb\nx\nc\nd\n");
    repo.commit_all("base");

    repo.write("notes.txt", b"a\nb1\nx\nc1\nd\n");
    let worktree_before_stage = repo.read("notes.txt");

    let unstaged = parse_diff(&repo.git_capture(diff_argv(false, Some("notes.txt"))))
        .expect("parse unstaged diff");
    let file = unstaged.first().expect("one file");
    let hunk = file.hunks.first().expect("one hunk");
    let first_removed = hunk
        .lines
        .iter()
        .position(|line| line.text == "b")
        .expect("find removed b");
    let stage_patch = patch(
        file,
        0,
        Some(first_removed..(first_removed + 2)),
        Direction::Stage,
    )
    .expect("stage patch");
    repo.apply_patch(Direction::Stage, &stage_patch);

    assert_eq!(repo.read("notes.txt"), worktree_before_stage);

    let staged_after_stage = repo.git_capture(diff_argv(true, Some("notes.txt")));
    assert!(staged_after_stage.contains("+b1"));
    assert!(!staged_after_stage.contains("+c1"));

    let staged = parse_diff(&staged_after_stage).expect("parse staged diff");
    let staged_file = staged.first().expect("staged file");
    let staged_hunk = staged_file.hunks.first().expect("staged hunk");
    let unstage_index = staged_hunk
        .lines
        .iter()
        .position(|line| line.text == "b")
        .expect("staged removed b");
    let unstage_patch = patch(
        staged_file,
        0,
        Some(unstage_index..(unstage_index + 2)),
        Direction::Unstage,
    )
    .expect("unstage patch");
    repo.apply_patch(Direction::Unstage, &unstage_patch);

    assert_eq!(repo.read("notes.txt"), worktree_before_stage);
    assert!(
        repo.git_capture(diff_argv(true, Some("notes.txt")))
            .is_empty()
    );

    let unstaged_again = parse_diff(&repo.git_capture(diff_argv(false, Some("notes.txt"))))
        .expect("parse unstaged again");
    let unstaged_file = unstaged_again.first().expect("unstaged file");
    let unstaged_hunk = unstaged_file.hunks.first().expect("unstaged hunk");
    let discard_index = unstaged_hunk
        .lines
        .iter()
        .position(|line| line.text == "c")
        .expect("find removed c");
    let discard_patch = patch(
        unstaged_file,
        0,
        Some(discard_index..(discard_index + 2)),
        Direction::Discard,
    )
    .expect("discard patch");
    repo.apply_patch(Direction::Discard, &discard_patch);

    assert_eq!(repo.read("notes.txt"), "a\nb1\nx\nc\nd\n");
}

#[test]
fn diff_uses_literal_pathspec_for_metacharacters() {
    let repo = TempRepo::new();
    repo.write("literal[1].txt", b"base\n");
    repo.write("literal1.txt", b"base\n");
    repo.commit_all("base");

    repo.write("literal[1].txt", b"literal\n");
    repo.write("literal1.txt", b"glob\n");

    let diff = parse_diff(&repo.git_capture(diff_argv(false, Some("literal[1].txt"))))
        .expect("parse literal path diff");
    assert_eq!(diff.len(), 1);
    assert_eq!(diff[0].new_path.as_deref(), Some("literal[1].txt"));
}

#[test]
fn status_lists_nested_untracked_files_individually() {
    let repo = TempRepo::new();
    repo.write("tracked.txt", b"base\n");
    repo.commit_all("base");

    repo.write("nested/one.txt", b"1\n");
    repo.write("nested/deeper/two.txt", b"2\n");

    let status = parse_status(&repo.git_capture(status_argv())).expect("parse status");
    let mut untracked: Vec<String> = status
        .files
        .iter()
        .filter(|file| file.unstaged == Some(FileState::Untracked))
        .map(|file| file.path.clone())
        .collect();
    untracked.sort();

    assert_eq!(untracked, vec!["nested/deeper/two.txt", "nested/one.txt"]);
}

#[test]
fn preserves_crlf_and_index_in_stage_unstage_patches() {
    let repo = TempRepo::new();
    repo.write("crlf.txt", b"a\r\nb\r\nc\r\n");
    repo.commit_all("base");

    repo.write("crlf.txt", b"a\r\nb1\r\nc1\r\n");
    let worktree_before = repo.read("crlf.txt");

    let unstaged = parse_diff(&repo.git_capture(diff_argv(false, Some("crlf.txt"))))
        .expect("parse unstaged diff");
    let file = unstaged.first().expect("unstaged file");
    assert!(file.header.iter().any(|line| line.starts_with("index ")));

    let hunk = file.hunks.first().expect("unstaged hunk");
    let stage_index = hunk
        .lines
        .iter()
        .position(|line| line.text == "b\r")
        .expect("removed b with crlf");
    let stage_patch = patch(
        file,
        0,
        Some(stage_index..(stage_index + 2)),
        Direction::Stage,
    )
    .expect("stage patch");
    assert!(stage_patch.contains("index "));
    assert!(stage_patch.contains("\r\n"));
    repo.apply_patch(Direction::Stage, &stage_patch);

    assert_eq!(repo.read("crlf.txt"), worktree_before);

    let staged = parse_diff(&repo.git_capture(diff_argv(true, Some("crlf.txt"))))
        .expect("parse staged diff");
    let staged_file = staged.first().expect("staged file");
    let staged_hunk = staged_file.hunks.first().expect("staged hunk");
    let unstage_index = staged_hunk
        .lines
        .iter()
        .position(|line| line.text == "b\r")
        .expect("staged removed b with crlf");
    let unstage_patch = patch(
        staged_file,
        0,
        Some(unstage_index..(unstage_index + 2)),
        Direction::Unstage,
    )
    .expect("unstage patch");
    assert!(unstage_patch.contains("index "));
    assert!(unstage_patch.contains("\r\n"));
    repo.apply_patch(Direction::Unstage, &unstage_patch);

    assert!(
        repo.git_capture(diff_argv(true, Some("crlf.txt")))
            .is_empty()
    );
    assert_eq!(repo.read("crlf.txt"), worktree_before);
}

#[test]
fn parses_show_and_log_for_ordinary_and_merge_commits() {
    let repo = TempRepo::new();
    repo.write("base.txt", b"base\n");
    repo.commit_all("base");

    run_git(&repo.path, ["switch", "-c", "side"]);
    repo.write("side.txt", b"side\n");
    repo.commit_all("side");

    run_git(&repo.path, ["switch", "main"]);
    repo.write("main.txt", b"main\n");
    repo.commit_all("main");

    run_git(&repo.path, ["merge", "--no-ff", "side", "-m", "merge side"]);

    let merge_oid = repo.git_capture(["rev-parse", "HEAD"]).trim().to_string();
    let ordinary_oid = repo.git_capture(["rev-parse", "HEAD^1"]).trim().to_string();

    let ordinary_diff =
        parse_diff(&repo.git_capture(show_argv(&ordinary_oid))).expect("ordinary show");
    assert!(!ordinary_diff.is_empty());

    let merge_diff = parse_diff(&repo.git_capture(show_argv(&merge_oid))).expect("merge show");
    assert!(!merge_diff.is_empty());

    let commits = parse_log(&repo.git_capture(log_argv(0, 10))).expect("parse log");
    assert!(commits.iter().any(|commit| commit.parents.len() == 1));
    assert!(commits.iter().any(|commit| commit.parents.len() > 1));
}

fn run_git<I, S>(repo: &Path, args: I)
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let output = Command::new("git")
        .args(args)
        .current_dir(repo)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run git command");
    if !output.status.success() {
        panic!(
            "git command failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

fn capture_git<I, S>(repo: &Path, args: I) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let output = Command::new("git")
        .args(args)
        .current_dir(repo)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("capture git command");
    if !output.status.success() {
        panic!(
            "git capture failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    String::from_utf8(output.stdout).expect("git output utf8")
}
