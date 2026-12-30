use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use gakode_core::{ChatId, Paths};

fn unique_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!("gakode-core-test-{label}-{nanos}"))
}

#[test]
fn derived_paths_are_relative_to_their_roots() {
    let paths = Paths {
        config_file: PathBuf::from("/cfg/config.json"),
        state_dir: PathBuf::from("/state"),
        runtime_dir: PathBuf::from("/run"),
    };
    assert_eq!(paths.socket(), PathBuf::from("/run/daemon.sock"));
    assert_eq!(
        paths.credentials(),
        PathBuf::from("/state/credentials.json")
    );
    assert_eq!(paths.projects(), PathBuf::from("/state/projects.json"));
    assert_eq!(paths.chats(), PathBuf::from("/state/chats"));
    let chat = ChatId::from("c-test");
    assert_eq!(
        paths.claude_cwd(&chat),
        PathBuf::from("/state/claude/c-test")
    );
}

#[test]
fn ensure_creates_0700_directories() {
    let state_dir = unique_dir("state");
    let runtime_dir = unique_dir("runtime");
    let paths = Paths {
        config_file: unique_dir("config").join("config.json"),
        state_dir: state_dir.clone(),
        runtime_dir: runtime_dir.clone(),
    };

    paths.ensure().unwrap();

    for dir in [
        &paths.config_file.parent().unwrap().to_path_buf(),
        &state_dir,
        &runtime_dir,
    ] {
        let mode = std::fs::metadata(dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "{dir:?} should be 0700");
    }

    let _ = std::fs::remove_dir_all(paths.config_file.parent().unwrap());
    let _ = std::fs::remove_dir_all(state_dir);
    let _ = std::fs::remove_dir_all(runtime_dir);
}
