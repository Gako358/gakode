//! End-to-end tests for the gakode program and its wiring (IF-18). They use a temporary XDG
//! environment, a local fake HTTP model server, and an unjailed worker beside
//! `env!("CARGO_BIN_EXE_gakode")`; they never touch the real daemon, systemd unit, state or
//! accounts. Run `cargo build` on the workspace first so the worker binary exists.

mod support;

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::Duration;

use gakode_contracts::{
    ChatPush, ChatState, ClientRequest, ClientResponse, Part, TermFrame, TermKind, TermOpen,
    Terminals, ToolContent, ToolStatus,
};
use gakode_core::TermId;
use tokio::time::Instant;

#[tokio::test]
async fn ac01_gakode_starts_the_daemon_itself_and_status_reports_it() {
    let (addr, _log) = support::spawn_fake_model_server().await;
    let env = support::Env::new(addr).await;

    let status_before = env.run_cli(&["status"]).await;
    assert!(
        String::from_utf8_lossy(&status_before.stdout).contains("not running"),
        "status before any daemon exists: {status_before:?}"
    );

    // `gakode` with no subcommand (the attach path) must start the daemon itself through
    // start.rs's detached-spawn path: there is no systemd user unit in this sandbox, so it
    // falls back to `spawn_detached`. The daemon it starts outlives this child process.
    let mut attach = env.spawn_cli_attach();
    support::wait_for_socket(&env.paths.socket(), Duration::from_secs(15)).await;
    let _ = attach.kill();
    let _ = attach.wait();

    let mut client = env.connect().await;
    let overview_ack = support::request(&client, ClientRequest::WatchOverview).await;
    assert!(matches!(overview_ack, ClientResponse::Done));
    let mut pushes = client.pushes();
    let push = tokio::time::timeout(Duration::from_secs(5), pushes.recv())
        .await
        .expect("an overview push arrives")
        .expect("pushes channel stays open");
    match push {
        gakode_contracts::Push::Overview { overview } => {
            assert!(overview.projects.is_empty());
            assert!(overview.chats.is_empty());
        }
        other => panic!("expected an Overview push, got {other:?}"),
    }

    let status_after = env.run_cli(&["status"]).await;
    assert!(status_after.status.success());
    let stdout = String::from_utf8_lossy(&status_after.stdout);
    assert!(stdout.contains("running"), "status output: {stdout}");

    let _ = support::request(&client, ClientRequest::Shutdown { force: true }).await;
}

#[tokio::test]
async fn gakode_reports_a_broken_config_file_instead_of_a_generic_timeout() {
    let (addr, _log) = support::spawn_fake_model_server().await;
    let env = support::Env::new(addr).await;
    std::fs::write(&env.paths.config_file, "{ not valid json")
        .expect("overwrite config.json with something broken");

    let started = std::time::Instant::now();
    let output = env.run_cli(&[]).await;
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "a daemon that fails to start on a broken config must be reported promptly, not only \
         after the full connect timeout"
    );
    assert!(
        !output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("exited before starting"),
        "stderr must explain that the daemon itself failed, not report a generic timeout: \
         {stderr}"
    );
}

#[tokio::test]
async fn ac03_terminal_and_a_running_turn_survive_a_client_disconnect() {
    let (addr, _log) = support::spawn_fake_model_server().await;
    let mut env = support::Env::new(addr).await;
    env.start_daemon().await;
    let marker = env.root.join("term-marker");

    let (term_id, chat) = {
        let mut client = env.connect().await;
        support::request(&client, ClientRequest::WatchOverview).await;
        let mut pushes = client.pushes();
        let project =
            support::open_unjailed_project(&client, &mut pushes, env.project_root()).await;
        let chat = support::create_chat(&client, &project, "test").await;

        let response = support::request(
            &client,
            ClientRequest::TermOpen {
                open: TermOpen {
                    project: None,
                    cwd: env.project_root(),
                    kind: TermKind::Command {
                        argv: vec![
                            "sh".into(),
                            "-c".into(),
                            format!("sleep 2 && touch {}", marker.display()),
                        ],
                    },
                    title: None,
                    cols: 80,
                    rows: 24,
                },
            },
        )
        .await;
        let term_id = match response {
            ClientResponse::Term { id } => id,
            other => panic!("expected a Term id, got {other:?}"),
        };

        // A model turn that is still running must also survive the disconnect below, not only
        // the shell command in the terminal.
        support::send_text(&client, &chat, "SLOW_TURN: this reply takes a while").await;
        support::wait_for_chat(&mut pushes, &chat, Duration::from_secs(5), |summary| {
            !matches!(summary.state, ChatState::Idle)
        })
        .await;

        (term_id, chat)
        // `client` drops here: closing its connection, like a closed pane.
    };

    tokio::time::sleep(Duration::from_millis(2_500)).await;
    assert!(
        marker.exists(),
        "the shell command must keep running while no client is attached"
    );

    let mut client = env.connect().await;
    support::request(&client, ClientRequest::WatchOverview).await;
    let mut pushes = client.pushes();
    support::wait_for_chat(&mut pushes, &chat, Duration::from_secs(10), |summary| {
        matches!(summary.state, ChatState::Idle)
    })
    .await;

    let response = support::request(
        &client,
        ClientRequest::TermWatch {
            term: term_id,
            cols: 80,
            rows: 24,
        },
    )
    .await;
    assert!(matches!(response, ClientResponse::Done));
}

#[tokio::test]
async fn ac04_daemon_crash_recovers_and_resends_full_tool_history() {
    let (addr, log) = support::spawn_fake_model_server().await;
    let mut env = support::Env::new(addr).await;
    env.start_daemon().await;

    let mut client = env.connect().await;
    support::request(&client, ClientRequest::WatchOverview).await;
    let mut pushes = client.pushes();
    let project = support::open_unjailed_project(&client, &mut pushes, env.project_root()).await;
    let chat = support::create_chat_with_agent(&client, &project, Some("test-lead"), "test").await;

    support::send_text(&client, &chat, "CRASH_TOOL_TEST: run a command then crash").await;
    support::wait_for_chat(&mut pushes, &chat, Duration::from_secs(10), |summary| {
        matches!(summary.state, ChatState::Tool)
    })
    .await;

    env.kill_daemon_hard();
    env.start_daemon().await;

    let mut client2 = env.connect().await;
    support::request(&client2, ClientRequest::WatchOverview).await;
    let mut pushes2 = client2.pushes();
    support::wait_for_chat(&mut pushes2, &chat, Duration::from_secs(10), |summary| {
        matches!(summary.state, ChatState::Interrupted)
    })
    .await;

    support::send_text(&client2, &chat, "CRASH_TOOL_TEST: please continue").await;
    support::wait_for_chat(&mut pushes2, &chat, Duration::from_secs(15), |summary| {
        matches!(summary.state, ChatState::Idle)
    })
    .await;

    let continuations: Vec<_> = log
        .snapshot()
        .into_iter()
        .filter(|r| r.body.contains("CRASH_TOOL_TEST") && r.body.contains("\"tool_result\""))
        .collect();
    assert!(
        !continuations.is_empty(),
        "the resumed turn must resend the earlier tool call's history to the model"
    );
    assert!(
        continuations.iter().any(|r| r.body.contains("crash_call")),
        "the resent history must include a result for the call that was running at crash time"
    );
    let _ = project;
}

#[tokio::test]
async fn ac05_lead_chat_reads_edits_runs_and_spawns_two_concurrent_subagents() {
    let (addr, log) = support::spawn_fake_model_server().await;
    let mut env = support::Env::new(addr).await;
    std::fs::write(env.project_root().join("README.md"), "sentinel-read-xyz\n")
        .expect("seed README.md");
    std::fs::write(env.project_root().join("NOTES.md"), "sentinel-cafe\n").expect("seed NOTES.md");
    env.start_daemon().await;

    let mut client = env.connect().await;
    support::request(&client, ClientRequest::WatchOverview).await;
    let mut pushes = client.pushes();
    let project = support::open_unjailed_project(&client, &mut pushes, env.project_root()).await;
    let chat = support::create_chat_with_agent(&client, &project, Some("test-lead"), "test").await;

    support::send_text(
        &client,
        &chat,
        "read README.md, edit NOTES.md, run a command and start two sub-agents",
    )
    .await;
    support::wait_for_chat(&mut pushes, &chat, Duration::from_secs(5), |summary| {
        !matches!(summary.state, ChatState::Idle)
    })
    .await;
    support::wait_for_chat(&mut pushes, &chat, Duration::from_secs(30), |summary| {
        matches!(summary.state, ChatState::Idle)
    })
    .await;

    // The real worker must have actually run read_file, edit_file and shell_command: each had
    // an independently checkable effect.
    let notes = std::fs::read_to_string(env.project_root().join("NOTES.md")).expect("NOTES.md");
    assert_eq!(
        notes, "updated\n",
        "edit_file must really have run through the unjailed worker"
    );
    assert!(
        env.project_root().join("shell-effect.marker").exists(),
        "shell_command must really have run through the unjailed worker"
    );
    assert!(
        log.any_contains("sentinel-read-xyz"),
        "read_file's real file content must have reached the model as a tool result"
    );

    // Two sub-agents really ran as their own model turns, and genuinely overlapped rather than
    // running one after another.
    let subagent_requests = log.subagent_shaped();
    assert_eq!(
        subagent_requests.len(),
        2,
        "both sub-agents must have made exactly one model request each, got {}",
        subagent_requests.len()
    );
    let (a, b) = (&subagent_requests[0], &subagent_requests[1]);
    assert!(
        a.started_at < b.finished_at && b.started_at < a.finished_at,
        "the two sub-agent turns must run at the same time, not serialized"
    );

    // Both sub-agent reports must come back as tool results in the lead's own history.
    let final_request = log
        .snapshot()
        .into_iter()
        .rev()
        .find(|r| r.body.contains("gakode__spawn_agent") && r.body.contains("\"tool_result\""))
        .expect("a final lead request carrying both sub-agent results");
    assert!(final_request.body.contains("spawn_agent_a"));
    assert!(final_request.body.contains("spawn_agent_b"));
}

#[tokio::test]
async fn ac05_shipped_lead_delegates_edits_and_command_to_parallel_subagents() {
    let (addr, log) = support::spawn_fake_model_server().await;
    let mut env = support::Env::new(addr).await;
    std::fs::write(env.project_root().join("README.md"), "sentinel-read-xyz\n")
        .expect("seed README.md");
    std::fs::write(env.project_root().join("NOTES.md"), "sentinel-cafe\n").expect("seed NOTES.md");
    env.start_daemon().await;

    let mut client = env.connect().await;
    support::request(&client, ClientRequest::WatchOverview).await;
    let mut pushes = client.pushes();
    let project = support::open_unjailed_project(&client, &mut pushes, env.project_root()).await;
    let chat = support::create_chat(&client, &project, "test").await;

    support::send_text(
        &client,
        &chat,
        "SHIPPED_LEAD_WORKFLOW: delegate read/edit and shell work to two parallel sub-agents",
    )
    .await;
    support::wait_for_chat(&mut pushes, &chat, Duration::from_secs(5), |summary| {
        !matches!(summary.state, ChatState::Idle)
    })
    .await;
    support::wait_for_chat(&mut pushes, &chat, Duration::from_secs(30), |summary| {
        matches!(summary.state, ChatState::Idle)
    })
    .await;

    let notes = std::fs::read_to_string(env.project_root().join("NOTES.md")).expect("NOTES.md");
    assert_eq!(notes, "updated\n");
    assert!(env.project_root().join("shell-effect.marker").exists());
    assert!(
        log.any_contains("sentinel-read-xyz"),
        "the delegated read_file result must reach the model"
    );

    let snapshot = log.snapshot();
    let ship_a = snapshot
        .iter()
        .find(|r| {
            !r.body.contains("\"tool_result\"")
                && !r.body.contains("gakode__spawn_agent")
                && r.body.contains("SHIPPED_LEAD_WORKFLOW ship-a")
        })
        .expect("a first sub-agent request for ship-a");
    let ship_b = snapshot
        .iter()
        .find(|r| {
            !r.body.contains("\"tool_result\"")
                && !r.body.contains("gakode__spawn_agent")
                && r.body.contains("SHIPPED_LEAD_WORKFLOW ship-b")
        })
        .expect("a first sub-agent request for ship-b");
    assert!(
        ship_a.started_at < ship_b.finished_at && ship_b.started_at < ship_a.finished_at,
        "the shipped lead's two delegated sub-agents must run concurrently"
    );

    let final_request = snapshot
        .iter()
        .rfind(|r| r.body.contains("gakode__spawn_agent"))
        .expect("a final lead request");
    let body: serde_json::Value = serde_json::from_str(&final_request.body).expect("lead JSON");
    let results: Vec<_> = body["messages"]
        .as_array()
        .expect("lead messages")
        .iter()
        .filter(|message| message["role"] == "user")
        .flat_map(|message| message["content"].as_array().expect("message content"))
        .filter(|block| block["type"] == "tool_result")
        .collect();
    for (id, sentinel) in [
        ("spawn_agent_a", "child-a-done-sentinel"),
        ("spawn_agent_b", "child-b-done-sentinel"),
    ] {
        let result = results
            .iter()
            .find(|block| block["tool_use_id"] == id)
            .unwrap_or_else(|| panic!("missing tool_result for {id}"));
        assert_eq!(result["is_error"], false, "failed tool_result for {id}");
        let content = result["content"].as_array().expect("report content");
        assert!(
            content.iter().any(|part| {
                part["type"] == "text"
                    && part["text"]
                        .as_str()
                        .is_some_and(|text| text.contains(sentinel))
            }),
            "expected {sentinel} in tool_result for {id}"
        );
    }
}

#[tokio::test]
async fn ac08_private_profile_denies_a_disallowed_model_and_sends_no_request() {
    let (addr, log) = support::spawn_fake_model_server().await;
    let mut env = support::Env::new(addr).await;
    env.start_daemon().await;

    let mut client = env.connect().await;
    support::request(&client, ClientRequest::WatchOverview).await;
    let mut pushes = client.pushes();
    let project = support::open_unjailed_project(&client, &mut pushes, env.project_root()).await;
    let chat = support::create_chat(&client, &project, "private").await;

    support::send_text(&client, &chat, "DENY_MODEL_TEST: try the copilot model").await;
    support::wait_for_chat(&mut pushes, &chat, Duration::from_secs(5), |summary| {
        !matches!(summary.state, ChatState::Idle)
    })
    .await;
    support::wait_for_chat(&mut pushes, &chat, Duration::from_secs(15), |summary| {
        matches!(summary.state, ChatState::Idle)
    })
    .await;

    assert!(
        log.subagent_shaped().is_empty(),
        "a denied spawn_agent must never send a request shaped like the sub-agent's own turn"
    );

    let watch_ack =
        support::request(&client, ClientRequest::ChatWatch { chat: chat.clone() }).await;
    assert!(matches!(watch_ack, ClientResponse::Done));
    let snapshot = loop {
        match tokio::time::timeout(Duration::from_secs(5), pushes.recv())
            .await
            .expect("chat snapshot arrives")
            .expect("pushes channel stays open")
        {
            gakode_contracts::Push::Chat {
                chat: pushed_chat,
                item: ChatPush::Reset { snapshot },
            } if pushed_chat == chat => break snapshot,
            _ => continue,
        }
    };

    let denied = snapshot.records.iter().any(|record| match &record.body {
        gakode_contracts::LogBody::Message { message, .. } => {
            message.parts.iter().any(|part| match part {
                Part::ToolOutput { result, .. } => {
                    result.status == ToolStatus::Denied
                        && result.content.iter().any(|content| match content {
                            ToolContent::Text { text } => text.contains("test/test-model"),
                            _ => false,
                        })
                }
                _ => false,
            })
        }
        _ => false,
    });
    assert!(
        denied,
        "spawn_agent with a github-copilot model under profile `private` must be denied and \
         list the allowed models"
    );
    let _ = project;
}

#[tokio::test]
async fn ac11_cancel_stops_a_unique_command_within_3s_and_the_next_message_still_works() {
    let (addr, _log) = support::spawn_fake_model_server().await;
    let mut env = support::Env::new(addr).await;
    env.start_daemon().await;

    let mut client = env.connect().await;
    support::request(&client, ClientRequest::WatchOverview).await;
    let mut pushes = client.pushes();
    let project = support::open_unjailed_project(&client, &mut pushes, env.project_root()).await;
    let chat = support::create_chat_with_agent(&client, &project, Some("test-lead"), "test").await;

    let dur = support::unique_sleep_seconds();
    support::send_text(
        &client,
        &chat,
        &format!("CANCEL_TEST dur={dur}: run a long command"),
    )
    .await;
    support::wait_for_chat(&mut pushes, &chat, Duration::from_secs(10), |summary| {
        matches!(summary.state, ChatState::Tool)
    })
    .await;

    let cancelled_at = std::time::Instant::now();
    support::request(&client, ClientRequest::ChatCancel { chat: chat.clone() }).await;
    support::wait_for_chat(&mut pushes, &chat, Duration::from_secs(3), |summary| {
        matches!(summary.state, ChatState::Idle)
    })
    .await;
    assert!(
        cancelled_at.elapsed() < Duration::from_secs(3),
        "cancellation must land within 3 seconds"
    );

    tokio::time::sleep(Duration::from_millis(500)).await;
    if let Ok(leftover) = std::process::Command::new("pgrep")
        .args(["-f", &format!("sleep {dur}")])
        .output()
    {
        assert!(
            !leftover.status.success(),
            "the cancelled shell command (unique duration {dur}) must not still be running"
        );
    }

    support::send_text(&client, &chat, "CANCEL_TEST_FOLLOWUP: are you still there").await;
    support::wait_for_chat(&mut pushes, &chat, Duration::from_secs(5), |summary| {
        !matches!(summary.state, ChatState::Idle)
    })
    .await;
    support::wait_for_chat(&mut pushes, &chat, Duration::from_secs(10), |summary| {
        matches!(summary.state, ChatState::Idle)
    })
    .await;
    let _ = project;
}

#[tokio::test]
async fn ac11_cancel_reaches_mcp_server_within_3s_and_next_turn_works() {
    use gakode_contracts::{LogBody, Role};
    use tokio::time::{Instant, timeout_at};

    let (addr, _log) = support::spawn_fake_model_server().await;
    let marker = std::env::temp_dir().join(format!(
        "gakode-mcp-cancelled-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock")
            .as_nanos()
    ));
    let mut env = support::Env::new_with_mcp_cancel_marker(addr, marker.clone()).await;
    env.start_daemon().await;

    let mut client = env.connect().await;
    support::request(&client, ClientRequest::WatchOverview).await;
    let mut pushes = client.pushes();
    let project = support::open_unjailed_project(&client, &mut pushes, env.project_root()).await;
    let chat = support::create_chat(&client, &project, "test").await;

    support::send_text(
        &client,
        &chat,
        "CANCEL_MCP_TEST: call fake mcp hang then cancel",
    )
    .await;
    // Tool state can precede dispatch; only the server can confirm the call is in flight.
    let entered = support::hang_entered_marker(&marker);
    let ready_by = Instant::now() + Duration::from_secs(10);
    support::wait_for_chat(&mut pushes, &chat, Duration::from_secs(10), |summary| {
        matches!(summary.state, ChatState::Tool)
    })
    .await;
    support::wait_for_marker(&entered, ready_by, "the fake MCP server must enter hang").await;
    assert!(
        !marker.exists(),
        "unexpected cancellation before ChatCancel"
    );

    let deadline = Instant::now() + Duration::from_secs(3);
    let response = timeout_at(
        deadline,
        support::request(&client, ClientRequest::ChatCancel { chat: chat.clone() }),
    )
    .await
    .expect("ChatCancel must return within 3 seconds");
    assert!(matches!(response, ClientResponse::Done));
    support::wait_for_chat(&mut pushes, &chat, deadline - Instant::now(), |summary| {
        matches!(summary.state, ChatState::Idle)
    })
    .await;
    support::wait_for_marker(
        &marker,
        deadline,
        "the fake MCP server must acknowledge notifications/cancelled",
    )
    .await;
    assert!(
        Instant::now() < deadline,
        "MCP cancellation must settle within 3 seconds"
    );

    support::send_text(&client, &chat, "CANCEL_MCP_TEST_FOLLOWUP: still there?").await;
    support::wait_for_chat(&mut pushes, &chat, Duration::from_secs(5), |summary| {
        !matches!(summary.state, ChatState::Idle)
    })
    .await;
    support::wait_for_chat(&mut pushes, &chat, Duration::from_secs(10), |summary| {
        matches!(summary.state, ChatState::Idle)
    })
    .await;

    let history = support::request(
        &client,
        ClientRequest::ChatHistory {
            chat,
            before: u64::MAX,
        },
    )
    .await;
    let ClientResponse::Records { records } = history else {
        panic!("expected chat history, got {history:?}");
    };
    let reply = records.iter().rev().find_map(|record| match &record.body {
        LogBody::Message { message, .. } if message.role == Role::Assistant => Some(message),
        _ => None,
    });
    assert!(
        reply.is_some_and(|message| message.parts.iter().any(|part| {
            matches!(part, Part::Text { text } if text == "follow up done after mcp cancel")
        })),
        "expected the assistant's reply to the follow-up, got {reply:?}"
    );

    let _ = std::fs::remove_file(&entered);
    let _ = std::fs::remove_file(&marker);
}

#[tokio::test]
async fn ac11_cancel_reaches_a_running_subagent_within_3s() {
    let (addr, log) = support::spawn_fake_model_server().await;
    let mut env = support::Env::new(addr).await;
    env.start_daemon().await;

    let mut client = env.connect().await;
    support::request(&client, ClientRequest::WatchOverview).await;
    let mut pushes = client.pushes();
    let project = support::open_unjailed_project(&client, &mut pushes, env.project_root()).await;
    let chat = support::create_chat(&client, &project, "test").await;

    support::send_text(
        &client,
        &chat,
        "CANCEL_SUBAGENT_TEST: spawn a sub-agent then cancel",
    )
    .await;

    let mut subagent_id = None;
    support::wait_for_overview(&mut pushes, Duration::from_secs(10), |overview| {
        subagent_id = overview
            .chats
            .iter()
            .find(|c| c.parent.as_ref() == Some(&chat))
            .map(|c| c.id.clone());
        subagent_id.is_some()
    })
    .await;
    let subagent_id = subagent_id.expect("the sub-agent's chat id must appear in the overview");

    let cancelled_at = std::time::Instant::now();
    support::request(&client, ClientRequest::ChatCancel { chat: chat.clone() }).await;
    support::wait_for_chat(
        &mut pushes,
        &subagent_id,
        Duration::from_secs(3),
        |summary| {
            !matches!(
                summary.state,
                ChatState::Starting
                    | ChatState::Thinking
                    | ChatState::Responding
                    | ChatState::Tool
                    | ChatState::WaitingAgents
            )
        },
    )
    .await;
    assert!(
        cancelled_at.elapsed() < Duration::from_secs(3),
        "cancelling the lead chat must reach the running sub-agent within 3 seconds"
    );
    assert!(
        log.subagent_shaped().len() <= 1,
        "the cancelled sub-agent must not have been given a second turn"
    );
    let _ = project;
}

#[test]
fn registry_rejects_a_duplicate_key_binding() {
    let result = std::panic::catch_unwind(|| {
        let mut registry = gakode_tui::Registry::new();
        registry.bind(gakode_tui::Binding {
            keys: "SPC z z",
            label: "first",
            command: "test.first",
        });
        registry.bind(gakode_tui::Binding {
            keys: "SPC z z",
            label: "second",
            command: "test.second",
        });
    });
    assert!(
        result.is_err(),
        "binding the same key chord twice must panic, as the Keys table's owner column assumes"
    );
}

#[tokio::test]
async fn client_reexecutes_the_daemons_exe_once_on_a_protocol_mismatch() {
    let (addr, _log) = support::spawn_fake_model_server().await;
    let env = support::Env::new(addr).await;
    let socket_path = env.paths.socket();
    let marker = env.root.join("reexec-marker");
    let script = env.root.join("reexec-target.sh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\necho \"reexeced:$GAKODE_REEXEC\" > {}\nexit 0\n",
            marker.display()
        ),
    )
    .expect("write script");
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();

    let listener = tokio::net::UnixListener::bind(&socket_path).expect("bind fake daemon socket");
    let script_for_server: PathBuf = script.clone();
    tokio::spawn(async move {
        let (mut stream, _) = match listener.accept().await {
            Ok(pair) => pair,
            Err(_) => return,
        };
        let _hello: Option<gakode_contracts::ClientFrame> =
            gakode_core::read_frame(&mut stream).await.unwrap_or(None);
        let mismatch = gakode_contracts::ServerFrame::Mismatch {
            protocol: gakode_contracts::PROTOCOL,
            build: "fake".into(),
            exe: script_for_server,
        };
        let _ = gakode_core::write_frame(&mut stream, &mismatch).await;
    });

    let output = env.run_cli(&["status"]).await;
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let content = std::fs::read_to_string(&marker).expect("the re-exec target must have run");
    assert_eq!(content.trim(), "reexeced:1");
}

/// Renders a `TermFrame`'s rows the same way `support::wait_for_screen` does internally, so a
/// substring check can span the whole screen.
fn frame_text(frame: &TermFrame) -> String {
    frame
        .changed
        .iter()
        .map(|row| row.runs.iter().map(|r| r.text.as_str()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Finds `needle` on some row of `frame` and returns that row and the column right after it.
/// Assumes plain ASCII (one cell per character), which is all the tests below type.
fn find_text_end(frame: &TermFrame, needle: &str) -> Option<(u16, u16)> {
    frame.changed.iter().find_map(|row| {
        let line: String = row.runs.iter().map(|r| r.text.as_str()).collect();
        let idx = line.find(needle)?;
        let end = line[..idx + needle.len()].chars().count();
        Some((row.y as u16, end as u16))
    })
}

/// Like `support::wait_for_screen`, but also returns the cursor, checked together with the
/// text to avoid a cursor that lags the text by one poll. Injects no mouse event to flush a
/// redraw, unlike `support::wait_for_screen`: a missing redraw must show up as a timeout, not
/// be nudged into appearing.
async fn wait_for_frame(
    service: &gakode_term::TermService,
    id: &TermId,
    timeout: Duration,
    mut pred: impl FnMut(&TermFrame) -> bool,
) -> TermFrame {
    let mut rev = service.revision(id).expect("terminal exists");
    let deadline = Instant::now() + timeout;
    loop {
        let frame = service.frame(id, None).expect("terminal exists");
        if pred(&frame) {
            return frame;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            panic!(
                "timed out waiting for the expected screen content and cursor, last seen:\n{}\ncursor: {:?}",
                frame_text(&frame),
                frame.cursor
            );
        }
        let _ =
            tokio::time::timeout(remaining.min(Duration::from_millis(150)), rev.changed()).await;
    }
}

#[tokio::test]
async fn screen_discover_without_roots_reports_it_and_keys_still_work() {
    let (addr, _log) = support::spawn_fake_model_server().await;
    let mut env = support::Env::new_for_screen_test(addr).await;
    env.start_daemon().await;

    let service = gakode_term::TermService::new();
    let term = support::open_screen(&service, &env, 100, 30).await;

    wait_for_frame(&service, &term, Duration::from_secs(15), |frame| {
        let text = frame_text(frame);
        text.contains("Overview")
            && text.contains("no projects yet: SPC p r adds one, SPC p d finds them")
    })
    .await;

    support::send_keys(&service, &term, &["SPC", "p", "d"]).await;
    wait_for_frame(&service, &term, Duration::from_secs(5), |frame| {
        frame_text(frame)
            .contains("no project roots set (projects.discover); SPC p r adds a project")
    })
    .await;

    support::send_keys(&service, &term, &["SPC"]).await;
    wait_for_frame(&service, &term, Duration::from_secs(5), |frame| {
        frame_text(frame).contains("Maximize window")
    })
    .await;

    support::send_keys(&service, &term, &["ESC"]).await;
    wait_for_frame(&service, &term, Duration::from_secs(5), |frame| {
        !frame_text(frame).contains("Maximize window")
    })
    .await;

    support::send_keys(&service, &term, &["SPC", "e", "e"]).await;
    wait_for_frame(&service, &term, Duration::from_secs(5), |frame| {
        frame_text(frame).contains("No project selected: SPC p p to switch, SPC p r to add one")
    })
    .await;

    gakode_contracts::Terminals::close(&*service, &term)
        .await
        .expect("close the pty");
}

#[tokio::test]
async fn screen_discover_with_roots_lists_projects_and_escape_closes() {
    let (addr, _log) = support::spawn_fake_model_server().await;
    let mut env = support::Env::new_for_screen_test(addr).await;

    // Kept short, outside `env.root` (already a long name): the discover popup draws the full
    // path unwrapped, so a longer one would run off-screen in the 100-col pty before either
    // child's name appears.
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock")
        .subsec_nanos();
    let discover_root = std::env::temp_dir().join(format!("gkd{nanos}"));
    std::fs::create_dir_all(discover_root.join("projA")).expect("seed projA");
    std::fs::create_dir_all(discover_root.join("projB")).expect("seed projB");

    let config_bytes = std::fs::read(&env.paths.config_file).expect("read config.json");
    let mut config: serde_json::Value =
        serde_json::from_slice(&config_bytes).expect("parse config.json");
    config["projects"]["discover"] = serde_json::json!([discover_root]);
    std::fs::write(
        &env.paths.config_file,
        serde_json::to_vec_pretty(&config).expect("serialize config.json"),
    )
    .expect("rewrite config.json with a discover root");

    env.start_daemon().await;

    let service = gakode_term::TermService::new();
    let term = support::open_screen(&service, &env, 100, 30).await;
    wait_for_frame(&service, &term, Duration::from_secs(15), |frame| {
        frame_text(frame).contains("Overview")
    })
    .await;

    support::send_keys(&service, &term, &["SPC", "p", "d"]).await;
    wait_for_frame(&service, &term, Duration::from_secs(5), |frame| {
        let text = frame_text(frame);
        text.contains("projA") && text.contains("projB")
    })
    .await;

    support::type_chars(&service, &term, "pjb").await;
    wait_for_frame(&service, &term, Duration::from_secs(5), |frame| {
        let text = frame_text(frame);
        !text.contains("projA") && text.contains("projB")
    })
    .await;

    support::send_keys(&service, &term, &["ESC"]).await;
    wait_for_frame(&service, &term, Duration::from_secs(5), |frame| {
        let text = frame_text(frame);
        !text.contains("projA") && !text.contains("projB")
    })
    .await;

    support::send_keys(&service, &term, &["SPC"]).await;
    wait_for_frame(&service, &term, Duration::from_secs(5), |frame| {
        frame_text(frame).contains("Maximize window")
    })
    .await;

    gakode_contracts::Terminals::close(&*service, &term)
        .await
        .expect("close the pty");
    let _ = std::fs::remove_dir_all(&discover_root);
}

#[tokio::test]
async fn screen_typing_is_visible_in_prompts_and_chats() {
    let (addr, _log) = support::spawn_fake_model_server().await;
    let mut env = support::Env::new_for_screen_test(addr).await;
    env.start_daemon().await;
    let project_root = env.project_root();

    let service = gakode_term::TermService::new();
    let term = support::open_screen(&service, &env, 100, 30).await;
    wait_for_frame(&service, &term, Duration::from_secs(15), |frame| {
        frame_text(frame).contains("Overview")
    })
    .await;

    support::send_keys(&service, &term, &["SPC", "p", "r"]).await;
    wait_for_frame(&service, &term, Duration::from_secs(5), |frame| {
        let text = frame_text(frame);
        text.contains("Add project directory (absolute path)")
            && text.contains("> ")
            && text.contains("type here")
            && text.contains(" RET: confirm  ESC: cancel ")
            && frame.cursor.is_some()
    })
    .await;

    support::type_line(&service, &term, &project_root.display().to_string()).await;
    wait_for_frame(&service, &term, Duration::from_secs(10), |frame| {
        frame_text(frame).contains("ready")
    })
    .await;
    wait_for_frame(&service, &term, Duration::from_secs(5), |frame| {
        frame_text(frame).contains("SPC e e: open last or new chat, then i to write")
    })
    .await;

    support::send_keys(&service, &term, &["SPC", "e", "e"]).await;
    wait_for_frame(&service, &term, Duration::from_secs(5), |frame| {
        frame_text(frame).contains(" i: write a message ")
    })
    .await;

    support::send_keys(&service, &term, &["i"]).await;
    wait_for_frame(&service, &term, Duration::from_secs(5), |frame| {
        frame_text(frame).contains(" INSERT  ESC RET: send  C-RET: send ")
    })
    .await;

    let typed = "TYPE_VISIBLE_CHECK";
    support::type_chars(&service, &term, typed).await;
    let frame = wait_for_frame(&service, &term, Duration::from_secs(5), |frame| {
        frame_text(frame).contains(typed) && frame.cursor.is_some()
    })
    .await;
    let (expected_row, expected_col) =
        find_text_end(&frame, typed).expect("the typed text must be on screen");
    let screen = frame_text(&frame);
    let cursor = frame.cursor.expect("a cursor after typing");
    assert_eq!(
        cursor.row, expected_row,
        "cursor must be on the typed text's own row; screen was:\n{screen}"
    );
    assert_eq!(
        cursor.col, expected_col,
        "cursor must sit right after the typed text; screen was:\n{screen}"
    );

    gakode_contracts::Terminals::close(&*service, &term)
        .await
        .expect("close the pty");
}

/// Drives the real `gakode` binary through a pseudo terminal (`gakode_term::TermService`,
/// already a dependency of this crate) and reads back the frames it renders, instead of only
/// talking to the daemon's own wire protocol as the other tests above do: the only way to
/// prove a user can actually work with the program. Round 5 fixed the two bugs the first
/// version of this test found (`gakode-tui` never sent `WatchOverview`; its leader/registry
/// treated "SPC" as an absolute key instead of relative to the leader), so every key below is
/// the documented one ("SPC p r", not a bare "p r").
///
/// Split in two: this one covers the overview, opening a project through the real
/// confirmation, starting a chat and a full message/approval round trip. The rest (the
/// overview showing the chat's state, finding a file, a terminal pane, detach and reattach) is
/// in `screen_terminal_navigation_detach_and_reattach` below.
#[tokio::test]
async fn screen_chat_message_and_approval() {
    let (addr, _log) = support::spawn_fake_model_server().await;
    let mut env = support::Env::new_for_screen_test(addr).await;
    env.start_daemon().await;
    let project_root = env.project_root();

    let service = gakode_term::TermService::new();
    let term = support::open_screen(&service, &env, 100, 30).await;
    support::wait_for_screen(&service, &term, Duration::from_secs(15), |s| {
        s.contains("Overview")
    })
    .await;

    support::open_project_unjailed(&service, &term, &project_root).await;

    // Start a chat with the documented keys ("SPC e n": new chat).
    support::send_keys(&service, &term, &["SPC", "e", "n"]).await;
    support::wait_for_screen(&service, &term, Duration::from_secs(5), |s| {
        s.contains("i: write a message")
    })
    .await;

    // A typed message gives the fake model's answer on the screen (enter the vim prompt with
    // "i", type, leave insert mode, then "RET" in Normal sends, per the Keys table).
    support::send_keys(&service, &term, &["i"]).await;
    support::type_chars(&service, &term, "SCREEN_TEXT_TEST: say hello").await;
    support::send_keys(&service, &term, &["ESC", "RET"]).await;
    // The reply's text streams in before the turn settles; wait for both the reply and the
    // turn time to stop running (no trailing "s…"), since typing the next message while still
    // "thinking" is unreliable.
    support::wait_for_screen(&service, &term, Duration::from_secs(10), |s| {
        s.contains("Hello from the fake model!")
            && s.contains('\u{23f1}')
            && !s.contains("s\u{2026}")
    })
    .await;

    // An approval appears, and "SPC e y" runs the command.
    support::send_keys(&service, &term, &["i"]).await;
    support::type_chars(&service, &term, "SCREEN_TOOL_TEST: run a command").await;
    support::send_keys(&service, &term, &["ESC", "RET"]).await;
    support::wait_for_screen(&service, &term, Duration::from_secs(10), |s| {
        s.contains('\u{1f6a7}')
    })
    .await;
    support::send_keys(&service, &term, &["SPC", "e", "y"]).await;
    support::wait_for_screen(&service, &term, Duration::from_secs(10), |s| {
        s.contains("done with the command")
    })
    .await;
    assert!(
        project_root.join("screen-test.marker").exists(),
        "the approved shell_command must really have run through the real worker"
    );

    gakode_contracts::Terminals::close(&*service, &term)
        .await
        .expect("close the pty");
}

/// The rest of the scenario from `screen_chat_message_and_approval`: going back to the
/// overview (which shows the chat's own state there), finding a file, a real terminal pane
/// (`echo` output visible, `stty size` matching the pane, also after a window split), a clean
/// detach, and reattaching to find the same chat and terminal still there.
#[tokio::test]
async fn screen_terminal_navigation_detach_and_reattach() {
    let (addr, _log) = support::spawn_fake_model_server().await;
    let mut env = support::Env::new_for_screen_test(addr).await;
    env.start_daemon().await;
    let project_root = env.project_root();
    std::fs::write(project_root.join("findme-marker.txt"), "x\n").expect("seed a findable file");

    let service = gakode_term::TermService::new();
    let term = support::open_screen(&service, &env, 100, 30).await;
    support::wait_for_screen(&service, &term, Duration::from_secs(15), |s| {
        s.contains("Overview")
    })
    .await;

    support::open_project_unjailed(&service, &term, &project_root).await;
    support::send_keys(&service, &term, &["SPC", "e", "n"]).await;
    support::wait_for_screen(&service, &term, Duration::from_secs(5), |s| {
        s.contains("i: write a message")
    })
    .await;

    // "SPC o" goes back to the overview, which shows the chat's own state (a fresh chat is
    // "idle" until it gets its first message).
    support::send_keys(&service, &term, &["SPC", "o"]).await;
    support::wait_for_screen(&service, &term, Duration::from_secs(5), |s| {
        s.contains("Overview") && s.contains("idle")
    })
    .await;

    // "SPC p p" (switch project) and Enter (the only project listed) gets back to it.
    support::send_keys(&service, &term, &["SPC", "p", "p"]).await;
    support::wait_for_screen(&service, &term, Duration::from_secs(5), |s| {
        s.contains("Switch project")
    })
    .await;
    support::send_keys(&service, &term, &["RET"]).await;
    // "ready" alone is ambiguous here: the overview's own project row also renders that word
    // (e.g. "project [ready] unjailed"), so it can already be on screen behind the picker
    // before the switch actually lands on the project's own pane. The picker lists the
    // project's root path too, so it must be gone before that path means `ProjectView`'s header.
    let project_root_text = project_root.display().to_string();
    let on_project_pane = |s: &str| {
        s.contains(&project_root_text) && s.contains("ready") && !s.contains("Switch project")
    };
    support::wait_for_screen(&service, &term, Duration::from_secs(5), on_project_pane).await;

    // "SPC SPC" (or "SPC f f") finds a file: type part of the seeded file's name and see it
    // listed. The float itself draws no title or border (only a pane's own border carries a
    // view's title), so the first visible sign it opened is the unfiltered file list once its
    // `rg --files` call returns (the project's own seeded `flake.nix`, before any filtering).
    support::send_keys(&service, &term, &["SPC", "SPC"]).await;
    support::wait_for_screen(&service, &term, Duration::from_secs(5), |s| {
        s.contains("flake.nix")
    })
    .await;
    support::type_chars(&service, &term, "findme").await;
    support::wait_for_screen(&service, &term, Duration::from_secs(5), |s| {
        s.contains("findme-marker.txt") && !s.contains("flake.nix")
    })
    .await;
    // The project's pane stays visible behind the float, so wait for the float to go: a key sent
    // before the program has read the ESC would reach it as an Alt chord.
    support::send_keys(&service, &term, &["ESC"]).await;
    support::wait_for_screen(&service, &term, Duration::from_secs(5), |s| {
        on_project_pane(s) && !s.contains("findme")
    })
    .await;

    // "SPC t n" opens a real shell in this (full-width) pane: its output is visible, and its
    // pty really gets resized to the pane's own area. The pane opens asynchronously, and keys
    // typed before the shell's prompt shows would go to the project's pane instead.
    let shell_prompt = |s: &str| s.contains('$');
    support::send_keys(&service, &term, &["SPC", "t", "n"]).await;
    support::wait_for_screen(&service, &term, Duration::from_secs(10), shell_prompt).await;
    support::type_line(&service, &term, "echo SCREEN_TERM_MARKER_1").await;
    support::wait_for_screen(&service, &term, Duration::from_secs(10), |s| {
        s.contains("SCREEN_TERM_MARKER_1")
    })
    .await;
    support::type_line(&service, &term, "stty size").await;
    let full_width = support::wait_for_screen(&service, &term, Duration::from_secs(10), |s| {
        support::find_stty_size(s).is_some()
    })
    .await;
    let (full_rows, full_cols) = support::find_stty_size(&full_width).expect("an stty size line");
    assert!(
        (full_rows, full_cols) != (24, 80),
        "the shell's pty must really have been resized, not left at term.new's 80x24 default \
         (got {full_rows}x{full_cols})"
    );
    assert!(
        full_rows > 0 && full_rows <= 30 && full_cols > 0 && full_cols <= 100,
        "the reported size ({full_rows}x{full_cols}) must be within the outer pty's own 30x100"
    );

    // Back to the project (through the overview, the terminal pane's own leader is
    // `terminalLeader`, not a bare "SPC"), split the window, and open a second terminal in the
    // now-narrower pane: its own `stty size` must track that smaller area, not the one above.
    support::send_keys(&service, &term, &["C-SPC", "o"]).await;
    support::wait_for_screen(&service, &term, Duration::from_secs(5), |s| {
        s.contains("Overview")
    })
    .await;
    support::send_keys(&service, &term, &["SPC", "p", "p"]).await;
    support::wait_for_screen(&service, &term, Duration::from_secs(5), |s| {
        s.contains("Switch project")
    })
    .await;
    support::send_keys(&service, &term, &["RET"]).await;
    support::wait_for_screen(&service, &term, Duration::from_secs(5), on_project_pane).await;
    support::send_keys(&service, &term, &["C-w", "v"]).await;
    support::send_keys(&service, &term, &["SPC", "t", "n"]).await;
    support::wait_for_screen(&service, &term, Duration::from_secs(10), shell_prompt).await;
    support::type_line(&service, &term, "echo SCREEN_TERM_MARKER_2").await;
    support::wait_for_screen(&service, &term, Duration::from_secs(10), |s| {
        s.contains("SCREEN_TERM_MARKER_2")
    })
    .await;
    support::type_line(&service, &term, "stty size").await;
    let split_width = support::wait_for_screen(&service, &term, Duration::from_secs(10), |s| {
        support::find_stty_size(s).is_some()
    })
    .await;
    let (split_rows, split_cols) =
        support::find_stty_size(&split_width).expect("an stty size line");
    assert!(
        split_cols < full_cols,
        "a vertically split pane must be narrower than the full-width one (got {split_cols} \
         vs {full_cols})"
    );
    assert!(
        (split_rows, split_cols) != (24, 80) && split_rows > 0 && split_cols > 0,
        "the split pane's pty must also really have been resized (got {split_rows}x{split_cols})"
    );

    // Back to a Normal-capture pane, then "SPC q" detaches and leaves the outer terminal
    // clean: the client process exits with status 0.
    let mut effects = gakode_contracts::Terminals::side_effects(&*service);
    support::send_keys(&service, &term, &["C-SPC", "o"]).await;
    support::wait_for_screen(&service, &term, Duration::from_secs(5), |s| {
        s.contains("Overview")
    })
    .await;
    support::send_keys(&service, &term, &["SPC", "q"]).await;
    let exit_code = loop {
        match tokio::time::timeout(Duration::from_secs(10), effects.recv())
            .await
            .expect("an exit effect arrives")
            .expect("the effects channel stays open")
        {
            gakode_contracts::TermEffect::Exited { term: exited, code } if exited == term => {
                break code;
            }
            _ => continue,
        }
    };
    assert_eq!(exit_code, Some(0), "detaching must exit the client cleanly");
    let after_detach =
        support::wait_for_screen(&service, &term, Duration::from_secs(5), |_| true).await;
    assert!(
        !after_detach.contains("Overview"),
        "a clean detach must leave the alternate screen, not strand the TUI's own content:\n{after_detach}"
    );
    gakode_contracts::Terminals::close(&*service, &term)
        .await
        .expect("close the detached pty");

    // Attaching again shows the same chat and terminal: a fresh client finds both still
    // listed on the project's own pane.
    let term2 = support::open_screen(&service, &env, 100, 30).await;
    support::wait_for_screen(&service, &term2, Duration::from_secs(15), |s| {
        s.contains("Overview")
    })
    .await;
    support::send_keys(&service, &term2, &["SPC", "p", "p"]).await;
    support::wait_for_screen(&service, &term2, Duration::from_secs(5), |s| {
        s.contains("Switch project")
    })
    .await;
    support::send_keys(&service, &term2, &["RET"]).await;
    let reattached = support::wait_for_screen(&service, &term2, Duration::from_secs(10), |s| {
        on_project_pane(s) && s.contains("terminal")
    })
    .await;
    assert!(
        reattached.contains("New chat") || reattached.contains("idle"),
        "the chat opened before detaching must still be listed:\n{reattached}"
    );
    assert!(
        reattached.matches("terminal").count() >= 2,
        "both terminals opened before detaching must still be listed:\n{reattached}"
    );

    gakode_contracts::Terminals::close(&*service, &term2)
        .await
        .expect("close the final pty");
}

/// `ProjectClose` on a project with a chat running a tool call and a live terminal must
/// cancel the turn, close the terminal, close the project, keep the chat listed with its
/// history, leave no leftover process, and not let any late call reopen it.
#[tokio::test]
async fn ac01_project_close_cancels_the_turn_closes_the_terminal_and_stays_closed() {
    let (addr, _log) = support::spawn_fake_model_server().await;
    let mut env = support::Env::new(addr).await;
    env.start_daemon().await;

    let mut client = env.connect().await;
    support::request(&client, ClientRequest::WatchOverview).await;
    let mut pushes = client.pushes();
    let project = support::open_unjailed_project(&client, &mut pushes, env.project_root()).await;
    let chat = support::create_chat_with_agent(&client, &project, Some("test-lead"), "test").await;

    let dur = support::unique_sleep_seconds();
    support::send_text(
        &client,
        &chat,
        &format!("CANCEL_TEST dur={dur}: run a long command"),
    )
    .await;
    support::wait_for_chat(&mut pushes, &chat, Duration::from_secs(10), |summary| {
        matches!(summary.state, ChatState::Tool)
    })
    .await;

    let term_response = support::request(
        &client,
        ClientRequest::TermOpen {
            open: TermOpen {
                project: Some(project.clone()),
                cwd: env.project_root(),
                kind: TermKind::Shell,
                title: None,
                cols: 80,
                rows: 24,
            },
        },
    )
    .await;
    let term = match term_response {
        ClientResponse::Term { id } => id,
        other => panic!("expected a Term id, got {other:?}"),
    };

    let response = support::request(
        &client,
        ClientRequest::ProjectClose {
            project: project.clone(),
        },
    )
    .await;
    assert!(
        matches!(response, ClientResponse::Done),
        "ProjectClose must succeed: {response:?}"
    );

    // All three conditions below (closed project, closed terminal, idle chat) can land in a
    // single overview push: checked together so a wait never blocks on a push that already
    // passed while an earlier, separate wait was still consuming it.
    support::wait_for_overview(&mut pushes, Duration::from_secs(10), |overview| {
        let project_closed = overview
            .projects
            .iter()
            .find(|p| p.id == project)
            .is_some_and(|p| matches!(p.state, gakode_contracts::ProjectState::Closed));
        let terminal_gone = !overview.terminals.iter().any(|t| t.id == term);
        let chat_idle = overview
            .chats
            .iter()
            .find(|c| c.id == chat)
            .is_some_and(|c| matches!(c.state, ChatState::Idle));
        project_closed && terminal_gone && chat_idle
    })
    .await;

    let history = support::request(
        &client,
        ClientRequest::ChatHistory {
            chat: chat.clone(),
            before: u64::MAX,
        },
    )
    .await;
    let ClientResponse::Records { records } = history else {
        panic!("expected chat history, got {history:?}");
    };
    let has_cancel_message = records.iter().any(|record| {
        matches!(&record.body, gakode_contracts::LogBody::Message { message, .. }
        if message.role == gakode_contracts::Role::User
            && message.parts.iter().any(|part| matches!(
                part,
                gakode_contracts::Part::Text { text } if text.contains("CANCEL_TEST")
            )))
    });
    assert!(
        has_cancel_message,
        "chat history after the close must still contain the CANCEL_TEST user message"
    );
    let has_finished_turn = records
        .iter()
        .any(|record| matches!(record.body, gakode_contracts::LogBody::TurnFinished { .. }));
    assert!(
        has_finished_turn,
        "chat history after the close must contain the finished (cancelled) turn"
    );

    tokio::time::sleep(Duration::from_millis(500)).await;
    if let Ok(leftover) = std::process::Command::new("pgrep")
        .args(["-f", &format!("sleep {dur}")])
        .output()
    {
        assert!(
            !leftover.status.success(),
            "shutdown must not leave the cancelled shell command (unique duration {dur}) running"
        );
    }

    // No leftover call (e.g. from the cancelled turn's own tool call) must restart the
    // worker/jail after the close.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let mut client2 = env.connect().await;
    support::request(&client2, ClientRequest::WatchOverview).await;
    let mut pushes2 = client2.pushes();
    support::wait_for_project(&mut pushes2, &project, Duration::from_secs(5), |summary| {
        matches!(summary.state, gakode_contracts::ProjectState::Closed)
    })
    .await;
}

/// The overview's `x` sends `TermClose`, `ChatDelete` and `ProjectForget` at once: the daemon
/// runs them concurrently, and together they must remove a busy project without touching disk.
#[tokio::test]
async fn deleting_a_busy_project_removes_it_with_its_chats_and_keeps_its_files() {
    let (addr, _log) = support::spawn_fake_model_server().await;
    let mut env = support::Env::new(addr).await;
    env.start_daemon().await;

    let mut client = env.connect().await;
    support::request(&client, ClientRequest::WatchOverview).await;
    let mut pushes = client.pushes();
    let project = support::open_unjailed_project(&client, &mut pushes, env.project_root()).await;
    let chat = support::create_chat_with_agent(&client, &project, Some("test-lead"), "test").await;
    let dur = support::unique_sleep_seconds();
    support::send_text(
        &client,
        &chat,
        &format!("CANCEL_TEST dur={dur}: run a long command"),
    )
    .await;
    support::wait_for_chat(&mut pushes, &chat, Duration::from_secs(10), |summary| {
        matches!(summary.state, ChatState::Tool)
    })
    .await;
    let ClientResponse::Term { id: term } = support::request(
        &client,
        ClientRequest::TermOpen {
            open: TermOpen {
                project: Some(project.clone()),
                cwd: env.project_root(),
                kind: TermKind::Shell,
                title: None,
                cols: 80,
                rows: 24,
            },
        },
    )
    .await
    else {
        panic!("expected a Term id");
    };

    let responses = tokio::join!(
        support::request(&client, ClientRequest::TermClose { term }),
        support::request(&client, ClientRequest::ChatDelete { chat }),
        support::request(&client, ClientRequest::ProjectForget { project }),
    );
    assert!(
        matches!(
            responses,
            (
                ClientResponse::Done,
                ClientResponse::Done,
                ClientResponse::Done
            )
        ),
        "every part of the deletion must succeed: {responses:?}"
    );

    tokio::time::sleep(Duration::from_millis(500)).await;
    let mut client2 = env.connect().await;
    support::request(&client2, ClientRequest::WatchOverview).await;
    let mut pushes2 = client2.pushes();
    support::wait_for_overview(&mut pushes2, Duration::from_secs(5), |overview| {
        overview.projects.is_empty()
            && overview.chats.is_empty()
            && overview.terminals.is_empty()
            && overview.attention.is_empty()
    })
    .await;
    assert!(env.project_root().is_dir(), "project files must be kept");
}

/// Drives the real program through a pty to check the top and bottom bars show the project
/// and chat title text, then that "SPC e s" returns to the overview with the project shown
/// as closed.
#[tokio::test]
async fn screen_status_bars_and_shutdown_key_close_the_project() {
    let (addr, _log) = support::spawn_fake_model_server().await;
    let mut env = support::Env::new_for_screen_test(addr).await;
    env.start_daemon().await;
    let project_root = env.project_root();

    let service = gakode_term::TermService::new();
    let term = support::open_screen(&service, &env, 100, 30).await;
    support::wait_for_screen(&service, &term, Duration::from_secs(15), |s| {
        s.contains("Overview")
    })
    .await;

    support::open_project_unjailed(&service, &term, &project_root).await;

    support::send_keys(&service, &term, &["SPC", "e", "n"]).await;
    support::wait_for_screen(&service, &term, Duration::from_secs(5), |s| {
        s.contains("i: write a message")
    })
    .await;

    support::wait_for_screen(&service, &term, Duration::from_secs(5), |s| {
        s.contains("project \u{2502} New chat") && s.contains("total ")
    })
    .await;

    support::send_keys(&service, &term, &["SPC", "e", "s"]).await;
    support::wait_for_screen(&service, &term, Duration::from_secs(10), |s| {
        s.contains("Overview") && s.contains("closed")
    })
    .await;

    gakode_contracts::Terminals::close(&*service, &term)
        .await
        .expect("close the pty");
}
