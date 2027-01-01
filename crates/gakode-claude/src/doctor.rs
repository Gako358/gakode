use std::io;
use std::path::Path;
use std::process::ExitStatus;

use gakode_contracts::{Check, CheckStatus};
use gakode_core::Paths;
use tokio::process::Command;

use crate::turn;

const DOCUMENTED_FLAGS: &[&str] = &[
    "-p",
    "--input-format",
    "--output-format",
    "--verbose",
    "--include-partial-messages",
    "--system-prompt-file",
    "--model",
    "--resume",
    "--mcp-config",
];

const PROBE_FLAGS: &[&str] = &[
    "--strict-mcp-config",
    "--tools",
    "--setting-sources",
    "--allowedTools",
    "--effort",
];

fn not_found_message(program: &str) -> String {
    if program.contains('/') {
        format!(
            "`{program}` not found; install claude-code or set the home-manager option programs.gakode.claude.package"
        )
    } else {
        format!(
            "`{program}` not found on PATH; install claude-code or set the home-manager option programs.gakode.claude.package"
        )
    }
}

fn spawn_error(program: &str, e: io::Error) -> io::Error {
    if e.kind() == io::ErrorKind::NotFound {
        io::Error::new(io::ErrorKind::NotFound, not_found_message(program))
    } else {
        e
    }
}

/// Runs `claude auth login` in this terminal. gakode never reads or stores the
/// resulting credentials (D-08).
pub async fn login(program: &str) -> io::Result<ExitStatus> {
    Command::new(program)
        .arg("auth")
        .arg("login")
        .status()
        .await
        .map_err(|e| spawn_error(program, e))
}

pub async fn check(program: &str, paths: &Paths, self_exe: &Path, probe: bool) -> Vec<Check> {
    let _ = self_exe;
    let mut checks = Vec::new();

    match Command::new(program).arg("--version").output().await {
        Ok(out) if out.status.success() => checks.push(Check {
            name: "claude-version".to_string(),
            status: CheckStatus::Ok,
            detail: String::from_utf8_lossy(&out.stdout).trim().to_string(),
        }),
        Ok(out) => checks.push(Check {
            name: "claude-version".to_string(),
            status: CheckStatus::Fail,
            detail: format!("exit {:?}", out.status.code()),
        }),
        Err(e) => {
            checks.push(Check {
                name: "claude-version".to_string(),
                status: CheckStatus::Fail,
                detail: spawn_error(program, e).to_string(),
            });
            return checks;
        }
    }

    match Command::new(program).arg("--help").output().await {
        Ok(out) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout);
            for flag in DOCUMENTED_FLAGS {
                let found = text.contains(flag);
                checks.push(Check {
                    name: format!("claude-flag-{flag}"),
                    status: if found {
                        CheckStatus::Ok
                    } else {
                        CheckStatus::Fail
                    },
                    detail: if found {
                        "found".to_string()
                    } else {
                        "missing".to_string()
                    },
                });
            }
            for flag in PROBE_FLAGS {
                let found = text.contains(flag);
                checks.push(Check {
                    name: format!("claude-probe-{flag}"),
                    status: if found {
                        CheckStatus::Ok
                    } else {
                        CheckStatus::Warn
                    },
                    detail: if found {
                        "found".to_string()
                    } else {
                        "unverified, see EV-REAL".to_string()
                    },
                });
            }
        }
        _ => checks.push(Check {
            name: "claude-help".to_string(),
            status: CheckStatus::Warn,
            detail: "unavailable".to_string(),
        }),
    }

    if probe {
        match turn::probe_turn(program, paths).await {
            Ok(()) => checks.push(Check {
                name: "claude-probe-turn".to_string(),
                status: CheckStatus::Ok,
                detail: "gakode-only tool list confirmed".to_string(),
            }),
            Err(message) => checks.push(Check {
                name: "claude-probe-turn".to_string(),
                status: CheckStatus::Fail,
                detail: message,
            }),
        }
    }

    checks
}

#[cfg(test)]
mod tests {
    use super::not_found_message;

    #[test]
    fn not_found_message_describes_path_and_path_lookup_cases() {
        assert_eq!(
            not_found_message("claude"),
            "`claude` not found on PATH; install claude-code or set the home-manager option programs.gakode.claude.package"
        );
        assert_eq!(
            not_found_message("/nix/store/claude"),
            "`/nix/store/claude` not found; install claude-code or set the home-manager option programs.gakode.claude.package"
        );
    }
}
