use gakode_contracts::{ClientResult, Push};
use gakode_core::{InputEvent, KeyCode};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{
    Block, Borders, List, ListItem, ListState, Paragraph, StatefulWidget, Widget,
};
use serde_json::Value;

use crate::view::{Action, Capture, Cx, Handled, PickItem, RenderCx, View, ViewSpec};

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
        let InputEvent::Key { key } = ev else {
            return Handled::No;
        };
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
    fn command(&mut self, _id: &str, _cx: &mut Cx) -> Handled {
        Handled::No
    }
    fn message(&mut self, _value: Value, _cx: &mut Cx) {}
    fn push(&mut self, _push: &Push, _cx: &mut Cx) {}
    fn response(&mut self, _tag: u64, _result: &ClientResult, _cx: &mut Cx) {}
    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCx) -> Option<(u16, u16)> {
        let block = Block::default()
            .borders(Borders::ALL)
            .title(self.label.clone());
        let inner = block.inner(area);
        block
            .style(Style::default().fg(cx.theme.fg).bg(cx.theme.bg_alt))
            .render(area, buf);
        Paragraph::new(self.text.clone())
            .style(Style::default().fg(cx.theme.white))
            .render(inner, buf);
        Some((inner.x + self.text.chars().count() as u16, inner.y))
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
