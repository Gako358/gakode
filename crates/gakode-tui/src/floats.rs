use gakode_contracts::{ClientResult, Push};
use gakode_core::{InputEvent, KeyCode};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, List, ListItem, ListState, Paragraph, StatefulWidget, Widget,
};
use serde_json::Value;

use crate::view::{Action, Capture, Cx, Handled, PickItem, RenderCx, View, ViewSpec};

const PROMPT_MARKER: &str = "> ";
const PROMPT_PLACEHOLDER: &str = "type here";
const PROMPT_HINT: &str = " RET: confirm  ESC: cancel ";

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

    /// Indices of `items` matching the current filter (case-insensitive substring of the
    /// label or detail), in original order.
    fn matching(&self) -> Vec<usize> {
        if self.filter.is_empty() {
            return (0..self.items.len()).collect();
        }
        let needle = self.filter.to_lowercase();
        self.items
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                item.label.to_lowercase().contains(&needle)
                    || item.detail.to_lowercase().contains(&needle)
            })
            .map(|(i, _)| i)
            .collect()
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
        let title = if self.filter.is_empty() {
            self.title.clone()
        } else {
            format!("{} / {}", self.title, self.filter)
        };
        let block = Block::default().borders(Borders::ALL).title(title);
        let inner = block.inner(area);
        block
            .style(Style::default().fg(cx.theme.fg).bg(cx.theme.bg_alt))
            .render(area, buf);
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
        StatefulWidget::render(list, inner, buf, &mut state);
        None
    }
}

pub(crate) struct PromptView {
    label: String,
    text: String,
    run: Option<Box<dyn FnOnce(String) -> Vec<Action> + Send>>,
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
            InputEvent::Key { key } => match key.code {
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
            },
            InputEvent::Paste { text } => {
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
        let block = Block::default()
            .borders(Borders::ALL)
            .title(self.label.clone())
            .title_bottom(PROMPT_HINT)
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
        let row_style = Style::default().bg(cx.theme.line);
        buf.set_style(row, row_style);

        let marker_width = Span::raw(PROMPT_MARKER).width() as u16;
        buf.set_stringn(
            row.x,
            row.y,
            PROMPT_MARKER,
            row.width as usize,
            row_style.fg(cx.theme.white),
        );
        let text_x = row.x + marker_width.min(row.width);
        let text_width = row.width.saturating_sub(marker_width);
        let last_col = row.x + row.width - 1;

        if self.text.is_empty() {
            buf.set_stringn(
                text_x,
                row.y,
                PROMPT_PLACEHOLDER,
                text_width as usize,
                row_style.fg(cx.theme.muted),
            );
            return Some((text_x.min(last_col), row.y));
        }

        // One column is kept free of text so the cursor can sit right after it
        // instead of on the border.
        let text_render_width = text_width.saturating_sub(1);
        let (visible, cursor_offset) = scroll_to_cursor(&self.text, text_render_width);
        buf.set_stringn(
            text_x,
            row.y,
            &visible,
            text_render_width as usize,
            row_style.fg(cx.theme.white),
        );
        Some(((text_x + cursor_offset).min(last_col), row.y))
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
    use super::{PROMPT_HINT, PROMPT_PLACEHOLDER, PromptView, scroll_to_cursor};
    use crate::theme::Theme;
    use crate::view::{Action, Cx, Handled, RenderCx, View};
    use gakode_contracts::{Catalog, Overview};
    use gakode_core::{InputEvent, Key, KeyCode, Mods};
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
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
}
