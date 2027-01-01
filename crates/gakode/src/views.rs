pub fn registry() -> gakode_tui::Registry {
    let mut registry = gakode_tui::Registry::new();
    gakode_views::register(&mut registry);
    gakode_chatview::register(&mut registry);
    gakode_views_git::register(&mut registry);
    gakode_views_log::register(&mut registry);
    gakode_views_pr::register(&mut registry);
    gakode_views_review::register(&mut registry);
    gakode_views_notes::register(&mut registry);
    registry
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::str::FromStr;

    use gakode_contracts::{
        ChatState, ChatSummary, ClientRequest, McpStatus, Overview, ProjectState, ProjectSummary,
        TermKind, TermSummary,
    };
    use gakode_core::{InputEvent, Key, KeyCode, Mods, ProjectId, TermId};
    use gakode_tui::{Action, App, Binding, Cx, Place, ViewSpec};

    fn leader() -> Key {
        Key::from_str("C-SPC").unwrap()
    }

    fn press(app: &mut App, keys: &str) {
        for tok in keys.split_whitespace() {
            let key = Key::from_str(tok).unwrap_or_else(|_| panic!("invalid key token: {tok}"));
            app.handle_input(InputEvent::Key { key });
        }
    }

    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            app.handle_input(InputEvent::Key {
                key: Key {
                    code: KeyCode::Char(c),
                    mods: Mods::default(),
                },
            });
        }
    }

    fn ready_project(id: &str, with_gh: bool) -> ProjectSummary {
        ProjectSummary {
            id: ProjectId::from(id),
            root: PathBuf::from(format!("/tmp/{id}")),
            name: id.to_string(),
            state: ProjectState::Ready,
            jailed: true,
            profile: "default".to_string(),
            mcp: if with_gh {
                vec![McpStatus {
                    name: "gh".to_string(),
                    ok: true,
                    message: None,
                }]
            } else {
                Vec::new()
            },
            warnings: Vec::new(),
            last_used: 0,
        }
    }

    // The Keys table assigns every chord to exactly one owner; Registry::bind panics on a
    // collision, so assembling the real registry is the first point all owners meet.
    #[test]
    fn full_registry_has_no_duplicate_bindings() {
        let _ = super::registry();
    }

    #[test]
    fn git_push_force_with_lease_chain_from_git_status_queues_the_expected_project_tool_call() {
        let project = ready_project("p-1", false);
        let mut app = App::new(
            super::registry(),
            ViewSpec::project(&project.id),
            100,
            30,
            leader(),
        )
        .expect("view registered");
        app.overview(Overview {
            projects: vec![project.clone()],
            ..Overview::default()
        });
        app.take_outbox();

        press(&mut app, "SPC /");
        app.take_outbox();

        press(&mut app, "SPC g p");
        type_text(&mut app, "feature/lease");
        app.handle_input(InputEvent::Key {
            key: Key {
                code: KeyCode::Enter,
                mods: Mods::default(),
            },
        });
        app.handle_input(InputEvent::Key {
            key: Key {
                code: KeyCode::Down,
                mods: Mods::default(),
            },
        });
        app.handle_input(InputEvent::Key {
            key: Key {
                code: KeyCode::Enter,
                mods: Mods::default(),
            },
        });
        app.handle_input(InputEvent::Key {
            key: Key {
                code: KeyCode::Enter,
                mods: Mods::default(),
            },
        });

        assert!(!app.has_float(), "prompt/pick/confirm chain should close");

        let outbox = app.take_outbox();
        assert!(
            outbox.iter().any(|(_, req)| {
                matches!(
                    req,
                    ClientRequest::ProjectTool { project: req_project, tool, args }
                        if req_project == &project.id
                            && tool == "git__push"
                            && args.get("branch").and_then(serde_json::Value::as_str)
                                == Some("feature/lease")
                            && args.get("setUpstream").and_then(serde_json::Value::as_bool)
                                == Some(true)
                            && args.get("forceWithLease").and_then(serde_json::Value::as_bool)
                                == Some(true)
                )
            }),
            "force-with-lease path should queue git__push with lease in ProjectTool"
        );
    }

    #[test]
    fn pr_prompt_enter_opens_pr_view_in_current_pane_and_kicks_off_loading_requests() {
        let project = ready_project("p-1", true);
        let mut app = App::new(
            super::registry(),
            ViewSpec::project(&project.id),
            100,
            30,
            leader(),
        )
        .expect("view registered");
        app.overview(Overview {
            projects: vec![project.clone()],
            ..Overview::default()
        });
        app.take_outbox();

        press(&mut app, "SPC g r");
        type_text(&mut app, "42");
        app.handle_input(InputEvent::Key {
            key: Key {
                code: KeyCode::Enter,
                mods: Mods::default(),
            },
        });

        assert!(!app.has_float(), "PR prompt should close after Enter");

        let outbox = app.take_outbox();
        assert!(
            outbox.iter().any(|(_, req)| {
                matches!(
                    req,
                    ClientRequest::ProjectExec {
                        project: req_project,
                        argv,
                        ..
                    } if req_project == &project.id
                        && argv
                            == &vec![
                                "git".to_string(),
                                "remote".to_string(),
                                "get-url".to_string(),
                                "origin".to_string(),
                            ]
                )
            }),
            "opening PR from prompt should replace current pane and trigger repo resolution"
        );
    }

    #[test]
    fn close_others_in_project_closes_sibling_git_status_panes() {
        let project = ready_project("p-1", false);
        let mut app = App::new(
            super::registry(),
            ViewSpec::project(&project.id),
            100,
            30,
            leader(),
        )
        .expect("view registered");
        app.overview(Overview {
            projects: vec![project],
            ..Overview::default()
        });

        press(&mut app, "SPC /");
        app.take_outbox();
        press(&mut app, "C-w v");
        assert_eq!(
            app.pane_count(),
            2,
            "split should create two git-status panes"
        );

        press(&mut app, "SPC k p");

        assert_eq!(
            app.pane_count(),
            1,
            "close others in project should keep only the focused git-status pane"
        );
    }

    fn press_git_q_from_chat(chat_survives: bool) -> App {
        let project = ready_project("p-1", false);
        let mut chat = running_chat(&project.id, "c-1");
        chat.title = "my chat title".into();
        let mut overview = Overview {
            projects: vec![project],
            chats: vec![chat.clone()],
            ..Overview::default()
        };
        let mut app = App::new(
            super::registry(),
            ViewSpec::chat(&chat.id),
            100,
            30,
            leader(),
        )
        .expect("view registered");
        app.overview(overview.clone());
        // Opening git status twice must not make `q` return to git status itself.
        press(&mut app, "SPC g g");
        press(&mut app, "SPC g g");
        assert!(app.screen(100, 30).join("\n").contains("q back"));
        if !chat_survives {
            overview.chats.clear();
            app.overview(overview);
        }
        app.take_outbox();
        press(&mut app, "q");
        app
    }

    #[test]
    fn q_in_git_status_returns_to_the_chat_it_replaced() {
        let mut app = press_git_q_from_chat(true);
        assert!(
            app.take_outbox().iter().any(
                |(_, req)| matches!(req, ClientRequest::ChatWatch { chat } if chat.as_str() == "c-1")
            ),
            "the chat must be opened again"
        );
        assert!(!app.screen(100, 30).join("\n").contains("q back"));
    }

    #[test]
    fn q_in_git_status_returns_to_the_overview_when_the_chat_is_gone() {
        let mut app = press_git_q_from_chat(false);
        assert!(app.screen(100, 30).join("\n").contains("Overview"));
    }

    fn running_chat(project: &ProjectId, id: &str) -> ChatSummary {
        let mut chat = gakode_contracts::testing::chat_summary(id, ChatState::Tool);
        chat.project = project.clone();
        chat
    }

    fn queued_chat(project: &ProjectId, id: &str) -> ChatSummary {
        let mut chat = gakode_contracts::testing::chat_summary(id, ChatState::Idle);
        chat.project = project.clone();
        chat.queued = 1;
        chat
    }

    fn terminal(project: &ProjectId, id: &str, exited: Option<i32>) -> TermSummary {
        TermSummary {
            id: TermId::from(id),
            project: Some(project.clone()),
            title: "shell".to_string(),
            kind: TermKind::Shell,
            exited,
        }
    }

    fn one_project_close(outbox: &[(u64, ClientRequest)], project: &ProjectId) -> usize {
        outbox
            .iter()
            .filter(|(_, req)| matches!(req, ClientRequest::ProjectClose { project: p } if p == project))
            .count()
    }

    #[test]
    fn idle_project_shutdown_queues_one_project_close_and_returns_to_the_overview() {
        let project = ready_project("p-1", false);
        let mut app = App::new(
            super::registry(),
            ViewSpec::project(&project.id),
            100,
            30,
            leader(),
        )
        .expect("view registered");
        app.overview(Overview {
            projects: vec![project.clone()],
            ..Overview::default()
        });
        app.take_outbox();

        press(&mut app, "SPC e s");

        assert!(
            !app.has_float(),
            "an idle project must not ask for confirmation"
        );
        let outbox = app.take_outbox();
        assert_eq!(
            one_project_close(&outbox, &project.id),
            1,
            "SPC e s on an idle project must queue exactly one ProjectClose"
        );
        assert_eq!(app.pane_count(), 1, "shutdown must leave exactly one pane");
        assert!(
            app.screen(100, 30).join("\n").contains("Overview"),
            "shutdown must open the overview in the project's pane"
        );
    }

    fn open_other_project_view(cx: &mut Cx) {
        cx.act(Action::Open {
            spec: ViewSpec::project(&ProjectId::from("p-2")),
            place: Place::VSplit,
        });
    }

    #[test]
    fn shutdown_closes_only_the_target_projects_panes_and_opens_the_overview_in_its_place() {
        let p1 = ready_project("p-1", false);
        let p2 = ready_project("p-2", false);
        let mut registry = super::registry();
        registry.bind(Binding {
            keys: "Z z",
            label: "test: open the other project",
            command: "test.open-other-project",
        });
        registry.global("test.open-other-project", open_other_project_view);

        let mut app = App::new(registry, ViewSpec::project(&p1.id), 100, 30, leader())
            .expect("view registered");
        app.overview(Overview {
            projects: vec![p1.clone(), p2.clone()],
            ..Overview::default()
        });
        app.take_outbox();

        press(&mut app, "C-w v");
        assert_eq!(app.pane_count(), 2, "split should create a second p-1 pane");
        press(&mut app, "SPC Z z");
        assert_eq!(app.pane_count(), 3, "opening p-2 should add a third pane");
        // `focus_next` cycles pane ids in ascending order (1, 2, 3), so this always lands
        // back on one of the two p-1 panes created above, regardless of their layout.
        press(&mut app, "C-w w");

        press(&mut app, "SPC e s");

        assert!(
            !app.has_float(),
            "an idle project must not ask for confirmation"
        );
        let outbox = app.take_outbox();
        assert_eq!(
            one_project_close(&outbox, &p1.id),
            1,
            "shutdown must queue exactly one ProjectClose for the target project"
        );
        assert_eq!(
            one_project_close(&outbox, &p2.id),
            0,
            "the other project must not be closed"
        );
        assert_eq!(
            app.pane_count(),
            2,
            "only the other project's pane should remain beside the overview"
        );
    }

    #[test]
    fn shutdown_with_a_running_chat_asks_for_confirmation_and_y_shuts_down() {
        let project = ready_project("p-1", false);
        let chat = running_chat(&project.id, "c-1");
        let mut app = App::new(
            super::registry(),
            ViewSpec::project(&project.id),
            100,
            30,
            leader(),
        )
        .expect("view registered");
        app.overview(Overview {
            projects: vec![project.clone()],
            chats: vec![chat],
            ..Overview::default()
        });
        app.take_outbox();

        press(&mut app, "SPC e s");

        assert!(app.has_float(), "a running chat must ask for confirmation");
        assert!(
            app.take_outbox().is_empty(),
            "nothing must be queued before confirming"
        );

        press(&mut app, "y");

        assert!(!app.has_float(), "confirming must close the float");
        let outbox = app.take_outbox();
        assert_eq!(
            one_project_close(&outbox, &project.id),
            1,
            "confirming must queue exactly one ProjectClose"
        );
    }

    #[test]
    fn shutdown_with_a_queued_message_asks_for_confirmation() {
        let project = ready_project("p-1", false);
        let chat = queued_chat(&project.id, "c-1");
        let mut app = App::new(
            super::registry(),
            ViewSpec::project(&project.id),
            100,
            30,
            leader(),
        )
        .expect("view registered");
        app.overview(Overview {
            projects: vec![project.clone()],
            chats: vec![chat],
            ..Overview::default()
        });
        app.take_outbox();

        press(&mut app, "SPC e s");

        assert!(
            app.has_float(),
            "a queued message must ask for confirmation"
        );
        assert!(
            app.take_outbox().is_empty(),
            "nothing must be queued before confirming"
        );
    }

    #[test]
    fn shutdown_with_a_live_terminal_asks_for_confirmation() {
        let project = ready_project("p-1", false);
        let term = terminal(&project.id, "t-1", None);
        let mut app = App::new(
            super::registry(),
            ViewSpec::project(&project.id),
            100,
            30,
            leader(),
        )
        .expect("view registered");
        app.overview(Overview {
            projects: vec![project.clone()],
            terminals: vec![term],
            ..Overview::default()
        });
        app.take_outbox();

        press(&mut app, "SPC e s");

        assert!(app.has_float(), "a live terminal must ask for confirmation");
        assert!(
            app.take_outbox().is_empty(),
            "nothing must be queued before confirming"
        );
    }

    #[test]
    fn shutdown_confirmation_n_and_esc_cancel_without_queuing_anything() {
        let project = ready_project("p-1", false);
        for decline in ["n", "ESC"] {
            let chat = running_chat(&project.id, "c-1");
            let mut app = App::new(
                super::registry(),
                ViewSpec::project(&project.id),
                100,
                30,
                leader(),
            )
            .expect("view registered");
            app.overview(Overview {
                projects: vec![project.clone()],
                chats: vec![chat],
                ..Overview::default()
            });
            app.take_outbox();

            press(&mut app, "SPC e s");
            assert!(app.has_float(), "a running chat must ask for confirmation");

            press(&mut app, decline);

            assert!(
                !app.has_float(),
                "{decline} must close the confirmation float"
            );
            assert!(
                app.take_outbox().is_empty(),
                "{decline} must not queue a ProjectClose"
            );
        }
    }

    #[test]
    fn shutdown_with_only_an_exited_terminal_needs_no_confirmation() {
        let project = ready_project("p-1", false);
        let term = terminal(&project.id, "t-1", Some(0));
        let mut app = App::new(
            super::registry(),
            ViewSpec::project(&project.id),
            100,
            30,
            leader(),
        )
        .expect("view registered");
        app.overview(Overview {
            projects: vec![project.clone()],
            terminals: vec![term],
            ..Overview::default()
        });
        app.take_outbox();

        press(&mut app, "SPC e s");

        assert!(
            !app.has_float(),
            "an exited terminal alone must not ask for confirmation"
        );
        let outbox = app.take_outbox();
        assert_eq!(
            one_project_close(&outbox, &project.id),
            1,
            "shutdown must still queue one ProjectClose"
        );
    }

    #[test]
    fn shutdown_confirmation_with_a_multiline_name_keeps_line_count_and_key_line() {
        let mut project = ready_project("p-1", false);
        project.name = "line\n".repeat(20);
        let chat = running_chat(&project.id, "c-1");
        let mut app = App::new(
            super::registry(),
            ViewSpec::project(&project.id),
            100,
            30,
            leader(),
        )
        .expect("view registered");
        app.overview(Overview {
            projects: vec![project.clone()],
            chats: vec![chat],
            ..Overview::default()
        });
        app.take_outbox();

        press(&mut app, "SPC e s");
        assert!(app.has_float(), "a running chat must ask for confirmation");

        // The confirm float is `centered_rect(100x30, 60, 50)` -> Rect{x:20,y:7,w:60,h:15};
        // its bordered inner area is rows 8..=20, cols 21..79.
        let screen = app.screen(100, 30);
        let inner_lines: Vec<String> = screen[8..=20]
            .iter()
            .map(|row| row.chars().skip(21).take(58).collect::<String>())
            .filter(|line| !line.trim().is_empty())
            .collect();
        assert_eq!(
            inner_lines.len(),
            3,
            "a project name full of newlines must not inflate the confirmation's line count:\n{inner_lines:?}"
        );
        assert!(
            inner_lines
                .iter()
                .any(|line| line.contains("y: shut down  n: cancel")),
            "the key line must stay inside the fixed-size confirmation box:\n{inner_lines:?}"
        );
    }

    #[test]
    fn shutdown_notice_with_a_multiline_project_name_stays_one_line() {
        let mut project = ready_project("p-1", false);
        project.name = "line\n".repeat(5) + "tab\tTAILMARK";
        let mut app = App::new(
            super::registry(),
            ViewSpec::project(&project.id),
            100,
            30,
            leader(),
        )
        .expect("view registered");
        app.overview(Overview {
            projects: vec![project.clone()],
            ..Overview::default()
        });
        app.take_outbox();

        press(&mut app, "SPC e s");
        assert!(
            !app.has_float(),
            "an idle project must not ask for confirmation"
        );

        let notice_row = app.screen(100, 30)[29].clone();
        assert!(
            !notice_row.contains('\n') && !notice_row.contains('\t'),
            "the notice row must not contain a raw newline or tab:\n{notice_row:?}"
        );
        assert!(
            notice_row.contains("TAILMARK"),
            "a name with embedded newlines/tabs must still show as one whole line, not get \
             cut off at the first control character:\n{notice_row:?}"
        );
    }

    #[test]
    fn stop_turn_key_e_q_in_a_chat_pane_queues_chat_cancel() {
        let project = ready_project("p-1", false);
        let chat = running_chat(&project.id, "c-1");
        let chat_id = chat.id.clone();
        let mut app = App::new(
            super::registry(),
            ViewSpec::chat(&chat_id),
            100,
            30,
            leader(),
        )
        .expect("view registered");
        app.overview(Overview {
            projects: vec![project],
            chats: vec![chat],
            ..Overview::default()
        });
        app.take_outbox();

        press(&mut app, "SPC e q");

        let outbox = app.take_outbox();
        assert!(
            outbox.iter().any(
                |(_, req)| matches!(req, ClientRequest::ChatCancel { chat } if chat == &chat_id)
            ),
            "SPC e q must send ChatCancel for the focused chat"
        );
    }
}
