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

    use gakode_contracts::{ClientRequest, McpStatus, Overview, ProjectState, ProjectSummary};
    use gakode_core::{InputEvent, Key, KeyCode, Mods, ProjectId};
    use gakode_tui::{App, ViewSpec};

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
}
