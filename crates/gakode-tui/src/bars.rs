use std::path::{Path, PathBuf};

use gakode_contracts::{AttentionBody, ChatSummary, Overview, ProjectState};
use gakode_core::{ChatId, sanitize};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use crate::theme::Theme;
use crate::view::ViewSpec;
use crate::windows::pane_project;

/// ECA's own colour for the context bar's used cells, set without the theme.
const BAR_USED_COLOR: Color = Color::Rgb(0x98, 0xc3, 0x79);
/// ECA's own colour for the bottom line's background while an approval waits.
pub(crate) const WAITING_BG: Color = Color::Rgb(0x4a, 0x40, 0x00);

/// The chat whose text and clock the bars show: the chat itself for a `chat` view,
/// otherwise the pane's project's most recently updated top-level chat.
pub(crate) fn bar_chat<'a>(spec: &ViewSpec, overview: &'a Overview) -> Option<&'a ChatSummary> {
    if spec.kind == "chat" {
        let chat_id = spec.arg.get("chat")?.as_str()?;
        return overview.chats.iter().find(|c| c.id.as_str() == chat_id);
    }
    let project = pane_project(spec, overview)?;
    overview
        .chats
        .iter()
        .filter(|c| c.project == project && c.parent.is_none())
        .max_by_key(|c| c.updated)
}

/// The clock runs exactly when a turn has started and its prompt has not finished yet.
pub(crate) fn clock_running(chat: &ChatSummary) -> bool {
    chat.turn_started.is_some() && chat.last_worked_ms.is_none()
}

/// True while `chat` or one of its sub-agents waits for an approval or a question,
/// whichever chat in the tree actually holds the call (the parent stays in
/// `WaitingAgents` while its child waits, per `AttentionItem.root_chat`).
pub(crate) fn chat_waiting(chat: &ChatId, overview: &Overview) -> bool {
    overview.attention.iter().any(|a| &a.root_chat == chat)
}

/// True only for a waiting approval, not a question: the bottom line's background only
/// changes for the former.
fn chat_waiting_for_approval(chat: &ChatId, overview: &Overview) -> bool {
    overview
        .attention
        .iter()
        .any(|a| &a.root_chat == chat && matches!(a.body, AttentionBody::Approval { .. }))
}

fn total_worked_ms(chat: &ChatSummary, now: u64) -> u64 {
    match chat.turn_started {
        Some(started) if clock_running(chat) => chat.worked_ms + now.saturating_sub(started),
        _ => chat.worked_ms,
    }
}

/// `42s`, `1m`, `1m 4s`, `72m 5s`: minutes never roll over into hours.
pub fn format_duration(ms: u64) -> String {
    let secs = ms / 1000;
    if secs < 60 {
        format!("{secs}s")
    } else {
        let m = secs / 60;
        let s = secs % 60;
        if s == 0 {
            format!("{m}m")
        } else {
            format!("{m}m {s}s")
        }
    }
}

/// `999`, `12K`, `510.1K`, `1M`; a value that rounds up to `1000.0K` (999,950 and up)
/// shows as `1M` instead.
pub fn format_tokens(n: u64) -> String {
    if n < 1000 {
        n.to_string()
    } else if n < 999_950 {
        format_unit(n as f64 / 1000.0, "K")
    } else {
        format_unit(n as f64 / 1_000_000.0, "M")
    }
}

fn format_unit(value: f64, suffix: &str) -> String {
    let text = format!("{value:.1}");
    let text = text.strip_suffix(".0").unwrap_or(&text);
    format!("{text}{suffix}")
}

fn clean(s: &str) -> String {
    sanitize(s).replace(['\n', '\t'], " ")
}

/// Full-width row above the window area. A chat pane shows the project and the chat's
/// title, with a waiting mark; every other pane keeps the project, agent and model.
pub(crate) fn top_bar_text(spec: &ViewSpec, overview: &Overview) -> String {
    let Some(project_id) = pane_project(spec, overview) else {
        return "gakode".to_string();
    };
    let Some(project) = overview.projects.iter().find(|p| p.id == project_id) else {
        return "gakode".to_string();
    };
    let project_name = clean(&project.name);
    let Some(chat) = bar_chat(spec, overview) else {
        return project_name;
    };
    if spec.kind == "chat" {
        let title = clean(&chat.title);
        return if chat_waiting(&chat.id, overview) {
            format!("{project_name} │ 🚧 {title}")
        } else {
            format!("{project_name} │ {title}")
        };
    }
    let agent = clean(&chat.agent);
    let mut text = format!("{project_name} │ {agent}");
    if !(chat.model.provider.is_empty() && chat.model.model.is_empty()) {
        text.push_str(&format!(" │ {}", clean(&chat.model.to_string())));
        if let Some(variant) = &chat.variant {
            text.push_str(&format!(" ({})", clean(variant)));
        }
    }
    text
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// `root`, with a home-directory prefix replaced by `~`; any other root is shown as-is.
fn display_path(root: &Path) -> String {
    if let Some(home) = home_dir()
        && let Ok(rest) = root.strip_prefix(&home)
    {
        return if rest.as_os_str().is_empty() {
            "~".to_string()
        } else {
            format!("~/{}", rest.display())
        };
    }
    root.display().to_string()
}

fn project_path_text(spec: &ViewSpec, overview: &Overview) -> String {
    let Some(project_id) = pane_project(spec, overview) else {
        return String::new();
    };
    let Some(project) = overview.projects.iter().find(|p| p.id == project_id) else {
        return String::new();
    };
    display_path(&project.root)
}

fn cost_text(chat: &ChatSummary) -> Option<String> {
    chat.cost_usd.map(|v| {
        if chat.cost_estimated {
            format!("(~${v:.2})")
        } else {
            format!("(${v:.2})")
        }
    })
}

fn tokens_text(chat: &ChatSummary) -> Option<String> {
    match (chat.context_tokens, chat.context_limit) {
        (Some(t), Some(l)) => Some(format!("{} / {}", format_tokens(t), format_tokens(l))),
        (Some(t), None) => Some(format_tokens(t)),
        (None, _) => None,
    }
}

const BAR_CELLS: u32 = 16;

/// `None` when tokens or the limit are unknown (the bar itself is left out then, even if
/// the raw token count is still shown next to it via `tokens_text`); otherwise the number
/// of the bar's `BAR_CELLS` cells that are used, clamped so tokens past the limit still
/// show a full bar.
fn context_bar_used_cells(chat: &ChatSummary) -> Option<u32> {
    match (chat.context_tokens, chat.context_limit) {
        (Some(t), Some(l)) if l > 0 => Some(
            ((t as f64 / l as f64) * f64::from(BAR_CELLS))
                .round()
                .clamp(0.0, f64::from(BAR_CELLS)) as u32,
        ),
        _ => None,
    }
}

/// Right-hand block of the bottom line, built as styled spans so the context bar's used
/// and free cells and the trust mark each keep their own colour (no column arithmetic
/// over the mixed-width glyphs elsewhere in the line is needed: `Line::width` measures
/// the whole thing for the caller's narrowing loop).
fn assemble_right(
    total: Option<&str>,
    turn: Option<&str>,
    bar_used: Option<u32>,
    tokens: Option<&str>,
    cost: Option<&str>,
    allow_all: bool,
    theme: &Theme,
) -> Line<'static> {
    let comment = Style::default().fg(theme.comment);
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut first = true;

    if let Some(text) = total {
        spans.push(Span::styled(text.to_string(), comment));
        first = false;
    }
    if let Some(text) = turn {
        if !first {
            spans.push(Span::raw("  "));
        }
        spans.push(Span::styled(text.to_string(), comment));
        first = false;
    }
    if let Some(used) = bar_used {
        if !first {
            spans.push(Span::raw("  "));
        }
        let free = BAR_CELLS - used;
        if used > 0 {
            spans.push(Span::styled(
                "█".repeat(used as usize),
                Style::default().fg(BAR_USED_COLOR),
            ));
        }
        if free > 0 {
            spans.push(Span::styled(
                "█".repeat(free as usize),
                Style::default().fg(theme.muted),
            ));
        }
        first = false;
    }
    if let Some(text) = tokens {
        if !first {
            spans.push(Span::raw(" "));
        }
        spans.push(Span::styled(text.to_string(), comment));
        first = false;
    }
    if let Some(text) = cost {
        if !first {
            spans.push(Span::raw(" "));
        }
        spans.push(Span::styled(text.to_string(), comment));
        first = false;
    }
    if !first {
        spans.push(Span::raw("  "));
    }
    let trust_style = if allow_all {
        Style::default().fg(theme.red).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.muted)
    };
    spans.push(Span::styled(if allow_all { "●" } else { "○" }, trust_style));

    Line::from(spans)
}

/// The bottom line's two halves: the project path on the left, and the total and turn
/// time, the context bar, the tokens, the cost and the trust mark on the right, fitted
/// into `width` by dropping parts in order (path, then the bar, total, tokens and turn
/// time) until it fits, but never dropping the cost or the trust mark.
pub(crate) struct BottomLine {
    pub path: String,
    pub right: Line<'static>,
    /// The background turns to `WAITING_BG` for this and not for a waiting question,
    /// which still gets the turn time's 🚧 mark but not the background.
    pub approval_waiting: bool,
}

pub(crate) fn bottom_line(
    spec: &ViewSpec,
    overview: &Overview,
    now: u64,
    width: u16,
    theme: &Theme,
) -> BottomLine {
    let Some(chat) = bar_chat(spec, overview) else {
        return BottomLine {
            path: String::new(),
            right: Line::default(),
            approval_waiting: false,
        };
    };
    let waiting = chat_waiting(&chat.id, overview);
    let approval_waiting = chat_waiting_for_approval(&chat.id, overview);
    let full_path = project_path_text(spec, overview);
    let total = format!("total {}", format_duration(total_worked_ms(chat, now)));
    let symbol = if waiting { "🚧" } else { "⏱" };
    let turn = if clock_running(chat) {
        let elapsed = chat.turn_started.map_or(0, |s| now.saturating_sub(s));
        Some(format!("{symbol} {}…", format_duration(elapsed)))
    } else {
        chat.last_worked_ms
            .map(|ms| format!("{symbol} {}", format_duration(ms)))
    };
    let bar_used = context_bar_used_cells(chat);
    let tokens = tokens_text(chat);
    let cost = cost_text(chat);

    let mut drop_path = false;
    let mut drop_bar = false;
    let mut drop_total = false;
    let mut drop_tokens = false;
    let mut drop_turn = false;
    loop {
        let path = if drop_path {
            String::new()
        } else {
            full_path.clone()
        };
        let right = assemble_right(
            (!drop_total).then_some(total.as_str()),
            (!drop_turn).then_some(turn.as_deref()).flatten(),
            if drop_bar { None } else { bar_used },
            (!drop_tokens).then_some(tokens.as_deref()).flatten(),
            cost.as_deref(),
            chat.allow_all,
            theme,
        );
        let right_width = right.width() as u16;
        let fits = if path.is_empty() {
            right_width <= width
        } else {
            let path_width = Line::raw(path.clone()).width() as u16;
            path_width + 1 + right_width <= width
        };
        let exhausted = drop_path && drop_bar && drop_total && drop_tokens && drop_turn;
        if fits || exhausted {
            return BottomLine {
                path,
                right,
                approval_waiting,
            };
        }
        if !drop_path {
            drop_path = true;
        } else if !drop_bar {
            drop_bar = true;
        } else if !drop_total {
            drop_total = true;
        } else if !drop_tokens {
            drop_tokens = true;
        } else {
            drop_turn = true;
        }
    }
}

/// Right end of the bottom row: which safeguards are off. Empty when none are.
pub(crate) fn bottom_bar_warning(spec: &ViewSpec, overview: &Overview) -> &'static str {
    let allow_all = bar_chat(spec, overview).is_some_and(|c| c.allow_all);
    // `jailed` is also false for a project that was never started, so it only counts
    // while a worker is starting or running.
    let unjailed = pane_project(spec, overview)
        .and_then(|id| overview.projects.iter().find(|p| p.id == id))
        .is_some_and(|p| {
            !p.jailed && matches!(p.state, ProjectState::Starting { .. } | ProjectState::Ready)
        });
    match (allow_all, unjailed) {
        (true, true) => "❄ ALLOW ALL │ UNJAILED",
        (true, false) => "❄ ALLOW ALL",
        (false, true) => "❄ UNJAILED",
        (false, false) => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gakode_contracts::testing::{chat_summary, project_summary};
    use gakode_contracts::{AttentionBody, AttentionItem, ChatState, TermKind, TermSummary};
    use gakode_core::config::ModelRef;
    use gakode_core::{AttentionId, CallId, ProjectId};
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::widgets::{Paragraph, Widget};

    fn project(name: &str) -> gakode_contracts::ProjectSummary {
        project_summary(name, ProjectState::Ready)
    }

    #[test]
    fn top_bar_shows_gakode_without_a_project() {
        let overview = Overview::default();
        let spec = ViewSpec::overview();
        assert_eq!(top_bar_text(&spec, &overview), "gakode");
    }

    #[test]
    fn top_bar_for_a_project_without_chats_shows_only_the_project_name() {
        let project = project("PROJECT");
        let overview = Overview {
            projects: vec![project.clone()],
            ..Overview::default()
        };
        let spec = ViewSpec::project(&project.id);
        assert_eq!(top_bar_text(&spec, &overview), "PROJECT");
    }

    fn chat_in(project: &gakode_contracts::ProjectSummary, id: &str) -> ChatSummary {
        let mut chat = chat_summary(id, ChatState::Idle);
        chat.project = project.id.clone();
        chat.agent = "AGENT".to_string();
        chat.model = ModelRef {
            provider: "PROVIDER".to_string(),
            model: "MODEL".to_string(),
        };
        chat
    }

    #[test]
    fn top_bar_shows_project_agent_and_model_without_a_variant() {
        let project = project("PROJECT");
        let chat = chat_in(&project, "c-1");
        let overview = Overview {
            projects: vec![project.clone()],
            chats: vec![chat],
            ..Overview::default()
        };
        let spec = ViewSpec::project(&project.id);
        assert_eq!(
            top_bar_text(&spec, &overview),
            "PROJECT │ AGENT │ PROVIDER/MODEL"
        );
    }

    #[test]
    fn top_bar_appends_the_variant_in_parentheses() {
        let project = project("PROJECT");
        let mut chat = chat_in(&project, "c-1");
        chat.variant = Some("VARIANT".to_string());
        let overview = Overview {
            projects: vec![project.clone()],
            chats: vec![chat],
            ..Overview::default()
        };
        let spec = ViewSpec::project(&project.id);
        assert_eq!(
            top_bar_text(&spec, &overview),
            "PROJECT │ AGENT │ PROVIDER/MODEL (VARIANT)"
        );
    }

    #[test]
    fn top_bar_leaves_out_an_empty_model_reference_with_its_separator() {
        let project = project("PROJECT");
        let mut chat = chat_in(&project, "c-1");
        chat.model = ModelRef {
            provider: String::new(),
            model: String::new(),
        };
        chat.variant = Some("VARIANT".to_string());
        let overview = Overview {
            projects: vec![project.clone()],
            chats: vec![chat],
            ..Overview::default()
        };
        let spec = ViewSpec::project(&project.id);
        assert_eq!(top_bar_text(&spec, &overview), "PROJECT │ AGENT");
    }

    fn attention_for(chat: &ChatId, root_chat: &ChatId) -> AttentionItem {
        AttentionItem {
            id: AttentionId::new(),
            project: ProjectId::from_root(std::path::Path::new("/tmp/gakode-test")),
            chat: chat.clone(),
            root_chat: root_chat.clone(),
            agent: "agent".to_string(),
            call: CallId::new(),
            at: 0,
            body: AttentionBody::Question {
                question: "?".to_string(),
                options: Vec::new(),
                allow_freeform: false,
                multiple: false,
            },
        }
    }

    fn approval_for(chat: &ChatId, root_chat: &ChatId) -> AttentionItem {
        AttentionItem {
            body: AttentionBody::Approval {
                tool: "shell_command".to_string(),
                args: serde_json::Value::Null,
                preview: None,
                reason: None,
            },
            ..attention_for(chat, root_chat)
        }
    }

    #[test]
    fn a_sub_agent_approval_marks_the_root_chat() {
        let project = project("PROJECT");
        let parent = chat_in(&project, "parent");
        let mut child = chat_in(&project, "child");
        child.parent = Some(parent.id.clone());
        let overview = Overview {
            projects: vec![project.clone()],
            chats: vec![parent.clone(), child.clone()],
            attention: vec![attention_for(&child.id, &parent.id)],
            ..Overview::default()
        };

        let parent_spec = ViewSpec::chat(&parent.id);
        assert_eq!(top_bar_text(&parent_spec, &overview), "PROJECT │ 🚧 ");

        let child_spec = ViewSpec::chat(&child.id);
        assert_eq!(top_bar_text(&child_spec, &overview), "PROJECT │ ");
    }

    #[test]
    fn duration_and_token_formats_match_eca() {
        assert_eq!(format_duration(42_000), "42s");
        assert_eq!(format_duration(60_000), "1m");
        assert_eq!(format_duration(64_000), "1m 4s");
        assert_eq!(format_duration(4_325_000), "72m 5s");

        assert_eq!(format_tokens(999), "999");
        assert_eq!(format_tokens(12_000), "12K");
        assert_eq!(format_tokens(510_100), "510.1K");
        assert_eq!(format_tokens(1_000_000), "1M");
        assert_eq!(format_tokens(999_950), "1M");
        assert_eq!(format_tokens(999_949), "999.9K");
    }

    fn chat_for_bottom(project: &gakode_contracts::ProjectSummary) -> ChatSummary {
        chat_in(project, "c-1")
    }

    fn line_text(line: &Line) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn bottom_line_drops_parts_in_order_and_never_the_warning() {
        let theme = Theme::default();
        let project = project("PROJ");
        let mut chat = chat_for_bottom(&project);
        chat.worked_ms = 4_000;
        chat.last_worked_ms = Some(2_000);
        chat.context_tokens = Some(510_100);
        chat.context_limit = Some(1_000_000);
        chat.cost_usd = Some(1.23);
        let overview = Overview {
            projects: vec![project.clone()],
            chats: vec![chat],
            ..Overview::default()
        };
        let spec = ViewSpec::project(&project.id);

        let full = bottom_line(&spec, &overview, 0, 200, &theme);
        assert_eq!(full.path, "PROJ");
        let full_text = line_text(&full.right);
        assert!(full_text.contains("total 4s"));
        assert!(full_text.contains('█'));
        assert!(full_text.contains("510.1K / 1M"));
        assert!(full_text.contains("($1.23)"));
        assert!(full_text.contains("⏱ 2s"));
        let full_right_width = full.right.width() as u16;

        // Too narrow for the path and the right block together: the path goes first.
        let no_path = bottom_line(&spec, &overview, 0, full_right_width, &theme);
        assert_eq!(no_path.path, "");
        assert_eq!(line_text(&no_path.right), full_text);

        // Narrower still: the bar goes next, the raw tokens stay.
        let no_bar = bottom_line(&spec, &overview, 0, full_right_width - 1, &theme);
        assert_eq!(no_bar.path, "");
        let no_bar_text = line_text(&no_bar.right);
        assert!(!no_bar_text.contains('█'));
        assert!(no_bar_text.contains("510.1K / 1M"));
        let no_bar_width = no_bar.right.width() as u16;

        // Then the total.
        let no_total = bottom_line(&spec, &overview, 0, no_bar_width - 1, &theme);
        let no_total_text = line_text(&no_total.right);
        assert!(!no_total_text.contains("total"));
        assert!(no_total_text.contains("510.1K / 1M"));
        let no_total_width = no_total.right.width() as u16;

        // Then the tokens.
        let no_tokens = bottom_line(&spec, &overview, 0, no_total_width - 1, &theme);
        let no_tokens_text = line_text(&no_tokens.right);
        assert!(!no_tokens_text.contains("510.1K"));
        assert!(no_tokens_text.contains("⏱ 2s"));
        let no_tokens_width = no_tokens.right.width() as u16;

        // Then the turn time, last. The cost and the trust mark are never dropped.
        let no_turn = bottom_line(&spec, &overview, 0, no_tokens_width - 1, &theme);
        let no_turn_text = line_text(&no_turn.right);
        assert!(!no_turn_text.contains('⏱'));
        assert!(no_turn_text.contains("($1.23)"));
        assert!(no_turn_text.contains('○'));
    }

    #[test]
    fn cost_is_marked_when_estimated() {
        let theme = Theme::default();
        let project = project("PROJ");
        let mut chat = chat_for_bottom(&project);
        chat.cost_usd = Some(0.5);
        chat.cost_estimated = true;
        let overview = Overview {
            projects: vec![project.clone()],
            chats: vec![chat],
            ..Overview::default()
        };
        let spec = ViewSpec::project(&project.id);
        let line = bottom_line(&spec, &overview, 0, 200, &theme);
        assert!(line_text(&line.right).contains("(~$0.50)"));
    }

    #[test]
    fn only_a_waiting_approval_changes_the_background_a_waiting_question_still_marks_the_turn() {
        let theme = Theme::default();
        let project = project("PROJ");
        let mut chat = chat_for_bottom(&project);
        chat.last_worked_ms = Some(2_000);
        let chat_id = chat.id.clone();
        let spec = ViewSpec::project(&project.id);

        let with_approval = Overview {
            projects: vec![project.clone()],
            chats: vec![chat.clone()],
            attention: vec![approval_for(&chat_id, &chat_id)],
            ..Overview::default()
        };
        let approval_line = bottom_line(&spec, &with_approval, 0, 200, &theme);
        assert!(approval_line.approval_waiting);
        assert!(line_text(&approval_line.right).contains('🚧'));

        let with_question = Overview {
            projects: vec![project.clone()],
            chats: vec![chat],
            attention: vec![attention_for(&chat_id, &chat_id)],
            ..Overview::default()
        };
        let question_line = bottom_line(&spec, &with_question, 0, 200, &theme);
        assert!(!question_line.approval_waiting);
        assert!(line_text(&question_line.right).contains('🚧'));
    }

    /// The context bar is 16 cells, used part `BAR_USED_COLOR`, free part `theme.muted`,
    /// proportional to tokens / limit (clamped when tokens exceed the limit); the trust
    /// mark is red and bold for `allow_all`, `theme.muted` otherwise.
    #[test]
    fn the_context_bar_and_trust_mark_have_their_own_cell_colours() {
        let theme = Theme::default();
        let project = project("PROJ");

        for (tokens, limit, allow_all, expected_used) in [
            (0u64, 1_000_000u64, false, 0u32),
            (500_000, 1_000_000, false, 8),
            (1_000_000, 1_000_000, true, 16),
            (2_000_000, 1_000_000, true, 16),
        ] {
            let mut chat = chat_for_bottom(&project);
            chat.context_tokens = Some(tokens);
            chat.context_limit = Some(limit);
            chat.allow_all = allow_all;
            let overview = Overview {
                projects: vec![project.clone()],
                chats: vec![chat],
                ..Overview::default()
            };
            let spec = ViewSpec::project(&project.id);
            let line = bottom_line(&spec, &overview, 0, 200, &theme);

            let area = Rect::new(0, 0, 60, 1);
            let mut buf = Buffer::empty(area);
            Paragraph::new(line.right.clone()).render(area, &mut buf);
            let symbols: Vec<&str> = (0..area.width).map(|x| buf[(x, 0)].symbol()).collect();
            let bar_x = symbols
                .iter()
                .position(|s| *s == "█")
                .unwrap_or_else(|| panic!("the context bar is drawn for {tokens}/{limit}"))
                as u16;

            for cell in 0..expected_used {
                assert_eq!(
                    buf[(bar_x + u16::try_from(cell).unwrap(), 0)].fg,
                    BAR_USED_COLOR,
                    "used cell {cell} for {tokens}/{limit}"
                );
            }
            for cell in expected_used..BAR_CELLS {
                assert_eq!(
                    buf[(bar_x + u16::try_from(cell).unwrap(), 0)].fg,
                    theme.muted,
                    "free cell {cell} for {tokens}/{limit}"
                );
            }

            let trust_symbol = if allow_all { "●" } else { "○" };
            let trust_x = symbols
                .iter()
                .position(|s| *s == trust_symbol)
                .unwrap_or_else(|| panic!("the trust mark is drawn for allow_all={allow_all}"))
                as u16;
            let trust_cell = &buf[(trust_x, 0)];
            if allow_all {
                assert_eq!(trust_cell.fg, theme.red);
                assert!(trust_cell.modifier.contains(Modifier::BOLD));
            } else {
                assert_eq!(trust_cell.fg, theme.muted);
            }
        }
    }

    #[test]
    fn bottom_bar_warning_names_each_safeguard_that_is_off() {
        for (allow_all, jailed, expected) in [
            (false, true, ""),
            (true, true, "❄ ALLOW ALL"),
            (false, false, "❄ UNJAILED"),
            (true, false, "❄ ALLOW ALL │ UNJAILED"),
        ] {
            let mut project = project("PROJECT");
            project.jailed = jailed;
            let mut chat = chat_in(&project, "c-1");
            chat.allow_all = allow_all;
            let spec = ViewSpec::chat(&chat.id);
            let overview = Overview {
                projects: vec![project],
                chats: vec![chat],
                ..Overview::default()
            };
            assert_eq!(bottom_bar_warning(&spec, &overview), expected);
        }
    }

    #[test]
    fn bottom_bar_warning_shows_unjailed_without_chats_but_not_for_a_closed_project() {
        for (state, expected) in [
            (ProjectState::Ready, "❄ UNJAILED"),
            (ProjectState::Closed, ""),
        ] {
            let mut project = project_summary("PROJECT", state);
            project.jailed = false;
            let spec = ViewSpec::project(&project.id);
            let overview = Overview {
                projects: vec![project],
                ..Overview::default()
            };
            assert_eq!(bottom_bar_warning(&spec, &overview), expected);
        }
    }

    #[test]
    fn bar_chat_for_a_chat_view_is_that_chat_even_as_a_sub_agent() {
        let project = project("PROJECT");
        let mut parent = chat_in(&project, "parent");
        parent.updated = 5;
        let mut sub = chat_in(&project, "sub");
        sub.parent = Some(parent.id.clone());
        sub.updated = 10;
        let sub_id = sub.id.clone();
        let overview = Overview {
            projects: vec![project.clone()],
            chats: vec![parent, sub],
            ..Overview::default()
        };
        let spec = ViewSpec::chat(&sub_id);
        assert_eq!(
            bar_chat(&spec, &overview).map(|c| c.id.clone()),
            Some(sub_id)
        );
    }

    #[test]
    fn bar_chat_for_a_terminal_pane_is_the_newest_top_level_chat_of_its_project() {
        let project = project("PROJECT");
        let mut older = chat_in(&project, "older");
        older.updated = 10;
        let mut newer = chat_in(&project, "newer");
        newer.updated = 20;
        let mut sub = chat_in(&project, "newest-but-sub");
        sub.parent = Some(newer.id.clone());
        sub.updated = 30;
        let newer_id = newer.id.clone();
        let term = TermSummary {
            id: gakode_core::TermId::from("t-1"),
            project: Some(project.id.clone()),
            title: "shell".to_string(),
            kind: TermKind::Shell,
            exited: None,
        };
        let overview = Overview {
            projects: vec![project.clone()],
            chats: vec![older, newer, sub],
            terminals: vec![term.clone()],
            ..Overview::default()
        };
        let spec = ViewSpec::term(&term.id);
        assert_eq!(
            bar_chat(&spec, &overview).map(|c| c.id.clone()),
            Some(newer_id)
        );
    }

    #[test]
    fn project_name_control_characters_and_newline_are_cleaned() {
        let project = project("Alpha\x01Beta\nGamma\tDelta");
        let overview = Overview {
            projects: vec![project.clone()],
            ..Overview::default()
        };
        let spec = ViewSpec::project(&project.id);
        assert_eq!(top_bar_text(&spec, &overview), "AlphaBeta Gamma Delta");
    }
}
