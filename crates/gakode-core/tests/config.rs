use std::time::{SystemTime, UNIX_EPOCH};

use gakode_core::config::{ApprovalMode, Config, ConfigError, HookKind, HookWhen, ModelRef, Price};

const SAMPLE: &str = r#"{
  "schemaVersion": 1,
  "defaultAgent": "lead",
  "defaultProfile": "github",
  "agentsFile": "/nix/store/x-AGENTS.md",
  "agentsFileJailed": "/nix/store/x-AGENTS-jail.md",
  "agentsFileUnjailed": "/nix/store/x-AGENTS-unjailed.md",
  "agentsDirs": ["/nix/store/x-agents"],
  "skillsDirs": ["/nix/store/x-skills"],
  "commandsDirs": [],
  "reviewStandardsFile": null,
  "worker": "/nix/store/x/bin/gakode-worker",
  "jail": { "enable": true, "launcher": "/nix/store/x/bin/gakode-jail" },
  "providers": {
    "github-copilot": { "kind": "copilot" },
    "anthropic": { "kind": "anthropic", "baseUrl": "https://api.anthropic.com", "apiKeyFile": null },
    "claude": { "kind": "claude-code", "program": "claude" }
  },
  "models": {
    "anthropic/claude-opus-5-6": {
      "contextTokens": null, "maxOutputTokens": null,
      "price": null, "variants": { "high": { "effort": "high", "extra": {} } }
    }
  },
  "profiles": {
    "github": {
      "default": { "model": "claude/claude-haiku-4-5-20251001", "variant": null },
      "agents": { "lead": { "model": "anthropic/claude-opus-5-6", "variant": "high" } },
      "extraModels": []
    }
  },
  "approval": {
    "byDefault": "ask",
    "deny":  { "gakode__shell_command": { "argsMatchers": { "command": [".*\\bnix\\b.*--expr\\b.*"] } } },
    "ask":   {},
    "allow": { "nix__cargo": {} }
  },
  "hooks": {
    "jail-path-guard": {
      "type": "preToolCall", "matcher": "gakode__(read_file|write_file|edit_file)",
      "command": ["/nix/store/x/bin/gakode-jail-path-guard"],
      "timeoutMs": 10000, "failClosed": true, "when": "jailed"
    }
  },
  "mcp": { "gh": { "command": ["/nix/store/x/bin/gh-mcp", "--config", "/nix/store/x"], "env": {} } },
  "projects": {
    "discover": ["/home/user/Projects"],
    "settings": { "/home/user/Projects/x": { "profile": "private", "agent": "lead" } }
  },
  "notifications": { "approval": true, "question": true, "finished": true, "failed": true, "minTurnSeconds": 20 },
  "keys": { "terminalLeader": "C-SPC" },
  "limits": { "maxParallelAgents": 64, "toolOutputBytes": 50000 }
}"#;

fn write_sample(label: &str, json: &str) -> std::path::PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("gakode-core-config-{label}-{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.json");
    std::fs::write(&path, json).unwrap();
    path
}

#[test]
fn example_config_round_trips() {
    let config: Config = serde_json::from_str(SAMPLE).unwrap();
    let json = serde_json::to_string(&config).unwrap();
    let back: Config = serde_json::from_str(&json).unwrap();
    assert_eq!(config, back);
}

#[test]
fn config_load_validates_and_accepts_the_example() {
    let path = write_sample("ok", SAMPLE);
    let config = Config::load(&path).unwrap();
    assert_eq!(config.default_profile, "github");
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn config_load_rejects_unknown_default_profile() {
    let bad = SAMPLE.replace(
        "\"defaultProfile\": \"github\"",
        "\"defaultProfile\": \"missing\"",
    );
    let path = write_sample("bad-profile", &bad);
    let err = Config::load(&path).unwrap_err();
    assert!(matches!(err, ConfigError::UnknownProfile(p) if p == "missing"));
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn config_load_rejects_unknown_provider_reference() {
    let bad = SAMPLE.replace(
        "\"model\": \"claude/claude-haiku-4-5-20251001\", \"variant\": null",
        "\"model\": \"ghost/claude\", \"variant\": null",
    );
    let path = write_sample("bad-provider", &bad);
    let err = Config::load(&path).unwrap_err();
    assert!(matches!(err, ConfigError::UnknownProvider(p) if p == "ghost"));
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn price_round_trips_as_camel_case() {
    let price = Price {
        input: 1.5,
        output: 7.5,
        cache_read: 0.15,
        cache_write: 1.5,
    };
    let json = serde_json::to_value(&price).unwrap();
    assert_eq!(json["cacheRead"], 0.15);
    assert_eq!(json["cacheWrite"], 1.5);
    let back: Price = serde_json::from_value(json).unwrap();
    assert_eq!(price, back);
}

#[test]
fn model_ref_parses_and_displays_as_provider_slash_model() {
    let model_ref: ModelRef = "anthropic/claude-opus-5-6".parse().unwrap();
    assert_eq!(model_ref.provider, "anthropic");
    assert_eq!(model_ref.model, "claude-opus-5-6");
    assert_eq!(model_ref.to_string(), "anthropic/claude-opus-5-6");
    assert!("no-slash".parse::<ModelRef>().is_err());
}

#[test]
fn hook_and_approval_enums_use_their_documented_casing() {
    assert_eq!(
        serde_json::to_string(&HookKind::PreToolCall).unwrap(),
        "\"preToolCall\""
    );
    assert_eq!(
        serde_json::to_string(&HookWhen::Jailed).unwrap(),
        "\"jailed\""
    );
    assert_eq!(
        serde_json::to_string(&ApprovalMode::Ask).unwrap(),
        "\"ask\""
    );
}
