use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use gakode_contracts::{Assets, Settings, SettingsHandle};
use gakode_core::config::Config;
use serde_json::json;
use std::collections::BTreeMap;

fn minimal_config(default_profile: &str) -> Config {
    let raw = json!({
        "schemaVersion": 1,
        "defaultAgent": "lead",
        "defaultProfile": default_profile,
        "agentsFile": "/tmp/AGENTS.md",
        "agentsFileJailed": "/tmp/AGENTS-jail.md",
        "agentsFileUnjailed": "/tmp/AGENTS-unjailed.md",
        "agentsDirs": [],
        "skillsDirs": [],
        "commandsDirs": [],
        "reviewStandardsFile": null,
        "worker": null,
        "jail": { "enable": false, "launcher": "/tmp/gakode-jail" },
        "providers": { "default": { "kind": "anthropic", "baseUrl": "https://example.invalid", "apiKeyFile": null } },
        "models": {},
        "profiles": {
            "default": { "default": { "model": "default/test-model", "variant": null }, "agents": {}, "extraModels": [] }
        },
        "approval": { "byDefault": "ask", "deny": {}, "ask": {}, "allow": {} },
        "hooks": {},
        "mcp": {},
        "projects": { "discover": [], "settings": {} },
        "notifications": { "approval": true, "question": true, "finished": true, "failed": true, "minTurnSeconds": 20 },
        "keys": { "terminalLeader": "C-SPC" },
        "limits": { "maxParallelAgents": 64, "toolOutputBytes": 50000 }
    });
    serde_json::from_value(raw).expect("minimal config must deserialize")
}

fn settings(default_profile: &str) -> Settings {
    Settings {
        config: minimal_config(default_profile),
        assets: Assets {
            agents: BTreeMap::new(),
            skills: BTreeMap::new(),
            commands: BTreeMap::new(),
        },
    }
}

#[test]
fn reload_keeps_old_value_on_error() {
    let calls = Arc::new(AtomicU32::new(0));
    let calls_clone = calls.clone();
    let load: gakode_contracts::LoadSettings = Box::new(move || {
        let n = calls_clone.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            Ok(settings("default"))
        } else {
            Err("boom".to_string())
        }
    });

    let handle = SettingsHandle::new(load).expect("first load must succeed");
    let before = handle.current();
    assert_eq!(before.config.default_profile, "default");

    let result = handle.reload();
    assert_eq!(result, Err("boom".to_string()));

    let after = handle.current();
    assert_eq!(after.config.default_profile, "default");
    assert_eq!(before.config, after.config);
}

#[test]
fn reload_replaces_value_on_success() {
    let calls = Arc::new(AtomicU32::new(0));
    let calls_clone = calls.clone();
    let load: gakode_contracts::LoadSettings = Box::new(move || {
        let n = calls_clone.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            Ok(settings("default"))
        } else {
            Ok(settings("second"))
        }
    });

    let handle = SettingsHandle::new(load).expect("first load must succeed");
    handle.reload().expect("second load must succeed");
    assert_eq!(handle.current().config.default_profile, "second");
}
