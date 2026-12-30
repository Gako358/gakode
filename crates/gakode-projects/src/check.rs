use std::path::Path;

use gakode_contracts::{Check, CheckStatus, Settings};

use crate::launcher::resolve_worker_path;

/// Mirrors `<launcher> --check`: used by `gakode doctor` to report readiness without starting a worker.
pub async fn check(settings: &Settings, root: Option<&Path>) -> Vec<Check> {
    let mut out = Vec::new();
    let worker_path = match resolve_worker_path(settings.config.worker.as_ref()) {
        Ok(p) => {
            out.push(Check {
                name: "worker".into(),
                status: CheckStatus::Ok,
                detail: p.display().to_string(),
            });
            p
        }
        Err(e) => {
            out.push(Check {
                name: "worker".into(),
                status: CheckStatus::Fail,
                detail: e.to_string(),
            });
            return out;
        }
    };
    if !settings.config.jail.enable {
        out.push(Check {
            name: "jail".into(),
            status: CheckStatus::Warn,
            detail: "jail disabled in config".into(),
        });
        return out;
    }
    if !settings.config.jail.launcher.exists() {
        out.push(Check {
            name: "jail".into(),
            status: CheckStatus::Fail,
            detail: format!("{} not found", settings.config.jail.launcher.display()),
        });
        return out;
    }
    out.push(Check {
        name: "jail".into(),
        status: CheckStatus::Ok,
        detail: settings.config.jail.launcher.display().to_string(),
    });
    let Some(root) = root else { return out };
    if !root.join("flake.nix").exists() {
        out.push(Check {
            name: "flake.nix".into(),
            status: CheckStatus::Fail,
            detail: format!("{} has no flake.nix", root.display()),
        });
        return out;
    }
    let mut cmd = tokio::process::Command::new(&settings.config.jail.launcher);
    cmd.arg("--check")
        .arg("--root")
        .arg(root)
        .arg("--")
        .arg(&worker_path);
    match cmd.output().await {
        Ok(o) if o.status.success() => {
            out.push(Check {
                name: "jail check".into(),
                status: CheckStatus::Ok,
                detail: root.display().to_string(),
            });
        }
        Ok(o) => {
            let detail = String::from_utf8_lossy(&o.stderr)
                .lines()
                .last()
                .unwrap_or("launcher check failed")
                .to_string();
            out.push(Check {
                name: "jail check".into(),
                status: CheckStatus::Fail,
                detail,
            });
        }
        Err(e) => out.push(Check {
            name: "jail check".into(),
            status: CheckStatus::Fail,
            detail: e.to_string(),
        }),
    }
    out
}
