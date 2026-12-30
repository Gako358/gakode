mod common;

use gakode_chats::ChatService;
use gakode_contracts::testing::*;
use gakode_contracts::*;
use gakode_core::{CallId, ChatId, TurnId};
use serde_json::json;

#[test]
fn recovery_from_log_cut_at_every_record() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("recover");

    let chat_id = ChatId::new();
    let turn = TurnId::new();
    let call = ToolCall {
        id: CallId::new(),
        provider_id: "1".into(),
        name: "read_file".into(),
        args: json!({}),
    };

    let records: Vec<LogBody> = vec![
        LogBody::ChatCreated {
            project: project.id.clone(),
            root: project.root.clone(),
            agent: "lead".into(),
            profile: "test".into(),
            engine: EngineKind::Native,
            parent: None,
            title: "t".into(),
        },
        LogBody::TurnStarted {
            turn: turn.clone(),
            model: gakode_core::config::ModelRef {
                provider: "fake".into(),
                model: "model-a".into(),
            },
            variant: None,
            command: None,
        },
        LogBody::Message {
            turn: turn.clone(),
            message: Message {
                role: Role::User,
                parts: vec![Part::Text { text: "hi".into() }],
            },
        },
        LogBody::Message {
            turn: turn.clone(),
            message: Message {
                role: Role::Assistant,
                parts: vec![Part::ToolCall { call: call.clone() }],
            },
        },
    ];

    for cut in 1..=records.len() {
        let store = MemoryStore::new();
        for (i, body) in records[..cut].iter().enumerate() {
            if i == 0 {
                store.create(&chat_id, body.clone()).expect("create");
            } else {
                store.append(&chat_id, body.clone()).expect("append");
            }
        }

        let deps = common::make_deps_with_store(
            settings.clone(),
            &project,
            Vec::new(),
            Vec::new(),
            store.clone(),
        );

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let svc = ChatService::new(deps)
                .unwrap_or_else(|e| panic!("cut {cut} failed to recover: {e}"));
            let summaries = svc.watch().borrow().clone();
            let found = summaries
                .iter()
                .find(|s| s.id == chat_id)
                .unwrap_or_else(|| panic!("chat missing after cut {cut}"));

            if cut >= 2 {
                assert!(
                    matches!(found.state, ChatState::Interrupted),
                    "cut {cut} should close the open turn as interrupted, got {:?}",
                    found.state
                );
                let after = store.read(&chat_id).unwrap();
                assert!(
                    after.iter().any(|r| matches!(
                        r.body,
                        LogBody::TurnFinished {
                            outcome: FinishKind::Interrupted,
                            ..
                        }
                    )),
                    "cut {cut} should append an interrupted TurnFinished"
                );
                if cut == 4 {
                    let has_interrupted_output = after.iter().any(|r| match &r.body {
                        LogBody::Message { message, .. } => message.parts.iter().any(|p| match p {
                            Part::ToolOutput { result, .. } => {
                                matches!(result.status, ToolStatus::Interrupted)
                            }
                            _ => false,
                        }),
                        _ => false,
                    });
                    assert!(
                        has_interrupted_output,
                        "cut 4 should synthesize an interrupted tool output"
                    );
                }
            } else {
                assert!(
                    matches!(found.state, ChatState::Idle),
                    "cut {cut} should stay idle, got {:?}",
                    found.state
                );
            }
        });
    }
}
