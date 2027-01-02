use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use gakode_git::parse_diff;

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

    fn git_capture<I, S>(&self, args: I) -> String
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        capture_git(&self.path, args)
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

const DIFF_ARGS: [&str; 5] = ["diff", "--no-color", "--no-ext-diff", "--patch", "--binary"];

#[test]
fn parses_diff_for_no_newline_and_binary_changes() {
    let repo = TempRepo::new();

    repo.write("no-newline.txt", b"before");
    repo.write("bin.dat", &[0, 1, 2, 3, 4, 5]);
    repo.commit_all("base");

    repo.write("no-newline.txt", b"after");
    repo.write("bin.dat", &[5, 4, 3, 2, 1, 0]);

    let diff_out = repo.git_capture(DIFF_ARGS);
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
fn parses_diff_for_spaced_and_quoted_paths() {
    let repo = TempRepo::new();
    let paths = ["b/a spaced name.txt", "a \"quoted\" \\name.txt"];
    for path in paths {
        repo.write(path, b"before");
    }
    repo.commit_all("base");
    for path in paths {
        repo.write(path, b"after");
    }

    let diff_out = repo.git_capture(DIFF_ARGS);
    let files = parse_diff(&diff_out).expect("parse paths");
    assert_eq!(files.len(), paths.len());
    for path in paths {
        let file = files
            .iter()
            .find(|f| f.old_path.as_deref() == Some(path))
            .expect("old path");
        assert_eq!(file.new_path.as_deref(), Some(path));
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
