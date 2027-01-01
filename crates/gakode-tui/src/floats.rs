use std::path::PathBuf;

use gakode_contracts::{ClientResult, NoticeLevel, Push};
use gakode_core::{InputEvent, Key, KeyCode, Mods};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, List, ListItem, ListState, Paragraph, StatefulWidget, Widget,
};
use serde_json::Value;

use crate::completion::{CompletionItem, CompletionList};
use crate::theme::Theme;
use crate::view::{Action, Capture, Cx, Handled, PickItem, RenderCx, View, ViewSpec};

const PROMPT_MARKER: &str = "> ";
const PROMPT_PLACEHOLDER: &str = "type here";
const PICKER_PLACEHOLDER: &str = "type to filter";
const PROMPT_HINT: &str = " RET: confirm  ESC: cancel ";
const PROMPT_HINT_DIRECTORIES: &str = " TAB: complete  RET: confirm  ESC: cancel ";

fn no_mods(m: Mods) -> bool {
    !m.ctrl && !m.alt && !m.shift && !m.logo
}

fn ctrl_only(m: Mods) -> bool {
    m.ctrl && !m.alt && !m.shift && !m.logo
}

fn no_ctrl_alt_logo(m: Mods) -> bool {
    !m.ctrl && !m.alt && !m.logo
}

/// An unset or empty `$HOME` is treated the same: nothing to expand `~` against.
fn home_from_env() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Returns the suffix of `text` (by grapheme) that fits in `max_width` display columns,
/// dropping graphemes from the left so the end of the text stays visible, together with
/// the display-width cursor offset of that suffix (always the full text's end).
fn scroll_to_cursor(text: &str, max_width: u16) -> (String, u16) {
    let max_width = max_width as usize;
    let line = Line::from(text);
    let graphemes: Vec<&str> = line
        .styled_graphemes(Style::default())
        .map(|g| g.symbol)
        .collect();
    let widths: Vec<usize> = graphemes.iter().map(|g| Span::raw(*g).width()).collect();
    let mut start = 0;
    let mut total: usize = widths.iter().sum();
    while total > max_width && start < graphemes.len() {
        total -= widths[start];
        start += 1;
    }
    (graphemes[start..].concat(), total.min(max_width) as u16)
}

/// Draws the one-row text input in `row` and returns where its cursor belongs.
fn render_input_row(
    text: &str,
    placeholder: &str,
    row: Rect,
    buf: &mut Buffer,
    theme: &Theme,
) -> (u16, u16) {
    let row_style = Style::default().bg(theme.line);
    buf.set_style(row, row_style);

    let marker_width = Span::raw(PROMPT_MARKER).width() as u16;
    buf.set_stringn(
        row.x,
        row.y,
        PROMPT_MARKER,
        row.width as usize,
        row_style.fg(theme.white),
    );
    let text_x = row.x + marker_width.min(row.width);
    let text_width = row.width.saturating_sub(marker_width);
    let last_col = row.x + row.width - 1;

    if text.is_empty() {
        buf.set_stringn(
            text_x,
            row.y,
            placeholder,
            text_width as usize,
            row_style.fg(theme.muted),
        );
        return (text_x.min(last_col), row.y);
    }
    // One column is kept free of text so the cursor can sit right after it
    // instead of on the border.
    let text_render_width = text_width.saturating_sub(1);
    let (visible, cursor_offset) = scroll_to_cursor(text, text_render_width);
    buf.set_stringn(
        text_x,
        row.y,
        &visible,
        text_render_width as usize,
        row_style.fg(theme.white),
    );
    ((text_x + cursor_offset).min(last_col), row.y)
}

/// Finds the characters of `needle` in order, not necessarily adjacent, in `haystack`.
/// Returns the length and start of the tightest such stretch.
fn fuzzy_span(haystack: &[char], needle: &[char]) -> Option<(usize, usize)> {
    let (first, rest) = needle.split_first()?;
    (0..haystack.len())
        .filter(|&start| haystack[start] == *first)
        .filter_map(|start| {
            let mut end = start + 1;
            for c in rest {
                end += haystack[end..].iter().position(|h| h == c)? + 1;
            }
            Some((end - start, start))
        })
        .min()
}

/// Sort key of a picker item, best first; `None` when it does not match. Details match
/// only as a substring: project paths share long prefixes that nearly any short filter
/// would match fuzzily.
fn match_rank(item: &PickItem, filter: &str) -> Option<(bool, usize, bool, usize)> {
    let filter = filter.to_lowercase();
    let needle: Vec<char> = filter.chars().collect();
    let label: Vec<char> = item.label.to_lowercase().chars().collect();
    if let Some((span, start)) = fuzzy_span(&label, &needle) {
        return Some((false, span, span != label.len(), start));
    }
    item.detail
        .to_lowercase()
        .contains(&filter)
        .then_some((true, 0, false, 0))
}

pub(crate) struct PickerView {
    title: String,
    items: Vec<PickItem>,
    filter: String,
    selected: usize,
}

impl PickerView {
    pub(crate) fn new(title: String, items: Vec<PickItem>) -> Self {
        PickerView {
            title,
            items,
            filter: String::new(),
            selected: 0,
        }
    }

    /// Indices of `items` matching the current filter, best match first and otherwise in
    /// original order.
    fn matching(&self) -> Vec<usize> {
        if self.filter.is_empty() {
            return (0..self.items.len()).collect();
        }
        let mut ranked: Vec<_> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(i, item)| Some((match_rank(item, &self.filter)?, i)))
            .collect();
        ranked.sort_unstable();
        ranked.into_iter().map(|(_, i)| i).collect()
    }
}

impl View for PickerView {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "tui.picker".to_string(),
            arg: Value::Null,
        }
    }
    fn title(&self) -> String {
        self.title.clone()
    }
    fn capture(&self) -> Capture {
        Capture::Normal
    }
    fn open(&mut self, _cx: &mut Cx) {}
    fn close(&mut self, _cx: &mut Cx) {}
    fn input(&mut self, ev: &InputEvent, cx: &mut Cx) -> Handled {
        let InputEvent::Key { key } = ev else {
            return Handled::No;
        };
        let matching = self.matching();
        match key.code {
            KeyCode::Down => {
                if !matching.is_empty() {
                    self.selected = (self.selected + 1).min(matching.len() - 1);
                }
                Handled::Yes
            }
            KeyCode::Up => {
                self.selected = self.selected.saturating_sub(1);
                Handled::Yes
            }
            KeyCode::Enter => {
                let mut actions = matching
                    .get(self.selected)
                    .and_then(|&real_idx| self.items.get_mut(real_idx))
                    .map(|item| std::mem::take(&mut item.actions))
                    .unwrap_or_default();
                cx.act(Action::CloseWindow);
                for action in actions.drain(..) {
                    cx.act(action);
                }
                Handled::Yes
            }
            KeyCode::Esc => {
                cx.act(Action::CloseWindow);
                Handled::Yes
            }
            KeyCode::Backspace => {
                self.filter.pop();
                self.selected = 0;
                Handled::Yes
            }
            KeyCode::Char(c) => {
                self.filter.push(c);
                self.selected = 0;
                Handled::Yes
            }
            _ => Handled::No,
        }
    }
    fn command(&mut self, _id: &str, _cx: &mut Cx) -> Handled {
        Handled::No
    }
    fn message(&mut self, _value: Value, _cx: &mut Cx) {}
    fn push(&mut self, _push: &Push, _cx: &mut Cx) {}
    fn response(&mut self, _tag: u64, _result: &ClientResult, _cx: &mut Cx) {}
    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCx) -> Option<(u16, u16)> {
        let block = Block::default()
            .borders(Borders::ALL)
            .title(self.title.clone());
        let inner = block.inner(area);
        block
            .style(Style::default().fg(cx.theme.fg).bg(cx.theme.bg_alt))
            .render(area, buf);
        if inner.width == 0 || inner.height == 0 {
            return None;
        }
        let row = Rect { height: 1, ..inner };
        let cursor = render_input_row(&self.filter, PICKER_PLACEHOLDER, row, buf, cx.theme);
        let list_area = Rect {
            y: inner.y + 1,
            height: inner.height - 1,
            ..inner
        };
        let matching = self.matching();
        let items: Vec<ListItem> = matching
            .iter()
            .map(|&i| ListItem::new(format!("{}  {}", self.items[i].label, self.items[i].detail)))
            .collect();
        let list = List::new(items).highlight_style(
            Style::default()
                .fg(cx.theme.white)
                .add_modifier(Modifier::BOLD),
        );
        let selected = if matching.is_empty() {
            None
        } else {
            Some(self.selected.min(matching.len() - 1))
        };
        let mut state = ListState::default().with_selected(selected);
        StatefulWidget::render(list, list_area, buf, &mut state);
        Some(cursor)
    }
}

/// The directory read for an open completion list, cached so narrowing by typing or
/// Backspace filters it in memory instead of reading the directory again on every key.
struct DirectoryCache {
    dir: PathBuf,
    entries: Vec<(String, PathBuf)>,
}

pub(crate) struct PromptView {
    label: String,
    text: String,
    run: Option<Box<dyn FnOnce(String) -> Vec<Action> + Send>>,
    directories: bool,
    home: Option<PathBuf>,
    completion: Option<CompletionList>,
    directory_cache: Option<DirectoryCache>,
}

impl PromptView {
    pub(crate) fn new(
        label: String,
        initial: String,
        run: Box<dyn FnOnce(String) -> Vec<Action> + Send>,
    ) -> Self {
        PromptView {
            label,
            text: initial,
            run: Some(run),
            directories: false,
            home: None,
            completion: None,
            directory_cache: None,
        }
    }

    pub(crate) fn with_directories(
        label: String,
        run: Box<dyn FnOnce(String) -> Vec<Action> + Send>,
    ) -> Self {
        PromptView {
            directories: true,
            home: home_from_env(),
            ..PromptView::new(label, String::new(), run)
        }
    }

    /// Replaces empty text or a bare `~` with the absolute home directory (trailing `/`)
    /// before it is read, so a letter typed right after TAB still narrows an existing
    /// directory instead of becoming a relative path that resolves to nothing. Left
    /// alone when home is unknown.
    fn apply_home_shortcut(&mut self) {
        if (self.text.is_empty() || self.text == "~")
            && let Some(home) = &self.home
        {
            self.text = format!("{}/", home.display());
        }
    }

    /// TAB with no list open yet: reads the directory once and caches its entries so
    /// narrowing afterward does not read it again.
    fn start_directory_completion(&mut self, cx: &mut Cx) {
        self.apply_home_shortcut();
        let found = crate::completion::split_directory(&self.text, self.home.as_deref()).and_then(
            |(dir, prefix)| {
                crate::completion::read_directory(&dir).map(|entries| (dir, prefix, entries))
            },
        );
        let Some((dir, prefix, entries)) = found else {
            cx.act(Action::Notice {
                level: NoticeLevel::Info,
                text: "No completions".into(),
            });
            return;
        };
        let items = crate::completion::filter_entries(&entries, &prefix);
        self.directory_cache = Some(DirectoryCache { dir, entries });
        self.apply_directory_items(items, true, cx);
    }

    /// Typing or Backspace while a list is open: filters the cached entries in memory.
    /// Moving to a different directory (a `/` typed or deleted) closes the list instead
    /// of reading the new one; the next TAB reads it.
    fn narrow_directory_completion(&mut self, cx: &mut Cx) {
        let Some(cache) = self.directory_cache.as_ref() else {
            self.completion = None;
            return;
        };
        let resolved = crate::completion::split_directory(&self.text, self.home.as_deref());
        let Some((dir, prefix)) = resolved else {
            self.close_directory_completion();
            return;
        };
        if dir != cache.dir {
            self.close_directory_completion();
            return;
        }
        let items = crate::completion::filter_entries(&cache.entries, &prefix);
        self.apply_directory_items(items, false, cx);
    }

    /// `first` is only set for the very first TAB of a session: a single match inserts
    /// directly then, and an empty result shows a notice then, but not while narrowing
    /// an already-open list.
    fn apply_directory_items(&mut self, items: Vec<CompletionItem>, first: bool, cx: &mut Cx) {
        if first && items.len() == 1 {
            self.text = items.into_iter().next().expect("checked len == 1").insert;
            self.close_directory_completion();
            return;
        }
        match CompletionList::new(items) {
            Some(list) => self.completion = Some(list),
            None => {
                self.close_directory_completion();
                if first {
                    cx.act(Action::Notice {
                        level: NoticeLevel::Info,
                        text: "No completions".into(),
                    });
                }
            }
        }
    }

    fn close_directory_completion(&mut self) {
        self.completion = None;
        self.directory_cache = None;
    }

    fn move_completion(&mut self, down: bool) {
        if let Some(completion) = self.completion.as_mut() {
            completion.move_selection(down);
        }
    }

    fn accept_directory(&mut self) {
        if let Some(completion) = self.completion.take() {
            self.text = completion.selected().insert.clone();
        }
        self.directory_cache = None;
    }

    /// Keys while a directory completion list is open. Typing and Backspace are accepted
    /// with Shift held too (so `_`, `+` or a shifted Backspace still narrows the list, as
    /// in the chat prompt), everything else needs no modifier; any other key closes it.
    fn handle_list_key(&mut self, key: Key, cx: &mut Cx) -> Handled {
        if no_mods(key.mods) {
            match key.code {
                KeyCode::Tab | KeyCode::Enter => {
                    self.accept_directory();
                    return Handled::Yes;
                }
                KeyCode::Down => {
                    self.move_completion(true);
                    return Handled::Yes;
                }
                KeyCode::Up => {
                    self.move_completion(false);
                    return Handled::Yes;
                }
                KeyCode::Esc => {
                    self.close_directory_completion();
                    return Handled::Yes;
                }
                _ => {}
            }
        } else if ctrl_only(key.mods) {
            match key.code {
                KeyCode::Char('n') => {
                    self.move_completion(true);
                    return Handled::Yes;
                }
                KeyCode::Char('p') => {
                    self.move_completion(false);
                    return Handled::Yes;
                }
                _ => {}
            }
        }
        if no_ctrl_alt_logo(key.mods) {
            match key.code {
                KeyCode::Char(c) => {
                    self.text.push(c);
                    self.narrow_directory_completion(cx);
                    return Handled::Yes;
                }
                KeyCode::Backspace => {
                    self.text.pop();
                    self.narrow_directory_completion(cx);
                    return Handled::Yes;
                }
                _ => {}
            }
        }
        self.close_directory_completion();
        Handled::No
    }

    fn handle_key(&mut self, key: Key, cx: &mut Cx) -> Handled {
        if self.directories {
            if self.completion.is_some() {
                return self.handle_list_key(key, cx);
            }
            if key.code == KeyCode::Tab && no_mods(key.mods) {
                self.start_directory_completion(cx);
                return Handled::Yes;
            }
        }
        match key.code {
            KeyCode::Char(c) => {
                self.text.push(c);
                Handled::Yes
            }
            KeyCode::Backspace => {
                self.text.pop();
                Handled::Yes
            }
            KeyCode::Enter => {
                let mut actions = self
                    .run
                    .take()
                    .map(|run| run(std::mem::take(&mut self.text)))
                    .unwrap_or_default();
                cx.act(Action::CloseWindow);
                for action in actions.drain(..) {
                    cx.act(action);
                }
                Handled::Yes
            }
            KeyCode::Esc => {
                cx.act(Action::CloseWindow);
                Handled::Yes
            }
            _ => Handled::No,
        }
    }
}

impl View for PromptView {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "tui.prompt".to_string(),
            arg: Value::Null,
        }
    }
    fn title(&self) -> String {
        self.label.clone()
    }
    fn capture(&self) -> Capture {
        Capture::Text
    }
    fn open(&mut self, _cx: &mut Cx) {}
    fn close(&mut self, _cx: &mut Cx) {}
    fn input(&mut self, ev: &InputEvent, cx: &mut Cx) -> Handled {
        match ev {
            InputEvent::Key { key } => self.handle_key(*key, cx),
            InputEvent::Paste { text } => {
                self.close_directory_completion();
                self.text.extend(text.chars().filter(|c| !c.is_control()));
                Handled::Yes
            }
            _ => Handled::No,
        }
    }
    fn command(&mut self, _id: &str, _cx: &mut Cx) -> Handled {
        Handled::No
    }
    fn message(&mut self, _value: Value, _cx: &mut Cx) {}
    fn push(&mut self, _push: &Push, _cx: &mut Cx) {}
    fn response(&mut self, _tag: u64, _result: &ClientResult, _cx: &mut Cx) {}
    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCx) -> Option<(u16, u16)> {
        let hint = if self.directories {
            PROMPT_HINT_DIRECTORIES
        } else {
            PROMPT_HINT
        };
        let block = Block::default()
            .borders(Borders::ALL)
            .title(self.label.clone())
            .title_bottom(hint)
            .border_style(Style::default().fg(cx.theme.blue));
        let inner = block.inner(area);
        block
            .style(Style::default().fg(cx.theme.fg).bg(cx.theme.bg_alt))
            .render(area, buf);
        if inner.width == 0 || inner.height == 0 {
            return None;
        }
        let row = Rect {
            x: inner.x,
            y: inner.y,
            width: inner.width,
            height: 1,
        };
        let cursor = render_input_row(&self.text, PROMPT_PLACEHOLDER, row, buf, cx.theme);

        if let Some(completion) = &self.completion {
            let available = inner.height.saturating_sub(1);
            let rows = (completion.rows() as u16).min(available);
            let list_area = Rect {
                x: inner.x,
                y: inner.y + 1,
                width: inner.width,
                height: rows,
            };
            completion.render(list_area, buf, cx.theme);
        }

        Some(cursor)
    }
}

pub(crate) struct ConfirmView {
    text: String,
    yes: Vec<Action>,
}

impl ConfirmView {
    pub(crate) fn new(text: String, yes: Vec<Action>) -> Self {
        ConfirmView { text, yes }
    }
}

impl View for ConfirmView {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "tui.confirm".to_string(),
            arg: Value::Null,
        }
    }
    fn title(&self) -> String {
        "Confirm".to_string()
    }
    fn capture(&self) -> Capture {
        Capture::Normal
    }
    fn open(&mut self, _cx: &mut Cx) {}
    fn close(&mut self, _cx: &mut Cx) {}
    fn input(&mut self, ev: &InputEvent, cx: &mut Cx) -> Handled {
        let InputEvent::Key { key } = ev else {
            return Handled::No;
        };
        match key.code {
            KeyCode::Char('y') | KeyCode::Enter => {
                let mut yes = std::mem::take(&mut self.yes);
                cx.act(Action::CloseWindow);
                for action in yes.drain(..) {
                    cx.act(action);
                }
                Handled::Yes
            }
            KeyCode::Char('n') | KeyCode::Esc => {
                cx.act(Action::CloseWindow);
                Handled::Yes
            }
            _ => Handled::No,
        }
    }
    fn command(&mut self, _id: &str, _cx: &mut Cx) -> Handled {
        Handled::No
    }
    fn message(&mut self, _value: Value, _cx: &mut Cx) {}
    fn push(&mut self, _push: &Push, _cx: &mut Cx) {}
    fn response(&mut self, _tag: u64, _result: &ClientResult, _cx: &mut Cx) {}
    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCx) -> Option<(u16, u16)> {
        let block = Block::default().borders(Borders::ALL).title("Confirm");
        let inner = block.inner(area);
        block
            .style(Style::default().fg(cx.theme.fg).bg(cx.theme.bg_alt))
            .render(area, buf);
        Paragraph::new(self.text.clone())
            .style(Style::default().fg(cx.theme.white))
            .render(inner, buf);
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{PROMPT_HINT, PROMPT_PLACEHOLDER, PickerView, PromptView, scroll_to_cursor};
    use crate::completion::{CompletionItem, CompletionList};
    use crate::theme::Theme;
    use crate::view::{Action, Cx, Handled, PickItem, RenderCx, View};
    use gakode_contracts::{Catalog, Overview};
    use gakode_core::{InputEvent, Key, KeyCode, Mods};
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    fn render_cx<'a>(theme: &'a Theme, overview: &'a Overview) -> RenderCx<'a> {
        RenderCx {
            theme,
            focused: true,
            overview,
            now: 0,
        }
    }

    fn text_at(buf: &Buffer, x: u16, y: u16, width: u16) -> String {
        (x..x + width)
            .map(|col| buf[(col, y)].symbol().to_string())
            .collect()
    }

    fn type_char(view: &mut PromptView, c: char) {
        let overview = Overview::default();
        let catalog = Catalog::default();
        let mut next_tag = 1u64;
        let mut cx = Cx::new(&overview, &catalog, None, &mut next_tag);
        view.input(
            &InputEvent::Key {
                key: Key {
                    code: KeyCode::Char(c),
                    mods: Mods::default(),
                },
            },
            &mut cx,
        );
    }

    fn filtered_labels(items: &[(&str, &str)], filter: &str) -> Vec<String> {
        let mut view = PickerView::new("Switch project".to_string(), pick_items(items));
        view.filter = filter.to_string();
        view.matching()
            .into_iter()
            .map(|i| view.items[i].label.clone())
            .collect()
    }

    fn pick_items(items: &[(&str, &str)]) -> Vec<PickItem> {
        items
            .iter()
            .map(|(label, detail)| PickItem {
                label: label.to_string(),
                detail: detail.to_string(),
                actions: Vec::new(),
            })
            .collect()
    }

    #[test]
    fn picker_matches_characters_in_order_ignoring_case() {
        let items = [("emacs-flake", ""), ("Gakode", ""), ("dotfiles", "")];
        assert_eq!(filtered_labels(&items, "gkd"), ["Gakode"]);
        assert_eq!(filtered_labels(&items, "EFL"), ["emacs-flake"]);
        assert!(filtered_labels(&items, "dkg").is_empty());
    }

    #[test]
    fn picker_lists_the_tightest_label_match_first_and_path_matches_last() {
        let items = [
            ("notes", "/home/me/api/notes"),
            ("a-pretty-idea", ""),
            ("my-api", ""),
            ("api-web", ""),
            ("api", ""),
        ];
        assert_eq!(
            filtered_labels(&items, "api"),
            ["api", "api-web", "my-api", "a-pretty-idea", "notes"]
        );
    }

    #[test]
    fn picker_paths_do_not_match_fuzzily() {
        let items = [("notes", "/home/me/Projects/notes")];
        assert!(filtered_labels(&items, "hmp").is_empty());
        assert_eq!(filtered_labels(&items, "projects/no"), ["notes"]);
    }

    #[test]
    fn picker_shows_the_typed_filter_above_the_matches() {
        let theme = Theme::default();
        let overview = Overview::default();
        let mut view = PickerView::new(
            "Switch project".to_string(),
            pick_items(&[("dotfiles", ""), ("gakode", "")]),
        );
        let area = Rect::new(0, 0, 30, 5);
        let mut buf = Buffer::empty(area);
        let cursor = view.render(area, &mut buf, &render_cx(&theme, &overview));
        assert_eq!(text_at(&buf, 1, 1, 16), "> type to filter");
        assert_eq!(text_at(&buf, 1, 2, 8), "dotfiles");
        assert_eq!(cursor, Some((3, 1)));

        view.filter = "gkd".to_string();
        let mut buf = Buffer::empty(area);
        let cursor = view.render(area, &mut buf, &render_cx(&theme, &overview));
        assert_eq!(text_at(&buf, 1, 1, 6), "> gkd ");
        assert_eq!(text_at(&buf, 1, 2, 6), "gakode");
        assert_eq!(cursor, Some((6, 1)));
    }

    #[test]
    fn picker_keeps_the_selection_visible_in_a_list_longer_than_the_popup() {
        let theme = Theme::default();
        let overview = Overview::default();
        let labels: Vec<String> = (0..10).map(|i| format!("proj-{i}")).collect();
        let items: Vec<(&str, &str)> = labels.iter().map(|l| (l.as_str(), "")).collect();
        let mut view = PickerView::new("Discover projects".to_string(), pick_items(&items));
        view.selected = 9;
        let area = Rect::new(0, 0, 30, 5);
        let mut buf = Buffer::empty(area);
        view.render(area, &mut buf, &render_cx(&theme, &overview));
        assert_eq!(text_at(&buf, 1, 3, 6), "proj-9");
    }

    #[test]
    fn scroll_to_cursor_keeps_the_end_of_text_too_wide_to_fit() {
        let (visible, cursor) = scroll_to_cursor("abcdefghij", 4);
        assert_eq!(visible, "ghij");
        assert_eq!(cursor, 4);
    }

    #[test]
    fn prompt_shows_marker_placeholder_and_hint_when_empty() {
        let theme = Theme::default();
        let overview = Overview::default();
        let mut view = PromptView::new(
            "Add project directory (absolute path)".to_string(),
            String::new(),
            Box::new(|_| Vec::new()),
        );
        let area = Rect::new(0, 0, 30, 3);
        let mut buf = Buffer::empty(area);
        let cursor = view.render(area, &mut buf, &render_cx(&theme, &overview));

        assert_eq!(text_at(&buf, 1, 1, 2), "> ");
        assert_eq!(
            text_at(&buf, 3, 1, PROMPT_PLACEHOLDER.len() as u16),
            PROMPT_PLACEHOLDER
        );
        assert_eq!(cursor, Some((3, 1)));

        let bottom = text_at(&buf, 0, 2, area.width);
        assert!(bottom.contains("RET: confirm"));
        assert!(bottom.contains("ESC: cancel"));
        assert_eq!(PROMPT_HINT, " RET: confirm  ESC: cancel ");
    }

    #[test]
    fn prompt_cursor_counts_display_width_not_characters() {
        let theme = Theme::default();
        let overview = Overview::default();
        let mut view =
            PromptView::new("Label".to_string(), String::new(), Box::new(|_| Vec::new()));
        for c in ['a', 'b', '\u{3042}'] {
            type_char(&mut view, c);
        }
        let area = Rect::new(0, 0, 30, 3);
        let mut buf = Buffer::empty(area);
        let cursor = view.render(area, &mut buf, &render_cx(&theme, &overview));

        assert_eq!(text_at(&buf, 3, 1, 1), "a");
        assert_eq!(text_at(&buf, 4, 1, 1), "b");
        assert_eq!(text_at(&buf, 5, 1, 1), "\u{3042}");
        assert_eq!(
            text_at(&buf, 6, 1, 1),
            " ",
            "the wide grapheme's second cell is blank"
        );
        // marker (2) + "ab" (2) + the double-width grapheme (2)
        assert_eq!(cursor, Some((7, 1)));
    }

    #[test]
    fn long_text_scrolls_so_the_end_and_cursor_stay_visible() {
        let theme = Theme::default();
        let overview = Overview::default();
        let mut view =
            PromptView::new("Label".to_string(), String::new(), Box::new(|_| Vec::new()));
        let path = "/home/merrinx/Projects/workspace/platform";
        for c in path.chars() {
            type_char(&mut view, c);
        }
        // inner width 18, minus the 2-wide marker leaves 16 columns for text, one of
        // which is reserved for the cursor.
        let area = Rect::new(0, 0, 20, 3);
        let mut buf = Buffer::empty(area);
        let cursor = view.render(area, &mut buf, &render_cx(&theme, &overview));

        assert_eq!(text_at(&buf, 3, 1, 15), &path[path.len() - 15..]);
        assert_eq!(cursor, Some((18, 1)));
    }

    #[test]
    fn text_exactly_filling_the_text_width_still_scrolls_for_the_cursor() {
        let theme = Theme::default();
        let overview = Overview::default();
        let mut view =
            PromptView::new("Label".to_string(), String::new(), Box::new(|_| Vec::new()));
        let text = "0123456789abcdef";
        for c in text.chars() {
            type_char(&mut view, c);
        }
        // Same 16 columns of text width as above: the text exactly fills it, so the
        // reserved cursor column still has to drop its first character.
        let area = Rect::new(0, 0, 20, 3);
        let mut buf = Buffer::empty(area);
        let cursor = view.render(area, &mut buf, &render_cx(&theme, &overview));

        assert_eq!(text_at(&buf, 3, 1, 15), &text[1..]);
        assert_eq!(cursor, Some((18, 1)));
    }

    #[test]
    fn very_narrow_popup_keeps_the_cursor_inside_the_border_without_panicking() {
        let theme = Theme::default();
        let overview = Overview::default();
        let mut view =
            PromptView::new("Label".to_string(), String::new(), Box::new(|_| Vec::new()));
        type_char(&mut view, 'a');
        // Inner area is a single column, too narrow for the 2-wide marker.
        let area = Rect::new(0, 0, 3, 3);
        let mut buf = Buffer::empty(area);
        let cursor = view.render(area, &mut buf, &render_cx(&theme, &overview));

        assert_eq!(cursor, Some((1, 1)));
    }

    #[test]
    fn render_returns_none_when_the_inner_area_has_no_room() {
        let theme = Theme::default();
        let overview = Overview::default();
        let mut view =
            PromptView::new("Label".to_string(), String::new(), Box::new(|_| Vec::new()));
        let area = Rect::new(0, 0, 2, 2);
        let mut buf = Buffer::empty(area);
        assert_eq!(
            view.render(area, &mut buf, &render_cx(&theme, &overview)),
            None
        );
    }

    #[test]
    fn paste_appends_text_without_control_characters_on_one_line() {
        let overview = Overview::default();
        let catalog = Catalog::default();
        let mut next_tag = 1u64;
        let mut cx = Cx::new(&overview, &catalog, None, &mut next_tag);
        let mut view =
            PromptView::new("Label".to_string(), String::new(), Box::new(|_| Vec::new()));

        let handled = view.input(
            &InputEvent::Paste {
                text: "a\nb\tc".to_string(),
            },
            &mut cx,
        );

        assert_eq!(handled, Handled::Yes);
        assert_eq!(view.text, "abc");
    }

    #[test]
    fn enter_passes_the_full_typed_text_to_run() {
        let received: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let received_for_run = received.clone();
        let mut view = PromptView::new(
            "Label".to_string(),
            String::new(),
            Box::new(move |text| {
                *received_for_run.lock().unwrap() = Some(text);
                Vec::new()
            }),
        );
        for c in "hello".chars() {
            type_char(&mut view, c);
        }

        let overview = Overview::default();
        let catalog = Catalog::default();
        let mut next_tag = 1u64;
        let mut cx = Cx::new(&overview, &catalog, None, &mut next_tag);
        view.input(
            &InputEvent::Key {
                key: Key {
                    code: KeyCode::Enter,
                    mods: Mods::default(),
                },
            },
            &mut cx,
        );

        assert_eq!(received.lock().unwrap().as_deref(), Some("hello"));
        assert!(matches!(cx.actions.first(), Some(Action::CloseWindow)));
    }

    fn unique_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "gakode-tui-floats-test-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn noop_run() -> Box<dyn FnOnce(String) -> Vec<Action> + Send> {
        Box::new(|_| Vec::new())
    }

    fn type_str(view: &mut PromptView, s: &str) {
        for c in s.chars() {
            type_char(view, c);
        }
    }

    fn press_key(view: &mut PromptView, code: KeyCode, mods: Mods) -> (Handled, Vec<Action>) {
        let overview = Overview::default();
        let catalog = Catalog::default();
        let mut next_tag = 1u64;
        let mut cx = Cx::new(&overview, &catalog, None, &mut next_tag);
        let handled = view.input(
            &InputEvent::Key {
                key: Key { code, mods },
            },
            &mut cx,
        );
        (handled, cx.actions)
    }

    fn ctrl(c: char) -> (KeyCode, Mods) {
        (
            KeyCode::Char(c),
            Mods {
                ctrl: true,
                ..Mods::default()
            },
        )
    }

    #[test]
    fn tab_with_a_single_directory_match_inserts_it_directly() {
        let base = unique_dir("single-match");
        std::fs::create_dir_all(base.join("onlyone")).unwrap();
        let mut view = PromptView::with_directories("Label".to_string(), noop_run());
        type_str(&mut view, &format!("{}/", base.display()));

        let (_, actions) = press_key(&mut view, KeyCode::Tab, Mods::default());

        assert_eq!(view.text, format!("{}/onlyone/", base.display()));
        assert!(view.completion.is_none());
        assert!(actions.is_empty());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn tab_with_several_directory_matches_opens_a_list() {
        let base = unique_dir("several-matches");
        std::fs::create_dir_all(base.join("alpha")).unwrap();
        std::fs::create_dir_all(base.join("alphabet")).unwrap();
        let mut view = PromptView::with_directories("Label".to_string(), noop_run());
        type_str(&mut view, &format!("{}/al", base.display()));

        press_key(&mut view, KeyCode::Tab, Mods::default());

        let completion = view.completion.as_ref().expect("list should be open");
        assert_eq!(completion.selected().label, "alpha/");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn down_up_and_c_n_c_p_move_the_selection() {
        let base = unique_dir("move-selection");
        std::fs::create_dir_all(base.join("alpha")).unwrap();
        std::fs::create_dir_all(base.join("alphabet")).unwrap();
        let mut view = PromptView::with_directories("Label".to_string(), noop_run());
        type_str(&mut view, &format!("{}/al", base.display()));
        press_key(&mut view, KeyCode::Tab, Mods::default());

        press_key(&mut view, KeyCode::Down, Mods::default());
        assert_eq!(
            view.completion.as_ref().unwrap().selected().label,
            "alphabet/"
        );

        let (code, mods) = ctrl('p');
        press_key(&mut view, code, mods);
        assert_eq!(view.completion.as_ref().unwrap().selected().label, "alpha/");

        let (code, mods) = ctrl('n');
        press_key(&mut view, code, mods);
        assert_eq!(
            view.completion.as_ref().unwrap().selected().label,
            "alphabet/"
        );

        press_key(&mut view, KeyCode::Up, Mods::default());
        assert_eq!(view.completion.as_ref().unwrap().selected().label, "alpha/");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn tab_accepts_the_selection_without_submitting_then_enter_submits() {
        let base = unique_dir("accept-then-submit");
        std::fs::create_dir_all(base.join("alpha")).unwrap();
        std::fs::create_dir_all(base.join("alphabet")).unwrap();
        let received: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let received_for_run = received.clone();
        let mut view = PromptView::with_directories(
            "Label".to_string(),
            Box::new(move |text| {
                *received_for_run.lock().unwrap() = Some(text);
                Vec::new()
            }),
        );
        type_str(&mut view, &format!("{}/al", base.display()));
        press_key(&mut view, KeyCode::Tab, Mods::default());

        let (_, accept_actions) = press_key(&mut view, KeyCode::Tab, Mods::default());
        assert!(view.completion.is_none());
        assert!(
            !accept_actions
                .iter()
                .any(|a| matches!(a, Action::CloseWindow)),
            "accepting a completion must not submit the prompt"
        );
        let expected = format!("{}/alpha/", base.display());
        assert_eq!(view.text, expected);

        let (_, submit_actions) = press_key(&mut view, KeyCode::Enter, Mods::default());
        assert_eq!(received.lock().unwrap().as_deref(), Some(expected.as_str()));
        assert!(matches!(submit_actions.first(), Some(Action::CloseWindow)));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn esc_closes_only_the_list_first_then_closes_the_window() {
        let base = unique_dir("esc-twice");
        std::fs::create_dir_all(base.join("alpha")).unwrap();
        std::fs::create_dir_all(base.join("alphabet")).unwrap();
        let mut view = PromptView::with_directories("Label".to_string(), noop_run());
        let typed = format!("{}/al", base.display());
        type_str(&mut view, &typed);
        press_key(&mut view, KeyCode::Tab, Mods::default());
        assert!(view.completion.is_some());

        let (_, first_esc) = press_key(&mut view, KeyCode::Esc, Mods::default());
        assert!(view.completion.is_none());
        assert!(first_esc.is_empty());
        assert_eq!(view.text, typed);

        let (_, second_esc) = press_key(&mut view, KeyCode::Esc, Mods::default());
        assert!(matches!(second_esc.first(), Some(Action::CloseWindow)));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn typing_that_matches_nothing_closes_the_list_without_a_notice() {
        let base = unique_dir("narrow-to-nothing");
        std::fs::create_dir_all(base.join("alpha")).unwrap();
        std::fs::create_dir_all(base.join("alphabet")).unwrap();
        let mut view = PromptView::with_directories("Label".to_string(), noop_run());
        type_str(&mut view, &format!("{}/al", base.display()));
        press_key(&mut view, KeyCode::Tab, Mods::default());
        assert!(view.completion.is_some());

        let (_, actions) = press_key(&mut view, KeyCode::Char('z'), Mods::default());

        assert!(view.completion.is_none());
        assert!(
            actions.is_empty(),
            "narrowing to nothing must not show a notice"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn tab_with_no_matches_shows_a_notice() {
        let base = unique_dir("no-match");
        let mut view = PromptView::with_directories("Label".to_string(), noop_run());
        type_str(&mut view, &format!("{}/nope", base.display()));

        let (_, actions) = press_key(&mut view, KeyCode::Tab, Mods::default());

        assert!(view.completion.is_none());
        assert!(
            actions
                .iter()
                .any(|a| matches!(a, Action::Notice { text, .. } if text == "No completions"))
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn an_ordinary_prompt_still_ignores_tab() {
        let mut view = PromptView::new("Label".to_string(), String::new(), noop_run());
        type_str(&mut view, "abc");

        let (handled, actions) = press_key(&mut view, KeyCode::Tab, Mods::default());

        assert_eq!(handled, Handled::No);
        assert_eq!(view.text, "abc");
        assert!(actions.is_empty());
    }

    #[test]
    fn a_directory_prompt_mentions_tab_in_its_bottom_hint() {
        let theme = Theme::default();
        let overview = Overview::default();
        let mut view = PromptView::with_directories("Label".to_string(), noop_run());
        let area = Rect::new(0, 0, 40, 3);
        let mut buf = Buffer::empty(area);
        view.render(area, &mut buf, &render_cx(&theme, &overview));

        let bottom = text_at(&buf, 0, 2, area.width);
        assert!(bottom.contains("TAB: complete"));
    }

    #[test]
    fn directory_completion_list_renders_right_below_the_input_row_with_no_gap() {
        let theme = Theme::default();
        let overview = Overview::default();
        let mut view = PromptView::with_directories("Label".to_string(), noop_run());
        view.completion = CompletionList::new(vec![
            CompletionItem {
                label: "one/".into(),
                detail: String::new(),
                insert: "/one/".into(),
            },
            CompletionItem {
                label: "two/".into(),
                detail: String::new(),
                insert: "/two/".into(),
            },
        ]);
        // Area tall enough to leave room below the two rows the list actually uses;
        // that room must stay empty instead of the list sinking to the bottom of it.
        let area = Rect::new(0, 0, 20, 8);
        let mut buf = Buffer::empty(area);
        view.render(area, &mut buf, &render_cx(&theme, &overview));

        assert_eq!(text_at(&buf, 1, 1, 2), "> ");
        assert_eq!(text_at(&buf, 1, 2, 3), "one");
        assert_eq!(text_at(&buf, 1, 3, 3), "two");
        assert_eq!(
            text_at(&buf, 1, 4, 3),
            "   ",
            "no list row below the two items"
        );
    }

    #[test]
    fn directory_completion_list_does_not_panic_in_a_tiny_area() {
        let theme = Theme::default();
        let overview = Overview::default();
        let mut view = PromptView::with_directories("Label".to_string(), noop_run());
        view.completion = CompletionList::new(vec![CompletionItem {
            label: "one/".into(),
            detail: String::new(),
            insert: "/one/".into(),
        }]);
        let area = Rect::new(0, 0, 3, 3);
        let mut buf = Buffer::empty(area);
        let cursor = view.render(area, &mut buf, &render_cx(&theme, &overview));

        assert_eq!(cursor, Some((1, 1)));
    }

    #[test]
    fn tab_on_empty_text_lists_home_then_typing_narrows_it() {
        let home = unique_dir("home-empty");
        std::fs::create_dir_all(home.join("alpha")).unwrap();
        std::fs::create_dir_all(home.join("alphabet")).unwrap();
        std::fs::create_dir_all(home.join("beta")).unwrap();
        let mut view = PromptView::with_directories("Label".to_string(), noop_run());
        view.home = Some(home.clone());

        press_key(&mut view, KeyCode::Tab, Mods::default());
        assert_eq!(view.text, format!("{}/", home.display()));
        assert_eq!(
            view.completion
                .as_ref()
                .expect("list should be open")
                .rows(),
            3
        );

        type_char(&mut view, 'a');
        assert_eq!(
            view.completion
                .as_ref()
                .expect("list should still be open")
                .rows(),
            2,
            "typing a letter right after TAB on empty text must narrow, not close"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn tab_on_a_bare_tilde_lists_home_then_typing_narrows_it() {
        let home = unique_dir("home-tilde");
        std::fs::create_dir_all(home.join("alpha")).unwrap();
        std::fs::create_dir_all(home.join("alphabet")).unwrap();
        std::fs::create_dir_all(home.join("beta")).unwrap();
        let mut view = PromptView::with_directories("Label".to_string(), noop_run());
        view.home = Some(home.clone());
        view.text = "~".to_string();

        press_key(&mut view, KeyCode::Tab, Mods::default());
        assert_eq!(view.text, format!("{}/", home.display()));
        assert_eq!(
            view.completion
                .as_ref()
                .expect("list should be open")
                .rows(),
            3
        );

        type_char(&mut view, 'a');
        assert_eq!(
            view.completion
                .as_ref()
                .expect("list should still be open")
                .rows(),
            2,
            "typing a letter right after TAB on a bare tilde must narrow, not close"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn tab_on_empty_text_without_a_known_home_shows_a_notice_and_leaves_text_alone() {
        let mut view = PromptView::with_directories("Label".to_string(), noop_run());
        view.home = None;

        let (_, actions) = press_key(&mut view, KeyCode::Tab, Mods::default());

        assert_eq!(view.text, "");
        assert!(view.completion.is_none());
        assert!(
            actions
                .iter()
                .any(|a| matches!(a, Action::Notice { text, .. } if text == "No completions"))
        );
    }

    #[test]
    fn a_shifted_underscore_narrows_the_list_without_closing_it() {
        let base = unique_dir("shift-underscore");
        std::fs::create_dir_all(base.join("foo_bar")).unwrap();
        std::fs::create_dir_all(base.join("foo_baz")).unwrap();
        std::fs::create_dir_all(base.join("food")).unwrap();
        let mut view = PromptView::with_directories("Label".to_string(), noop_run());
        type_str(&mut view, &format!("{}/foo", base.display()));
        press_key(&mut view, KeyCode::Tab, Mods::default());
        assert_eq!(view.completion.as_ref().expect("list open").rows(), 3);

        let (handled, _) = press_key(
            &mut view,
            KeyCode::Char('_'),
            Mods {
                shift: true,
                ..Mods::default()
            },
        );

        assert_eq!(handled, Handled::Yes);
        assert_eq!(
            view.completion
                .as_ref()
                .expect("list should still be open")
                .rows(),
            2,
            "a shifted '_' must narrow the list, not close it"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_shifted_backspace_widens_the_list_without_closing_it() {
        let base = unique_dir("shift-backspace");
        std::fs::create_dir_all(base.join("foo_bar")).unwrap();
        std::fs::create_dir_all(base.join("foo_baz")).unwrap();
        std::fs::create_dir_all(base.join("food")).unwrap();
        let mut view = PromptView::with_directories("Label".to_string(), noop_run());
        type_str(&mut view, &format!("{}/foo_", base.display()));
        press_key(&mut view, KeyCode::Tab, Mods::default());
        assert_eq!(view.completion.as_ref().expect("list open").rows(), 2);

        let (handled, _) = press_key(
            &mut view,
            KeyCode::Backspace,
            Mods {
                shift: true,
                ..Mods::default()
            },
        );

        assert_eq!(handled, Handled::Yes);
        assert_eq!(
            view.completion
                .as_ref()
                .expect("list should still be open")
                .rows(),
            3,
            "a shifted Backspace must widen the list, not close it"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn paste_closes_the_directory_list() {
        let base = unique_dir("paste-closes-list");
        std::fs::create_dir_all(base.join("alpha")).unwrap();
        std::fs::create_dir_all(base.join("alphabet")).unwrap();
        let mut view = PromptView::with_directories("Label".to_string(), noop_run());
        type_str(&mut view, &format!("{}/al", base.display()));
        press_key(&mut view, KeyCode::Tab, Mods::default());
        assert!(view.completion.is_some());

        let overview = Overview::default();
        let catalog = Catalog::default();
        let mut next_tag = 1u64;
        let mut cx = Cx::new(&overview, &catalog, None, &mut next_tag);
        let handled = view.input(
            &InputEvent::Paste {
                text: "x".to_string(),
            },
            &mut cx,
        );

        assert_eq!(handled, Handled::Yes);
        assert!(view.completion.is_none());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn backspace_narrows_then_widens_the_list_and_keeps_it_open() {
        let base = unique_dir("backspace-narrow-widen");
        std::fs::create_dir_all(base.join("alpha")).unwrap();
        std::fs::create_dir_all(base.join("alphabet")).unwrap();
        std::fs::create_dir_all(base.join("beta")).unwrap();
        let mut view = PromptView::with_directories("Label".to_string(), noop_run());
        type_str(&mut view, &format!("{}/al", base.display()));
        press_key(&mut view, KeyCode::Tab, Mods::default());
        assert_eq!(
            view.completion.as_ref().expect("list open").rows(),
            2,
            "'al' matches alpha and alphabet"
        );

        press_key(&mut view, KeyCode::Backspace, Mods::default());
        assert_eq!(
            view.completion.as_ref().expect("list open").rows(),
            2,
            "'a' still matches only alpha and alphabet"
        );

        press_key(&mut view, KeyCode::Backspace, Mods::default());
        assert_eq!(
            view.completion
                .as_ref()
                .expect("list should still be open")
                .rows(),
            3,
            "backspacing back to an empty prefix widens to all three"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn enter_accepts_the_selection_without_submitting() {
        let base = unique_dir("enter-accepts");
        std::fs::create_dir_all(base.join("alpha")).unwrap();
        std::fs::create_dir_all(base.join("alphabet")).unwrap();
        let received: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let received_for_run = received.clone();
        let mut view = PromptView::with_directories(
            "Label".to_string(),
            Box::new(move |text| {
                *received_for_run.lock().unwrap() = Some(text);
                Vec::new()
            }),
        );
        type_str(&mut view, &format!("{}/al", base.display()));
        press_key(&mut view, KeyCode::Tab, Mods::default());

        let (_, actions) = press_key(&mut view, KeyCode::Enter, Mods::default());

        assert!(view.completion.is_none());
        assert!(
            !actions.iter().any(|a| matches!(a, Action::CloseWindow)),
            "RET must accept the selection, not submit the prompt"
        );
        assert_eq!(view.text, format!("{}/alpha/", base.display()));
        assert!(
            received.lock().unwrap().is_none(),
            "run must not have been called yet"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn narrowing_does_not_read_the_directory_again() {
        let base = unique_dir("no-reread");
        std::fs::create_dir_all(base.join("alpha")).unwrap();
        std::fs::create_dir_all(base.join("alphabet")).unwrap();
        let mut view = PromptView::with_directories("Label".to_string(), noop_run());
        type_str(&mut view, &format!("{}/a", base.display()));
        press_key(&mut view, KeyCode::Tab, Mods::default());
        assert_eq!(view.completion.as_ref().expect("list open").rows(), 2);

        // Added to disk after the TAB read the directory; a re-read while narrowing
        // would pick this up too, since it also starts with "al".
        std::fs::create_dir_all(base.join("alz")).unwrap();

        type_char(&mut view, 'l');

        assert_eq!(
            view.completion
                .as_ref()
                .expect("list should still be open")
                .rows(),
            2,
            "narrowing must filter the cached entries, not re-read the directory"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn typing_a_slash_closes_the_list_instead_of_reading_a_new_directory() {
        let base = unique_dir("slash-closes");
        std::fs::create_dir_all(base.join("alpha")).unwrap();
        std::fs::create_dir_all(base.join("alphabet")).unwrap();
        let mut view = PromptView::with_directories("Label".to_string(), noop_run());
        type_str(&mut view, &format!("{}/al", base.display()));
        press_key(&mut view, KeyCode::Tab, Mods::default());
        assert!(view.completion.is_some());

        type_char(&mut view, '/');

        assert!(
            view.completion.is_none(),
            "moving into a different directory must close the list, not read it"
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}
