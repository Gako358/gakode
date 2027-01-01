use std::path::PathBuf;

use gakode_contracts::CheckStatus;
use gakode_core::Paths;

fn fake_claude() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fake-claude"))
}

fn paths() -> Paths {
    let dir = std::env::temp_dir().join(format!("gakode-claude-doctor-{}", std::process::id()));
    Paths {
        config_file: dir.join("config.json"),
        state_dir: dir.join("state"),
        runtime_dir: dir.join("runtime"),
    }
}

#[tokio::test]
async fn check_reports_fail_for_a_missing_program() {
    let checks = gakode_claude::check(
        "/nonexistent/gakode-claude-test-program",
        &paths(),
        &fake_claude(),
        false,
    )
    .await;
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0].name, "claude-version");
    assert_eq!(checks[0].status, CheckStatus::Fail);
    assert!(
        checks[0]
            .detail
            .contains("`/nonexistent/gakode-claude-test-program`")
    );
    assert!(checks[0].detail.contains("programs.gakode.claude.package"));
}

#[tokio::test]
async fn check_reports_version_and_the_documented_and_probe_flags() {
    let program = fake_claude();
    let checks = gakode_claude::check(program.to_str().unwrap(), &paths(), &program, false).await;

    let version = checks.iter().find(|c| c.name == "claude-version").unwrap();
    assert_eq!(version.status, CheckStatus::Ok);

    let documented = checks
        .iter()
        .find(|c| c.name == "claude-flag---model")
        .unwrap();
    assert_eq!(documented.status, CheckStatus::Ok);

    let probe = checks
        .iter()
        .find(|c| c.name == "claude-probe---effort")
        .unwrap();
    assert_eq!(probe.status, CheckStatus::Ok);
}

#[tokio::test]
async fn login_runs_auth_login_against_the_program() {
    let status = gakode_claude::login(fake_claude().to_str().unwrap())
        .await
        .expect("the fixture program must start");
    assert!(status.success());
}

#[tokio::test]
async fn login_names_a_missing_absolute_program() {
    let err = gakode_claude::login("/nonexistent/gakode-claude-test-program")
        .await
        .expect_err("missing absolute program should fail");
    assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
    let detail = err.to_string();
    assert!(detail.contains("`/nonexistent/gakode-claude-test-program`"));
    assert!(detail.contains("programs.gakode.claude.package"));
}

#[tokio::test]
async fn login_names_a_missing_program_on_path() {
    let err = gakode_claude::login("gakode-claude-test-missing-program")
        .await
        .expect_err("missing PATH program should fail");
    assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
    let detail = err.to_string();
    assert!(detail.contains("`gakode-claude-test-missing-program` not found on PATH;"));
    assert!(detail.contains("programs.gakode.claude.package"));
}
