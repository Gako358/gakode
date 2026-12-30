use gakode_contracts::{AttentionBody, ClientRequest, Decision, Overview, Push};
use gakode_core::{AttentionId, ChatId, InputEvent, KeyCode, sanitize};
use gakode_tui::{Action, Capture, Cx, Handled, PickItem, Place, RenderCx, Then, View, ViewSpec};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Paragraph, Widget},
};
use serde_json::Value;

use crate::rows::{
    OverviewRow, StateKind, build_rows, chat_state_kind, format_cost, format_project_state,
    format_state, format_tokens, mcp_failure_badge, project_state_kind,
};

pub struct OverviewView {
    selected: usize,
}

pub fn create(_arg: &Value) -> Box<dyn View> {
    Box::new(OverviewView { selected: 0 })
}

fn attention_count(overview: &Overview, chat: &ChatId) -> usize {
    overview
        .attention
        .iter()
        .filter(|a| a.chat == *chat)
        .count()
}

fn state_color(theme: &gakode_tui::Theme, kind: StateKind) -> ratatui::style::Color {
    match kind {
        StateKind::Waiting => theme.yellow,
        StateKind::Failed => theme.red,
        StateKind::Running => theme.cyan,
        StateKind::Idle => theme.muted,
    }
}

impl View for OverviewView {
    fn spec(&self) -> ViewSpec {
        ViewSpec::overview()
    }

    fn title(&self) -> String {
        "Overview".into()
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
        if key.mods.ctrl || key.mods.alt || key.mods.logo {
            return Handled::No;
        }
        let rows = build_rows(cx.overview());
        match &key.code {
            KeyCode::Char('j') => {
                if self.selected + 1 < rows.len() {
                    self.selected += 1;
                }
                Handled::Yes
            }
            KeyCode::Char('k') => {
                self.selected = self.selected.saturating_sub(1);
                Handled::Yes
            }
            KeyCode::Enter => {
                if let Some(row) = rows.get(self.selected) {
                    let spec = match row {
                        OverviewRow::Project(p) => ViewSpec::project(&p.id),
                        OverviewRow::Chat { chat, .. } => ViewSpec::chat(&chat.id),
                    };
                    cx.act(Action::Open {
                        spec,
                        place: Place::Current,
                    });
                }
                Handled::Yes
            }
            KeyCode::Char('a') => {
                if let Some(id) = self.approval_id(&rows, cx) {
                    cx.request(ClientRequest::Decide {
                        id,
                        decision: Decision::Allow,
                    });
                }
                Handled::Yes
            }
            KeyCode::Char('d') => {
                if let Some(id) = self.approval_id(&rows, cx) {
                    cx.request(ClientRequest::Decide {
                        id,
                        decision: Decision::Deny { reason: None },
                    });
                }
                Handled::Yes
            }
            KeyCode::Char('A') => {
                if let Some((id, options, allow_freeform)) = self.question_info(&rows, cx) {
                    if options.is_empty() {
                        cx.act(Action::Prompt {
                            label: "Answer".into(),
                            initial: String::new(),
                            run: Box::new(move |text| {
                                vec![Action::Request {
                                    req: ClientRequest::Decide {
                                        id: id.clone(),
                                        decision: Decision::Answer { text },
                                    },
                                    then: Then::Nothing,
                                }]
                            }),
                        });
                    } else {
                        let mut items: Vec<PickItem> = options
                            .iter()
                            .map(|o| {
                                let id = id.clone();
                                let label = o.label.clone();
                                PickItem {
                                    label: sanitize(&o.label).into_owned(),
                                    detail: o.description.clone().unwrap_or_default(),
                                    actions: vec![Action::Request {
                                        req: ClientRequest::Decide {
                                            id,
                                            decision: Decision::Answer { text: label },
                                        },
                                        then: Then::Nothing,
                                    }],
                                }
                            })
                            .collect();
                        if allow_freeform {
                            let id = id.clone();
                            items.push(PickItem {
                                label: "Type your own answer".into(),
                                detail: String::new(),
                                actions: vec![Action::Prompt {
                                    label: "Answer".into(),
                                    initial: String::new(),
                                    run: Box::new(move |text| {
                                        vec![Action::Request {
                                            req: ClientRequest::Decide {
                                                id,
                                                decision: Decision::Answer { text },
                                            },
                                            then: Then::Nothing,
                                        }]
                                    }),
                                }],
                            });
                        }
                        cx.act(Action::Pick {
                            title: "Answer".into(),
                            items,
                        });
                    }
                }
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

    fn response(&mut self, _tag: u64, _result: &gakode_contracts::ClientResult, _cx: &mut Cx) {}

    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCx) -> Option<(u16, u16)> {
        let rows = build_rows(cx.overview);
        let theme = cx.theme;
        if rows.is_empty() {
            Paragraph::new(Line::styled(
                "no projects yet: SPC p r adds one, SPC p d finds them",
                Style::default().fg(theme.muted),
            ))
            .render(area, buf);
            return None;
        }
        let lines: Vec<Line> = rows
            .iter()
            .enumerate()
            .map(|(i, row)| {
                let selected = i == self.selected;
                let marker_style = if selected {
                    Style::default()
                        .fg(theme.white)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(theme.fg)
                };
                let mut spans = vec![Span::styled(
                    if selected { "> " } else { "  " },
                    marker_style,
                )];
                match row {
                    OverviewRow::Project(p) => {
                        let kind = project_state_kind(&p.state);
                        let mut state_text = format_project_state(&p.state);
                        if let gakode_contracts::ProjectState::Starting { since, .. } = &p.state {
                            let elapsed = cx.now.saturating_sub(*since) / 1000;
                            state_text = format!("{state_text} ({elapsed}s)");
                        }
                        spans.push(Span::styled(
                            sanitize(&p.name).into_owned(),
                            Style::default().fg(theme.blue).add_modifier(Modifier::BOLD),
                        ));
                        spans.push(Span::raw(format!(" [{state_text}] ")));
                        spans.push(Span::styled(
                            if p.jailed { "jailed" } else { "unjailed" },
                            Style::default().fg(theme.muted),
                        ));
                        let badge = mcp_failure_badge(&p.mcp);
                        if !badge.is_empty() {
                            spans.push(Span::styled(badge, Style::default().fg(theme.red)));
                        }
                        let _ = kind;
                    }
                    OverviewRow::Chat { chat, depth } => {
                        spans.push(Span::raw("  ".repeat(*depth as usize + 1)));
                        spans.push(Span::styled(
                            sanitize(&chat.title).into_owned(),
                            Style::default().fg(theme.fg),
                        ));
                        spans.push(Span::raw(" "));
                        spans.push(Span::styled(
                            format_state(&chat.state),
                            Style::default().fg(state_color(theme, chat_state_kind(&chat.state))),
                        ));
                        spans.push(Span::raw(format!(
                            " {}/{} {} {}",
                            chat.tasks_done,
                            chat.tasks_total,
                            format_tokens(&chat.usage, chat.context_percent),
                            format_cost(chat.cost_usd, chat.cost_estimated),
                        )));
                        let waiting = attention_count(cx.overview, &chat.id);
                        if waiting > 1 {
                            spans.push(Span::styled(
                                format!(" ({waiting} waiting)"),
                                Style::default()
                                    .fg(theme.yellow)
                                    .add_modifier(Modifier::BOLD),
                            ));
                        }
                    }
                }
                Line::from(spans)
            })
            .collect();
        Paragraph::new(lines).render(area, buf);
        None
    }
}

impl OverviewView {
    fn selected_chat<'a>(
        &self,
        rows: &'a [OverviewRow],
    ) -> Option<&'a gakode_contracts::ChatSummary> {
        match rows.get(self.selected)? {
            OverviewRow::Chat { chat, .. } => Some(chat),
            OverviewRow::Project(_) => None,
        }
    }

    fn approval_id(&self, rows: &[OverviewRow], cx: &Cx) -> Option<AttentionId> {
        let chat = self.selected_chat(rows)?;
        cx.overview()
            .attention
            .iter()
            .find(|a| a.chat == chat.id && matches!(a.body, AttentionBody::Approval { .. }))
            .map(|a| a.id.clone())
    }

    fn question_info(
        &self,
        rows: &[OverviewRow],
        cx: &Cx,
    ) -> Option<(AttentionId, Vec<gakode_contracts::QuestionOption>, bool)> {
        let chat = self.selected_chat(rows)?;
        let item = cx
            .overview()
            .attention
            .iter()
            .find(|a| a.chat == chat.id && matches!(a.body, AttentionBody::Question { .. }))?;
        let AttentionBody::Question {
            options,
            allow_freeform,
            ..
        } = &item.body
        else {
            return None;
        };
        Some((item.id.clone(), options.clone(), *allow_freeform))
    }
}
