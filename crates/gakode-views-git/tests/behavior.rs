use gakode_contracts::{
    ClientRequest, ClientResponse, ClientResult, ExecOutput, Overview, ProjectState, ProjectSummary,
};
use gakode_core::ProjectId;
use gakode_tui::{Action, Harness, Registry};

const STATUS: &[&str] = &[
    "git",
    "status",
    "--porcelain=v2",
    "--branch",
    "--untracked-files=all",
    "-z",
];
const APPLY: &[&str] = &["git", "apply", "--cached", "--recount", "-"];
const REVERSE: &[&str] = &["git", "apply", "--cached", "--reverse", "--recount", "-"];

fn exec(request: &ClientRequest, expected: &[&str]) -> Option<String> {
    let ClientRequest::ProjectExec {
        project,
        argv,
        stdin,
    } = request
    else {
        panic!("expected ProjectExec");
    };
    assert_eq!(project.as_str(), "p-1");
    assert_eq!(argv, expected);
    stdin.clone()
}

fn respond(h: &mut Harness, tag: u64, stdout: &str) {
    h.respond(
        tag,
        ClientResult::Ok {
            value: ClientResponse::Exec {
                output: ExecOutput {
                    exit_code: Some(0),
                    stdout: stdout.into(),
                    stderr: String::new(),
                    truncated: false,
                },
            },
        },
    );
}

fn status_view(status: &str) -> Harness {
    let mut h = Harness::new(
        gakode_views_git::create(&serde_json::json!({"project":"p-1"})),
        80,
        24,
    );
    let requests = h.requests();
    assert_eq!(requests.len(), 1);
    respond(&mut h, requests[0].0, status);
    h
}

#[test]
fn register_has_unique_bindings() {
    let mut registry = Registry::new();
    gakode_views_git::register(&mut registry);
}

#[test]
fn git_status_view_requests_project_exec_on_open() {
    let mut h = Harness::new(
        gakode_views_git::create(&serde_json::json!({"project":"p-1"})),
        80,
        24,
    );
    h.overview(Overview {
        projects: vec![ProjectSummary {
            id: ProjectId::from("p-1"),
            root: "/tmp/p".into(),
            name: "project".into(),
            state: ProjectState::Ready,
            jailed: true,
            profile: "github".into(),
            mcp: vec![],
            warnings: vec![],
            last_used: 0,
        }],
        chats: vec![],
        attention: vec![],
        terminals: vec![],
    });

    let requests = h.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(exec(&requests[0].1, STATUS), None);
}

#[test]
fn file_stage_and_unstage_target_only_the_index() {
    for (xy, key, expected) in [
        (".M", "s", &["git", "add", "--", ":(literal)a file"][..]),
        (
            "M.",
            "u",
            &["git", "restore", "--staged", "--", ":(literal)a file"][..],
        ),
    ] {
        let mut h = status_view(&format!("1 {xy} N... 100644 100644 100644 aa bb a file\0"));
        h.key(key);
        let requests = h.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(exec(&requests[0].1, expected), None);
        respond(&mut h, requests[0].0, "");
        let refresh = h.requests();
        assert_eq!(refresh.len(), 1);
        assert_eq!(exec(&refresh[0].1, STATUS), None);
    }
}

#[test]
fn unstage_added_file_uses_rm_cached_for_unborn_index() {
    let mut h = status_view("1 A. N... 000000 100644 100644 00 bb added.txt\0");
    h.key("u");
    let requests = h.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        exec(
            &requests[0].1,
            &[
                "git",
                "rm",
                "--cached",
                "--force",
                "--quiet",
                "--",
                ":(literal)added.txt",
            ],
        ),
        None
    );
}

#[test]
fn unstage_added_modified_file_uses_restore_when_head_exists() {
    let status = concat!(
        "# branch.oid 0123456789abcdef0123456789abcdef01234567\0",
        "# branch.head main\0",
        "1 AM N... 000000 100644 100644 00 bb added.txt\0",
    );
    let mut h = status_view(status);
    h.key("u");
    let requests = h.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        exec(
            &requests[0].1,
            &["git", "restore", "--staged", "--", ":(literal)added.txt"],
        ),
        None
    );
}

#[test]
fn unstage_rename_restores_both_paths() {
    let mut h =
        status_view("2 R. N... 100644 100644 100644 aa bb R100 old name.txt\0new name.txt\0");
    h.key("u");
    let requests = h.requests();
    assert_eq!(requests.len(), 1);
    let ClientRequest::ProjectExec { argv, .. } = &requests[0].1 else {
        panic!("expected ProjectExec");
    };
    assert_eq!(argv[0..4], ["git", "restore", "--staged", "--"]);
    let mut paths = argv[4..].to_vec();
    paths.sort();
    assert_eq!(paths, [":(literal)new name.txt", ":(literal)old name.txt"]);
}

#[test]
fn hunk_and_visual_stage_and_unstage_target_only_the_index() {
    let diff = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,4 +1,4 @@\n-old\n+new\n keep\n-before\n+after\n end\n";
    for (xy, staged, key, expected) in [(".M", false, "s", APPLY), ("M.", true, "u", REVERSE)] {
        for (selection, whole_hunk) in [("j j", true), ("j j j v j", false)] {
            let mut h = status_view(&format!("1 {xy} N... 100644 100644 100644 aa bb f\0"));
            h.key("RET");
            let requests = h.requests();
            assert_eq!(requests.len(), 2);
            for (cached, (tag, req)) in [false, true].into_iter().zip(requests) {
                let mut argv = vec![
                    "git",
                    "-c",
                    "core.quotepath=false",
                    "diff",
                    "--no-color",
                    "--no-ext-diff",
                    "--patch",
                    "--binary",
                ];
                if cached {
                    argv.push("--cached");
                }
                argv.extend(["--", ":(literal)f"]);
                assert_eq!(exec(&req, &argv), None);
                respond(&mut h, tag, if cached == staged { diff } else { "" });
            }
            h.key(selection);
            h.key(key);
            let requests = h.requests();
            assert_eq!(requests.len(), 1);
            let patch = exec(&requests[0].1, expected).expect("apply stdin");
            assert!(patch.contains("-old\n+new\n keep\n"));
            assert_eq!(patch.contains("-before\n"), whole_hunk);
            assert_eq!(patch.contains("+after\n"), whole_hunk);
        }
    }
}

#[test]
fn visual_anchor_blocks_file_level_stage_unstage_and_discard() {
    let mut h = status_view(concat!(
        "1 .M N... 100644 100644 100644 aa bb first.txt\0",
        "1 M. N... 100644 100644 100644 cc dd second.txt\0",
    ));
    h.key("RET");
    let requests = h.requests();
    assert_eq!(requests.len(), 2);
    respond(
        &mut h,
        requests[0].0,
        "diff --git a/first.txt b/first.txt\n--- a/first.txt\n+++ b/first.txt\n@@ -1 +1 @@\n-old\n+new\n",
    );
    respond(&mut h, requests[1].0, "");

    h.key("j j j v");
    for _ in 0..10 {
        let on_second = h
            .screen()
            .iter()
            .any(|line| line.contains("> [") && line.contains("second.txt"));
        if on_second {
            break;
        }
        h.key("j");
    }
    assert!(
        h.screen()
            .iter()
            .any(|line| line.contains("> [") && line.contains("second.txt"))
    );

    h.key("s");
    h.key("u");
    assert!(h.requests().is_empty());
    let mut blocked = h
        .actions()
        .iter()
        .filter(|action| {
            matches!(
                action,
                Action::Notice { text, .. } if text.contains("visual selection")
                    || text.contains("Visual selection")
            )
        })
        .count();

    h.key("x");
    let actions = h.actions();
    let confirm = actions.iter().find_map(|action| {
        let Action::Confirm { yes, .. } = action else {
            return None;
        };
        let [Action::Message { value }] = yes.as_slice() else {
            return None;
        };
        Some(value.clone())
    });
    h.message(confirm.expect("discard confirmation"));

    assert!(h.requests().is_empty());
    blocked += h
        .actions()
        .iter()
        .filter(|action| {
            matches!(
                action,
                Action::Notice { text, .. } if text.contains("visual selection")
                    || text.contains("Visual selection")
            )
        })
        .count();
    assert!(blocked >= 3);
}

fn discard_prompt(h: &mut Harness) -> serde_json::Value {
    h.key("x");
    assert!(h.requests().is_empty());
    let actions = h.actions();
    let [Action::Confirm { yes, .. }] = actions.as_slice() else {
        panic!("expected discard confirmation");
    };
    let [Action::Message { value }] = yes.as_slice() else {
        panic!("expected discard callback");
    };
    value.clone()
}

#[test]
fn discard_cancels_or_removes_only_untracked_and_restores_only_unstaged() {
    for (status, expected) in [
        (
            "? a file\0",
            &["git", "clean", "-f", "--", ":(literal)a file"],
        ),
        (
            "1 AM N... 000000 100644 100644 00 bb a file\0",
            &["git", "restore", "--worktree", "--", ":(literal)a file"],
        ),
        (
            "1 MM N... 100644 100644 100644 aa bb a file\0",
            &["git", "restore", "--worktree", "--", ":(literal)a file"],
        ),
    ] {
        let mut h = status_view(status);
        let before = h.screen();
        drop(discard_prompt(&mut h));
        assert_eq!(h.screen(), before);
        assert!(h.requests().is_empty());
        let yes = discard_prompt(&mut h);
        h.message(yes);
        let requests = h.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(exec(&requests[0].1, expected), None);
    }
}

#[test]
fn discard_preserves_staged_only_additions_and_modifications() {
    for status in [
        "1 A. N... 000000 100644 100644 00 bb f\0",
        "1 M. N... 100644 100644 100644 aa bb f\0",
    ] {
        let mut h = status_view(status);
        let yes = discard_prompt(&mut h);
        h.message(yes);
        assert!(h.requests().is_empty());
        assert!(matches!(h.actions().as_slice(), [Action::Notice { .. }]));
    }
}

struct Repo(std::path::PathBuf);

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Repo {
    fn new() -> Self {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("gakode-status-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        let repo = Self(path);
        repo.run(&["git", "init", "-b", "main"], None);
        repo
    }

    fn run(&self, argv: &[&str], stdin: Option<&str>) -> String {
        use std::io::Write;
        use std::process::{Command, Stdio};

        assert_eq!(argv[0], "git");
        let mut child = Command::new(argv[0])
            .args(&argv[1..])
            .current_dir(&self.0)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        if let Some(text) = stdin {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(text.as_bytes())
                .unwrap();
        }
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{argv:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn execute(&self, h: &mut Harness, count: usize) {
        let requests = h.requests();
        assert_eq!(requests.len(), count);
        for (tag, request) in requests {
            let ClientRequest::ProjectExec { argv, stdin, .. } = request else {
                panic!("expected ProjectExec");
            };
            let args: Vec<_> = argv.iter().map(String::as_str).collect();
            respond(h, tag, &self.run(&args, stdin.as_deref()));
        }
    }
}

#[test]
fn real_worktree_discard_cleans_untracked_but_preserves_the_index() {
    let repo = Repo::new();
    let file = repo.0.join("f");
    std::fs::write(&file, "untracked").unwrap();
    let mut h = status_view(&repo.run(STATUS, None));
    drop(discard_prompt(&mut h));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "untracked");
    let yes = discard_prompt(&mut h);
    h.message(yes);
    repo.execute(&mut h, 1);
    assert!(!file.exists());

    std::fs::write(&file, "staged").unwrap();
    repo.run(&["git", "add", "f"], None);
    std::fs::write(&file, "unstaged").unwrap();
    let mut h = status_view(&repo.run(STATUS, None));
    let yes = discard_prompt(&mut h);
    h.message(yes);
    repo.execute(&mut h, 1);
    repo.execute(&mut h, 1);
    let yes = discard_prompt(&mut h);
    h.message(yes);
    assert!(h.requests().is_empty());
    assert_eq!(repo.run(&["git", "show", ":f"], None), "staged");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "staged");
}

#[test]
fn file_actions_use_literal_pathspec_for_wildcard_looking_names() {
    let repo = Repo::new();
    let wildcard = repo.0.join("0*.txt");
    let sibling = repo.0.join("0a.txt");
    std::fs::write(&wildcard, "one").unwrap();
    std::fs::write(&sibling, "two").unwrap();

    let mut h = status_view("? 0*.txt\0");
    h.key("s");
    repo.execute(&mut h, 1);
    assert_eq!(repo.run(&["git", "show", ":0*.txt"], None), "one");
    assert_eq!(repo.run(&["git", "ls-files", "--", "0a.txt"], None), "");

    let repo = Repo::new();
    let wildcard = repo.0.join("0*.txt");
    let sibling = repo.0.join("0a.txt");
    std::fs::write(&wildcard, "one").unwrap();
    std::fs::write(&sibling, "two").unwrap();

    let mut h = status_view("? 0*.txt\0");
    let yes = discard_prompt(&mut h);
    h.message(yes);
    repo.execute(&mut h, 1);
    assert!(!wildcard.exists());
    assert!(sibling.exists());
}

#[test]
fn real_worktree_unstage_is_safe_on_initial_index() {
    let repo = Repo::new();
    let file = repo.0.join("added.txt");
    std::fs::write(&file, "content").unwrap();
    repo.run(&["git", "add", "added.txt"], None);

    let mut h = status_view(&repo.run(STATUS, None));
    h.key("u");
    repo.execute(&mut h, 1);
    assert!(
        repo.run(&["git", "status", "--porcelain"], None)
            .contains("?? added.txt")
    );
}

#[test]
fn real_worktree_unstage_added_modified_in_unborn_repo_is_index_only() {
    let repo = Repo::new();
    let edited = repo.0.join("0*.txt");
    let kept = repo.0.join("z.txt");

    std::fs::write(&edited, "staged\n").unwrap();
    std::fs::write(&kept, "keep\n").unwrap();
    repo.run(&["git", "add", "0*.txt", "z.txt"], None);
    std::fs::write(&edited, "worktree\nbytes\n").unwrap();

    let mut h = status_view(&repo.run(STATUS, None));
    h.key("u");

    let requests = h.requests();
    assert_eq!(requests.len(), 1);
    let (tag, request) = &requests[0];
    let ClientRequest::ProjectExec { argv, stdin, .. } = request else {
        panic!("expected ProjectExec");
    };
    assert_eq!(stdin, &None);
    assert_eq!(
        argv,
        &vec![
            "git",
            "rm",
            "--cached",
            "--force",
            "--quiet",
            "--",
            ":(literal)0*.txt",
        ]
    );

    let args: Vec<_> = argv.iter().map(String::as_str).collect();
    respond(&mut h, *tag, &repo.run(&args, None));
    repo.execute(&mut h, 1);

    let status = repo.run(&["git", "status", "--porcelain"], None);
    assert!(status.contains("?? 0*.txt"), "status: {status}");
    assert!(status.contains("A  z.txt"), "status: {status}");
    assert_eq!(
        std::fs::read_to_string(&edited).unwrap(),
        "worktree\nbytes\n"
    );
    assert_eq!(repo.run(&["git", "show", ":z.txt"], None), "keep\n");
}

#[test]
fn real_worktree_survives_file_hunk_and_visual_stage_and_unstage() {
    let repo = Repo::new();
    let file = repo.0.join("f");
    let base = "old\nkeep\nbefore\nend\n";
    let edited = "new\nkeep\nafter\nend\n";
    std::fs::write(&file, base).unwrap();
    repo.run(&["git", "add", "f"], None);
    repo.run(
        &[
            "git",
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-m",
            "base",
        ],
        None,
    );
    std::fs::write(&file, edited).unwrap();
    for (selection, staged, unstaged) in [
        ("", edited, base),
        ("j j", edited, base),
        (
            "j j j v j",
            "new\nkeep\nbefore\nend\n",
            "old\nkeep\nafter\nend\n",
        ),
    ] {
        for (key, expected) in [("s", staged), ("u", unstaged)] {
            if key == "u" {
                repo.run(&["git", "add", "f"], None);
            }
            let mut h = status_view(&repo.run(STATUS, None));
            if !selection.is_empty() {
                h.key("RET");
                repo.execute(&mut h, 2);
                h.key(selection);
            }
            h.key(key);
            repo.execute(&mut h, 1);
            assert_eq!(std::fs::read_to_string(&file).unwrap(), edited);
            assert_eq!(repo.run(&["git", "show", ":f"], None), expected);
        }
    }
}

#[test]
fn commit_editor_keeps_active_line_visible_while_typing_and_scrolling() {
    let mut h = Harness::new(
        gakode_views_git::create(&serde_json::json!({"project":"p-1"})),
        80,
        8,
    );
    let requests = h.requests();
    assert_eq!(requests.len(), 1);
    respond(
        &mut h,
        requests[0].0,
        concat!(
            "# branch.oid 0123456789abcdef0123456789abcdef01234567\0",
            "# branch.head main\0",
        ),
    );

    h.key("c i a RET b RET c RET d RET e RET f RET g RET h RET i RET j");
    let lines = h.screen();
    assert_eq!(lines.len(), 8);
    let screen = lines.join("\n");
    assert!(screen.contains("  j"));
    assert!(screen.contains("  i"));
    assert!(!screen.contains("  a"));

    h.key("!");
    let typing_screen = h.screen().join("\n");
    assert!(typing_screen.contains("j!"));

    h.key("ESC k");
    let up_screen = h.screen().join("\n");
    assert!(up_screen.contains("  i"));

    h.key("j");
    let down_screen = h.screen().join("\n");
    assert!(down_screen.contains("j!"));

    h.key("RET");
    assert!(
        h.actions()
            .iter()
            .any(|action| matches!(action, Action::Confirm { .. }))
    );
    h.message(serde_json::json!({"type":"confirm_commit"}));
    let reqs = h.requests();
    assert_eq!(reqs.len(), 1);
    let ClientRequest::ProjectExec { stdin, .. } = &reqs[0].1 else {
        panic!("expected ProjectExec");
    };
    let commit_message = stdin.as_deref().expect("commit stdin");
    assert!(commit_message.contains("j!"));

    let stdout = (1..=12)
        .map(|idx| format!("stdout line {idx}"))
        .collect::<Vec<_>>()
        .join("\n");
    let stderr = (1..=12)
        .map(|idx| format!("stderr line {idx}"))
        .collect::<Vec<_>>()
        .join("\n");
    h.respond(
        reqs[0].0,
        ClientResult::Ok {
            value: ClientResponse::Exec {
                output: ExecOutput {
                    exit_code: Some(1),
                    stdout,
                    stderr,
                    truncated: false,
                },
            },
        },
    );

    h.key("G");
    let diagnostics_bottom = h.screen().join("\n");
    assert!(diagnostics_bottom.contains("stderr line 12"));

    h.key("a");
    h.key("?");
    let resumed_screen = h.screen().join("\n");
    assert!(resumed_screen.contains("j!?"));
    assert!(!resumed_screen.contains("stderr line 12"));
}
