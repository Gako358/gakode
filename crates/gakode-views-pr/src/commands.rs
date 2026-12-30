use gakode_contracts::NoticeLevel;
use gakode_core::ProjectId;
use gakode_tui::{Action, Binding, Cx, Place, Registry, ViewSpec};

use crate::gh::{parse_number, parse_repo_from_pr_url};

pub fn register(r: &mut Registry) {
    r.bind(Binding {
        keys: "g i",
        label: "PR inbox",
        command: "pr.inbox",
    });
    r.bind(Binding {
        keys: "g r",
        label: "PR by number or URL",
        command: "pr.open",
    });

    r.global("pr.inbox", open_inbox);
    r.global("pr.open", open_pr_prompt);
}

fn open_inbox(cx: &mut Cx) {
    let arg = if let Some(project) = cx.project() {
        serde_json::json!({"project": project.as_str()})
    } else {
        serde_json::Value::Null
    };
    cx.act(Action::Open {
        spec: ViewSpec {
            kind: "pr-inbox".to_string(),
            arg,
        },
        place: Place::Current,
    });
}

fn open_pr_prompt(cx: &mut Cx) {
    let project = cx.project().map(|p| p.as_str().to_string());
    cx.act(Action::Prompt {
        label: "PR number or URL".into(),
        initial: String::new(),
        run: Box::new(move |text| open_actions_for_input(&text, project.as_deref())),
    });
}

fn open_actions_for_input(input: &str, project: Option<&str>) -> Vec<Action> {
    if let Some((repo, number)) = parse_repo_from_pr_url(input) {
        return vec![Action::Open {
            spec: pr_spec(project.map(ProjectId::from), Some(repo), number),
            place: Place::Current,
        }];
    }
    if let Some(number) = parse_number(input) {
        if let Some(project) = project {
            return vec![Action::Open {
                spec: pr_spec(Some(ProjectId::from(project)), None, number),
                place: Place::Current,
            }];
        }
        return vec![Action::Notice {
            level: NoticeLevel::Warn,
            text: "Select a project first, or enter a full PR URL".into(),
        }];
    }
    vec![Action::Notice {
        level: NoticeLevel::Warn,
        text: "Enter a pull request number or URL".into(),
    }]
}

pub(crate) fn pr_spec(project: Option<ProjectId>, repo: Option<String>, number: u64) -> ViewSpec {
    let mut arg = serde_json::json!({"number": number});
    if let Some(p) = project {
        arg["project"] = serde_json::Value::String(p.as_str().to_string());
    }
    if let Some(repo) = repo {
        arg["repo"] = serde_json::Value::String(repo);
    }
    ViewSpec {
        kind: "pr".to_string(),
        arg,
    }
}

#[cfg(test)]
mod tests {
    use super::open_actions_for_input;
    use gakode_tui::Action;

    #[test]
    fn parses_pr_url_to_open_action() {
        let actions = open_actions_for_input("https://github.com/acme/app/pull/42", None);
        assert_eq!(actions.len(), 1);
        let Action::Open { spec, .. } = &actions[0] else {
            panic!("expected open action");
        };
        assert_eq!(spec.kind, "pr");
        assert_eq!(spec.arg["repo"], "acme/app");
        assert_eq!(spec.arg["number"], 42);
    }

    #[test]
    fn rejects_number_without_project() {
        let actions = open_actions_for_input("42", None);
        assert!(matches!(actions[0], Action::Notice { .. }));
    }
}
