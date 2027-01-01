//! Behavioural tests for `TermService` driven through real PTYs running
//! small programs (`printf`, `cat`, `bash`, `sh`, `seq`), never Neovim.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gakode_contracts::{Color, ServiceError, TermEffect, TermFrame, TermKind, TermOpen, Terminals};
use gakode_core::InputEvent;
use gakode_term::TermService;

fn command(argv: &[&str]) -> TermOpen {
    TermOpen {
        project: None,
        cwd: std::env::temp_dir(),
        kind: TermKind::Command {
            argv: argv.iter().map(|s| s.to_string()).collect(),
        },
        title: None,
        cols: 40,
        rows: 10,
    }
}

async fn wait_for<F: Fn(&TermFrame) -> bool>(
    service: &std::sync::Arc<TermService>,
    id: &gakode_core::TermId,
    predicate: F,
) -> TermFrame {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let frame = service.frame(id, None).expect("terminal exists");
        if predicate(&frame) {
            return frame;
        }
        if std::time::Instant::now() > deadline {
            panic!("condition never became true; last frame: {frame:?}");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn row_text(frame: &TermFrame, y: u32) -> String {
    frame
        .changed
        .iter()
        .find(|row| row.y == y)
        .map(row_runs_text)
        .unwrap_or_default()
}

/// Joined run text with trailing blank cells trimmed off: a row's last run
/// usually extends across the unwritten tail of the line with the same
/// (default) style, which is not meaningful content for these tests.
fn row_runs_text(row: &gakode_contracts::Row) -> String {
    let text: String = row.runs.iter().map(|r| r.text.as_str()).collect();
    text.trim_end().to_string()
}

/// Polls `predicate` every 20 ms until it is true, or panics after 5 s (long
/// enough to be safe on a loaded CI machine, short enough that a genuine
/// regression still fails the test instead of hanging it).
async fn wait_until(mut predicate: impl FnMut() -> bool, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if predicate() {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn write_executable_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
    std::fs::set_permissions(&path, perms).unwrap();
    path
}

fn unique_temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "gakode-term-test-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn truecolor_cell_reports_exact_rgb() {
    let service = TermService::new();
    let id = service
        .open(
            command(&["printf", "\x1b[38;2;10;20;30mX"]),
            BTreeMap::new(),
        )
        .await
        .unwrap();
    let frame = wait_for(&service, &id, |f| row_text(f, 0).contains('X')).await;
    let row = frame.changed.iter().find(|r| r.y == 0).unwrap();
    let run = row
        .runs
        .iter()
        .find(|r| r.text.contains('X'))
        .expect("X rendered");
    assert_eq!(run.style.fg, Some(Color::Rgb(10, 20, 30)));
    service.close(&id).await.unwrap();
}

#[tokio::test]
async fn wide_character_consumes_two_cells() {
    let service = TermService::new();
    let id = service
        .open(command(&["printf", "你"]), BTreeMap::new())
        .await
        .unwrap();
    let frame = wait_for(&service, &id, |f| row_text(f, 0).contains('\u{4f60}')).await;
    let row = frame.changed.iter().find(|r| r.y == 0).unwrap();
    let first = row
        .runs
        .first()
        .expect("a run starting with the wide character");
    assert!(first.text.starts_with('\u{4f60}'));
    // The wide character occupies the first two columns; the spacer cell it
    // produces must not be double-counted, so the row's cell widths still
    // add up to the full 40-column width.
    let total_cells: u16 = row.runs.iter().map(|r| r.cells).sum();
    assert_eq!(total_cells, 40);
    service.close(&id).await.unwrap();
}

#[tokio::test]
async fn alternate_screen_hides_and_restores_primary_content() {
    let service = TermService::new();
    let script = "printf primary; sleep 0.2; printf '\\033[?1049h'; sleep 0.2; printf alt; \
                  sleep 0.2; printf '\\033[?1049l'; sleep 0.5";
    let id = service
        .open(command(&["sh", "-c", script]), BTreeMap::new())
        .await
        .unwrap();

    wait_for(&service, &id, |f| row_text(f, 0).contains("primary")).await;
    wait_for(&service, &id, |f| row_text(f, 0).contains("alt")).await;
    wait_for(&service, &id, |f| row_text(f, 0).contains("primary")).await;
    service.close(&id).await.unwrap();
}

#[tokio::test]
async fn resize_changes_reported_dimensions() {
    let service = TermService::new();
    let id = service
        .open(command(&["cat"]), BTreeMap::new())
        .await
        .unwrap();
    service.resize(&id, 10, 3).unwrap();
    let frame = service.frame(&id, None).unwrap();
    assert_eq!((frame.cols, frame.rows), (10, 3));
    service.close(&id).await.unwrap();
}

#[tokio::test]
async fn changed_rows_are_reported_against_a_full_frame() {
    let service = TermService::new();
    let open = TermOpen {
        project: None,
        cwd: std::env::temp_dir(),
        kind: TermKind::Command {
            argv: vec!["cat".to_string()],
        },
        title: None,
        cols: 10,
        rows: 4,
    };
    let id = service.open(open, BTreeMap::new()).await.unwrap();

    // Fill row 0 exactly; a terminal defers the wrap until the next cell is
    // written, so row 1 is still untouched here.
    service
        .input(
            &id,
            InputEvent::Paste {
                text: "AAAAAAAAAA".to_string(),
            },
        )
        .await
        .unwrap();
    let full = wait_for(&service, &id, |f| row_text(f, 0) == "AAAAAAAAAA").await;
    assert!(full.full);
    let since = full.rev;

    // One more cell forces the deferred wrap onto row 1, leaving row 0 as is.
    service
        .input(
            &id,
            InputEvent::Paste {
                text: "B".to_string(),
            },
        )
        .await
        .unwrap();
    let diff = loop {
        let frame = service.frame(&id, Some(since)).unwrap();
        if frame.changed.iter().any(|r| r.y == 1) {
            break frame;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert!(!diff.full);
    assert!(diff.changed.iter().any(|r| r.y == 1), "row 1 changed");
    assert!(
        !diff.changed.iter().any(|r| r.y == 0),
        "row 0 untouched by the second write"
    );
    service.close(&id).await.unwrap();
}

#[tokio::test]
async fn cursor_report_works_without_a_client() {
    let service = TermService::new();
    let id = service
        .open(command(&["cat"]), BTreeMap::new())
        .await
        .unwrap();
    let frame = service.frame(&id, None).unwrap();
    assert_eq!(
        frame.cursor,
        Some(gakode_contracts::Cursor {
            row: 0,
            col: 0,
            shape: gakode_contracts::CursorShape::Block,
        })
    );
    service.close(&id).await.unwrap();
}

#[tokio::test]
async fn osc52_read_is_always_refused() {
    let service = TermService::new();
    let open = TermOpen {
        project: None,
        cwd: std::env::temp_dir(),
        kind: TermKind::Command {
            argv: vec![
                "bash".to_string(),
                "-c".to_string(),
                "printf '\\033]52;c;?\\007'; if read -r -t 1 ans; then printf GOT; else printf NONE; fi".to_string(),
            ],
        },
        title: None,
        cols: 40,
        rows: 10,
    };
    let id = service.open(open, BTreeMap::new()).await.unwrap();
    let frame = wait_for(&service, &id, |f| {
        let text = row_text(f, 0);
        text.contains("NONE") || text.contains("GOT")
    })
    .await;
    assert!(
        row_text(&frame, 0).contains("NONE"),
        "no OSC 52 response should have been delivered"
    );
    service.close(&id).await.unwrap();
}

#[tokio::test]
async fn scrollback_returns_numbered_lines_oldest_first_with_from_and_count() {
    let service = TermService::new();
    let open = TermOpen {
        project: None,
        cwd: std::env::temp_dir(),
        kind: TermKind::Command {
            argv: vec!["seq".to_string(), "1".to_string(), "200".to_string()],
        },
        title: None,
        cols: 10,
        rows: 3,
    };
    let id = service.open(open, BTreeMap::new()).await.unwrap();
    let list_rx = service.watch_list();
    wait_until(
        || {
            list_rx
                .borrow()
                .iter()
                .any(|s| s.id == id && s.exited.is_some())
        },
        "seq to write all 200 lines and exit",
    )
    .await;

    // `from == 0` is the newest history line; fetching "all of it" and
    // checking it is oldest-first and consecutive proves the ordering
    // without having to predict the exact scroll arithmetic by hand.
    let all_history = service.scrollback(&id, 0, u16::MAX).unwrap();
    assert!(!all_history.is_empty());
    let values: Vec<i64> = all_history
        .iter()
        .map(|r| row_runs_text(r).parse().unwrap())
        .collect();
    assert_eq!(values[0], 1, "oldest line is seq's first number");
    for pair in values.windows(2) {
        assert_eq!(
            pair[0] + 1,
            pair[1],
            "scrollback rows must be oldest first and consecutive"
        );
    }
    let total = all_history.len() as u32;

    // A range near the oldest end of history is truncated, not an error:
    // only the lines that actually exist come back, still oldest first.
    let near_end = service.scrollback(&id, total - 3, 10).unwrap();
    let near_end_values: Vec<i64> = near_end
        .iter()
        .map(|r| row_runs_text(r).parse().unwrap())
        .collect();
    assert_eq!(near_end_values, vec![1, 2, 3]);

    // A `from` entirely beyond the oldest line is simply empty, never an
    // error.
    assert!(service.scrollback(&id, total, 5).unwrap().is_empty());

    // The newest history line sits directly above the live screen: its
    // value plus one must be whatever the top row of the screen shows.
    let frame = service.frame(&id, None).unwrap();
    let top_row: i64 = row_runs_text(frame.changed.iter().find(|r| r.y == 0).unwrap())
        .parse()
        .unwrap();
    assert_eq!(*values.last().unwrap() + 1, top_row);

    service.close(&id).await.unwrap();
}

#[tokio::test]
async fn osc52_write_becomes_a_clipboard_effect() {
    let service = TermService::new();
    let script =
        "printf '\\033]52;c;%s\\007' \"$(printf 'hello clipboard' | base64 | tr -d '\\n')\"";
    let id = service
        .open(command(&["sh", "-c", script]), BTreeMap::new())
        .await
        .unwrap();
    let mut effects = service.side_effects();
    let effect = tokio::time::timeout(Duration::from_secs(5), effects.recv())
        .await
        .expect("a clipboard effect should arrive")
        .unwrap();
    match effect {
        TermEffect::Clipboard { term, text } => {
            assert_eq!(term, id);
            assert_eq!(text, "hello clipboard");
        }
        other => panic!("expected a Clipboard effect, got {other:?}"),
    }
    service.close(&id).await.unwrap();
}

#[tokio::test]
async fn editor_choice_prefers_editor_env_then_path_then_errors() {
    let service = TermService::new();
    let dir = unique_temp_dir("editor-choice");
    let open = TermOpen {
        project: None,
        cwd: std::env::temp_dir(),
        kind: TermKind::Editor {
            path: None,
            line: None,
        },
        title: None,
        cols: 40,
        rows: 10,
    };

    // $EDITOR named "nvim" wins outright.
    let editor_nvim = write_executable_script(&dir, "nvim", "printf FAKE_NVIM_FROM_EDITOR");
    let mut env = BTreeMap::new();
    env.insert(
        "EDITOR".to_string(),
        editor_nvim.to_string_lossy().into_owned(),
    );
    let id = service.open(open.clone(), env).await.unwrap();
    wait_for(&service, &id, |f| {
        row_text(f, 0).contains("FAKE_NVIM_FROM_EDITOR")
    })
    .await;
    service.close(&id).await.unwrap();

    // $EDITOR is not neovim: falls back to nvim on $PATH.
    let path_dir = dir.join("bin");
    std::fs::create_dir_all(&path_dir).unwrap();
    let _path_nvim = write_executable_script(&path_dir, "nvim", "printf FAKE_NVIM_FROM_PATH");
    let not_editor = write_executable_script(&dir, "not-an-editor", "printf should-not-run");
    let mut env = BTreeMap::new();
    env.insert(
        "EDITOR".to_string(),
        not_editor.to_string_lossy().into_owned(),
    );
    env.insert("PATH".to_string(), path_dir.to_string_lossy().into_owned());
    let id = service.open(open.clone(), env).await.unwrap();
    wait_for(&service, &id, |f| {
        row_text(f, 0).contains("FAKE_NVIM_FROM_PATH")
    })
    .await;
    service.close(&id).await.unwrap();

    // Neither $EDITOR nor $PATH has neovim: a clean error, nothing opened.
    let empty_bin = dir.join("empty-bin");
    std::fs::create_dir_all(&empty_bin).unwrap();
    let mut env = BTreeMap::new();
    env.insert(
        "EDITOR".to_string(),
        not_editor.to_string_lossy().into_owned(),
    );
    env.insert("PATH".to_string(), empty_bin.to_string_lossy().into_owned());
    let err = service.open(open, env).await.unwrap_err();
    assert!(matches!(err, ServiceError::Invalid { .. }));
}

#[tokio::test]
async fn close_kills_the_whole_process_group_even_if_it_ignores_hup() {
    let service = TermService::new();
    let marker = unique_temp_dir("close-group").join("pid");
    let script = format!(
        "trap '' HUP; sleep 100 & echo $! > {}; wait",
        marker.display()
    );
    let id = service
        .open(command(&["sh", "-c", &script]), BTreeMap::new())
        .await
        .unwrap();

    wait_until(
        || std::fs::read_to_string(&marker).is_ok_and(|s| s.trim().parse::<u32>().is_ok()),
        "the background job's pid to be recorded",
    )
    .await;
    let bg_pid: u32 = std::fs::read_to_string(&marker)
        .unwrap()
        .trim()
        .parse()
        .unwrap();

    let start = Instant::now();
    service.close(&id).await.unwrap();
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "close must not block the service, took {:?}",
        start.elapsed()
    );

    wait_until(
        || process_gone_or_zombie(bg_pid),
        "the HUP-ignoring background job to be killed along with its group",
    )
    .await;
}

fn process_gone_or_zombie(pid: u32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(contents) => contents.split_whitespace().nth(2) == Some("Z"),
    }
}

#[tokio::test]
async fn shutdown_closes_every_open_terminal() {
    let service = TermService::new();
    let a = service
        .open(command(&["cat"]), BTreeMap::new())
        .await
        .unwrap();
    let b = service
        .open(command(&["cat"]), BTreeMap::new())
        .await
        .unwrap();
    service.shutdown().await;
    assert!(matches!(
        service.frame(&a, None),
        Err(ServiceError::NotFound)
    ));
    assert!(matches!(
        service.frame(&b, None),
        Err(ServiceError::NotFound)
    ));
}

#[tokio::test]
async fn undercurl_and_hidden_attributes_are_reported() {
    let service = TermService::new();
    // SGR 4:3 is the curly/undercurl underline style; SGR 8 is conceal/hidden.
    let id = service
        .open(
            command(&["printf", "\x1b[4:3mU\x1b[0m\x1b[8mH"]),
            BTreeMap::new(),
        )
        .await
        .unwrap();
    let frame = wait_for(&service, &id, |f| row_text(f, 0).contains('H')).await;
    let row = frame.changed.iter().find(|r| r.y == 0).unwrap();
    let undercurl_run = row
        .runs
        .iter()
        .find(|r| r.text.contains('U'))
        .expect("U rendered");
    assert_eq!(undercurl_run.style.attrs & 128, 128, "undercurl bit");
    let hidden_run = row
        .runs
        .iter()
        .find(|r| r.text.contains('H'))
        .expect("H rendered");
    assert_eq!(hidden_run.style.attrs & 64, 64, "hidden bit");
    service.close(&id).await.unwrap();
}

#[tokio::test]
async fn cursor_stays_on_the_wide_characters_first_cell() {
    let service = TermService::new();
    // Print the wide character then move left one cell; a naive terminal
    // would land on the invisible second (spacer) cell, column 1, not the
    // glyph's own first cell, column 0.
    let id = service
        .open(command(&["printf", "\u{4f60}\x1b[D"]), BTreeMap::new())
        .await
        .unwrap();
    wait_for(&service, &id, |f| row_text(f, 0).contains('\u{4f60}')).await;
    wait_until(
        || service.frame(&id, None).unwrap().cursor.map(|c| c.col) == Some(0),
        "the cursor to snap back onto the wide character's first cell",
    )
    .await;
    let cursor = service.frame(&id, None).unwrap().cursor.unwrap();
    assert_eq!((cursor.row, cursor.col), (0, 0));
    service.close(&id).await.unwrap();
}

#[tokio::test]
async fn cursor_is_none_when_hidden() {
    let service = TermService::new();
    let id = service
        .open(command(&["printf", "\x1b[?25l"]), BTreeMap::new())
        .await
        .unwrap();
    wait_until(
        || service.frame(&id, None).unwrap().cursor.is_none(),
        "the cursor to become hidden",
    )
    .await;
    service.close(&id).await.unwrap();
}

#[tokio::test]
async fn resize_forces_a_full_frame_even_for_an_old_since() {
    let service = TermService::new();
    let id = service
        .open(command(&["cat"]), BTreeMap::new())
        .await
        .unwrap();
    let baseline = service.frame(&id, None).unwrap();
    let since = baseline.rev;

    service.resize(&id, 20, 6).unwrap();
    let frame = service.frame(&id, Some(since)).unwrap();
    assert!(
        frame.full,
        "a since from before a resize must get a full frame"
    );
    assert_eq!(frame.changed.len(), frame.rows as usize);
    service.close(&id).await.unwrap();
}

#[tokio::test]
async fn alternate_screen_switch_forces_a_full_frame_even_for_a_recent_since() {
    let service = TermService::new();
    let script = "sleep 0.1; printf '\\033[?1049h'; sleep 0.3";
    let id = service
        .open(command(&["sh", "-c", script]), BTreeMap::new())
        .await
        .unwrap();
    let since = service.frame(&id, None).unwrap().rev;

    let frame = loop {
        let frame = service.frame(&id, Some(since)).unwrap();
        if frame.full {
            break frame;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert!(frame.full);
    service.close(&id).await.unwrap();
}

#[tokio::test]
async fn an_old_revision_without_any_reset_still_diffs_correctly() {
    let service = TermService::new();
    let open = TermOpen {
        project: None,
        cwd: std::env::temp_dir(),
        kind: TermKind::Command {
            argv: vec!["cat".to_string()],
        },
        title: None,
        cols: 10,
        rows: 3,
    };
    let id = service.open(open, BTreeMap::new()).await.unwrap();
    let since = service.frame(&id, None).unwrap().rev;

    for i in 0..20 {
        service
            .input(
                &id,
                InputEvent::Paste {
                    text: (i % 10).to_string(),
                },
            )
            .await
            .unwrap();
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let frame = service.frame(&id, Some(since)).unwrap();
    assert!(
        !frame.full,
        "no resize or screen switch happened, so this since is not too old for a diff"
    );
    assert!(!frame.changed.is_empty());
    service.close(&id).await.unwrap();
}

#[tokio::test]
async fn mouse_reporting_state_is_reflected_in_the_frame() {
    let service = TermService::new();
    let script = "printf '\\033[?1000h'; sleep 0.3; printf '\\033[?1000l'; sleep 0.3";
    let id = service
        .open(command(&["sh", "-c", script]), BTreeMap::new())
        .await
        .unwrap();
    wait_until(
        || service.frame(&id, None).unwrap().mouse,
        "mouse reporting to turn on",
    )
    .await;
    wait_until(
        || !service.frame(&id, None).unwrap().mouse,
        "mouse reporting to turn back off",
    )
    .await;
    service.close(&id).await.unwrap();
}

#[tokio::test]
async fn title_updates_and_reset_title_restores_the_default() {
    let service = TermService::new();
    let script = "printf '\\033[22;0t'; sleep 0.1; printf '\\033]0;Hello Title\\007'; \
                  sleep 0.2; printf '\\033[23;0t'; sleep 0.2";
    let id = service
        .open(command(&["sh", "-c", script]), BTreeMap::new())
        .await
        .unwrap();
    wait_until(
        || service.frame(&id, None).unwrap().title == "Hello Title",
        "the title to update",
    )
    .await;
    wait_until(
        || service.frame(&id, None).unwrap().title.is_empty(),
        "popping the title stack to reset it to the default",
    )
    .await;
    service.close(&id).await.unwrap();
}

#[tokio::test]
async fn size_cursor_and_colour_queries_are_answered_without_a_client() {
    let service = TermService::new();
    // None of these responses end in a newline, so canonical-mode `read`
    // would never see them (and its default echo would also leak the raw
    // response as visible caret-escaped text); turn both off first and read
    // one byte at a time instead, which only needs *some* byte to arrive.
    let script = "\
stty -icanon -echo
printf '\\033[6n'; r1=N; read -N 1 -t 1 _ 2>/dev/null && r1=G
printf '\\033[18t'; r2=N; read -N 1 -t 1 _ 2>/dev/null && r2=G
printf '\\033]10;?\\007'; r3=N; read -N 1 -t 1 _ 2>/dev/null && r3=G
printf '%s%s%s' \"$r1\" \"$r2\" \"$r3\"";
    let id = service
        .open(command(&["bash", "-c", script]), BTreeMap::new())
        .await
        .unwrap();
    let frame = wait_for(&service, &id, |f| {
        let text = row_text(f, 0);
        text.contains('G') || text.contains('N')
    })
    .await;
    assert_eq!(
        row_text(&frame, 0),
        "GGG",
        "cursor position, text area size and foreground colour queries must all be answered"
    );
    service.close(&id).await.unwrap();
}

#[tokio::test]
async fn output_after_the_program_exits_is_still_shown() {
    let service = TermService::new();
    let id = service
        .open(command(&["printf", "still here"]), BTreeMap::new())
        .await
        .unwrap();
    let list_rx = service.watch_list();
    wait_until(
        || {
            list_rx
                .borrow()
                .iter()
                .any(|s| s.id == id && s.exited.is_some())
        },
        "the program to exit",
    )
    .await;
    let frame = service.frame(&id, None).unwrap();
    assert!(row_text(&frame, 0).contains("still here"));
}

#[tokio::test]
async fn exit_code_appears_in_the_overview_list() {
    let service = TermService::new();
    let id = service
        .open(command(&["sh", "-c", "exit 42"]), BTreeMap::new())
        .await
        .unwrap();
    let list_rx = service.watch_list();
    wait_until(
        || {
            list_rx
                .borrow()
                .iter()
                .any(|s| s.id == id && s.exited == Some(42))
        },
        "exit code 42 to appear in the overview list",
    )
    .await;
}

#[tokio::test]
async fn client_env_is_used_but_term_and_colorterm_always_win() {
    let service = TermService::new();
    let mut env = BTreeMap::new();
    env.insert("TERM".to_string(), "dumb".to_string());
    env.insert("COLORTERM".to_string(), "no".to_string());
    env.insert("GAKODE_TEST_VAR".to_string(), "present".to_string());
    let id = service
        .open(
            command(&[
                "sh",
                "-c",
                "printf '%s %s %s' \"$TERM\" \"$COLORTERM\" \"$GAKODE_TEST_VAR\"",
            ]),
            env,
        )
        .await
        .unwrap();
    let frame = wait_for(&service, &id, |f| row_text(f, 0).contains("present")).await;
    assert_eq!(row_text(&frame, 0), "xterm-256color truecolor present");
    service.close(&id).await.unwrap();
}

#[tokio::test]
async fn nonexistent_working_directory_is_a_clean_error() {
    let service = TermService::new();
    let open = TermOpen {
        project: None,
        cwd: std::env::temp_dir().join("gakode-term-does-not-exist-xyz"),
        kind: TermKind::Command {
            argv: vec!["true".to_string()],
        },
        title: None,
        cols: 10,
        rows: 2,
    };
    let err = service.open(open, BTreeMap::new()).await.unwrap_err();
    assert!(matches!(err, ServiceError::Invalid { .. }));
    assert!(service.watch_list().borrow().is_empty());
}

#[tokio::test]
async fn a_flooding_terminal_does_not_slow_down_another_one() {
    let service = TermService::new();
    let flood = service
        .open(command(&["yes"]), BTreeMap::new())
        .await
        .unwrap();
    let idle = service
        .open(command(&["cat"]), BTreeMap::new())
        .await
        .unwrap();

    // Let the flood genuinely produce a lot of output before measuring.
    tokio::time::sleep(Duration::from_millis(200)).await;

    let start = Instant::now();
    service
        .input(
            &idle,
            InputEvent::Paste {
                text: "ping".to_string(),
            },
        )
        .await
        .unwrap();
    let _ = service.frame(&idle, None).unwrap();
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(3),
        "an idle terminal must stay responsive while another floods output, took {elapsed:?}"
    );

    // The scrollback is bounded by the fixed scrolling_history configured in
    // Emulator::new, so a flood cannot grow memory without bound either.
    let flood_frame = service.frame(&flood, None).unwrap();
    assert!(flood_frame.scrollback <= 10_000);

    service.close(&flood).await.unwrap();
    service.close(&idle).await.unwrap();
}

fn frame_contains(
    service: &std::sync::Arc<TermService>,
    id: &gakode_core::TermId,
    needle: &str,
) -> bool {
    let frame = service.frame(id, None).unwrap();
    frame
        .changed
        .iter()
        .any(|r| row_runs_text(r).contains(needle))
}

#[tokio::test]
async fn stty_size_matches_the_terminal_after_open_and_after_resizes() {
    let service = TermService::new();
    // A bare interactive shell's own prompt and line editing (redrawn on
    // every SIGWINCH) is extra, shell-specific overhead the service has no
    // control over; a loop that only reads a line and reports the size
    // keeps the check exactly as strict without depending on that.
    let open = TermOpen {
        project: None,
        cwd: std::env::temp_dir(),
        kind: TermKind::Command {
            argv: vec![
                "sh".to_string(),
                "-c".to_string(),
                "while IFS= read -r _; do stty size; done".to_string(),
            ],
        },
        title: None,
        cols: 60,
        rows: 15,
    };
    let id = service.open(open, BTreeMap::new()).await.unwrap();

    service
        .input(
            &id,
            InputEvent::Paste {
                text: "\n".to_string(),
            },
        )
        .await
        .unwrap();
    wait_until(
        || frame_contains(&service, &id, "15 60"),
        "stty size to report the terminal's size at open",
    )
    .await;

    service.resize(&id, 20, 8).unwrap();
    service
        .input(
            &id,
            InputEvent::Paste {
                text: "\n".to_string(),
            },
        )
        .await
        .unwrap();
    wait_until(
        || frame_contains(&service, &id, "8 20"),
        "stty size to report the first resize",
    )
    .await;

    service.resize(&id, 100, 30).unwrap();
    service
        .input(
            &id,
            InputEvent::Paste {
                text: "\n".to_string(),
            },
        )
        .await
        .unwrap();
    wait_until(
        || frame_contains(&service, &id, "30 100"),
        "stty size to report the second resize",
    )
    .await;

    service.close(&id).await.unwrap();
}

#[tokio::test]
async fn a_program_sees_sigwinch_when_the_real_pty_is_resized() {
    let service = TermService::new();
    // A shell only processes a pending trap once it returns to its own
    // command loop, never while blocked inside one single long-running
    // foreground command (this is documented, deliberate shell behaviour,
    // not something to work around): looping many short sleeps gives it
    // that chance promptly and repeatedly instead of only once at the end.
    let id = service
        .open(
            command(&[
                "sh",
                "-c",
                "trap 'echo WINCH_SEEN' WINCH; \
                 for i in $(seq 1 100); do sleep 0.1; done; echo finished",
            ]),
            BTreeMap::new(),
        )
        .await
        .unwrap();
    // Give the trap time to install before resizing.
    tokio::time::sleep(Duration::from_millis(200)).await;

    service.resize(&id, 50, 20).unwrap();
    wait_until(
        || frame_contains(&service, &id, "WINCH_SEEN"),
        "the program to receive SIGWINCH after a real resize",
    )
    .await;

    service.close(&id).await.unwrap();
}

#[tokio::test]
async fn resize_to_zero_columns_or_rows_is_ignored() {
    let service = TermService::new();
    let id = service
        .open(command(&["cat"]), BTreeMap::new())
        .await
        .unwrap();
    let before = service.frame(&id, None).unwrap();

    service.resize(&id, 0, 24).unwrap();
    service.resize(&id, 80, 0).unwrap();
    service.resize(&id, 0, 0).unwrap();

    let after = service.frame(&id, None).unwrap();
    assert_eq!(
        (after.cols, after.rows),
        (before.cols, before.rows),
        "a zero-sized resize must be ignored, not applied"
    );
    service.close(&id).await.unwrap();
}

#[tokio::test]
async fn resize_after_the_program_exited_does_not_break_the_service() {
    let service = TermService::new();
    let id = service
        .open(command(&["printf", "hi"]), BTreeMap::new())
        .await
        .unwrap();
    let list_rx = service.watch_list();
    wait_until(
        || {
            list_rx
                .borrow()
                .iter()
                .any(|s| s.id == id && s.exited.is_some())
        },
        "the program to exit",
    )
    .await;

    // Resizing a terminal whose program already exited must not panic,
    // error, or disturb the rest of the service.
    service.resize(&id, 30, 10).unwrap();

    // The service as a whole must still work fine afterward.
    let other = service
        .open(command(&["cat"]), BTreeMap::new())
        .await
        .unwrap();
    service.frame(&other, None).unwrap();
    service.close(&other).await.unwrap();
}

/// Replays one frame onto a watcher's own reconstructed screen, the way a
/// real client would: a full frame replaces everything it knows, a partial
/// frame only the rows it names.
fn apply_frame(screen: &mut HashMap<u32, gakode_contracts::Row>, frame: &TermFrame) {
    if frame.full {
        screen.clear();
    }
    for row in &frame.changed {
        screen.insert(row.y, row.clone());
    }
}

#[tokio::test]
async fn two_watchers_at_different_speeds_rebuild_the_exact_screen() {
    let service = TermService::new();
    let script = "printf line1; sleep 0.1; printf '\\r\\nline2'; sleep 0.1; \
                  printf '\\r\\nline3'; sleep 0.1; printf '\\r\\nline4'; sleep 0.3";
    // Rows are sized to exactly the four printed lines: every row ends up
    // touched, so a plain blank-row start never masquerades as "the same
    // everywhere" and this genuinely exercises the incremental diff.
    let open = TermOpen {
        project: None,
        cwd: std::env::temp_dir(),
        kind: TermKind::Command {
            argv: vec!["sh".to_string(), "-c".to_string(), script.to_string()],
        },
        title: None,
        cols: 20,
        rows: 4,
    };
    let id = service.open(open, BTreeMap::new()).await.unwrap();

    // The slow watcher only ever calls `frame()` once, at the very end,
    // starting from the revision it saw right after open.
    let slow_since = service.frame(&id, None).unwrap().rev;

    // The fast watcher polls after every line appears, each time starting
    // from the revision its own previous poll returned.
    let mut fast_screen: HashMap<u32, gakode_contracts::Row> = HashMap::new();
    let mut fast_since: Option<u64> = None;
    for line in ["line1", "line2", "line3", "line4"] {
        wait_until(|| frame_contains(&service, &id, line), "line to appear").await;
        let frame = service.frame(&id, fast_since).unwrap();
        apply_frame(&mut fast_screen, &frame);
        fast_since = Some(frame.rev);
    }

    let slow_frame = service.frame(&id, Some(slow_since)).unwrap();
    let mut slow_screen: HashMap<u32, gakode_contracts::Row> = HashMap::new();
    apply_frame(&mut slow_screen, &slow_frame);

    let truth = service.frame(&id, None).unwrap();
    for row in &truth.changed {
        assert_eq!(
            fast_screen.get(&row.y),
            Some(row),
            "fast watcher's row {} does not match",
            row.y
        );
        assert_eq!(
            slow_screen.get(&row.y),
            Some(row),
            "slow watcher's row {} does not match",
            row.y
        );
    }
    service.close(&id).await.unwrap();
}

#[tokio::test]
async fn a_double_alternate_screen_switch_gives_a_full_frame() {
    let service = TermService::new();
    let script = "sleep 0.1; printf '\\033[?1049h'; sleep 0.1; printf '\\033[?1049l'; sleep 0.3";
    let id = service
        .open(command(&["sh", "-c", script]), BTreeMap::new())
        .await
        .unwrap();
    let since = service.frame(&id, None).unwrap().rev;

    tokio::time::sleep(Duration::from_millis(600)).await;
    let frame = service.frame(&id, Some(since)).unwrap();
    assert!(
        frame.full,
        "switching to the alternate screen and back must still force a full frame"
    );
    service.close(&id).await.unwrap();
}

#[tokio::test]
async fn title_only_change_bumps_revision_without_changing_rows() {
    let service = TermService::new();
    let script = "sleep 0.2; printf '\\033]0;New Title\\007'; sleep 0.3";
    let id = service
        .open(command(&["sh", "-c", script]), BTreeMap::new())
        .await
        .unwrap();
    let since = service.frame(&id, None).unwrap().rev;

    wait_until(
        || service.frame(&id, None).unwrap().title == "New Title",
        "the title to update",
    )
    .await;

    let frame = service.frame(&id, Some(since)).unwrap();
    assert!(
        frame.rev > since,
        "a title change must still bump the revision"
    );
    assert!(
        frame.changed.is_empty(),
        "a title-only change must not report any changed rows"
    );
    service.close(&id).await.unwrap();
}

#[tokio::test]
async fn an_unwatched_flooding_terminal_builds_no_snapshots() {
    let service = TermService::new();
    let flood = service
        .open(command(&["yes"]), BTreeMap::new())
        .await
        .unwrap();

    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        service.snapshot_builds(&flood).unwrap(),
        0,
        "nobody watched this terminal, so no screen snapshot should have been built"
    );

    let _ = service.frame(&flood, None).unwrap();
    assert!(
        service.snapshot_builds(&flood).unwrap() >= 1,
        "the first watcher must see a freshly built snapshot"
    );

    service.close(&flood).await.unwrap();
}
