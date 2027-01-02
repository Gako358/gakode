//! Header, rule, task list, progress, stop and waiting prompts above the input.

use gakode_contracts::{QueuedPrompt, TaskBoard, TaskStatus};

use crate::attachment::PendingImage;

use super::*;

#[derive(Default)]
pub(super) struct Footer {
    queue: Vec<QueuedPrompt>,
    tasks_open: bool,
    edit_tag: Option<u64>,
}

const QUEUE_CUT_CHARS: usize = 40;
const MAX_SHOWN_QUEUED: usize = 3;

/// Sanitized, single-line text: the one place queue and task text reach the screen. Task
/// subjects come from the agent and waiting prompts from the user, so bidirectional and
/// zero-width characters are escaped visibly rather than just dropped.
fn clean(text: &str) -> String {
    transcript::visible(text).replace(['\n', '\t'], " ")
}

fn cut(text: &str, max_chars: usize) -> String {
    let cleaned = clean(text);
    let mut chars = cleaned.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
}

fn static_media_type(media_type: &str) -> &'static str {
    match media_type {
        "image/png" => "image/png",
        "image/jpeg" => "image/jpeg",
        "image/gif" => "image/gif",
        "image/webp" => "image/webp",
        "image/bmp" => "image/bmp",
        _ => "image/*",
    }
}

fn mcp_spans(cx: &RenderCx, project: Option<&ProjectId>) -> Vec<Span<'static>> {
    let key = Span::styled("mcps:", Style::default().fg(cx.theme.comment));
    let value_style = Style::default()
        .fg(cx.theme.fg)
        .add_modifier(Modifier::BOLD);
    let mcp = project
        .and_then(|id| cx.overview.projects.iter().find(|p| &p.id == id))
        .map(|p| p.mcp.as_slice())
        .unwrap_or(&[]);
    if mcp.is_empty() {
        return vec![key, Span::styled("0", value_style)];
    }
    let failed = mcp.iter().filter(|s| !s.ok).count();
    let running = mcp.len() - failed;
    let mut spans = vec![key];
    match (failed, running) {
        (0, r) => spans.push(Span::styled(
            r.to_string(),
            Style::default().fg(cx.theme.green),
        )),
        (f, 0) => spans.push(Span::styled(
            f.to_string(),
            Style::default().fg(cx.theme.red),
        )),
        (f, r) => {
            spans.push(Span::styled(
                f.to_string(),
                Style::default().fg(cx.theme.red),
            ));
            spans.push(Span::raw("/"));
            spans.push(Span::styled(
                r.to_string(),
                Style::default().fg(cx.theme.green),
            ));
        }
    }
    spans
}

impl ChatView {
    fn task_board(&self) -> Option<&TaskBoard> {
        self.snapshot
            .as_ref()?
            .records
            .iter()
            .rev()
            .find_map(|record| match &record.body {
                LogBody::Tasks { board } => Some(board),
                _ => None,
            })
    }

    fn task_lines(&self, theme: &Theme) -> Vec<Line<'static>> {
        let Some(summary) = &self.summary else {
            return Vec::new();
        };
        let (done, total) = (summary.tasks_done, summary.tasks_total);
        if total == 0 {
            return Vec::new();
        }
        let prefix_style = Style::default()
            .fg(theme.operator)
            .add_modifier(Modifier::ITALIC);
        let counter = Span::styled(
            format!(" ({done}/{total})"),
            Style::default()
                .fg(theme.comment)
                .add_modifier(Modifier::ITALIC),
        );
        let Some(board) = self.task_board() else {
            return vec![Line::from(vec![
                Span::styled("Tasks", prefix_style),
                counter,
            ])];
        };
        let arrow = if self.footer.tasks_open { "⏷" } else { "⏵" };
        let active = board
            .active_summary
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let mut spans = Vec::new();
        match active {
            Some(text) => {
                spans.push(Span::styled(format!("{arrow} Task:"), prefix_style));
                spans.push(Span::raw(" "));
                spans.push(Span::styled(clean(text), Style::default().fg(theme.green)));
            }
            None => {
                let subject = board
                    .tasks
                    .iter()
                    .find(|t| t.status == TaskStatus::InProgress)
                    .map(|t| clean(&t.subject));
                spans.push(Span::styled(format!("{arrow} Tasks"), prefix_style));
                if let Some(subject) = subject {
                    spans.push(Span::raw(" "));
                    spans.push(Span::styled(subject, Style::default().fg(theme.green)));
                }
            }
        }
        spans.push(counter);
        let mut lines = vec![Line::from(spans)];
        if self.footer.tasks_open {
            for task in &board.tasks {
                let marker = if task.status == TaskStatus::Done {
                    "[x]"
                } else {
                    "[ ]"
                };
                let style = match task.status {
                    TaskStatus::Done => Style::default()
                        .fg(theme.comment)
                        .add_modifier(Modifier::CROSSED_OUT),
                    TaskStatus::InProgress => Style::default()
                        .fg(theme.green)
                        .add_modifier(Modifier::BOLD),
                    TaskStatus::Pending => Style::default().fg(theme.fg),
                };
                lines.push(Line::styled(
                    format!("- {marker} {}", clean(&task.subject)),
                    style,
                ));
            }
        }
        lines
    }

    fn progress_text(&self) -> Option<String> {
        let state = &self.summary.as_ref()?.state;
        Some(match state {
            ChatState::Idle | ChatState::Failed { .. } | ChatState::Interrupted => return None,
            ChatState::Starting | ChatState::Thinking => "Waiting model".to_string(),
            ChatState::Responding => "Generating".to_string(),
            ChatState::Tool | ChatState::WaitingAgents => self
                .activity
                .running_text()
                .map(str::to_string)
                .unwrap_or_else(|| "Calling tool".to_string()),
            ChatState::WaitingApproval => "Waiting for tool call approval".to_string(),
            ChatState::WaitingQuestion => "Waiting for your answer".to_string(),
            ChatState::Compacting => "Compacting chat".to_string(),
            ChatState::RateLimited { until: Some(ts) } => format!("Rate limited until {ts}"),
            ChatState::RateLimited { until: None } => "Rate limited".to_string(),
        })
    }

    fn progress_line(&self, cx: &RenderCx) -> Option<Line<'static>> {
        let text = self.progress_text()?;
        Some(Line::from(vec![
            Span::styled(text, Style::default().fg(cx.theme.light_blue)),
            Span::styled(spinner_dots(cx.now), Style::default().fg(cx.theme.fg)),
        ]))
    }

    /// While a turn runs or something waits: covers every state `progress_text` covers, plus
    /// a queued prompt that still has not started (e.g. right after the turn it was queued
    /// behind has finished, before the next one starts).
    fn stop_line(&self, theme: &Theme) -> Option<Line<'static>> {
        let working = self.summary.as_ref().is_some_and(|s| {
            !matches!(
                s.state,
                ChatState::Idle | ChatState::Failed { .. } | ChatState::Interrupted
            )
        });
        if !working && self.footer.queue.is_empty() {
            return None;
        }
        let hint = if self.editing {
            "(C-c C-c)"
        } else {
            "(SPC e q)"
        };
        Some(Line::from(vec![
            Span::raw("⏳ "),
            Span::styled(
                "stop",
                Style::default()
                    .fg(theme.red)
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
            ),
            Span::raw(" "),
            Span::styled(hint.to_string(), crate::paint::Tone::Hint.style(theme)),
        ]))
    }

    fn queue_lines(&self, theme: &Theme) -> Vec<Line<'static>> {
        let queue = &self.footer.queue;
        if queue.is_empty() {
            return Vec::new();
        }
        let total = queue.len();
        let text_style = Style::default()
            .fg(theme.comment)
            .add_modifier(Modifier::ITALIC);
        let mark_style = Style::default()
            .fg(theme.red)
            .add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
        let mut lines: Vec<Line<'static>> = queue
            .iter()
            .take(MAX_SHOWN_QUEUED)
            .enumerate()
            .map(|(i, prompt)| {
                let prefix = if total == 1 {
                    "Queued: ".to_string()
                } else {
                    format!("Queued {}/{total}: ", i + 1)
                };
                let image = if prompt.images > 0 { "[image] " } else { "" };
                let text = cut(&prompt.text, QUEUE_CUT_CHARS);
                Line::from(vec![
                    Span::styled(format!("{prefix}{image}{text} "), text_style),
                    Span::styled("[-]".to_string(), mark_style),
                ])
            })
            .collect();
        if total > MAX_SHOWN_QUEUED {
            lines.push(Line::styled(
                format!("+{} more", total - MAX_SHOWN_QUEUED),
                text_style,
            ));
        }
        if !self.editing
            && let Some(last) = lines.last_mut()
        {
            last.spans.push(Span::styled(
                "  SPC e u edit  SPC e d remove",
                crate::paint::Tone::Hint.style(theme),
            ));
        }
        lines
    }

    fn rule_line(&self, width: u16, cx: &RenderCx) -> Line<'static> {
        let title = self.prompt_title(self.has_free_text_question(cx.overview));
        let color = if self.editing {
            cx.theme.blue
        } else {
            cx.theme.gray
        };
        let style = Style::default().fg(color);
        let title_width = Span::raw(title.clone()).width();
        let total = width as usize;
        if title_width >= total {
            return Line::styled(title, style);
        }
        let remaining = total - title_width;
        let left = remaining / 2;
        let right = remaining - left;
        Line::styled(
            format!("{}{title}{}", "─".repeat(left), "─".repeat(right)),
            style,
        )
    }

    pub(super) fn render_header(&self, area: Rect, buf: &mut Buffer, cx: &RenderCx) {
        buf.set_style(area, Style::default().bg(cx.theme.gray));
        let Some(summary) = &self.summary else {
            Widget::render(
                Paragraph::new(Line::styled(
                    self.chat.as_str().to_string(),
                    Style::default().fg(cx.theme.fg),
                )),
                area,
                buf,
            );
            return;
        };
        let key_style = Style::default().fg(cx.theme.comment);
        let value_style = Style::default()
            .fg(cx.theme.fg)
            .add_modifier(Modifier::BOLD);
        let mut left = vec![
            Span::styled("model:", key_style),
            Span::styled(clean(&summary.model.to_string()), value_style),
            Span::raw("  "),
            Span::styled("agent:", key_style),
            Span::styled(clean(&summary.agent), value_style),
            Span::raw("  "),
            Span::styled("variant:", key_style),
            Span::styled(
                summary
                    .variant
                    .as_deref()
                    .map(clean)
                    .unwrap_or_else(|| "-".to_string()),
                value_style,
            ),
            Span::raw("  "),
        ];
        left.extend(mcp_spans(cx, self.project.as_ref()));
        Widget::render(Paragraph::new(Line::from(left)), area, buf);

        let mut right: Vec<Span<'static>> = Vec::new();
        if summary.auto_edit {
            right.push(Span::styled("EDITS", Style::default().fg(cx.theme.cyan)));
        }
        if summary.allow_all {
            if !right.is_empty() {
                right.push(Span::raw("  "));
            }
            right.push(Span::styled("ALLOW ALL", Style::default().fg(cx.theme.red)));
        }
        if matches!(summary.state, ChatState::Failed { .. }) {
            if !right.is_empty() {
                right.push(Span::raw("  "));
            }
            right.push(Span::styled("failed", Style::default().fg(cx.theme.red)));
        }
        if !right.is_empty() {
            let width = right
                .iter()
                .map(|s| s.width() as u16)
                .sum::<u16>()
                .min(area.width);
            let x = area.right().saturating_sub(width).max(area.x);
            let rect = Rect::new(x, area.y, width, 1);
            Widget::render(Paragraph::new(Line::from(right)), rect, buf);
        }
    }

    /// Title text by prompt state; a pending image is folded in here instead of taking its
    /// own text row.
    pub(super) fn prompt_title(&self, question_free_text: bool) -> String {
        let base = if self.editing {
            match self.prompt.buffer.mode() {
                VimMode::Insert => " INSERT  ESC RET: send  C-RET: send ",
                VimMode::Normal => " NORMAL  RET: send  i: insert  ESC: transcript ",
                _ => " ESC: back to normal mode ",
            }
        } else if self.transcript.visual_anchor().is_some() {
            " VISUAL  y: copy  ESC: cancel "
        } else if question_free_text {
            " answer the question above "
        } else {
            " i: write a message "
        };
        match &self.prompt.pending_image {
            // `chip_label` already sanitizes and flattens the path/error for display
            // (titles render raw, unfiltered-for-control-characters text in ratatui 0.29);
            // the stored path itself is untouched.
            Some(image) => format!("{} [image: {}] ", base.trim_end(), image.chip_label()),
            None => base.to_string(),
        }
    }

    pub(super) fn footer_lines(&self, width: u16, cx: &RenderCx) -> Vec<Line<'static>> {
        let mut lines = vec![self.rule_line(width, cx)];
        lines.extend(self.task_lines(cx.theme));
        if let Some(progress) = self.progress_line(cx) {
            lines.push(progress);
        }
        if let Some(stop) = self.stop_line(cx.theme) {
            lines.push(stop);
        }
        lines.extend(self.queue_lines(cx.theme));
        lines
    }

    pub(super) fn footer_live(&mut self, event: &LiveEvent) {
        if let LiveEvent::Queue { items } = event {
            self.footer.queue = items.clone();
        }
    }

    pub(super) fn footer_reset(&mut self) {
        self.footer.queue.clear();
        // A take already in flight keeps its tag across the reset: the daemon already removed
        // that prompt from its queue, so dropping the tag here would make `footer_response`
        // ignore the reply and lose it for good.
    }

    fn edit_slot_busy(&self) -> bool {
        self.editing
            // A draft left in the buffer after returning to the transcript (ESC ESC) is not
            // `editing` anymore, but overwriting it on edit or take-queued response would
            // still lose it.
            || !self.prompt.buffer.text().is_empty()
            || self.prompt.pending_image.is_some()
            || self.pending_send.is_some()
            || self.footer.edit_tag.is_some()
    }

    fn single_queued_id(&self) -> Option<u64> {
        match self.footer.queue.as_slice() {
            [only] => Some(only.id),
            _ => None,
        }
    }

    fn queue_pick_items(&self, actions: impl Fn(u64) -> Vec<Action>) -> Vec<PickItem> {
        self.footer
            .queue
            .iter()
            .map(|prompt| PickItem {
                label: cut(&prompt.text, QUEUE_CUT_CHARS),
                detail: if prompt.images > 0 {
                    "[image]".to_string()
                } else {
                    String::new()
                },
                actions: actions(prompt.id),
            })
            .collect()
    }

    fn start_edit_queued(&mut self, id: u64, cx: &mut Cx) {
        if self.edit_slot_busy() {
            cx.act(Action::Notice {
                level: NoticeLevel::Warn,
                text: "finish the current draft first".into(),
            });
            return;
        }
        let images = self
            .footer
            .queue
            .iter()
            .find(|q| q.id == id)
            .map(|q| q.images)
            .unwrap_or(0);
        if images > 1 {
            cx.act(Action::Notice {
                level: NoticeLevel::Warn,
                text: "can't edit a prompt with more than one image".into(),
            });
            return;
        }
        self.footer.edit_tag = Some(cx.request(ClientRequest::ChatTakeQueued {
            chat: self.chat.clone(),
            id,
        }));
    }

    fn begin_edit_queued(&mut self, cx: &mut Cx) {
        if self.footer.queue.is_empty() {
            return;
        }
        if let Some(id) = self.single_queued_id() {
            self.start_edit_queued(id, cx);
            return;
        }
        let items = self.queue_pick_items(|id| {
            vec![Action::Message {
                value: serde_json::json!({ "edit_queued": id }),
            }]
        });
        cx.act(Action::Pick {
            title: "Edit queued prompt".into(),
            items,
        });
    }

    fn begin_remove_queued(&mut self, cx: &mut Cx) {
        if self.footer.queue.is_empty() {
            return;
        }
        let chat = self.chat.clone();
        if let Some(id) = self.single_queued_id() {
            cx.act(Action::Request {
                req: ClientRequest::ChatTakeQueued { chat, id },
                then: Then::Nothing,
            });
            return;
        }
        let items = self.queue_pick_items(|id| {
            vec![Action::Request {
                req: ClientRequest::ChatTakeQueued {
                    chat: chat.clone(),
                    id,
                },
                then: Then::Nothing,
            }]
        });
        cx.act(Action::Pick {
            title: "Remove queued prompt".into(),
            items,
        });
    }

    /// Sends a taken prompt back to the queue instead of losing it, because the input slot
    /// was busy or the parts do not fit what a single staged image and a text row can hold.
    fn send_back_queued(&mut self, parts: Vec<Part>, cx: &mut Cx, notice: &str) {
        cx.act(Action::Request {
            req: ClientRequest::ChatSend {
                chat: self.chat.clone(),
                input: parts,
            },
            then: Then::Nothing,
        });
        cx.act(Action::Notice {
            level: NoticeLevel::Warn,
            text: notice.into(),
        });
    }

    fn finish_edit_queued(&mut self, parts: Vec<Part>, cx: &mut Cx) {
        if self.edit_slot_busy() {
            self.send_back_queued(
                parts,
                cx,
                "the draft filled up meanwhile; the prompt was queued again",
            );
            return;
        }
        let mut text = String::new();
        let mut images: Vec<Part> = Vec::new();
        let mut unsupported = false;
        for part in &parts {
            match part {
                Part::Text { text: t } => {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(t);
                }
                Part::Image { .. } => images.push(part.clone()),
                _ => unsupported = true,
            }
        }
        if unsupported || images.len() > 1 {
            self.send_back_queued(
                parts,
                cx,
                "can't restore this prompt for editing; it was queued again",
            );
            return;
        }
        self.prompt.buffer.set_text(&gakode_core::sanitize(&text));
        if let Some(Part::Image { media_type, data }) = images.into_iter().next() {
            self.next_compose_id = self.next_compose_id.wrapping_add(1);
            self.active_compose_id = Some(self.next_compose_id);
            self.prompt.pending_image = Some(PendingImage {
                path: "queued image".to_string(),
                media_type: static_media_type(&media_type),
                state: PendingImageState::Ready {
                    image: Part::Image { media_type, data },
                    raster: None,
                },
            });
        }
        self.editing = true;
    }

    pub(super) fn footer_command(&mut self, id: &str, cx: &mut Cx) -> bool {
        match id {
            "chat.toggle-tasks" => self.footer.tasks_open = !self.footer.tasks_open,
            "chat.edit-queued" => self.begin_edit_queued(cx),
            "chat.remove-queued" => self.begin_remove_queued(cx),
            _ => return false,
        }
        true
    }

    pub(super) fn footer_message(&mut self, value: &serde_json::Value, cx: &mut Cx) -> bool {
        let Some(id) = value.get("edit_queued").and_then(serde_json::Value::as_u64) else {
            return false;
        };
        self.start_edit_queued(id, cx);
        true
    }

    pub(super) fn footer_response(&mut self, tag: u64, result: &ClientResult, cx: &mut Cx) -> bool {
        if self.footer.edit_tag != Some(tag) {
            return false;
        }
        self.footer.edit_tag = None;
        match result {
            ClientResult::Ok {
                value: ClientResponse::Parts { parts },
            } => self.finish_edit_queued(parts.clone(), cx),
            ClientResult::Err { error } => cx.act(Action::Notice {
                level: NoticeLevel::Warn,
                text: error.to_string(),
            }),
            ClientResult::Ok { .. } => {}
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gakode_contracts::testing::project_summary;
    use gakode_contracts::{McpStatus, Overview, ProjectState};

    fn render_cx<'a>(theme: &'a Theme, overview: &'a Overview) -> RenderCx<'a> {
        RenderCx {
            theme,
            focused: true,
            overview,
            now: 0,
        }
    }

    #[test]
    fn mcp_spans_colors_running_green_when_nothing_failed() {
        let theme = Theme::default();
        let mut project = project_summary("p-mcp-green", ProjectState::Ready);
        project.mcp = vec![
            McpStatus {
                name: "a".into(),
                ok: true,
                message: None,
            },
            McpStatus {
                name: "b".into(),
                ok: true,
                message: None,
            },
        ];
        let id = project.id.clone();
        let overview = Overview {
            projects: vec![project],
            ..Overview::default()
        };
        let spans = mcp_spans(&render_cx(&theme, &overview), Some(&id));
        let running = spans
            .iter()
            .find(|s| s.content.as_ref() == "2")
            .expect("a running-count span");
        assert_eq!(running.style.fg, Some(theme.green));
    }

    #[test]
    fn the_queue_hint_is_appended_only_when_not_editing() {
        let mut view = ChatView::new(ChatId::default());
        view.footer.queue = vec![QueuedPrompt {
            id: 1,
            text: "later".into(),
            images: 0,
        }];
        let theme = Theme::default();

        let lines = view.queue_lines(&theme);
        let last = lines.last().expect("one queued line");
        assert!(last.spans.iter().any(|s| s.content.contains("SPC e u")));

        view.editing = true;
        let lines = view.queue_lines(&theme);
        let last = lines.last().expect("one queued line");
        assert!(
            !last
                .spans
                .iter()
                .any(|s| s.content.contains("SPC e u") || s.content.as_ref() == " "),
            "nothing must be appended while editing, not even a stray space"
        );
    }
}
