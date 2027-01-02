#[allow(dead_code)]
mod support;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use gakode_contracts::Terminals;

fn write_fake_gh_server(script_path: &Path) {
    let script = r#"#!/bin/sh
set -eu

log=${GAKODE_TEST_GH_CALL_LOG:-}

reply() {
  id="$1"
  body="$2"
  printf '{"jsonrpc":"2.0","id":%s,%s}\n' "$id" "$body"
}

read -r init
case "$init" in
  *'"method":"initialize"'*) ;;
  *) exit 1 ;;
esac
reply 0 '"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"fake-gh","version":"1"}}'

read -r initialized
case "$initialized" in
  *'notifications/initialized'*) ;;
  *) exit 1 ;;
esac

read -r list
case "$list" in
  *'"method":"tools/list"'*) ;;
  *) exit 1 ;;
esac
reply 1 '"result":{"tools":[{"name":"pr_inbox","description":"fake inbox","inputSchema":{"type":"object","properties":{},"additionalProperties":true}}]}'

while IFS= read -r req; do
  if [ -n "$log" ]; then
    printf '%s\n' "$req" >> "$log"
  fi
  case "$req" in
    *'"method":"tools/call"'*)
      id=$(printf '%s' "$req" | sed -n 's/.*"id":[[:space:]]*\([0-9][0-9]*\).*/\1/p')
      [ -n "$id" ] || id=2
      reply "$id" "\"result\":$GAKODE_TEST_GH_INBOX_RESULT"
      ;;
    *)
      id=$(printf '%s' "$req" | sed -n 's/.*"id":[[:space:]]*\([0-9][0-9]*\).*/\1/p')
      [ -n "$id" ] || id=99
      reply "$id" '"error":{"code":-32601,"message":"unsupported method"}'
      ;;
  esac
done
"#;
    std::fs::write(script_path, script).expect("write fake gh server script");
    let mut perms = std::fs::metadata(script_path)
        .expect("fake gh script metadata")
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(script_path, perms).expect("make fake gh script executable");
}

fn configure_env_with_fake_gh(env: &support::Env, gh_script: &Path, call_log: &Path) {
    let config_path = &env.paths.config_file;
    let mut config: serde_json::Value = serde_json::from_slice(
        &std::fs::read(config_path).expect("read config.json before fake gh wiring"),
    )
    .expect("parse config.json before fake gh wiring");
    let inbox = include_str!("../../gakode-views-pr/tests/fixtures/pr_inbox_ok.json");
    let result = serde_json::json!({
        "content": [{"type": "text", "text": inbox}],
        "isError": false
    });
    config["mcp"] = serde_json::json!({
        "gh": {
            "command": ["/bin/sh", gh_script],
            "env": {
                "GAKODE_TEST_GH_CALL_LOG": call_log,
                "GAKODE_TEST_GH_INBOX_RESULT": result.to_string()
            }
        }
    });
    std::fs::write(
        config_path,
        serde_json::to_vec_pretty(&config).expect("serialize config.json with fake gh server"),
    )
    .expect("write config.json with fake gh server");
}

fn init_git_repo(path: &Path) {
    let run = |args: &[&str]| {
        let output = Command::new("git")
            .args(args)
            .current_dir(path)
            .output()
            .expect("run git command for test repo");
        assert!(
            output.status.success(),
            "git {:?} failed\nstdout: {}\nstderr: {}",
            args,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    };
    run(&["init", "-b", "main"]);
    run(&["config", "user.name", "Gakode Test"]);
    run(&["config", "user.email", "gakode@example.invalid"]);
    let file = path.join("pty-status.txt");
    std::fs::write(&file, "hello\n").expect("seed tracked file");
    run(&["add", "pty-status.txt"]);
    run(&["commit", "-m", "seed"]);
    std::fs::write(file, "changed\n").expect("modify tracked file");

    // An unpatched lazygit loads this on its own and would fail to start on it; the
    // bundled binary is patched to skip repository-local config entirely.
    std::fs::write(path.join(".git/lazygit.yml"), "gui: [not valid yaml\n")
        .expect("seed malformed per-repo lazygit config");
}

/// `disableStartupPopups` keeps lazygit's first-start popup out of the way; written under
/// the env's own `XDG_CONFIG_HOME` since `start_daemon` sets `XDG_*`, not `HOME`.
fn write_lazygit_config(xdg_config_home: &Path) {
    let dir = xdg_config_home.join("lazygit");
    std::fs::create_dir_all(&dir).expect("create lazygit config dir");
    std::fs::write(dir.join("config.yml"), "disableStartupPopups: true\n")
        .expect("write lazygit config.yml");
}

#[tokio::test]
async fn git_and_pr_views_are_registered_and_pr_inbox_uses_the_gh_mcp_server() {
    let (addr, _log) = support::spawn_fake_model_server().await;
    let mut env = support::Env::new_for_screen_test(addr).await;
    init_git_repo(&env.project_root());
    write_lazygit_config(&env.root.join("config"));

    let fake_gh = env.root.join("fake-gh-mcp.sh");
    let gh_calls = env.root.join("fake-gh-calls.log");
    write_fake_gh_server(&fake_gh);
    configure_env_with_fake_gh(&env, &fake_gh, &gh_calls);

    env.start_daemon().await;

    let service = gakode_term::TermService::new();
    let term = support::open_screen(&service, &env, 100, 30).await;
    support::wait_for_screen(&service, &term, Duration::from_secs(15), |s| {
        s.contains("Overview")
    })
    .await;

    support::open_project_unjailed(&service, &term, &env.project_root()).await;

    support::send_keys(&service, &term, &["SPC", "/"]).await;
    support::wait_for_screen(&service, &term, Duration::from_secs(10), |s| {
        s.contains("pty-status.txt")
    })
    .await;

    let root_text = env.project_root().display().to_string();
    support::send_keys(&service, &term, &["q"]).await;
    support::wait_for_screen(&service, &term, Duration::from_secs(10), |s| {
        s.contains(&root_text) && !s.contains("pty-status.txt")
    })
    .await;

    support::send_keys(&service, &term, &["SPC", "g", "i"]).await;
    support::wait_for_screen(&service, &term, Duration::from_secs(10), |s| {
        s.contains("PR inbox") && s.contains("acme/app#42 Fix parser regression")
    })
    .await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let calls = loop {
        if let Ok(calls) = std::fs::read_to_string(&gh_calls)
            && calls.contains("\"method\":\"tools/call\"")
        {
            break calls;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for fake gh tool call log at {}",
            gh_calls.display()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert!(
        calls.contains("pr_inbox"),
        "the PR inbox view must call gh__pr_inbox via the configured gh MCP server; calls:\n{calls}"
    );

    Terminals::close(&*service, &term)
        .await
        .expect("close the pty after git/pr wiring test");
}
