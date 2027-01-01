use gakode_core::{Key, KeyCode, Mods};
use gakode_vim::{Access, Pos, TextBuffer, VimEvent};

fn plain(code: KeyCode) -> Key {
    Key {
        code,
        mods: Mods {
            ctrl: false,
            alt: false,
            shift: false,
            logo: false,
        },
    }
}

fn ctrl(c: char) -> Key {
    Key {
        code: KeyCode::Char(c),
        mods: Mods {
            ctrl: true,
            alt: false,
            shift: false,
            logo: false,
        },
    }
}

/// A tiny notation for key sequences used only by these tests: plain characters
/// map to themselves, and `<Name>` tokens map to special keys or ctrl combos
/// (`<C-x>`), independent of gakode-core's own `FromStr` for `Key`.
fn seq(s: &str) -> Vec<Key> {
    let mut out = Vec::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        // `<` doubles as both the outdent key and a token opener; only treat it
        // as an opener when followed by a letter (a real `<Name>` token).
        if c != '<' || !chars.peek().is_some_and(|c| c.is_ascii_alphabetic()) {
            out.push(plain(KeyCode::Char(c)));
            continue;
        }
        let mut tok = String::new();
        for c2 in chars.by_ref() {
            if c2 == '>' {
                break;
            }
            tok.push(c2);
        }
        out.push(match tok.as_str() {
            "Esc" => plain(KeyCode::Esc),
            "CR" => plain(KeyCode::Enter),
            "BS" => plain(KeyCode::Backspace),
            "Tab" => plain(KeyCode::Tab),
            "Del" => plain(KeyCode::Delete),
            "Left" => plain(KeyCode::Left),
            "Right" => plain(KeyCode::Right),
            "Up" => plain(KeyCode::Up),
            "Down" => plain(KeyCode::Down),
            t if t.starts_with("C-") => ctrl(t.chars().nth(2).expect("ctrl token")),
            other => panic!("unknown key token <{other}>"),
        });
    }
    out
}

fn run_on(buf: &mut TextBuffer, keys: &str, page: u16) -> VimEvent {
    let mut last = VimEvent::None;
    for k in seq(keys) {
        last = buf.handle(k, page);
    }
    last
}

fn run(start: &str, keys: &str) -> (TextBuffer, VimEvent) {
    let mut buf = TextBuffer::new(Access::Editable);
    buf.set_text(start);
    let event = run_on(&mut buf, keys, 10);
    (buf, event)
}

struct Case {
    start: &'static str,
    keys: &'static str,
    text: &'static str,
    cursor: Pos,
}

fn check(cases: &[Case]) {
    for c in cases {
        let (buf, _) = run(c.start, c.keys);
        assert_eq!(
            buf.text(),
            c.text,
            "text after {:?} on {:?}",
            c.keys,
            c.start
        );
        assert_eq!(
            buf.cursor(),
            c.cursor,
            "cursor after {:?} on {:?}",
            c.keys,
            c.start
        );
    }
}

#[test]
fn simple_motions() {
    check(&[
        Case {
            start: "hello world",
            keys: "w",
            text: "hello world",
            cursor: Pos { line: 0, col: 6 },
        },
        Case {
            start: "hello world",
            keys: "e",
            text: "hello world",
            cursor: Pos { line: 0, col: 4 },
        },
        Case {
            start: "hello world",
            keys: "wb",
            text: "hello world",
            cursor: Pos { line: 0, col: 0 },
        },
        Case {
            start: "hello world",
            keys: "$",
            text: "hello world",
            cursor: Pos { line: 0, col: 10 },
        },
        Case {
            start: "  hello",
            keys: "^",
            text: "  hello",
            cursor: Pos { line: 0, col: 2 },
        },
        Case {
            start: "line1\nline2\nline3",
            keys: "jj",
            text: "line1\nline2\nline3",
            cursor: Pos { line: 2, col: 0 },
        },
        Case {
            start: "line1\nline2\nline3",
            keys: "Gk",
            text: "line1\nline2\nline3",
            cursor: Pos { line: 1, col: 0 },
        },
        Case {
            start: "one\ntwo\nthree",
            keys: "gg",
            text: "one\ntwo\nthree",
            cursor: Pos { line: 0, col: 0 },
        },
        Case {
            start: "one\ntwo\nthree",
            keys: "2gg",
            text: "one\ntwo\nthree",
            cursor: Pos { line: 1, col: 0 },
        },
        Case {
            start: "foo(bar(baz))",
            keys: "f(%",
            text: "foo(bar(baz))",
            cursor: Pos { line: 0, col: 12 },
        },
        Case {
            start: "foo.bar",
            keys: "fb",
            text: "foo.bar",
            cursor: Pos { line: 0, col: 4 },
        },
        Case {
            start: "foo.bar",
            keys: "tb",
            text: "foo.bar",
            cursor: Pos { line: 0, col: 3 },
        },
        Case {
            start: "foo.bar.baz",
            keys: "fb;",
            text: "foo.bar.baz",
            cursor: Pos { line: 0, col: 8 },
        },
    ]);
}

#[test]
fn counts() {
    check(&[
        Case {
            start: "foo bar baz",
            keys: "2w",
            text: "foo bar baz",
            cursor: Pos { line: 0, col: 8 },
        },
        Case {
            start: "aaaa",
            keys: "3x",
            text: "a",
            cursor: Pos { line: 0, col: 0 },
        },
        Case {
            start: "one\ntwo\nthree\nfour",
            keys: "3j",
            text: "one\ntwo\nthree\nfour",
            cursor: Pos { line: 3, col: 0 },
        },
        Case {
            start: "a\nb\nc\nd\ne",
            keys: "2dd",
            text: "c\nd\ne",
            cursor: Pos { line: 0, col: 0 },
        },
        Case {
            start: "one\ntwo\nthree\nfour\nfive",
            keys: "3G",
            text: "one\ntwo\nthree\nfour\nfive",
            cursor: Pos { line: 2, col: 0 },
        },
    ]);
}

#[test]
fn operators_and_motions() {
    check(&[
        Case {
            start: "hello world",
            keys: "dw",
            text: "world",
            cursor: Pos { line: 0, col: 0 },
        },
        Case {
            start: "hello world",
            keys: "de",
            text: " world",
            cursor: Pos { line: 0, col: 0 },
        },
        Case {
            start: "hello world",
            keys: "yw$p",
            text: "hello worldhello ",
            cursor: Pos { line: 0, col: 16 },
        },
        Case {
            start: "one two three",
            keys: "d$",
            text: "",
            cursor: Pos { line: 0, col: 0 },
        },
        Case {
            start: "  indented",
            keys: "^D",
            text: "  ",
            cursor: Pos { line: 0, col: 1 },
        },
    ]);
}

#[test]
fn text_objects() {
    check(&[
        Case {
            start: "(bar)",
            keys: "di(",
            text: "()",
            cursor: Pos { line: 0, col: 1 },
        },
        Case {
            start: "(bar)",
            keys: "da(",
            text: "",
            cursor: Pos { line: 0, col: 0 },
        },
        Case {
            start: "{bar}",
            keys: "di{",
            text: "{}",
            cursor: Pos { line: 0, col: 1 },
        },
        Case {
            start: "\"ab\"",
            keys: "di\"",
            text: "\"\"",
            cursor: Pos { line: 0, col: 1 },
        },
        Case {
            start: "foo bar baz",
            keys: "wdiw",
            text: "foo  baz",
            cursor: Pos { line: 0, col: 4 },
        },
        Case {
            start: "foo bar baz",
            keys: "wdaw",
            text: "foo baz",
            cursor: Pos { line: 0, col: 4 },
        },
        Case {
            start: "a\nb\n\nc\nd",
            keys: "dip",
            text: "\nc\nd",
            cursor: Pos { line: 0, col: 0 },
        },
        Case {
            start: "outer(inner(x))",
            keys: "fx2di(",
            text: "outer()",
            cursor: Pos { line: 0, col: 6 },
        },
    ]);
}

#[test]
fn visual_mode() {
    check(&[
        Case {
            start: "hello world",
            keys: "vlld",
            text: "lo world",
            cursor: Pos { line: 0, col: 0 },
        },
        Case {
            start: "line1\nline2\nline3",
            keys: "Vjd",
            text: "line3",
            cursor: Pos { line: 0, col: 0 },
        },
        Case {
            start: "hello world",
            keys: "vey",
            text: "hello world",
            cursor: Pos { line: 0, col: 0 },
        },
        Case {
            start: "abc",
            keys: "V>",
            text: "    abc",
            cursor: Pos { line: 0, col: 0 },
        },
    ]);
}

#[test]
fn edit_commands() {
    check(&[
        Case {
            start: "abc",
            keys: "x",
            text: "bc",
            cursor: Pos { line: 0, col: 0 },
        },
        Case {
            start: "abc",
            keys: "lX",
            text: "bc",
            cursor: Pos { line: 0, col: 0 },
        },
        Case {
            start: "foo bar",
            keys: "cwbaz<Esc>",
            text: "baz bar",
            cursor: Pos { line: 0, col: 2 },
        },
        Case {
            start: "abc",
            keys: "rz",
            text: "zbc",
            cursor: Pos { line: 0, col: 0 },
        },
        Case {
            start: "line1\nline2",
            keys: "J",
            text: "line1 line2",
            cursor: Pos { line: 0, col: 5 },
        },
        Case {
            start: "abc",
            keys: "~~~",
            text: "ABC",
            cursor: Pos { line: 0, col: 2 },
        },
        Case {
            start: "foo",
            keys: "yyp",
            text: "foo\nfoo",
            cursor: Pos { line: 1, col: 0 },
        },
        Case {
            start: "foo",
            keys: "yyP",
            text: "foo\nfoo",
            cursor: Pos { line: 0, col: 0 },
        },
        Case {
            start: "abc",
            keys: ">>",
            text: "    abc",
            cursor: Pos { line: 0, col: 0 },
        },
        Case {
            start: "    abc",
            keys: "<<",
            text: "abc",
            cursor: Pos { line: 0, col: 0 },
        },
    ]);
}

#[test]
fn dot_repeats_ciw_at_the_new_position() {
    let (buf, _) = run("foo bar", "ciwbaz<Esc>w.");
    assert_eq!(buf.text(), "baz baz");
    assert_eq!(buf.cursor(), Pos { line: 0, col: 6 });
}

#[test]
fn dot_repeats_a_simple_delete() {
    let (buf, _) = run("aaa\nbbb\nccc", "xj.");
    assert_eq!(buf.text(), "aa\nbb\nccc");
}

#[test]
fn undo_and_redo() {
    let mut buf = TextBuffer::new(Access::Editable);
    buf.set_text("abc");
    run_on(&mut buf, "x", 10);
    assert_eq!(buf.text(), "bc");
    let undo_event = run_on(&mut buf, "u", 10);
    assert_eq!(undo_event, VimEvent::Changed);
    assert_eq!(buf.text(), "abc");
    assert_eq!(buf.cursor(), Pos { line: 0, col: 0 });
    let redo_event = run_on(&mut buf, "<C-r>", 10);
    assert_eq!(redo_event, VimEvent::Changed);
    assert_eq!(buf.text(), "bc");
}

#[test]
fn undo_with_no_history_is_a_no_op() {
    let mut buf = TextBuffer::new(Access::Editable);
    buf.set_text("abc");
    let event = run_on(&mut buf, "u", 10);
    assert_eq!(event, VimEvent::None);
    assert_eq!(buf.text(), "abc");
}

#[test]
fn multiple_undo_levels() {
    let mut buf = TextBuffer::new(Access::Editable);
    buf.set_text("abcdef");
    run_on(&mut buf, "xxx", 10);
    assert_eq!(buf.text(), "def");
    run_on(&mut buf, "uuu", 10);
    assert_eq!(buf.text(), "abcdef");
}

#[test]
fn wide_characters_count_as_one_column() {
    let (buf, _) = run("日本語", "l");
    assert_eq!(buf.cursor(), Pos { line: 0, col: 1 });
    assert_eq!(buf.text(), "日本語");

    let (buf, _) = run("日本語", "x");
    assert_eq!(buf.text(), "本語");
    assert_eq!(buf.cursor(), Pos { line: 0, col: 0 });
}

#[test]
fn combining_characters_form_a_single_grapheme() {
    // "e\u{0301}" is two Unicode scalars (base + combining acute) but one
    // grapheme cluster, so it must behave as a single column.
    let combined = "e\u{0301}bc";
    let (buf, _) = run(combined, "l");
    assert_eq!(buf.cursor(), Pos { line: 0, col: 1 });

    let single = "e\u{0301}";
    let (buf, _) = run(single, "x");
    assert_eq!(buf.text(), "");
}

#[test]
fn empty_buffer_is_safe() {
    let mut buf = TextBuffer::new(Access::Editable);
    assert_eq!(buf.text(), "");
    assert_eq!(buf.cursor(), Pos { line: 0, col: 0 });

    for keys in [
        "w", "b", "e", "$", "^", "x", "X", "dd", "dw", "~", "p", "P", "J", "G", "gg",
    ] {
        let mut b = TextBuffer::new(Access::Editable);
        run_on(&mut b, keys, 10);
        assert_eq!(
            b.text(),
            "",
            "keys {keys:?} on an empty buffer should stay empty"
        );
    }

    let event = run_on(&mut buf, "x", 10);
    assert_eq!(event, VimEvent::None);
    let event = run_on(&mut buf, "o", 10);
    assert_eq!(event, VimEvent::Changed);
    assert_eq!(buf.text(), "\n");
}

#[test]
fn search_motions() {
    let (buf, event) = run("foo bar foo baz", "/foo<CR>");
    assert_eq!(buf.cursor(), Pos { line: 0, col: 8 });
    assert_eq!(event, gakode_vim::VimEvent::ModeChanged);

    let (buf, _) = run("foo bar foo baz", "/foo<CR>n");
    assert_eq!(buf.cursor(), Pos { line: 0, col: 0 });

    let (buf, _) = run("foo bar foo", "*");
    assert_eq!(buf.cursor(), Pos { line: 0, col: 8 });
}

#[test]
fn readonly_blocks_editing_keys_but_allows_motion_and_yank() {
    let mut buf = TextBuffer::new(Access::ReadOnly);
    buf.set_text("hello world");

    let event = run_on(&mut buf, "x", 10);
    assert!(matches!(event, VimEvent::Unhandled { .. }));
    assert_eq!(buf.text(), "hello world");

    let event = run_on(&mut buf, "w", 10);
    assert_eq!(event, VimEvent::Moved);
    assert_eq!(buf.cursor(), Pos { line: 0, col: 6 });

    let event = run_on(&mut buf, "0yw", 10);
    assert_eq!(
        event,
        VimEvent::Yank {
            text: "hello ".to_string()
        }
    );
}

#[test]
fn readonly_enter_does_not_submit() {
    let mut buf = TextBuffer::new(Access::ReadOnly);
    let event = run_on(&mut buf, "<CR>", 10);
    assert!(matches!(event, VimEvent::Unhandled { .. }));
}

#[test]
fn editable_enter_submits() {
    let mut buf = TextBuffer::new(Access::Editable);
    let event = run_on(&mut buf, "<CR>", 10);
    assert_eq!(event, VimEvent::Submit);
}

#[test]
fn insert_mode_typing_and_backspace() {
    let (buf, _) = run("", "ihello<BS><BS><Esc>");
    assert_eq!(buf.text(), "hel");
    assert_eq!(buf.cursor(), Pos { line: 0, col: 2 });
}

#[test]
fn set_text_resets_undo_history() {
    let mut buf = TextBuffer::new(Access::Editable);
    buf.set_text("abc");
    run_on(&mut buf, "x", 10);
    buf.set_text("xyz");
    let event = run_on(&mut buf, "u", 10);
    assert_eq!(event, VimEvent::None);
    assert_eq!(buf.text(), "xyz");
}

#[test]
fn append_lines_follows_cursor_when_at_end() {
    let mut buf = TextBuffer::new(Access::Editable);
    buf.set_text("first");
    buf.append_lines(&["second".to_string(), "third".to_string()]);
    assert_eq!(buf.cursor().line, 2);
    assert_eq!(buf.text(), "first\nsecond\nthird");
}

#[test]
fn replace_lines_replaces_a_range() {
    let mut buf = TextBuffer::new(Access::Editable);
    buf.set_text("a\nb\nc\nd");
    buf.replace_lines(1..3, &["x".to_string()]);
    assert_eq!(buf.text(), "a\nx\nd");
}

#[test]
fn insert_is_ignored_when_readonly() {
    let mut buf = TextBuffer::new(Access::ReadOnly);
    buf.set_text("abc");
    buf.insert("zzz");
    assert_eq!(buf.text(), "abc");
}

#[test]
fn search_matches_reports_grapheme_ranges() {
    let mut buf = TextBuffer::new(Access::Editable);
    buf.set_text("foo bar foo");
    run_on(&mut buf, "/foo<CR>", 10);
    let matches = buf.search_matches(0);
    assert_eq!(matches, vec![0..3, 8..11]);
}

// 1. `cw`/`cW` behave like `ce`/`cE` on a word, but like a plain change of
// the motion when the cursor starts on blank ground (vim's own exception to
// the exception).
#[test]
fn cw_and_big_cw_act_like_ce_on_a_word() {
    check(&[
        Case {
            start: "foo.bar",
            keys: "cwX<Esc>",
            text: "X.bar",
            cursor: Pos { line: 0, col: 0 },
        },
        Case {
            start: "foo.bar baz",
            keys: "cWX<Esc>",
            text: "X baz",
            cursor: Pos { line: 0, col: 0 },
        },
    ]);
}

#[test]
fn cw_on_blank_ground_behaves_like_dw_then_insert() {
    let (buf, _) = run("  foo", "cw");
    assert_eq!(buf.text(), "foo");
    assert_eq!(buf.cursor(), Pos { line: 0, col: 0 });
}

// 2. j, k, gj, gk and the C- scroll keys keep the column they were asked
// for across lines too short to hold it; `$` keeps "end of line" itself,
// not merely the column it currently resolves to.
#[test]
fn j_and_k_keep_the_wanted_column_across_short_lines() {
    let mut buf = TextBuffer::new(Access::Editable);
    buf.set_text("abcdefgh\nab\nabcdefghij");
    run_on(&mut buf, "6l", 10);
    assert_eq!(buf.cursor(), Pos { line: 0, col: 6 });
    run_on(&mut buf, "j", 10);
    assert_eq!(buf.cursor(), Pos { line: 1, col: 1 }, "short line clamps");
    run_on(&mut buf, "j", 10);
    assert_eq!(
        buf.cursor(),
        Pos { line: 2, col: 6 },
        "column 6 is remembered once the line is long enough again"
    );
    let event = run_on(&mut buf, "2k", 10);
    assert_eq!(event, VimEvent::Moved);
    assert_eq!(buf.cursor(), Pos { line: 0, col: 6 });
    // Edge: k at the first line and j at the last line are no-ops.
    let event = run_on(&mut buf, "k", 10);
    assert_eq!(event, VimEvent::None);
    assert_eq!(buf.cursor(), Pos { line: 0, col: 6 });
    run_on(&mut buf, "jj", 10);
    let event = run_on(&mut buf, "j", 10);
    assert_eq!(event, VimEvent::None);
    assert_eq!(buf.cursor(), Pos { line: 2, col: 6 });
}

#[test]
fn gj_and_gk_also_keep_the_wanted_column() {
    let mut buf = TextBuffer::new(Access::Editable);
    buf.set_text("abcdefgh\nab\nabcdefghij");
    run_on(&mut buf, "6l", 10);
    run_on(&mut buf, "gj", 10);
    assert_eq!(buf.cursor(), Pos { line: 1, col: 1 });
    run_on(&mut buf, "gj", 10);
    assert_eq!(buf.cursor(), Pos { line: 2, col: 6 });
    run_on(&mut buf, "gk", 10);
    assert_eq!(buf.cursor(), Pos { line: 1, col: 1 });
    run_on(&mut buf, "gk", 10);
    assert_eq!(buf.cursor(), Pos { line: 0, col: 6 });
}

#[test]
fn dollar_keeps_end_of_line_not_a_fixed_column() {
    let mut buf = TextBuffer::new(Access::Editable);
    buf.set_text("abcdefgh\nab\nabcdefghij");
    run_on(&mut buf, "$", 10);
    assert_eq!(buf.cursor(), Pos { line: 0, col: 7 });
    run_on(&mut buf, "j", 10);
    assert_eq!(
        buf.cursor(),
        Pos { line: 1, col: 1 },
        "end of the short line"
    );
    run_on(&mut buf, "j", 10);
    assert_eq!(
        buf.cursor(),
        Pos { line: 2, col: 9 },
        "end of the long line again, not the column $ first landed on"
    );
}

#[test]
fn scroll_keys_keep_the_wanted_column_too() {
    let mut buf = TextBuffer::new(Access::Editable);
    buf.set_text("abcdefgh\nab\nabcdefghij\nx\nabcdef");
    run_on(&mut buf, "6l", 4);
    assert_eq!(buf.cursor(), Pos { line: 0, col: 6 });
    run_on(&mut buf, "<C-f>", 4);
    assert_eq!(
        buf.cursor(),
        Pos { line: 4, col: 5 },
        "clamped to the short line"
    );
    run_on(&mut buf, "<C-b>", 4);
    assert_eq!(buf.cursor(), Pos { line: 0, col: 6 }, "column 6 remembered");
    run_on(&mut buf, "<C-d>", 4);
    assert_eq!(buf.cursor(), Pos { line: 2, col: 6 });
    run_on(&mut buf, "<C-u>", 4);
    assert_eq!(buf.cursor(), Pos { line: 0, col: 6 });
}

// 3. In ReadOnly, a visual text object only selects and can still be
// yanked; the actual mutating keys (`d`, `c`) stay blocked.
#[test]
fn readonly_visual_text_object_yank() {
    let mut buf = TextBuffer::new(Access::ReadOnly);
    buf.set_text("foo bar baz");
    let event = run_on(&mut buf, "viwy", 10);
    assert_eq!(
        event,
        VimEvent::Yank {
            text: "foo".to_string()
        }
    );
    assert_eq!(buf.text(), "foo bar baz");

    let mut buf = TextBuffer::new(Access::ReadOnly);
    buf.set_text("foo bar baz");
    let event = run_on(&mut buf, "yiw", 10);
    assert_eq!(
        event,
        VimEvent::Yank {
            text: "foo".to_string()
        }
    );

    let mut buf = TextBuffer::new(Access::ReadOnly);
    buf.set_text("a\nb\n\nc\nd");
    let event = run_on(&mut buf, "vapy", 10);
    assert_eq!(
        event,
        VimEvent::Yank {
            text: "a\nb\n".to_string()
        }
    );
    assert_eq!(buf.text(), "a\nb\n\nc\nd", "ReadOnly: nothing was mutated");
}

#[test]
fn readonly_visual_text_object_delete_still_blocked() {
    let mut buf = TextBuffer::new(Access::ReadOnly);
    buf.set_text("foo bar baz");
    let event = run_on(&mut buf, "viwd", 10);
    assert!(matches!(event, VimEvent::Unhandled { .. }));
    assert_eq!(buf.text(), "foo bar baz");
}

// 4. `.` takes a new count, overriding the one the change was first made
// with; `u` right after an insert session undoes the whole session.
#[test]
fn dot_takes_a_new_count() {
    let mut buf = TextBuffer::new(Access::Editable);
    buf.set_text("aaaaaaaaaa");
    run_on(&mut buf, "2x", 10);
    assert_eq!(buf.text(), "aaaaaaaa");
    run_on(&mut buf, "3.", 10);
    assert_eq!(buf.text(), "aaaaa", "3. deletes 3, not the original 2");
}

#[test]
fn plain_dot_without_a_count_repeats_the_original() {
    let mut buf = TextBuffer::new(Access::Editable);
    buf.set_text("aaaaaaaaaa");
    run_on(&mut buf, "2x", 10);
    run_on(&mut buf, ".", 10);
    assert_eq!(buf.text(), "aaaaaa");
}

#[test]
fn undo_after_an_insert_session_reverts_it_whole() {
    let mut buf = TextBuffer::new(Access::Editable);
    buf.set_text("abc");
    run_on(&mut buf, "AXYZ<Esc>", 10);
    assert_eq!(buf.text(), "abcXYZ");
    let event = run_on(&mut buf, "u", 10);
    assert_eq!(event, VimEvent::Changed);
    assert_eq!(buf.text(), "abc", "one u undoes the whole insert session");
    let event = run_on(&mut buf, "<C-r>", 10);
    assert_eq!(event, VimEvent::Changed);
    assert_eq!(buf.text(), "abcXYZ");
}

#[test]
fn undo_after_a_change_session_reverts_it_whole() {
    let mut buf = TextBuffer::new(Access::Editable);
    buf.set_text("foo bar");
    run_on(&mut buf, "cwbaz<BS><BS>zz<Esc>", 10);
    assert_eq!(buf.text(), "bzz bar");
    run_on(&mut buf, "u", 10);
    assert_eq!(
        buf.text(),
        "foo bar",
        "one u undoes the delete and every keystroke since"
    );
}

// 5. H, M, L and zz use the visible range (a private top line that follows
// the cursor with `page`); the C- keys move by half and a full page.
#[test]
fn h_m_l_use_the_visible_range() {
    let mut buf = TextBuffer::new(Access::Editable);
    buf.set_text("0\n1\n2\n3\n4\n5\n6\n7\n8\n9");
    run_on(&mut buf, "6j", 4);
    assert_eq!(buf.cursor(), Pos { line: 6, col: 0 });
    run_on(&mut buf, "H", 4);
    assert_eq!(
        buf.cursor(),
        Pos { line: 3, col: 0 },
        "top of the visible range"
    );
    run_on(&mut buf, "M", 4);
    assert_eq!(
        buf.cursor(),
        Pos { line: 4, col: 0 },
        "middle of the visible range"
    );
    run_on(&mut buf, "L", 4);
    assert_eq!(
        buf.cursor(),
        Pos { line: 6, col: 0 },
        "bottom of the visible range"
    );
}

#[test]
fn h_and_l_take_a_count_within_the_visible_range() {
    let mut buf = TextBuffer::new(Access::Editable);
    buf.set_text("0\n1\n2\n3\n4\n5\n6\n7\n8\n9");
    run_on(&mut buf, "6j", 4);
    run_on(&mut buf, "2H", 4);
    assert_eq!(buf.cursor(), Pos { line: 4, col: 0 });

    let mut buf2 = TextBuffer::new(Access::Editable);
    buf2.set_text("0\n1\n2\n3\n4\n5\n6\n7\n8\n9");
    run_on(&mut buf2, "6j", 4);
    run_on(&mut buf2, "2L", 4);
    assert_eq!(buf2.cursor(), Pos { line: 5, col: 0 });
}

#[test]
fn zz_centers_the_cursor_in_the_visible_range() {
    let mut buf = TextBuffer::new(Access::Editable);
    buf.set_text("0\n1\n2\n3\n4\n5\n6\n7\n8\n9");
    run_on(&mut buf, "6jzz", 4);
    run_on(&mut buf, "H", 4);
    assert_eq!(
        buf.cursor(),
        Pos { line: 5, col: 0 },
        "zz recentred, so H now reads the new top line"
    );
}

#[test]
fn scroll_keys_move_by_half_and_full_page() {
    let mut buf = TextBuffer::new(Access::Editable);
    buf.set_text("0\n1\n2\n3\n4\n5\n6\n7\n8\n9");
    run_on(&mut buf, "<C-f>", 4);
    assert_eq!(buf.cursor(), Pos { line: 4, col: 0 });
    run_on(&mut buf, "<C-f>", 4);
    assert_eq!(
        buf.cursor(),
        Pos { line: 8, col: 0 },
        "clamped to the last line"
    );
    run_on(&mut buf, "<C-b>", 4);
    assert_eq!(buf.cursor(), Pos { line: 4, col: 0 });
    run_on(&mut buf, "<C-d>", 4);
    assert_eq!(buf.cursor(), Pos { line: 6, col: 0 });
    run_on(&mut buf, "<C-u>", 4);
    assert_eq!(buf.cursor(), Pos { line: 4, col: 0 });
    // Edge: C-u at the top of the buffer is clamped, not negative.
    let mut top = TextBuffer::new(Access::Editable);
    top.set_text("0\n1\n2\n3\n4\n5\n6\n7\n8\n9");
    run_on(&mut top, "<C-u>", 4);
    assert_eq!(top.cursor(), Pos { line: 0, col: 0 });
}

// Every key of the supported set at least once with and without a count
// where vim allows one, and at the buffer's edges.
#[test]
fn big_word_motions_w_b_e() {
    check(&[
        Case {
            start: "foo.bar,baz qux",
            keys: "W",
            text: "foo.bar,baz qux",
            cursor: Pos { line: 0, col: 12 },
        },
        Case {
            start: "foo.bar,baz qux",
            keys: "2W",
            text: "foo.bar,baz qux",
            cursor: Pos { line: 0, col: 14 },
        },
        Case {
            start: "foo.bar,baz qux",
            keys: "B",
            text: "foo.bar,baz qux",
            cursor: Pos { line: 0, col: 0 },
        },
        Case {
            start: "foo.bar,baz qux",
            keys: "E",
            text: "foo.bar,baz qux",
            cursor: Pos { line: 0, col: 10 },
        },
        Case {
            start: "foo.bar,baz qux",
            keys: "2E",
            text: "foo.bar,baz qux",
            cursor: Pos { line: 0, col: 14 },
        },
    ]);
}

#[test]
fn backward_find_f_and_t_with_repeat() {
    check(&[
        Case {
            start: "foo.bar,baz qux",
            keys: "$Fb",
            text: "foo.bar,baz qux",
            cursor: Pos { line: 0, col: 8 },
        },
        Case {
            start: "foo.bar,baz qux",
            keys: "$2Fb",
            text: "foo.bar,baz qux",
            cursor: Pos { line: 0, col: 4 },
        },
        Case {
            start: "foo.bar,baz qux",
            keys: "$Tb",
            text: "foo.bar,baz qux",
            cursor: Pos { line: 0, col: 9 },
        },
        Case {
            start: "foo.bar,baz qux",
            keys: "$Fb;,",
            text: "foo.bar,baz qux",
            cursor: Pos { line: 0, col: 8 },
        },
    ]);
}

#[test]
fn find_and_match_bracket_edges_with_no_match_are_unhandled() {
    let (buf, event) = run("foo", "fz");
    assert!(matches!(event, VimEvent::Unhandled { .. }));
    assert_eq!(buf.cursor(), Pos { line: 0, col: 0 });

    let (buf, event) = run("abc", "%");
    assert!(matches!(event, VimEvent::Unhandled { .. }));
    assert_eq!(buf.cursor(), Pos { line: 0, col: 0 });
}

#[test]
fn paragraph_motions_with_count_and_at_edges() {
    let mut buf = TextBuffer::new(Access::Editable);
    buf.set_text("a\n\nb\nc\n\nd");
    run_on(&mut buf, "}", 10);
    assert_eq!(buf.cursor(), Pos { line: 1, col: 0 });
    run_on(&mut buf, "}", 10);
    assert_eq!(buf.cursor(), Pos { line: 4, col: 0 });
    run_on(&mut buf, "}", 10);
    assert_eq!(
        buf.cursor(),
        Pos { line: 5, col: 0 },
        "clamped to the last line"
    );
    let event = run_on(&mut buf, "}", 10);
    assert_eq!(event, VimEvent::None, "already at the edge");
    run_on(&mut buf, "{", 10);
    assert_eq!(buf.cursor(), Pos { line: 4, col: 0 });
    run_on(&mut buf, "{", 10);
    assert_eq!(buf.cursor(), Pos { line: 1, col: 0 });
    run_on(&mut buf, "{", 10);
    assert_eq!(
        buf.cursor(),
        Pos { line: 0, col: 0 },
        "clamped to the first line"
    );

    let mut buf2 = TextBuffer::new(Access::Editable);
    buf2.set_text("a\n\nb\nc\n\nd");
    run_on(&mut buf2, "2}", 10);
    assert_eq!(buf2.cursor(), Pos { line: 4, col: 0 });
}

#[test]
fn insert_entry_points_i_a_cap_i_cap_a() {
    check(&[
        Case {
            start: "  abc",
            keys: "IX<Esc>",
            text: "  Xabc",
            cursor: Pos { line: 0, col: 2 },
        },
        Case {
            start: "abc",
            keys: "AX<Esc>",
            text: "abcX",
            cursor: Pos { line: 0, col: 3 },
        },
    ]);
}

#[test]
fn open_line_above_and_below() {
    check(&[
        Case {
            start: "abc",
            keys: "oX<Esc>",
            text: "abc\nX",
            cursor: Pos { line: 1, col: 0 },
        },
        Case {
            start: "abc",
            keys: "OX<Esc>",
            text: "X\nabc",
            cursor: Pos { line: 0, col: 0 },
        },
    ]);
}

#[test]
fn substitute_s_and_whole_line_capital_s_with_count() {
    check(&[
        Case {
            start: "abc",
            keys: "sX<Esc>",
            text: "Xbc",
            cursor: Pos { line: 0, col: 0 },
        },
        Case {
            start: "abcdef",
            keys: "3sXYZ<Esc>",
            text: "XYZdef",
            cursor: Pos { line: 0, col: 2 },
        },
        Case {
            start: "abc\ndef",
            keys: "SX<Esc>",
            text: "X\ndef",
            cursor: Pos { line: 0, col: 0 },
        },
    ]);
}

#[test]
fn a_quote_and_a_paragraph_text_objects() {
    check(&[Case {
        start: "say \"hi\" now",
        keys: "da\"",
        text: "say  now",
        cursor: Pos { line: 0, col: 4 },
    }]);
    let mut buf = TextBuffer::new(Access::Editable);
    buf.set_text("a\nb\n\nc\nd");
    run_on(&mut buf, "dap", 10);
    assert_eq!(buf.text(), "c\nd");
}

#[test]
fn arrows_move_like_hjkl_and_complete_operators() {
    let mut b = TextBuffer::new(Access::Editable);
    b.set_text("one\ntwo\nthree");
    for (key, line, col) in [
        (KeyCode::Down, 1, 0),
        (KeyCode::Right, 1, 1),
        (KeyCode::Up, 0, 1),
        (KeyCode::Left, 0, 0),
    ] {
        b.handle(plain(key), 10);
        assert_eq!(b.cursor(), Pos { line, col });
    }
    b.handle(plain(KeyCode::Char('d')), 10);
    b.handle(plain(KeyCode::Down), 10);
    assert_eq!(b.text(), "three");
}

#[test]
fn refreshing_the_text_keeps_the_selection_inside_the_new_text() {
    let mut b = TextBuffer::new(Access::ReadOnly);
    b.set_text("one\ntwo\nthree");
    b.select(
        gakode_vim::VimMode::Visual,
        Pos { line: 2, col: 4 },
        Pos { line: 0, col: 1 },
    );
    b.refresh_text("one\ntwo");
    assert_eq!(
        b.selection(),
        Some((Pos { line: 0, col: 1 }, Pos { line: 1, col: 2 }))
    );
}

#[test]
fn refresh_tail_matches_refresh_text_for_the_same_result() {
    let mut a = TextBuffer::new(Access::ReadOnly);
    a.set_text("one\ntwo\nthree");
    let mut b = TextBuffer::new(Access::ReadOnly);
    b.set_text("one\ntwo\nthree");

    a.refresh_text("one\ntwo\nfour\nfive");
    b.refresh_tail(2, Some("four\nfive"));

    assert_eq!(a.lines(), b.lines());
    assert_eq!(a.cursor(), b.cursor());
}

#[test]
fn refresh_tail_with_no_tail_just_truncates_like_refresh_text() {
    let mut a = TextBuffer::new(Access::ReadOnly);
    a.set_text("one\ntwo\nthree");
    let mut b = TextBuffer::new(Access::ReadOnly);
    b.set_text("one\ntwo\nthree");

    a.refresh_text("one\ntwo");
    b.refresh_tail(2, None);

    assert_eq!(a.lines(), b.lines());
}

#[test]
fn refresh_tail_to_nothing_becomes_one_empty_line_like_refresh_text() {
    let mut a = TextBuffer::new(Access::ReadOnly);
    a.set_text("one\ntwo\nthree");
    let mut b = TextBuffer::new(Access::ReadOnly);
    b.set_text("one\ntwo\nthree");

    a.refresh_text("");
    b.refresh_tail(0, None);

    assert_eq!(a.lines(), b.lines());
    assert_eq!(b.lines(), [String::new()]);
}

#[test]
fn refresh_tail_keeps_the_selection_inside_the_new_text_like_refresh_text() {
    let mut a = TextBuffer::new(Access::ReadOnly);
    a.set_text("one\ntwo\nthree");
    a.select(
        gakode_vim::VimMode::Visual,
        Pos { line: 2, col: 4 },
        Pos { line: 0, col: 1 },
    );
    let mut b = TextBuffer::new(Access::ReadOnly);
    b.set_text("one\ntwo\nthree");
    b.select(
        gakode_vim::VimMode::Visual,
        Pos { line: 2, col: 4 },
        Pos { line: 0, col: 1 },
    );

    a.refresh_text("one\ntwo");
    b.refresh_tail(2, None);

    assert_eq!(a.selection(), b.selection());
    assert_eq!(
        b.selection(),
        Some((Pos { line: 0, col: 1 }, Pos { line: 1, col: 2 }))
    );
}

#[test]
fn replace_before_cursor_handles_multi_byte_graphemes() {
    let mut buf = TextBuffer::new(Access::Editable);
    buf.set_text("");
    run_on(&mut buf, "icafé🙂", 10);
    buf.replace_before_cursor(2, "X");
    assert_eq!(buf.text(), "cafX");
    assert_eq!(buf.cursor(), Pos { line: 0, col: 4 });
}

#[test]
fn replace_before_cursor_clamps_at_the_start_of_the_line() {
    let mut buf = TextBuffer::new(Access::Editable);
    buf.set_text("");
    run_on(&mut buf, "iab", 10);
    buf.replace_before_cursor(10, "X");
    assert_eq!(buf.text(), "X");
    assert_eq!(buf.cursor(), Pos { line: 0, col: 1 });
}

#[test]
fn replace_before_cursor_is_a_no_op_outside_insert_mode() {
    let mut buf = TextBuffer::new(Access::Editable);
    buf.set_text("hello");
    buf.set_cursor(Pos { line: 0, col: 4 });
    buf.replace_before_cursor(2, "X");
    assert_eq!(buf.text(), "hello");
}

#[test]
fn undo_after_typing_and_a_completion_reverts_both_together() {
    let mut buf = TextBuffer::new(Access::Editable);
    buf.set_text("");
    run_on(&mut buf, "i/ag", 10);
    buf.replace_before_cursor(3, "/agent ");
    run_on(&mut buf, "<Esc>", 10);
    assert_eq!(buf.text(), "/agent ");
    let event = run_on(&mut buf, "u", 10);
    assert_eq!(event, VimEvent::Changed);
    assert_eq!(buf.text(), "");
}
