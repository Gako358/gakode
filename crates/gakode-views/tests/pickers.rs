use gakode_contracts::{
    AttentionBody, AttentionItem, ChatState, ChatSummary, ClientRequest, Decision, Overview, Usage,
};
use gakode_core::config::ModelRef;
use gakode_core::{ChatId, ProjectId};
use gakode_tui::Harness;

fn chat(id: &str, project: &ProjectId, state: ChatState) -> ChatSummary {
    ChatSummary {
        id: id.into(),
        project: project.clone(),
        parent: None,
        agent: "lead".into(),
        profile: "github".into(),
        model: ModelRef {
            provider: "github-copilot".into(),
            model: "gpt-6.3-astra".into(),
        },
        variant: None,
        title: "chat".into(),
        state,
        step: None,
        tasks_done: 0,
        tasks_total: 0,
        usage: Usage::default(),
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
        updated: 1,
    }
}

fn approval(id: &str, project: &ProjectId, chat: &ChatId) -> AttentionItem {
    AttentionItem {
        id: id.into(),
        project: project.clone(),
        chat: chat.clone(),
        root_chat: chat.clone(),
        agent: "lead".into(),
        call: "t-1".into(),
        at: 1,
        body: AttentionBody::Approval {
            tool: "shell_command".into(),
            args: serde_json::json!({}),
            preview: None,
            reason: None,
        },
    }
}

/// The overview is itself a picker over its rows: a/d act on whichever attention item
/// belongs to the currently selected row, and send the matching Decide request.
#[test]
fn approving_the_selected_row_sends_the_matching_decide_request() {
    let project = ProjectId::from("p-1");
    let chat_summary = chat("c-1", &project, ChatState::WaitingApproval);
    let chat_id = chat_summary.id.clone();
    let mut h = Harness::new(
        gakode_views::overview::create(&serde_json::Value::Null),
        80,
        24,
    );
    h.overview(Overview {
        projects: vec![],
        chats: vec![chat_summary],
        attention: vec![approval("a-1", &project, &chat_id)],
        terminals: vec![],
    });

    h.key("a");
    let requests = h.requests();
    assert_eq!(requests.len(), 1);
    match &requests[0].1 {
        ClientRequest::Decide { id, decision } => {
            assert_eq!(id.as_str(), "a-1");
            assert!(matches!(decision, Decision::Allow));
        }
        _ => panic!("expected a Decide request"),
    }
}

#[test]
fn denying_moves_to_the_next_row_and_each_row_decides_its_own_item() {
    let project = ProjectId::from("p-1");
    let first = chat("c-1", &project, ChatState::WaitingApproval);
    let second = chat("c-2", &project, ChatState::WaitingApproval);
    let first_id = first.id.clone();
    let second_id = second.id.clone();
    let mut h = Harness::new(
        gakode_views::overview::create(&serde_json::Value::Null),
        80,
        24,
    );
    h.overview(Overview {
        projects: vec![],
        chats: vec![first, second],
        attention: vec![
            approval("a-1", &project, &first_id),
            approval("a-2", &project, &second_id),
        ],
        terminals: vec![],
    });

    h.key("d");
    let first_requests = h.requests();
    assert_eq!(first_requests.len(), 1);
    let first_decided = match &first_requests[0].1 {
        ClientRequest::Decide { id, decision } => {
            assert!(matches!(decision, Decision::Deny { reason: None }));
            id.as_str().to_string()
        }
        _ => panic!("expected a Decide request"),
    };

    h.key("j");
    h.key("d");
    let second_requests = h.requests();
    assert_eq!(second_requests.len(), 1);
    let second_decided = match &second_requests[0].1 {
        ClientRequest::Decide { id, .. } => id.as_str().to_string(),
        _ => panic!("expected a Decide request"),
    };

    assert_ne!(
        first_decided, second_decided,
        "each row decides its own attention item"
    );
}

#[test]
fn deciding_without_a_pending_item_sends_nothing() {
    let project = ProjectId::from("p-1");
    let chat_summary = chat("c-1", &project, ChatState::Idle);
    let mut h = Harness::new(
        gakode_views::overview::create(&serde_json::Value::Null),
        80,
        24,
    );
    h.overview(Overview {
        projects: vec![],
        chats: vec![chat_summary],
        attention: vec![],
        terminals: vec![],
    });

    h.key("a");
    h.key("d");
    assert!(h.requests().is_empty());
}
