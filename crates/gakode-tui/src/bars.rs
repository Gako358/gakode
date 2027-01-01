use gakode_contracts::{ChatSummary, Overview, ProjectState};
use gakode_core::sanitize;

use crate::view::ViewSpec;
use crate::windows::pane_project;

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

fn total_worked_ms(chat: &ChatSummary, now: u64) -> u64 {
    match chat.turn_started {
        Some(started) if clock_running(chat) => chat.worked_ms + now.saturating_sub(started),
        _ => chat.worked_ms,
    }
}

pub(crate) fn format_duration(ms: u64) -> String {
    let secs = ms / 1000;
    if secs >= 3600 {
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        let s = secs % 60;
        format!("{h}h {m:02}m {s:02}s")
    } else if secs >= 60 {
        let m = secs / 60;
        let s = secs % 60;
        format!("{m}m {s:02}s")
    } else {
        format!("{secs}s")
    }
}

fn clean(s: &str) -> String {
    sanitize(s).replace(['\n', '\t'], " ")
}

/// Full-width row above the window area: project, agent and model (with variant), for
/// `bar_chat`'s chat.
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

/// Full-width row below the window area: total and latest prompt working time, for
/// `bar_chat`'s chat. Empty when there is no such chat.
pub(crate) fn bottom_bar_text(spec: &ViewSpec, overview: &Overview, now: u64) -> String {
    let Some(chat) = bar_chat(spec, overview) else {
        return String::new();
    };
    let total = format_duration(total_worked_ms(chat, now));
    if clock_running(chat) {
        let elapsed = chat
            .turn_started
            .map_or(0, |started| now.saturating_sub(started));
        format!("total {total} │ working {}", format_duration(elapsed))
    } else if let Some(last) = chat.last_worked_ms {
        format!("total {total} │ last {}", format_duration(last))
    } else {
        format!("total {total}")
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
    use gakode_contracts::{ChatState, TermKind, TermSummary};
    use gakode_core::config::ModelRef;

    fn project(name: &str) -> gakode_contracts::ProjectSummary {
        project_summary(name, ProjectState::Ready)
    }

    #[test]
    fn top_bar_shows_gakode_without_a_project() {
        let overview = Overview::default();
        let spec = ViewSpec::overview();
        assert_eq!(top_bar_text(&spec, &overview), "gakode");
        assert_eq!(bottom_bar_text(&spec, &overview, 0), "");
    }

    #[test]
    fn top_bar_for_a_project_without_chats_shows_only_the_project_name_and_the_bottom_bar_is_empty()
    {
        let project = project("PROJECT");
        let overview = Overview {
            projects: vec![project.clone()],
            ..Overview::default()
        };
        let spec = ViewSpec::project(&project.id);
        assert_eq!(top_bar_text(&spec, &overview), "PROJECT");
        assert_eq!(bottom_bar_text(&spec, &overview, 0), "");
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

    #[test]
    fn bottom_bar_shows_total_0s_before_the_first_prompt() {
        let project = project("PROJECT");
        let chat = chat_in(&project, "c-1");
        let overview = Overview {
            projects: vec![project.clone()],
            chats: vec![chat],
            ..Overview::default()
        };
        let spec = ViewSpec::project(&project.id);
        assert_eq!(bottom_bar_text(&spec, &overview, 1_000), "total 0s");
    }

    #[test]
    fn bottom_bar_shows_the_running_total_and_elapsed_prompt_time() {
        let project = project("PROJECT");
        let mut chat = chat_in(&project, "c-1");
        chat.worked_ms = 3_599_000;
        chat.turn_started = Some(1_000);
        chat.last_worked_ms = None;
        let overview = Overview {
            projects: vec![project.clone()],
            chats: vec![chat],
            ..Overview::default()
        };
        let spec = ViewSpec::project(&project.id);
        let now = 1_000 + 124_000;
        assert_eq!(
            bottom_bar_text(&spec, &overview, now),
            "total 1h 02m 03s │ working 2m 04s"
        );
    }

    #[test]
    fn bottom_bar_freezes_the_last_prompt_time_once_it_finishes() {
        let project = project("PROJECT");
        let mut chat = chat_in(&project, "c-1");
        chat.worked_ms = 3_723_000;
        chat.turn_started = Some(1_000);
        chat.last_worked_ms = Some(124_000);
        let overview = Overview {
            projects: vec![project.clone()],
            chats: vec![chat],
            ..Overview::default()
        };
        let spec = ViewSpec::project(&project.id);
        assert_eq!(
            bottom_bar_text(&spec, &overview, 999_999),
            "total 1h 02m 03s │ last 2m 04s"
        );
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
    fn format_duration_switches_units_at_its_boundaries() {
        assert_eq!(format_duration(59_000), "59s");
        assert_eq!(format_duration(60_000), "1m 00s");
        assert_eq!(format_duration(3_600_000), "1h 00m 00s");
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
