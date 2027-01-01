use gakode_contracts::{AgentMode, Catalog, ClientRequest, ExecOutput};
use gakode_core::ProjectId;
use gakode_tui::{CompletionItem, is_valid_name};
use gakode_vim::{Pos, graphemes};

use crate::slash::{self, Arg};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Command,
    Agent,
    Profile,
    Path,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Target {
    pub kind: Kind,
    pub word: String,
    pub replace: usize,
}

fn is_boundary(g: &str) -> bool {
    g.chars().next().is_some_and(char::is_whitespace) || matches!(g, "(" | "[" | "\"" | "'" | "`")
}

fn is_name_char(g: &str) -> bool {
    let mut chars = g.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-',
        _ => false,
    }
}

/// Extent of the `[a-z0-9-]+` run right after a leading `/`, regardless of whether it is
/// already followed by whitespace, or even non-empty: the command may still be mid-typed.
fn command_name_end(gs: &[&str]) -> usize {
    let mut end = 1;
    while end < gs.len() && is_name_char(gs[end]) {
        end += 1;
    }
    end
}

fn command_target(line: &str, cursor_col: usize) -> Option<Target> {
    let gs: Vec<&str> = graphemes(line).collect();
    if gs.first() != Some(&"/") {
        return None;
    }
    let end = command_name_end(&gs);
    let cursor_col = cursor_col.min(gs.len());
    if cursor_col < 1 || cursor_col > end {
        return None;
    }
    Some(Target {
        kind: Kind::Command,
        word: gs[1..cursor_col].concat(),
        replace: cursor_col,
    })
}

/// Drops a leading `@` and then a leading `./`, which would hide the match in the listed names.
/// Callers still count both in `replace`, so that accepting a name removes them from the prompt.
fn path_word(gs: &[&str]) -> String {
    let gs = gs.strip_prefix(&["@"]).unwrap_or(gs);
    gs.strip_prefix(&[".", "/"]).unwrap_or(gs).concat()
}

/// The argument of an unshadowed built-in whose `Arg` takes an agent, profile or path name;
/// other arguments (`None`, `Text`) are not offered here and fall through to the general
/// path rule.
fn builtin_arg_target(line: &str, cursor_col: usize, catalog: &Catalog) -> Option<Target> {
    let gs: Vec<&str> = graphemes(line).collect();
    if gs.first() != Some(&"/") {
        return None;
    }
    let end = command_name_end(&gs);
    if end >= gs.len() || !gs[end].chars().next().is_some_and(char::is_whitespace) {
        return None;
    }
    let cursor_col = cursor_col.min(gs.len());
    if cursor_col <= end {
        return None;
    }
    let name = gs[1..end].concat();
    if catalog.commands.iter().any(|c| c.name == name) {
        return None;
    }
    let kind = match slash::builtin(&name)?.arg {
        Arg::Agent => Kind::Agent,
        Arg::Profile => Kind::Profile,
        Arg::Path => Kind::Path,
        Arg::None | Arg::Text => return None,
    };
    let mut start = end + 1;
    while start < cursor_col && gs[start].chars().next().is_some_and(char::is_whitespace) {
        start += 1;
    }
    let word = &gs[start..cursor_col];
    Some(Target {
        kind,
        word: if kind == Kind::Path {
            path_word(word)
        } else {
            word.concat()
        },
        replace: word.len(),
    })
}

fn word_start(gs: &[&str], cursor_col: usize) -> usize {
    for i in (0..cursor_col).rev() {
        if is_boundary(gs[i]) {
            return i + 1;
        }
    }
    0
}

/// The word before the cursor on its own line, as a path.
fn generic_path_target(lines: &[String], cursor: Pos) -> Option<Target> {
    let line = lines.get(cursor.line).map(String::as_str).unwrap_or("");
    let gs: Vec<&str> = graphemes(line).collect();
    let cursor_col = cursor.col.min(gs.len());
    let start = word_start(&gs, cursor_col);
    if start == cursor_col {
        return None;
    }
    Some(Target {
        kind: Kind::Path,
        word: path_word(&gs[start..cursor_col]),
        replace: cursor_col - start,
    })
}

pub(crate) fn target(lines: &[String], cursor: Pos, catalog: &Catalog) -> Option<Target> {
    if cursor.line == 0 {
        let line0 = lines.first().map(String::as_str).unwrap_or("");
        if let Some(t) = command_target(line0, cursor.col) {
            return Some(t);
        }
        if let Some(t) = builtin_arg_target(line0, cursor.col, catalog) {
            return Some(t);
        }
    }
    generic_path_target(lines, cursor)
}

pub(crate) fn items(target: &Target, catalog: &Catalog, files: &[String]) -> Vec<CompletionItem> {
    let needle = target.word.to_lowercase();
    match target.kind {
        Kind::Command => catalog
            .commands
            .iter()
            .filter(|c| c.name.to_lowercase().starts_with(&needle))
            .map(|c| CompletionItem {
                label: format!("/{}", c.name),
                detail: c.description.clone(),
                insert: format!("/{} ", c.name),
            })
            .chain(
                slash::BUILTINS
                    .iter()
                    .filter(|b| !catalog.commands.iter().any(|c| c.name == b.name))
                    .filter(|b| b.name.to_lowercase().starts_with(&needle))
                    .map(|b| CompletionItem {
                        label: format!("/{}", b.name),
                        detail: b.description.to_string(),
                        insert: format!("/{} ", b.name),
                    }),
            )
            .collect(),
        Kind::Agent => catalog
            .agents
            .iter()
            .filter(|a| a.mode == AgentMode::Primary)
            .filter(|a| a.name.to_lowercase().starts_with(&needle))
            .map(|a| CompletionItem {
                label: a.name.clone(),
                detail: a.description.clone(),
                insert: a.name.clone(),
            })
            .collect(),
        Kind::Profile => catalog
            .profiles
            .iter()
            .filter(|p| p.to_lowercase().starts_with(&needle))
            .map(|p| CompletionItem {
                label: p.clone(),
                detail: String::new(),
                insert: p.clone(),
            })
            .collect(),
        Kind::Path => files
            .iter()
            .filter(|f| f.to_lowercase().contains(&needle))
            .map(|f| CompletionItem {
                label: f.clone(),
                detail: String::new(),
                insert: f.clone(),
            })
            .collect(),
    }
}

/// The typed word reaches the shell only as `$1` of the inner script, never interpolated into
/// it, so characters such as `-e`, `$(x)`, `'; x` or `*` are searched as plain text.
pub(crate) fn files_request(project: ProjectId, word: &str) -> ClientRequest {
    ClientRequest::ProjectExec {
        project,
        argv: vec![
            "bash".to_string(),
            "-c".to_string(),
            "rg --no-config --files | rg --no-config -i -F -e \"$1\" - | head -n 200".to_string(),
            "bash".to_string(),
            word.to_string(),
        ],
        stdin: None,
    }
}

fn is_cut_marker(line: &str) -> bool {
    line.starts_with("...") && line.contains("bytes of") && line.contains("omitted")
}

/// `output.truncated` means `gakode-exec` cut the byte stream in the middle of the last kept
/// line, so that line is dropped along with the cut marker and everything after it.
pub(crate) fn parse_files(output: &ExecOutput) -> (Vec<String>, bool) {
    let mut lines: Vec<&str> = output.stdout.lines().collect();
    if output.truncated {
        if let Some(cut) = lines.iter().position(|l| is_cut_marker(l)) {
            lines.truncate(cut);
        }
        lines.pop();
    }
    let complete = !output.truncated && lines.len() < 200;
    let names = lines
        .into_iter()
        .filter(|l| is_valid_name(l))
        .map(str::to_string)
        .collect();
    (names, complete)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gakode_contracts::{AgentInfo, CommandInfo};

    fn lines(s: &[&str]) -> Vec<String> {
        s.iter().map(|l| l.to_string()).collect()
    }

    fn pos(line: usize, col: usize) -> Pos {
        Pos { line, col }
    }

    #[test]
    fn slash_at_line_zero_is_a_command_target() {
        let t = target(&lines(&["/ag"]), pos(0, 3), &Catalog::default()).expect("target");
        assert_eq!(t.kind, Kind::Command);
        assert_eq!(t.word, "ag");
        assert_eq!(t.replace, 3);
    }

    #[test]
    fn right_after_the_slash_is_still_a_command_target_with_an_empty_word() {
        let t = target(&lines(&["/"]), pos(0, 1), &Catalog::default()).expect("target");
        assert_eq!(t.kind, Kind::Command);
        assert_eq!(t.word, "");
        assert_eq!(t.replace, 1);
    }

    #[test]
    fn an_unshadowed_builtin_agent_argument_may_be_empty() {
        let t = target(&lines(&["/agent "]), pos(0, 7), &Catalog::default()).expect("target");
        assert_eq!(t.kind, Kind::Agent);
        assert_eq!(t.word, "");
        assert_eq!(t.replace, 0);
    }

    #[test]
    fn an_unshadowed_builtin_profile_argument_is_the_rest_of_the_line() {
        let t =
            target(&lines(&["/profile priv"]), pos(0, 13), &Catalog::default()).expect("target");
        assert_eq!(t.kind, Kind::Profile);
        assert_eq!(t.word, "priv");
        assert_eq!(t.replace, 4);
    }

    #[test]
    fn a_catalog_command_shadowing_a_builtin_sends_its_argument_through_the_general_path_rule() {
        let catalog = Catalog {
            commands: vec![CommandInfo {
                name: "add-file".to_string(),
                description: String::new(),
            }],
            ..Catalog::default()
        };
        // The general rule takes the last word; the built-in rule would take `my @src/fo`.
        let t = target(&lines(&["/add-file my @src/fo"]), pos(0, 20), &catalog).expect("target");
        assert_eq!(t.kind, Kind::Path);
        assert_eq!(t.word, "src/fo");
        assert_eq!(t.replace, 7);
    }

    #[test]
    fn an_unshadowed_builtin_path_argument_drops_a_leading_at_sign_and_dot_slash() {
        for (line, word, replace) in [
            ("/add-file @src/fo", "src/fo", 7),
            ("/add-file ./src/fo", "src/fo", 8),
            ("/add-file @./src/fo", "src/fo", 9),
            ("/add-file @my dir/fo", "my dir/fo", 10),
            ("/attach-image ./x", "x", 3),
            ("/attach-image @", "", 1),
        ] {
            let t = target(&lines(&[line]), pos(0, line.len()), &Catalog::default());
            let expected = Target {
                kind: Kind::Path,
                word: word.to_string(),
                replace,
            };
            assert_eq!(t, Some(expected), "{line}");
        }
    }

    #[test]
    fn an_agent_or_profile_argument_keeps_a_leading_at_sign_and_dot_slash() {
        for (line, kind, word) in [
            ("/agent @lead", Kind::Agent, "@lead"),
            ("/profile ./private", Kind::Profile, "./private"),
        ] {
            let t = target(&lines(&[line]), pos(0, line.len()), &Catalog::default());
            let expected = Target {
                kind,
                word: word.to_string(),
                replace: word.len(),
            };
            assert_eq!(t, Some(expected), "{line}");
        }
    }

    #[test]
    fn a_lone_at_sign_lists_files() {
        let t = target(&lines(&["@"]), pos(0, 1), &Catalog::default()).expect("target");
        assert_eq!(t.kind, Kind::Path);
        assert_eq!(t.word, "");
        assert_eq!(t.replace, 1);
    }

    #[test]
    fn a_leading_dot_slash_is_dropped_but_counted_in_replace() {
        let t = target(&lines(&["./foo"]), pos(0, 5), &Catalog::default()).expect("target");
        assert_eq!(t.kind, Kind::Path);
        assert_eq!(t.word, "foo");
        assert_eq!(t.replace, 5);
    }

    #[test]
    fn at_src_ma_and_src_ma_resolve_to_the_same_word() {
        let with_at = target(&lines(&["@src/ma"]), pos(0, 7), &Catalog::default()).expect("t");
        let without_at = target(&lines(&["src/ma"]), pos(0, 6), &Catalog::default()).expect("t");
        assert_eq!(with_at.word, "src/ma");
        assert_eq!(without_at.word, "src/ma");
    }

    #[test]
    fn multi_line_text_completes_a_path_on_the_cursor_line_not_line_zero() {
        let t = target(
            &lines(&["/agent x", "more text @src/ma"]),
            pos(1, 17),
            &Catalog::default(),
        )
        .expect("target");
        assert_eq!(t.kind, Kind::Path);
        assert_eq!(t.word, "src/ma");
        assert_eq!(t.replace, 7);
    }

    #[test]
    fn graphemes_are_counted_not_bytes() {
        let t = target(
            &lines(&["caf\u{e9} \u{1f600}x"]),
            pos(0, 7),
            &Catalog::default(),
        )
        .expect("t");
        assert_eq!(t.word, "\u{1f600}x");
        assert_eq!(t.replace, 2);
    }

    #[test]
    fn an_empty_word_gives_none() {
        assert!(target(&lines(&["hello "]), pos(0, 6), &Catalog::default()).is_none());
    }

    #[test]
    fn command_items_are_the_catalog_plus_unshadowed_builtins_in_that_order() {
        let catalog = Catalog {
            commands: vec![CommandInfo {
                name: "fix".to_string(),
                description: "Fix code".to_string(),
            }],
            ..Catalog::default()
        };
        let t = Target {
            kind: Kind::Command,
            word: "f".to_string(),
            replace: 2,
        };
        let got = items(&t, &catalog, &[]);
        assert_eq!(
            got,
            vec![
                CompletionItem {
                    label: "/fix".to_string(),
                    detail: "Fix code".to_string(),
                    insert: "/fix ".to_string(),
                },
                CompletionItem {
                    label: "/find".to_string(),
                    detail: "Find a chat".to_string(),
                    insert: "/find ".to_string(),
                },
            ]
        );
    }

    #[test]
    fn a_catalog_command_shadows_the_builtin_of_the_same_name_in_items() {
        let catalog = Catalog {
            commands: vec![CommandInfo {
                name: "stop".to_string(),
                description: "User stop".to_string(),
            }],
            ..Catalog::default()
        };
        let t = Target {
            kind: Kind::Command,
            word: "stop".to_string(),
            replace: 5,
        };
        let got = items(&t, &catalog, &[]);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].detail, "User stop");
    }

    #[test]
    fn only_primary_agents_are_offered() {
        let catalog = Catalog {
            agents: vec![
                AgentInfo {
                    name: "lead".to_string(),
                    mode: AgentMode::Primary,
                    description: "Lead agent".to_string(),
                },
                AgentInfo {
                    name: "leader-sub".to_string(),
                    mode: AgentMode::Subagent,
                    description: "Sub agent".to_string(),
                },
            ],
            ..Catalog::default()
        };
        let t = Target {
            kind: Kind::Agent,
            word: "lead".to_string(),
            replace: 4,
        };
        let got = items(&t, &catalog, &[]);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].label, "lead");
        assert_eq!(got[0].insert, "lead");
    }

    #[test]
    fn profile_items_match_by_prefix_ignoring_case() {
        let catalog = Catalog {
            profiles: vec!["Private".to_string(), "github".to_string()],
            ..Catalog::default()
        };
        let t = Target {
            kind: Kind::Profile,
            word: "priv".to_string(),
            replace: 4,
        };
        let got = items(&t, &catalog, &[]);
        assert_eq!(
            got,
            vec![CompletionItem {
                label: "Private".to_string(),
                detail: String::new(),
                insert: "Private".to_string(),
            }]
        );
    }

    #[test]
    fn path_items_match_by_substring_ignoring_case() {
        let t = Target {
            kind: Kind::Path,
            word: "MA".to_string(),
            replace: 2,
        };
        let files = vec!["src/main.rs".to_string(), "src/lib.rs".to_string()];
        let got = items(&t, &Catalog::default(), &files);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].label, "src/main.rs");
        assert_eq!(got[0].insert, "src/main.rs");
    }

    #[test]
    fn files_request_passes_the_word_only_as_argv_4_never_interpolated() {
        const SCRIPT: &str =
            "rg --no-config --files | rg --no-config -i -F -e \"$1\" - | head -n 200";
        for word in ["-e", "$(x)", "'; x", "*"] {
            let ClientRequest::ProjectExec {
                argv,
                stdin,
                project: _,
            } = files_request(ProjectId::from("p"), word)
            else {
                panic!("expected ProjectExec");
            };
            assert_eq!(stdin, None);
            assert_eq!(argv.len(), 5);
            assert_eq!(argv[0], "bash");
            assert_eq!(argv[1], "-c");
            // The script is the same fixed string regardless of `word`: only argv[4] varies.
            assert_eq!(argv[2], SCRIPT);
            assert_eq!(argv[3], "bash");
            assert_eq!(argv[4], word);
        }
    }

    fn exec_output(stdout: &str, truncated: bool) -> ExecOutput {
        ExecOutput {
            exit_code: Some(0),
            stdout: stdout.to_string(),
            stderr: String::new(),
            truncated,
        }
    }

    fn file_lines(n: usize) -> String {
        (0..n)
            .map(|i| format!("src/file{i}.rs"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn fewer_than_200_lines_is_complete() {
        let (names, complete) = parse_files(&exec_output(&file_lines(199), false));
        assert_eq!(names.len(), 199);
        assert!(complete);
    }

    #[test]
    fn exactly_200_lines_is_not_complete() {
        let (names, complete) = parse_files(&exec_output(&file_lines(200), false));
        assert_eq!(names.len(), 200);
        assert!(!complete);
    }

    #[test]
    fn a_truncated_output_drops_the_cut_line_and_everything_after_the_marker() {
        let stdout = "src/a.rs\nsrc/b.r\n...12 bytes of stdout omitted...\nc.rs\nsrc/d.rs";
        let (names, complete) = parse_files(&exec_output(stdout, true));
        assert_eq!(names, vec!["src/a.rs".to_string()]);
        assert!(!complete);
    }

    #[test]
    fn names_with_control_characters_or_the_replacement_character_are_dropped() {
        let stdout = "src/a.rs\nsrc/\u{7}b.rs\nsrc/\u{fffd}c.rs\nsrc/d.rs";
        let (names, _) = parse_files(&exec_output(stdout, false));
        assert_eq!(names, vec!["src/a.rs".to_string(), "src/d.rs".to_string()]);
    }

    #[test]
    fn names_with_bidi_or_invisible_characters_are_dropped() {
        let disguised = ['\u{61c}', '\u{feff}']
            .into_iter()
            .chain('\u{200b}'..='\u{200f}')
            .chain('\u{202a}'..='\u{202e}')
            .chain('\u{2060}'..='\u{2064}')
            .chain('\u{2066}'..='\u{2069}');
        for c in disguised {
            let stdout = format!("src/a.rs\nsrc/{c}b.rs\nsrc/d.rs");
            let (names, _) = parse_files(&exec_output(&stdout, false));
            assert_eq!(names, ["src/a.rs", "src/d.rs"], "U+{:04X}", c as u32);
        }
    }

    #[test]
    fn ordinary_non_ascii_names_are_kept() {
        let stdout = "src/caf\u{e9}.rs\nsrc/cafe\u{301}.rs\n\u{65e5}\u{672c}/\u{8a9e}.md";
        let (names, _) = parse_files(&exec_output(stdout, false));
        assert_eq!(names, stdout.lines().collect::<Vec<_>>());
    }
}
