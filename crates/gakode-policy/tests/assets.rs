use std::fs;
use std::path::{Path, PathBuf};

use gakode_policy::load_settings;

// Every agent and skill shipped in `assets/` must load through the same `load_settings`
// path the daemon uses, so a front matter mistake in any of them fails here instead of
// at runtime (M1-T25 packet; IF-06 unknown front matter keys are errors).
const EXPECTED_AGENTS: &[&str] = &[
    "architect",
    "debug",
    "designer",
    "docs",
    "explorer",
    "implementor",
    "lead",
    "prreview",
    "refactorer",
    "remediator",
    "researcher",
    "reviewer",
    "security",
    "solo",
    "summary",
    "verifier",
    "version",
    "watcher",
];

const EXPECTED_SKILLS: &[&str] = &[
    "backend",
    "behavioral-validation",
    "ci",
    "frontend",
    "github",
    "implementation-planning",
    "java",
    "nix",
    "review-standards",
    "scala",
    "scala-sbt",
    "vue-typescript",
];

fn assets_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../assets")
        .canonicalize()
        .expect("assets/ exists next to crates/")
}

fn write_config(dir: &Path, assets: &Path) -> PathBuf {
    let config = serde_json::json!({
        "schemaVersion": 1,
        "defaultAgent": "lead",
        "defaultProfile": "default",
        "agentsFile": assets.join("AGENTS.md"),
        "agentsFileJailed": assets.join("AGENTS-jail.md"),
        "agentsFileUnjailed": assets.join("AGENTS-unjailed.md"),
        "agentsDirs": [assets.join("agents")],
        "skillsDirs": [assets.join("skills")],
        "commandsDirs": [],
        "reviewStandardsFile": null,
        "worker": null,
        "jail": { "enable": false, "launcher": "/bin/true" },
        "providers": {
            "anthropic": { "kind": "anthropic", "baseUrl": "https://api.anthropic.com", "apiKeyFile": null }
        },
        "models": {},
        "profiles": {
            "default": {
                "default": { "model": "anthropic/claude-haiku-4-5-20251001" },
                "agents": {},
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

#[test]
fn every_asset_agent_and_skill_loads() {
    let assets = assets_dir();
    let dir =
        std::env::temp_dir().join(format!("gakode-policy-assets-test-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = write_config(&dir, &assets);

    let settings = load_settings(&path).expect("every asset agent and skill must load");

    for name in EXPECTED_AGENTS {
        assert!(
            settings.assets.agents.contains_key(*name),
            "missing agent {name:?}, loaded: {:?}",
            settings.assets.agents.keys().collect::<Vec<_>>()
        );
    }
    assert_eq!(settings.assets.agents.len(), EXPECTED_AGENTS.len());

    for name in EXPECTED_SKILLS {
        assert!(
            settings.assets.skills.contains_key(*name),
            "missing skill {name:?}, loaded: {:?}",
            settings.assets.skills.keys().collect::<Vec<_>>()
        );
    }
    assert_eq!(settings.assets.skills.len(), EXPECTED_SKILLS.len());

    for name in ["lead", "designer", "version"] {
        let agent = &settings.assets.agents[name];
        assert!(
            !agent.prompt.trim().is_empty(),
            "{name} must keep its prompt body"
        );
    }

    fs::remove_dir_all(&dir).ok();
}
