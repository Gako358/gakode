use std::fs;

use gakode_core::config::{Config, ModelRef};
use gakode_policy::resolve_model;

// Mirrors the IF-02 example `config.json`, trimmed to what `resolve_model` reads: the
// `private` profile only allows `claude/...` models.
fn write_config(dir: &std::path::Path) -> std::path::PathBuf {
    let config = serde_json::json!({
        "schemaVersion": 1,
        "defaultAgent": "lead",
        "defaultProfile": "private",
        "agentsFile": dir.join("AGENTS.md"),
        "agentsFileJailed": dir.join("AGENTS-jail.md"),
        "agentsFileUnjailed": dir.join("AGENTS-unjailed.md"),
        "agentsDirs": [],
        "skillsDirs": [],
        "commandsDirs": [],
        "reviewStandardsFile": null,
        "worker": null,
        "jail": { "enable": false, "launcher": "/bin/true" },
        "providers": {
            "claude": { "kind": "claude-code", "program": "claude" }
        },
        "models": {},
        "profiles": {
            "private": {
                "default": { "model": "claude/claude-haiku-4-5-20251001", "variant": null },
                "agents": { "lead": { "model": "claude/claude-opus-5-6", "variant": "high" } },
                "extraModels": []
            }
        },
        "approval": { "byDefault": "ask", "deny": {}, "ask": {}, "allow": {} },
        "hooks": {},
        "mcp": {},
        "projects": { "discover": [], "settings": {} },
        "notifications": { "approval": true, "question": true, "finished": true, "failed": true, "minTurnSeconds": 20 },
        "keys": { "terminalLeader": "C-SPC" },
        "limits": { "maxParallelAgents": 64, "toolOutputBytes": 50000 }
    });
    let path = dir.join("config.json");
    fs::write(&path, serde_json::to_vec_pretty(&config).unwrap()).unwrap();
    path
}

fn model_ref(s: &str) -> ModelRef {
    serde_json::from_value(serde_json::Value::String(s.to_string())).unwrap()
}

#[test]
fn an_override_outside_the_profile_lists_the_allowed_models() {
    let dir = std::env::temp_dir().join(format!("gakode-policy-model-test-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = write_config(&dir);
    let config = Config::load(&path).expect("config loads");

    let over = model_ref("github-copilot/gpt-4");
    let err = resolve_model(&config, "private", "lead", Some(&over), None)
        .expect_err("model outside the profile must be refused");
    let message = err.to_string();
    assert!(message.contains("github-copilot/gpt-4"), "{message}");
    assert!(
        message.contains("claude/claude-haiku-4-5-20251001"),
        "{message}"
    );
    assert!(message.contains("claude/claude-opus-5-6"), "{message}");

    let allowed = resolve_model(
        &config,
        "private",
        "lead",
        Some(&model_ref("claude/claude-opus-5-6")),
        None,
    )
    .expect("a model inside the profile is allowed");
    assert_eq!(allowed.model, model_ref("claude/claude-opus-5-6"));

    fs::remove_dir_all(&dir).ok();
}
