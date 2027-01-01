use std::fs;
use std::path::{Path, PathBuf};

use gakode_core::sanitize;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Span;
use ratatui::widgets::{Clear, Widget};

use crate::theme::Theme;

const MAX_ROWS: usize = 8;

#[derive(Clone, Debug, PartialEq)]
pub struct CompletionItem {
    pub label: String,
    pub detail: String,
    pub insert: String,
}

/// Untrusted names, whether from a repository listing or the filesystem, could use bidi
/// controls or invisible characters to make one entry look like another in a completion
/// list and in the prompt that shows the accepted name.
pub fn is_valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.chars().any(|c| {
            c.is_control()
                || matches!(
                    c,
                    '\u{fffd}'
                        | '\u{61c}'
                        | '\u{200b}'..='\u{200f}'
                        | '\u{202a}'..='\u{202e}'
                        | '\u{2060}'..='\u{2064}'
                        | '\u{2066}'..='\u{2069}'
                        | '\u{feff}'
                )
        })
}

/// Directory completions for a path typed in a prompt, combining `split_directory`,
/// `read_directory` and `filter_entries` in one read. `PromptView` calls those three
/// separately instead, to cache the read directory across narrowing keystrokes; this one
/// is kept as a convenience for tests of the combined behaviour.
///
/// A leading `~` or `~/` stands for home and is substituted by its absolute path before
/// the rest of the text is read; empty text lists home directly. Any other text that is
/// not an absolute path yields nothing. Everything up to the last `/` is the directory to
/// read; the rest is matched as a case-insensitive prefix.
#[cfg(test)]
pub(crate) fn directories(text: &str, home: Option<&Path>) -> Vec<CompletionItem> {
    let Some((dir, prefix)) = split_directory(text, home) else {
        return Vec::new();
    };
    let Some(entries) = read_directory(&dir) else {
        return Vec::new();
    };
    filter_entries(&entries, &prefix)
}

/// Splits `text` (after substituting a leading `~` or `~/` for `home`) into the absolute
/// directory to read and the name prefix still typed; `None` when `text` does not resolve
/// to an absolute path (relative, or `~` without a known home). Does no I/O, so a caller
/// can use it to check whether a text edit stayed inside an already-read directory.
pub(crate) fn split_directory(text: &str, home: Option<&Path>) -> Option<(PathBuf, String)> {
    if text.is_empty() || text == "~" {
        let home = home?;
        Some((home.to_path_buf(), String::new()))
    } else if let Some(rest) = text.strip_prefix("~/") {
        let home = home?;
        Some(split_last_slash(&format!("{}/{rest}", home.display())))
    } else if text.starts_with('~') || !Path::new(text).is_absolute() {
        None
    } else {
        Some(split_last_slash(text))
    }
}

fn split_last_slash(full: &str) -> (PathBuf, String) {
    match full.rfind('/') {
        Some(0) => (PathBuf::from("/"), full[1..].to_string()),
        Some(idx) => (PathBuf::from(&full[..idx]), full[idx + 1..].to_string()),
        None => (PathBuf::from(full), String::new()),
    }
}

/// The valid directory entries of `dir` (name and full path), unfiltered by any name
/// prefix. `None` when `dir` cannot be read. A caller completing a typed prefix can cache
/// this for as long as a completion list for `dir` stays open and filter it again in
/// memory through `filter_entries` as the prefix changes, instead of reading the
/// directory on every keystroke.
pub(crate) fn read_directory(dir: &Path) -> Option<Vec<(String, PathBuf)>> {
    let entries = fs::read_dir(dir).ok()?;
    let mut matches: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_string();
            if !is_valid_name(&name) {
                return None;
            }
            let is_dir = match entry.file_type() {
                Ok(t) if t.is_symlink() => entry.path().metadata().is_ok_and(|m| m.is_dir()),
                Ok(t) => t.is_dir(),
                Err(_) => false,
            };
            is_dir.then(|| (name, entry.path()))
        })
        .collect();
    matches.sort_by(|a, b| a.0.cmp(&b.0));
    Some(matches)
}

/// Matches `prefix` against already-read `entries`, case-insensitively and as a prefix;
/// a hidden name is only included when `prefix` itself starts with `.`.
pub(crate) fn filter_entries(entries: &[(String, PathBuf)], prefix: &str) -> Vec<CompletionItem> {
    let hidden_ok = prefix.starts_with('.');
    let needle = prefix.to_lowercase();
    entries
        .iter()
        .filter(|(name, _)| {
            (hidden_ok || !name.starts_with('.')) && name.to_lowercase().starts_with(&needle)
        })
        .map(|(name, path)| CompletionItem {
            label: format!("{name}/"),
            detail: String::new(),
            insert: format!("{}/", path.display()),
        })
        .collect()
}

/// TAB completion's popup list: the offered items and which one is selected.
pub struct CompletionList {
    items: Vec<CompletionItem>,
    selected: usize,
}

fn clean(s: &str) -> String {
    sanitize(s).replace(['\n', '\t'], " ")
}

impl CompletionList {
    pub fn new(items: Vec<CompletionItem>) -> Option<Self> {
        if items.is_empty() {
            None
        } else {
            Some(CompletionList { items, selected: 0 })
        }
    }

    pub fn move_selection(&mut self, down: bool) {
        if down {
            self.selected = (self.selected + 1).min(self.items.len() - 1);
        } else {
            self.selected = self.selected.saturating_sub(1);
        }
    }

    pub fn selected(&self) -> &CompletionItem {
        &self.items[self.selected]
    }

    /// Rows the list actually draws in, so a caller can size its area to exactly that
    /// instead of leaving empty rows above a list anchored to the bottom.
    pub fn rows(&self) -> usize {
        self.items.len().min(MAX_ROWS)
    }

    /// Draws at the bottom of `area`, at most `MAX_ROWS` rows, scrolled so the selected
    /// row stays visible.
    pub fn render(&self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let rows = (area.height as usize).min(MAX_ROWS).min(self.items.len());
        if rows == 0 {
            return;
        }
        let start = self
            .selected
            .saturating_sub(rows - 1)
            .min(self.items.len() - rows);
        let y0 = area.y + area.height - rows as u16;

        for (i, item) in self.items[start..start + rows].iter().enumerate() {
            let index = start + i;
            let y = y0 + i as u16;
            let selected = index == self.selected;
            let bg = if selected { theme.line } else { theme.bg_alt };
            let label_fg = if selected { theme.white } else { theme.fg };
            let detail_fg = if selected { theme.white } else { theme.muted };

            let row = Rect {
                x: area.x,
                y,
                width: area.width,
                height: 1,
            };
            Clear.render(row, buf);
            buf.set_style(row, Style::default().bg(bg));

            let label = clean(&item.label);
            buf.set_stringn(
                area.x,
                y,
                &label,
                area.width as usize,
                Style::default().bg(bg).fg(label_fg),
            );

            let label_width = Span::raw(&label).width() as u16;
            let detail_x = area.x + label_width.min(area.width) + 2;
            if detail_x < area.x + area.width {
                let detail = clean(&item.detail);
                let remaining = (area.x + area.width - detail_x) as usize;
                buf.set_stringn(
                    detail_x,
                    y,
                    &detail,
                    remaining,
                    Style::default().bg(bg).fg(detail_fg),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{CompletionItem, CompletionList, directories, is_valid_name};
    use crate::theme::Theme;
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::style::{Color, Modifier, Style};
    use std::path::PathBuf;

    fn item(label: &str, detail: &str) -> CompletionItem {
        CompletionItem {
            label: label.to_string(),
            detail: detail.to_string(),
            insert: label.to_string(),
        }
    }

    fn text_at(buf: &Buffer, x: u16, y: u16, width: u16) -> String {
        (x..x + width)
            .map(|col| buf[(col, y)].symbol().to_string())
            .collect()
    }

    #[test]
    fn new_is_none_when_items_are_empty() {
        assert!(CompletionList::new(Vec::new()).is_none());
    }

    #[test]
    fn move_selection_stops_at_both_ends() {
        let mut list = CompletionList::new(vec![item("a", ""), item("b", ""), item("c", "")])
            .expect("non-empty");
        list.move_selection(false);
        assert_eq!(list.selected().label, "a");
        list.move_selection(true);
        list.move_selection(true);
        list.move_selection(true);
        assert_eq!(list.selected().label, "c");
    }

    #[test]
    fn rows_is_the_item_count_capped_at_eight() {
        let two = CompletionList::new(vec![item("a", ""), item("b", "")]).expect("non-empty");
        assert_eq!(two.rows(), 2);

        let items: Vec<CompletionItem> = (0..12).map(|i| item(&format!("item{i}"), "")).collect();
        let many = CompletionList::new(items).expect("non-empty");
        assert_eq!(many.rows(), 8);
    }

    #[test]
    fn renders_at_the_bottom_of_the_area() {
        let theme = Theme::default();
        let list = CompletionList::new(vec![item("one", "first"), item("two", "second")])
            .expect("non-empty");
        let area = Rect::new(0, 0, 20, 6);
        let mut buf = Buffer::empty(area);
        list.render(area, &mut buf, &theme);

        assert_eq!(text_at(&buf, 0, 3, 1), " ");
        assert_eq!(text_at(&buf, 0, 4, 3), "one");
        assert_eq!(text_at(&buf, 0, 5, 3), "two");
        assert_eq!(text_at(&buf, 5, 4, 5), "first");
        assert_eq!(text_at(&buf, 5, 5, 6), "second");
    }

    #[test]
    fn covers_what_was_drawn_underneath_and_nothing_else() {
        let theme = Theme::default();
        let list =
            CompletionList::new(vec![item("one", "x"), item("two", "y")]).expect("non-empty");
        let old = Style::default()
            .fg(Color::Red)
            .bg(Color::Green)
            .add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
        let screen = Rect::new(0, 0, 14, 5);
        let mut buf = Buffer::empty(screen);
        for y in 0..screen.height {
            buf.set_string(0, y, "#".repeat(screen.width as usize), old);
        }
        let before = buf.clone();
        list.render(Rect::new(2, 0, 10, 4), &mut buf, &theme);

        assert_eq!(text_at(&buf, 2, 2, 10), "one  x    ");
        assert_eq!(text_at(&buf, 2, 3, 10), "two  y    ");
        for y in 0..screen.height {
            for x in 0..screen.width {
                let cell = &buf[(x, y)];
                if (2..12).contains(&x) && (2..4).contains(&y) {
                    let bg = if y == 2 { theme.line } else { theme.bg_alt };
                    assert_eq!(cell.modifier, Modifier::empty(), "({x}, {y})");
                    assert_eq!(cell.bg, bg, "({x}, {y})");
                    assert_ne!(cell.fg, Color::Red, "({x}, {y})");
                } else {
                    assert_eq!(cell, &before[(x, y)], "({x}, {y})");
                }
            }
        }
    }

    #[test]
    fn selected_row_uses_line_and_white() {
        let theme = Theme::default();
        let mut list =
            CompletionList::new(vec![item("a", "x"), item("b", "y")]).expect("non-empty");
        list.move_selection(true);
        let area = Rect::new(0, 0, 10, 2);
        let mut buf = Buffer::empty(area);
        list.render(area, &mut buf, &theme);

        assert_eq!(buf[(0, 0)].bg, theme.bg_alt);
        assert_eq!(buf[(0, 0)].fg, theme.fg);
        assert_eq!(buf[(0, 1)].bg, theme.line);
        assert_eq!(buf[(0, 1)].fg, theme.white);
    }

    #[test]
    fn caps_at_eight_rows_and_scrolls_to_keep_the_selection_visible() {
        let theme = Theme::default();
        let items: Vec<CompletionItem> = (0..12).map(|i| item(&format!("item{i}"), "")).collect();
        let mut list = CompletionList::new(items).expect("non-empty");
        for _ in 0..11 {
            list.move_selection(true);
        }
        let area = Rect::new(0, 0, 10, 20);
        let mut buf = Buffer::empty(area);
        list.render(area, &mut buf, &theme);

        // 8 rows max, anchored to the bottom of the 20-row area, scrolled so
        // the last item (selected) is the last visible row.
        assert_eq!(text_at(&buf, 0, 11, 1), " ");
        assert_eq!(text_at(&buf, 0, 12, 5), "item4");
        assert_eq!(text_at(&buf, 0, 19, 6), "item11");
    }

    #[test]
    fn area_with_zero_or_one_row_does_not_panic() {
        let theme = Theme::default();
        let list = CompletionList::new(vec![item("a", "")]).expect("non-empty");

        let zero = Rect::new(0, 0, 10, 0);
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 1));
        list.render(zero, &mut buf, &theme);

        let one = Rect::new(0, 0, 10, 1);
        let mut buf = Buffer::empty(one);
        list.render(one, &mut buf, &theme);
        assert_eq!(text_at(&buf, 0, 0, 1), "a");
    }

    #[test]
    fn narrow_width_clips_the_detail_without_panicking() {
        let theme = Theme::default();
        let list = CompletionList::new(vec![item("longlabel", "detail")]).expect("non-empty");
        let area = Rect::new(0, 0, 4, 1);
        let mut buf = Buffer::empty(area);
        list.render(area, &mut buf, &theme);

        assert_eq!(text_at(&buf, 0, 0, 4), "long");
    }

    #[test]
    fn control_characters_in_labels_and_details_are_not_drawn() {
        let theme = Theme::default();
        let list = CompletionList::new(vec![item("a\u{7}b\nc\td", "e\u{1b}f")]).expect("non-empty");
        let area = Rect::new(0, 0, 20, 1);
        let mut buf = Buffer::empty(area);
        list.render(area, &mut buf, &theme);

        assert_eq!(text_at(&buf, 0, 0, 6), "ab c d");
        assert_eq!(text_at(&buf, 8, 0, 2), "ef");
    }

    #[test]
    fn is_valid_name_rejects_empty_and_control_names() {
        assert!(!is_valid_name(""));
        assert!(!is_valid_name("a\u{7}b"));
        assert!(!is_valid_name("a\u{fffd}b"));
    }

    #[test]
    fn is_valid_name_rejects_bidi_and_invisible_characters() {
        let disguised = ['\u{61c}', '\u{feff}']
            .into_iter()
            .chain('\u{200b}'..='\u{200f}')
            .chain('\u{202a}'..='\u{202e}')
            .chain('\u{2060}'..='\u{2064}')
            .chain('\u{2066}'..='\u{2069}');
        for c in disguised {
            assert!(!is_valid_name(&format!("a{c}b")), "U+{:04X}", c as u32);
        }
    }

    #[test]
    fn is_valid_name_keeps_ordinary_non_ascii_names() {
        assert!(is_valid_name("caf\u{e9}"));
        assert!(is_valid_name("\u{65e5}\u{672c}\u{8a9e}"));
    }

    fn unique_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "gakode-tui-completion-test-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn directories_lists_a_nested_level_sorted_by_name() {
        let base = unique_dir("nested");
        std::fs::create_dir_all(base.join("bbb")).unwrap();
        std::fs::create_dir_all(base.join("aaa")).unwrap();

        let text = format!("{}/", base.display());
        let got = directories(&text, None);

        assert_eq!(got.len(), 2);
        assert_eq!(got[0].label, "aaa/");
        assert_eq!(got[0].insert, format!("{}/aaa/", base.display()));
        assert_eq!(got[1].label, "bbb/");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn directories_expands_a_leading_tilde() {
        let home = unique_dir("tilde-home");
        std::fs::create_dir_all(home.join("sibling")).unwrap();

        let got = directories("~/sibling", Some(&home));

        assert_eq!(got.len(), 1);
        assert_eq!(got[0].insert, format!("{}/sibling/", home.display()));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn directories_lists_home_for_a_bare_tilde_or_empty_text() {
        let home = unique_dir("tilde-bare");
        std::fs::create_dir_all(home.join("only")).unwrap();

        let via_tilde = directories("~", Some(&home));
        let via_empty = directories("", Some(&home));

        assert_eq!(via_tilde.len(), 1);
        assert_eq!(via_tilde, via_empty);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn directories_gives_nothing_for_relative_text() {
        assert_eq!(directories("some/relative/path", None), Vec::new());
    }

    #[test]
    fn directories_leaves_out_a_plain_file() {
        let base = unique_dir("file-left-out");
        std::fs::create_dir_all(base.join("a-dir")).unwrap();
        std::fs::write(base.join("a-file"), b"x").unwrap();

        let got = directories(&format!("{}/", base.display()), None);

        assert_eq!(got.len(), 1);
        assert_eq!(got[0].label, "a-dir/");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn directories_follows_a_symlink_to_a_directory() {
        let base = unique_dir("symlink");
        let target = base.join("target");
        std::fs::create_dir_all(&target).unwrap();
        std::os::unix::fs::symlink(&target, base.join("link")).unwrap();

        let got = directories(&format!("{}/", base.display()), None);

        assert_eq!(got.len(), 2);
        assert!(got.iter().any(|i| i.label == "link/"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn directories_only_shows_hidden_names_when_the_typed_name_starts_with_a_dot() {
        let base = unique_dir("hidden");
        std::fs::create_dir_all(base.join(".hidden")).unwrap();
        std::fs::create_dir_all(base.join("visible")).unwrap();

        let without_dot = directories(&format!("{}/", base.display()), None);
        let with_dot = directories(&format!("{}/.", base.display()), None);

        assert_eq!(without_dot.len(), 1);
        assert_eq!(without_dot[0].label, "visible/");
        assert_eq!(with_dot.len(), 1);
        assert_eq!(with_dot[0].label, ".hidden/");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn directories_matches_the_prefix_ignoring_case() {
        let base = unique_dir("case");
        std::fs::create_dir_all(base.join("Downloads")).unwrap();

        let got = directories(&format!("{}/down", base.display()), None);

        assert_eq!(got.len(), 1);
        assert_eq!(got[0].label, "Downloads/");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn directories_gives_nothing_for_a_missing_directory() {
        let base = unique_dir("missing");
        let missing = base.join("does-not-exist");

        assert_eq!(
            directories(&format!("{}/x", missing.display()), None),
            Vec::new()
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn directories_gives_nothing_for_an_unreadable_directory() {
        use std::os::unix::fs::PermissionsExt;

        let base = unique_dir("unreadable");
        std::fs::create_dir_all(base.join("inside")).unwrap();
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o000)).unwrap();

        if std::fs::read_dir(&base).is_ok() {
            std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).unwrap();
            eprintln!(
                "skipping directories_gives_nothing_for_an_unreadable_directory: 0o000 is still readable here"
            );
            let _ = std::fs::remove_dir_all(&base);
            return;
        }

        let got = directories(&format!("{}/x", base.display()), None);
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).unwrap();

        assert_eq!(got, Vec::new());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn directories_leaves_out_a_name_with_a_control_character() {
        let base = unique_dir("control-char");
        std::fs::create_dir_all(base.join("a\u{7}b")).unwrap();
        std::fs::create_dir_all(base.join("plain")).unwrap();

        let got = directories(&format!("{}/", base.display()), None);

        assert_eq!(got.len(), 1);
        assert_eq!(got[0].label, "plain/");
        let _ = std::fs::remove_dir_all(&base);
    }
}
