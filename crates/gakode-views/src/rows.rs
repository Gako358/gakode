use std::collections::HashMap;

use gakode_contracts::{ChatState, ChatSummary, Overview, ProjectState, ProjectSummary};
use gakode_core::ChatId;

#[derive(Clone)]
pub enum OverviewRow {
    Project(ProjectSummary),
    Chat { chat: ChatSummary, depth: u8 },
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Group {
    Waiting,
    Failed,
    Running,
    Idle,
}

fn chat_group(state: &ChatState) -> Group {
    match state {
        ChatState::WaitingApproval | ChatState::WaitingQuestion | ChatState::WaitingAgents => {
            Group::Waiting
        }
        ChatState::Failed { .. } => Group::Failed,
        ChatState::Idle | ChatState::Interrupted => Group::Idle,
        ChatState::Starting
        | ChatState::Thinking
        | ChatState::Responding
        | ChatState::Tool
        | ChatState::RateLimited { .. }
        | ChatState::Compacting => Group::Running,
    }
}

fn project_group(state: &ProjectState) -> Group {
    match state {
        ProjectState::Failed { .. } => Group::Failed,
        ProjectState::Starting { .. } => Group::Running,
        ProjectState::Ready | ProjectState::Closed => Group::Idle,
    }
}

fn row_group(row: &OverviewRow) -> Group {
    match row {
        OverviewRow::Project(p) => project_group(&p.state),
        OverviewRow::Chat { chat, .. } => chat_group(&chat.state),
    }
}

fn row_key(row: &OverviewRow) -> u64 {
    match row {
        OverviewRow::Project(p) => p.last_used,
        OverviewRow::Chat { chat, .. } => chat.updated,
    }
}

fn chat_key(c: &ChatSummary) -> u64 {
    c.updated
}

/// Waiting rows first, then failed, running, idle; newest first inside each group. Sub-agents
/// are nested directly under their parent chat (depth 1, 2, ...), not mixed into the top-level
/// ordering, so a parent and its children always stay together.
pub fn build_rows(overview: &Overview) -> Vec<OverviewRow> {
    let mut children: HashMap<ChatId, Vec<ChatSummary>> = HashMap::new();
    let mut primaries: Vec<ChatSummary> = Vec::new();
    for chat in &overview.chats {
        match &chat.parent {
            Some(parent) => children
                .entry(parent.clone())
                .or_default()
                .push(chat.clone()),
            None => primaries.push(chat.clone()),
        }
    }

    let mut top: Vec<OverviewRow> = overview
        .projects
        .iter()
        .cloned()
        .map(OverviewRow::Project)
        .chain(
            primaries
                .into_iter()
                .map(|chat| OverviewRow::Chat { chat, depth: 0 }),
        )
        .collect();
    top.sort_by(|a, b| {
        row_group(a)
            .cmp(&row_group(b))
            .then_with(|| row_key(b).cmp(&row_key(a)))
    });

    let mut rows = Vec::with_capacity(top.len());
    for row in top {
        match row {
            OverviewRow::Chat { chat, depth } => {
                let id = chat.id.clone();
                rows.push(OverviewRow::Chat { chat, depth });
                append_children(&mut rows, &id, depth + 1, &mut children);
            }
            other => rows.push(other),
        }
    }
    rows
}

fn append_children(
    rows: &mut Vec<OverviewRow>,
    parent: &ChatId,
    depth: u8,
    children: &mut HashMap<ChatId, Vec<ChatSummary>>,
) {
    let Some(mut kids) = children.remove(parent) else {
        return;
    };
    kids.sort_by(|a, b| {
        chat_group(&a.state)
            .cmp(&chat_group(&b.state))
            .then_with(|| chat_key(b).cmp(&chat_key(a)))
    });
    for kid in kids {
        let id = kid.id.clone();
        rows.push(OverviewRow::Chat { chat: kid, depth });
        append_children(rows, &id, depth + 1, children);
    }
}

pub fn format_cost(cost_usd: Option<f64>, cost_estimated: bool) -> String {
    match cost_usd {
        None => "-".to_string(),
        Some(v) if cost_estimated => format!("~${v:.2}"),
        Some(v) => format!("${v:.2}"),
    }
}

/// Input tokens plus the context percent, e.g. "12.3k tok 45%". Context percent is omitted
/// when the engine has not reported one yet.
pub fn format_tokens(usage: &gakode_contracts::Usage, context_percent: Option<u8>) -> String {
    let total = usage.input + usage.output;
    let tokens = if total >= 1000 {
        format!("{:.1}k tok", total as f64 / 1000.0)
    } else {
        format!("{total} tok")
    };
    match context_percent {
        Some(p) => format!("{tokens} {p}%"),
        None => tokens,
    }
}

pub fn format_state(state: &ChatState) -> String {
    match state {
        ChatState::Idle => "idle".into(),
        ChatState::Starting => "starting".into(),
        ChatState::Thinking => "thinking".into(),
        ChatState::Responding => "responding".into(),
        ChatState::Tool => "tool".into(),
        ChatState::WaitingApproval => "waiting approval".into(),
        ChatState::WaitingQuestion => "waiting question".into(),
        ChatState::WaitingAgents => "waiting agents".into(),
        ChatState::RateLimited { .. } => "rate limited".into(),
        ChatState::Compacting => "compacting".into(),
        ChatState::Failed { message } => format!("failed: {message}"),
        ChatState::Interrupted => "interrupted".into(),
    }
}

pub fn format_project_state(state: &ProjectState) -> String {
    match state {
        ProjectState::Closed => "closed".into(),
        ProjectState::Starting { detail, .. } => format!("starting: {detail}"),
        ProjectState::Ready => "ready".into(),
        ProjectState::Failed { failure } => format!("failed: {}", failure.message),
    }
}

/// A short badge naming how many of a project's MCP servers failed to start, or an empty
/// string when all of them are fine (or there are none).
pub fn mcp_failure_badge(mcp: &[gakode_contracts::McpStatus]) -> String {
    let failed = mcp.iter().filter(|m| !m.ok).count();
    if failed == 0 {
        String::new()
    } else {
        format!(" mcp-fail:{failed}")
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum StateKind {
    Waiting,
    Failed,
    Running,
    Idle,
}

pub fn chat_state_kind(state: &ChatState) -> StateKind {
    match chat_group(state) {
        Group::Waiting => StateKind::Waiting,
        Group::Failed => StateKind::Failed,
        Group::Running => StateKind::Running,
        Group::Idle => StateKind::Idle,
    }
}

pub fn project_state_kind(state: &ProjectState) -> StateKind {
    match project_group(state) {
        Group::Waiting => StateKind::Waiting,
        Group::Failed => StateKind::Failed,
        Group::Running => StateKind::Running,
        Group::Idle => StateKind::Idle,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_cost_renders_as_dash() {
        assert_eq!(format_cost(None, false), "-");
    }

    #[test]
    fn estimated_cost_gets_a_tilde() {
        assert_eq!(format_cost(Some(1.5), true), "~$1.50");
    }

    #[test]
    fn known_cost_has_no_prefix() {
        assert_eq!(format_cost(Some(1.5), false), "$1.50");
    }

    #[test]
    fn tokens_under_a_thousand_are_shown_whole() {
        let usage = gakode_contracts::Usage {
            input: 100,
            output: 50,
            cache_read: 0,
            cache_write: 0,
        };
        assert_eq!(format_tokens(&usage, None), "150 tok");
    }

    #[test]
    fn tokens_over_a_thousand_are_abbreviated_with_context_percent() {
        let usage = gakode_contracts::Usage {
            input: 4000,
            output: 2500,
            cache_read: 0,
            cache_write: 0,
        };
        assert_eq!(format_tokens(&usage, Some(40)), "6.5k tok 40%");
    }

    #[test]
    fn mcp_failure_badge_counts_only_failed_servers() {
        let mcp = vec![
            gakode_contracts::McpStatus {
                name: "a".into(),
                ok: true,
                message: None,
            },
            gakode_contracts::McpStatus {
                name: "b".into(),
                ok: false,
                message: Some("x".into()),
            },
        ];
        assert_eq!(mcp_failure_badge(&mcp), " mcp-fail:1");
        assert_eq!(mcp_failure_badge(&[]), "");
    }
}
