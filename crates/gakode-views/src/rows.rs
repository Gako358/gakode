use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use gakode_contracts::{ChatState, ChatSummary, Overview, ProjectState, ProjectSummary};
use gakode_core::{ChatId, sanitize};

/// `sanitize` strips control characters but deliberately keeps `\n`/`\t` for callers that
/// render multi-line text. Overview rows are always a single line, so any remaining
/// newline/tab is flattened to a space on top of `sanitize`.
pub(crate) fn single_line(s: &str) -> Cow<'_, str> {
    let sanitized = sanitize(s);
    if sanitized.contains(['\n', '\t']) {
        Cow::Owned(
            sanitized
                .chars()
                .map(|c| if c == '\n' || c == '\t' { ' ' } else { c })
                .collect(),
        )
    } else {
        sanitized
    }
}

#[derive(Clone)]
#[allow(clippy::large_enum_variant)]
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
/// ordering, so a parent and its children always stay together. A chat whose declared parent
/// is missing, or that only reaches itself through a cycle of `parent` links, is never dropped:
/// once every reachable chat has been placed, whatever is left over is promoted to additional
/// roots so every chat is reachable exactly once.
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

    let mut visited: HashSet<ChatId> = HashSet::new();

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
                visited.insert(id.clone());
                rows.push(OverviewRow::Chat { chat, depth });
                append_children(&mut rows, &id, depth, &mut children, &mut visited);
            }
            other => rows.push(other),
        }
    }

    let mut leftover: Vec<ChatSummary> = children
        .values()
        .flatten()
        .filter(|c| !visited.contains(&c.id))
        .cloned()
        .collect();
    leftover.sort_by(|a, b| {
        chat_group(&a.state)
            .cmp(&chat_group(&b.state))
            .then_with(|| chat_key(b).cmp(&chat_key(a)))
    });
    for chat in leftover {
        if visited.contains(&chat.id) {
            continue;
        }
        let id = chat.id.clone();
        visited.insert(id.clone());
        rows.push(OverviewRow::Chat { chat, depth: 0 });
        append_children(&mut rows, &id, 0, &mut children, &mut visited);
    }

    rows
}

fn append_children(
    rows: &mut Vec<OverviewRow>,
    parent: &ChatId,
    depth: u8,
    children: &mut HashMap<ChatId, Vec<ChatSummary>>,
    visited: &mut HashSet<ChatId>,
) {
    let Some(mut kids) = children.remove(parent) else {
        return;
    };
    kids.retain(|kid| !visited.contains(&kid.id));
    kids.sort_by(|a, b| {
        chat_group(&a.state)
            .cmp(&chat_group(&b.state))
            .then_with(|| chat_key(b).cmp(&chat_key(a)))
    });
    let child_depth = depth.saturating_add(1);
    for kid in kids {
        let id = kid.id.clone();
        visited.insert(id.clone());
        rows.push(OverviewRow::Chat {
            chat: kid,
            depth: child_depth,
        });
        append_children(rows, &id, child_depth, children, visited);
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
        ChatState::Failed { message } => format!("failed: {}", single_line(message)),
        ChatState::Interrupted => "interrupted".into(),
    }
}

pub fn format_project_state(state: &ProjectState) -> String {
    match state {
        ProjectState::Closed => "closed".into(),
        ProjectState::Starting { detail, .. } => format!("starting: {}", single_line(detail)),
        ProjectState::Ready => "ready".into(),
        ProjectState::Failed { failure } => format!("failed: {}", single_line(&failure.message)),
    }
}

/// Short, bounded-width state tag without the free-text detail embedded in
/// `format_state`/`format_project_state`; pairs with `chat_state_detail`/
/// `project_state_detail` so a long error can be placed last instead of clipping
/// everything after it.
pub(crate) fn chat_state_label(state: &ChatState) -> &'static str {
    match state {
        ChatState::Idle => "idle",
        ChatState::Starting => "starting",
        ChatState::Thinking => "thinking",
        ChatState::Responding => "responding",
        ChatState::Tool => "tool",
        ChatState::WaitingApproval => "waiting approval",
        ChatState::WaitingQuestion => "waiting question",
        ChatState::WaitingAgents => "waiting agents",
        ChatState::RateLimited { .. } => "rate limited",
        ChatState::Compacting => "compacting",
        ChatState::Failed { .. } => "failed",
        ChatState::Interrupted => "interrupted",
    }
}

pub(crate) fn chat_state_detail(state: &ChatState) -> Option<Cow<'_, str>> {
    match state {
        ChatState::Failed { message } => Some(single_line(message)),
        _ => None,
    }
}

pub(crate) fn project_state_label(state: &ProjectState) -> &'static str {
    match state {
        ProjectState::Closed => "closed",
        ProjectState::Starting { .. } => "starting",
        ProjectState::Ready => "ready",
        ProjectState::Failed { .. } => "failed",
    }
}

pub(crate) fn project_state_detail(state: &ProjectState) -> Option<Cow<'_, str>> {
    match state {
        ProjectState::Starting { detail, .. } => Some(single_line(detail)),
        ProjectState::Failed { failure } => Some(single_line(&failure.message)),
        _ => None,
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
    use gakode_core::config::ModelRef;

    use super::*;

    fn chat(id: &str, parent: Option<&str>, state: ChatState, updated: u64) -> ChatSummary {
        ChatSummary {
            id: id.into(),
            project: "p-1".into(),
            parent: parent.map(ChatId::from),
            agent: "lead".into(),
            profile: "github".into(),
            model: ModelRef {
                provider: "github-copilot".into(),
                model: "gpt-6.3-astra".into(),
            },
            variant: None,
            title: id.into(),
            state,
            step: None,
            tasks_done: 0,
            tasks_total: 0,
            usage: gakode_contracts::Usage::default(),
            context_percent: None,
            context_tokens: None,
            context_limit: None,
            cost_usd: None,
            cost_estimated: false,
            auto_edit: false,
            allow_all: false,
            queued: 0,
            turn_started: None,
            worked_ms: 0,
            last_worked_ms: None,
            updated,
        }
    }

    fn overview(chats: Vec<ChatSummary>) -> Overview {
        Overview {
            projects: vec![],
            chats,
            attention: vec![],
            terminals: vec![],
        }
    }

    fn chat_ids(rows: &[OverviewRow]) -> Vec<String> {
        rows.iter()
            .filter_map(|r| match r {
                OverviewRow::Chat { chat, .. } => Some(chat.id.as_str().to_string()),
                OverviewRow::Project(_) => None,
            })
            .collect()
    }

    #[test]
    fn a_chat_with_a_missing_parent_becomes_a_root() {
        let rows = build_rows(&overview(vec![chat(
            "c-orphan",
            Some("c-missing"),
            ChatState::Idle,
            1,
        )]));
        assert_eq!(chat_ids(&rows), vec!["c-orphan"]);
    }

    #[test]
    fn a_two_cycle_of_parent_links_is_reachable_exactly_once() {
        let rows = build_rows(&overview(vec![
            chat("c-a", Some("c-b"), ChatState::Idle, 1),
            chat("c-b", Some("c-a"), ChatState::Idle, 2),
        ]));
        let ids = chat_ids(&rows);
        assert_eq!(ids.len(), 2, "both chats of the cycle appear, got {ids:?}");
        assert!(ids.contains(&"c-a".to_string()));
        assert!(ids.contains(&"c-b".to_string()));
    }

    #[test]
    fn a_chat_that_is_its_own_parent_appears_once() {
        let rows = build_rows(&overview(vec![chat(
            "c-self",
            Some("c-self"),
            ChatState::Idle,
            1,
        )]));
        assert_eq!(chat_ids(&rows), vec!["c-self"]);
    }

    #[test]
    fn a_deep_chain_of_parents_keeps_every_chat_reachable() {
        let mut chats = vec![chat("c-0", None, ChatState::Idle, 0)];
        for i in 1..60u64 {
            chats.push(chat(
                &format!("c-{i}"),
                Some(&format!("c-{}", i - 1)),
                ChatState::Idle,
                i,
            ));
        }
        let rows = build_rows(&overview(chats));
        assert_eq!(chat_ids(&rows).len(), 60);
    }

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
    fn single_line_flattens_embedded_newlines_and_tabs_to_spaces() {
        assert_eq!(single_line("a\nb\tc"), "a b c");
        assert_eq!(single_line("no control chars"), "no control chars");
    }

    #[test]
    fn failed_chat_state_renders_its_message_as_one_line() {
        let state = ChatState::Failed {
            message: "boom\nline two".into(),
        };
        assert_eq!(format_state(&state), "failed: boom line two");
    }

    #[test]
    fn starting_and_failed_project_state_render_as_one_line() {
        let starting = ProjectState::Starting {
            since: 0,
            detail: "building\tflake".into(),
        };
        assert_eq!(format_project_state(&starting), "starting: building flake");

        let failed = ProjectState::Failed {
            failure: gakode_contracts::StartFailure {
                kind: gakode_contracts::StartFailureKind::BadConfig,
                message: "bad\nconfig".into(),
                can_open_unjailed: false,
            },
        };
        assert_eq!(format_project_state(&failed), "failed: bad config");
    }

    #[test]
    fn chat_and_project_state_labels_omit_the_detail() {
        let failed = ChatState::Failed {
            message: "boom".into(),
        };
        assert_eq!(chat_state_label(&failed), "failed");
        assert_eq!(chat_state_detail(&failed).as_deref(), Some("boom"));
        assert_eq!(chat_state_detail(&ChatState::Idle), None);

        let failed = ProjectState::Failed {
            failure: gakode_contracts::StartFailure {
                kind: gakode_contracts::StartFailureKind::BadConfig,
                message: "boom".into(),
                can_open_unjailed: false,
            },
        };
        assert_eq!(project_state_label(&failed), "failed");
        assert_eq!(project_state_detail(&failed).as_deref(), Some("boom"));
        assert_eq!(project_state_detail(&ProjectState::Ready), None);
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
