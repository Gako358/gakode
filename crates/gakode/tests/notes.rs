#[allow(dead_code)]
mod support;

use std::path::Path;
use std::time::Duration;

use gakode_contracts::Terminals;

fn configure_notes_and_mugge(env: &support::Env, notes_dir: &Path) {
    let config_path = &env.paths.config_file;
    let mut config: serde_json::Value = serde_json::from_slice(
        &std::fs::read(config_path).expect("read config.json before notes wiring"),
    )
    .expect("parse config.json before notes wiring");
    config["notes"] = serde_json::json!({
        "enable": true,
        "directory": notes_dir,
    });
    config["mugge"] = serde_json::json!({ "enable": true });
    std::fs::write(
        config_path,
        serde_json::to_vec_pretty(&config).expect("serialize config.json with notes wiring"),
    )
    .expect("write config.json with notes wiring");
}

#[tokio::test]
async fn notes_capture_writes_to_temp_notes_directory() {
    let (addr, _log) = support::spawn_fake_model_server().await;
    let mut env = support::Env::new_for_screen_test(addr).await;
    let notes_dir = env.root.join("notes");
    std::fs::create_dir_all(&notes_dir).expect("create temporary notes directory");
    configure_notes_and_mugge(&env, &notes_dir);
    env.start_daemon().await;

    let service = gakode_term::TermService::new();
    let term = support::open_screen(&service, &env, 100, 30).await;
    support::wait_for_screen(&service, &term, Duration::from_secs(15), |s| {
        s.contains("Overview")
    })
    .await;

    support::open_project_unjailed(&service, &term, &env.project_root()).await;
    let project_root = env.project_root().display().to_string();
    support::wait_for_screen(&service, &term, Duration::from_secs(10), |s| {
        s.contains(&project_root) && s.contains("ready")
    })
    .await;

    support::send_keys(&service, &term, &["SPC", "n", "n"]).await;
    support::type_line(&service, &term, "capture from notes e2e").await;

    let tasks = notes_dir.join("tasks.org");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(content) = std::fs::read_to_string(&tasks)
            && content.contains("* TODO capture from notes e2e")
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for notes capture to update {}",
            tasks.display()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    support::wait_for_screen(&service, &term, Duration::from_secs(10), |s| {
        s.contains(&project_root)
    })
    .await;

    Terminals::close(&*service, &term)
        .await
        .expect("close the pty after notes capture test");
}
