use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus};
use std::time::{Duration, Instant, SystemTime};

use gakode_contracts::{ClientRequest, NoticeLevel, TermKind, TermOpen};
use gakode_core::{Paths, ProjectId, config::Config};
use gakode_notes::{Notes, NotesError};
use gakode_tui::{Action, Binding, Place, Registry, Then};
use rustix::io::Errno;
use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType, connect, socket_with};

const MUGGE_SOCKET_NAME: &str = "mugge.sock";
const MUGGE_START_TIMEOUT: Duration = Duration::from_secs(10);
const MUGGE_WAIT_STEP: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SocketProbe {
    Ready,
    Busy,
    Missing,
}

pub fn register(r: &mut Registry) {
    r.bind(Binding {
        keys: "n n",
        label: "capture task",
        command: "notes.capture",
    });
    r.bind(Binding {
        keys: "n t",
        label: "tasks.org",
        command: "notes.tasks",
    });
    r.bind(Binding {
        keys: "n p",
        label: "today",
        command: "notes.today",
    });
    r.bind(Binding {
        keys: "n P",
        label: "tomorrow",
        command: "notes.tomorrow",
    });
    r.bind(Binding {
        keys: "n w",
        label: "this week",
        command: "notes.week",
    });
    r.bind(Binding {
        keys: "t m",
        label: "mugge",
        command: "term.mugge",
    });

    r.global("notes.capture", |cx| cx.act(capture()));
    r.global("notes.tasks", |cx| cx.act(open_tasks(cx.project())));
    r.global("notes.today", |cx| cx.act(open_today(cx.project())));
    r.global("notes.tomorrow", |cx| cx.act(open_tomorrow(cx.project())));
    r.global("notes.week", |cx| cx.act(open_week(cx.project())));
    r.global("term.mugge", |cx| cx.act(open_mugge()));
}

#[derive(Clone, Debug)]
struct RuntimeConfig {
    notes_enabled: bool,
    notes_dir: PathBuf,
    mugge_enabled: bool,
    runtime_dir: PathBuf,
}

fn capture() -> Action {
    let cfg = match load_runtime_config() {
        Ok(cfg) => cfg,
        Err(err) => return notice(NoticeLevel::Error, err),
    };
    if !cfg.notes_enabled {
        return notice(NoticeLevel::Warn, "Notes are disabled in config");
    }

    let notes = Notes { dir: cfg.notes_dir };
    Action::Prompt {
        label: "TODO".to_string(),
        initial: String::new(),
        run: Box::new(move |text| {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return vec![Action::Notice {
                    level: NoticeLevel::Warn,
                    text: "TODO text is empty".to_string(),
                }];
            }
            match notes.capture(trimmed, SystemTime::now()) {
                Ok(()) => vec![Action::Notice {
                    level: NoticeLevel::Info,
                    text: "Captured TODO in notes Inbox".to_string(),
                }],
                Err(err) => vec![Action::Notice {
                    level: NoticeLevel::Error,
                    text: format!("Capture failed: {}", notes_error_message(&err)),
                }],
            }
        }),
    }
}

fn open_tasks(project: Option<&ProjectId>) -> Action {
    open_note_file(project, |notes, _| notes.tasks())
}

fn open_today(project: Option<&ProjectId>) -> Action {
    open_note_file(project, |notes, now| notes.day(now, 0))
}

fn open_tomorrow(project: Option<&ProjectId>) -> Action {
    open_note_file(project, |notes, now| notes.day(now, 1))
}

fn open_week(project: Option<&ProjectId>) -> Action {
    open_note_file(project, |notes, now| notes.week(now, 0))
}

fn open_note_file(
    project: Option<&ProjectId>,
    f: impl FnOnce(&Notes, SystemTime) -> Result<PathBuf, NotesError>,
) -> Action {
    let cfg = match load_runtime_config() {
        Ok(cfg) => cfg,
        Err(err) => return notice(NoticeLevel::Error, err),
    };
    if !cfg.notes_enabled {
        return notice(NoticeLevel::Warn, "Notes are disabled in config");
    }

    let notes = Notes { dir: cfg.notes_dir };
    match f(&notes, SystemTime::now()) {
        Ok(path) => open_editor(project, path),
        Err(err) => notice(
            NoticeLevel::Error,
            format!("Could not open notes file: {}", notes_error_message(&err)),
        ),
    }
}

fn open_mugge() -> Action {
    let cfg = match load_runtime_config() {
        Ok(cfg) => cfg,
        Err(err) => return notice(NoticeLevel::Error, err),
    };
    if !cfg.mugge_enabled {
        return notice(NoticeLevel::Warn, "Mugge is disabled in config");
    }

    let socket = cfg.runtime_dir.join(MUGGE_SOCKET_NAME);
    if let Err(err) = ensure_mugge_socket(&socket) {
        return notice(NoticeLevel::Error, err);
    }

    Action::Request {
        req: ClientRequest::TermOpen {
            open: TermOpen {
                project: None,
                cwd: cfg.runtime_dir,
                kind: TermKind::Command {
                    argv: mugge_dtach_argv(&socket),
                },
                title: Some("mugge".to_string()),
                cols: 120,
                rows: 24,
            },
        },
        then: Then::Open {
            place: Place::Current,
        },
    }
}

fn open_editor(project: Option<&ProjectId>, path: PathBuf) -> Action {
    let cwd = path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("/"));
    Action::Request {
        req: ClientRequest::TermOpen {
            open: TermOpen {
                project: project.cloned(),
                cwd,
                kind: TermKind::Editor {
                    path: Some(path),
                    line: None,
                },
                title: Some("nvim".to_string()),
                cols: 80,
                rows: 24,
            },
        },
        then: Then::Open {
            place: Place::Current,
        },
    }
}

fn load_runtime_config() -> Result<RuntimeConfig, String> {
    let paths = Paths::from_env().map_err(|err| format!("Could not resolve paths: {err}"))?;
    // Paths appends `gakode`; Mugge lives directly in XDG_RUNTIME_DIR.
    let mut runtime_dir = paths.runtime_dir;
    runtime_dir.pop();
    match Config::load(&paths.config_file) {
        Ok(cfg) => {
            let notes_enabled = cfg.notes.as_ref().map(|n| n.enable).unwrap_or(true);
            let notes_dir = cfg
                .notes
                .as_ref()
                .map(|n| n.directory.clone())
                .unwrap_or(default_notes_dir()?);
            let mugge_enabled = cfg.mugge.as_ref().map(|m| m.enable).unwrap_or(true);
            Ok(RuntimeConfig {
                notes_enabled,
                notes_dir,
                mugge_enabled,
                runtime_dir,
            })
        }
        Err(gakode_core::config::ConfigError::Io(err)) if err.kind() == io::ErrorKind::NotFound => {
            Ok(RuntimeConfig {
                notes_enabled: true,
                notes_dir: default_notes_dir()?,
                mugge_enabled: true,
                runtime_dir,
            })
        }
        Err(err) => Err(format!("Could not load config: {err}")),
    }
}

fn default_notes_dir() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").ok_or_else(|| "HOME is not set".to_string())?;
    Ok(PathBuf::from(home).join("Documents").join("notes"))
}

fn ensure_mugge_socket(socket: &Path) -> Result<(), String> {
    ensure_mugge_socket_with(
        socket,
        || {
            Command::new("systemctl")
                .args(["--user", "start", "mugge-chat"])
                .spawn()
                .map(|child| Box::new(child) as Box<dyn RunningProcess>)
        },
        socket_probe,
        std::thread::sleep,
        MUGGE_START_TIMEOUT,
        MUGGE_WAIT_STEP,
    )
}

trait RunningProcess {
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>>;
    fn kill(&mut self) -> io::Result<()>;
    fn wait(&mut self) -> io::Result<ExitStatus>;
}

impl RunningProcess for Child {
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        Child::try_wait(self)
    }

    fn kill(&mut self) -> io::Result<()> {
        Child::kill(self)
    }

    fn wait(&mut self) -> io::Result<ExitStatus> {
        Child::wait(self)
    }
}

fn ensure_mugge_socket_with(
    socket: &Path,
    start_service: impl FnMut() -> io::Result<Box<dyn RunningProcess>>,
    probe: impl FnMut(&Path) -> SocketProbe,
    sleep: impl FnMut(Duration),
    timeout: Duration,
    step: Duration,
) -> Result<(), String> {
    ensure_mugge_socket_with_clock(
        socket,
        start_service,
        probe,
        sleep,
        Instant::now,
        timeout,
        step,
    )
}

fn ensure_mugge_socket_with_clock(
    socket: &Path,
    mut start_service: impl FnMut() -> io::Result<Box<dyn RunningProcess>>,
    mut probe: impl FnMut(&Path) -> SocketProbe,
    mut sleep: impl FnMut(Duration),
    mut now: impl FnMut() -> Instant,
    timeout: Duration,
    step: Duration,
) -> Result<(), String> {
    let start = now();
    let deadline = start.checked_add(timeout).unwrap_or(start);

    enum StartState {
        NotStarted,
        Starting(Box<dyn RunningProcess>),
        Done,
    }

    let mut start_state = match probe(socket) {
        SocketProbe::Ready => return Ok(()),
        SocketProbe::Busy => StartState::NotStarted,
        SocketProbe::Missing => {
            let process =
                start_service().map_err(|err| format!("Failed to start mugge-chat: {err}"))?;
            StartState::Starting(process)
        }
    };

    loop {
        if let StartState::Starting(process) = &mut start_state {
            match process
                .try_wait()
                .map_err(|err| format!("Failed to wait for mugge-chat start command: {err}"))?
            {
                Some(status) if status.success() => start_state = StartState::Done,
                Some(status) => {
                    return Err(format!(
                        "systemctl --user start mugge-chat failed with status {status}"
                    ));
                }
                None => {}
            }
        }

        if matches!(probe(socket), SocketProbe::Ready) {
            return Ok(());
        }

        let current = now();
        if current >= deadline {
            break;
        }

        let remaining = deadline.saturating_duration_since(current);
        sleep(step.min(remaining));
    }

    if let StartState::Starting(process) = &mut start_state {
        terminate_process(&mut **process);
        return Err(format!(
            "systemctl --user start mugge-chat did not finish within {} seconds",
            timeout.as_secs()
        ));
    }

    let detail = match probe(socket) {
        SocketProbe::Ready => return Ok(()),
        SocketProbe::Busy => "remained busy",
        SocketProbe::Missing => "did not become ready",
    };

    Err(format!(
        "mugge socket {detail} within {} seconds: {}",
        timeout.as_secs(),
        socket.display()
    ))
}

fn terminate_process(process: &mut dyn RunningProcess) {
    if let Ok(None) = process.try_wait() {
        let _ = process.kill();
        let _ = process.wait();
    }
}

fn socket_probe(path: &Path) -> SocketProbe {
    let socket = match socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    ) {
        Ok(socket) => socket,
        Err(_) => return SocketProbe::Missing,
    };
    let addr = match SocketAddrUnix::new(path) {
        Ok(addr) => addr,
        Err(_) => return SocketProbe::Missing,
    };

    match connect(&socket, &addr) {
        Ok(()) => SocketProbe::Ready,
        Err(Errno::INPROGRESS | Errno::ALREADY | Errno::AGAIN) => SocketProbe::Busy,
        Err(_) => SocketProbe::Missing,
    }
}

fn mugge_dtach_argv(socket: &Path) -> Vec<String> {
    vec![
        "dtach".to_string(),
        "-a".to_string(),
        socket.to_string_lossy().to_string(),
        "-e".to_string(),
        "^\\".to_string(),
        "-r".to_string(),
        "ctrl_l".to_string(),
    ]
}

fn notes_error_message(err: &NotesError) -> String {
    match err {
        NotesError::Io(inner) => inner.to_string(),
        other => other.to_string(),
    }
}

fn notice(level: NoticeLevel, text: impl Into<String>) -> Action {
    Action::Notice {
        level,
        text: text.into(),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::fs;
    use std::os::unix::fs::DirBuilderExt;
    use std::os::unix::net::UnixListener;
    use std::os::unix::process::ExitStatusExt;
    use std::rc::Rc;

    use super::*;

    fn isolated_runtime(check: impl FnOnce(&Path)) {
        // Re-run only this test with private XDG paths and no system executables.
        if let Some(root) = std::env::var_os("GAKODE_NOTES_TEST_ROOT") {
            let root = PathBuf::from(root);
            assert_eq!(std::env::current_dir().unwrap(), root);
            assert_eq!(std::env::var_os("PATH").unwrap(), root.as_os_str());
            check(&root);
            return;
        }
        let thread = std::thread::current();
        let pid = std::process::id();
        let root = PathBuf::from(format!("/tmp/notes-{pid}-{:?}", thread.id()));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        fs::create_dir(root.join("run")).unwrap();
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", thread.name().unwrap()])
            .env_clear()
            .env("GAKODE_NOTES_TEST_ROOT", &root)
            .env("HOME", &root)
            .env("XDG_RUNTIME_DIR", root.join("run"))
            .env("PATH", &root)
            .current_dir(&root)
            .status();
        fs::remove_dir_all(root).unwrap();
        assert!(status.unwrap().success());
    }

    fn write_config(options: &str) {
        fs::create_dir_all(".config/gakode").unwrap();
        let config = r#"{
            "schemaVersion":1, "defaultAgent":"a", "defaultProfile":"p",
            "agentsFile":"a", "agentsFileJailed":"j", "agentsFileUnjailed":"u",
            "agentsDirs":[], "skillsDirs":[], "commandsDirs":[],
            "jail":{"enable":false,"launcher":"j"},
            "providers":{"c":{"kind":"copilot"}}, "models":{},
            "profiles":{"p":{"default":{"model":"c/m"}}},
            "approval":{"byDefault":"ask"}, "hooks":{}, "mcp":{}, "projects":{},
            "notifications":{"approval":false,"question":false,"finished":false,
                "failed":false,"minTurnSeconds":0},
            "keys":{"terminalLeader":"C-SPC"},
            "limits":{"maxParallelAgents":1,"toolOutputBytes":1}
        "#;
        fs::write(".config/gakode/config.json", format!("{config}{options}}}")).unwrap();
    }

    fn terminal(action: Action) -> TermOpen {
        match action {
            Action::Request {
                req: ClientRequest::TermOpen { open },
                then: Then::Open {
                    place: Place::Current,
                },
            } => open,
            Action::Notice { text, .. } => panic!("unexpected notice: {text}"),
            _ => panic!("expected terminal in current pane"),
        }
    }

    fn assert_mugge(socket: &Path) {
        let open = terminal(open_mugge());
        let TermKind::Command { argv } = open.kind else {
            panic!("expected dtach command");
        };
        let path = socket.to_str().unwrap();
        assert_eq!(argv, ["dtach", "-a", path, "-e", "^\\", "-r", "ctrl_l"]);
    }

    #[test]
    fn mugge_uses_xdg_socket_with_or_without_config() {
        isolated_runtime(|root| {
            let socket = root.join("run/mugge.sock");
            let _listener = UnixListener::bind(&socket).unwrap();
            assert_mugge(&socket);
            write_config("");
            assert_mugge(&socket);
            write_config(r#", "mugge":{"enable":true}"#);
            assert_mugge(&socket);
        });
    }

    #[test]
    fn mugge_starts_service_only_when_runtime_socket_is_missing() {
        let runtime_socket = PathBuf::from("/tmp/runtime/mugge.sock");
        let start_calls = Cell::new(0usize);
        let ready = Cell::new(false);

        let run = || {
            ensure_mugge_socket_with(
                &runtime_socket,
                || {
                    start_calls.set(start_calls.get() + 1);
                    ready.set(true);
                    Ok(Box::new(FakeProcess::exits_immediately(exit_status(0))))
                },
                |path| {
                    assert_eq!(path, runtime_socket.as_path());
                    if ready.get() {
                        SocketProbe::Ready
                    } else {
                        SocketProbe::Missing
                    }
                },
                |_| {},
                Duration::from_secs(10),
                Duration::from_millis(100),
            )
        };

        assert!(run().is_ok());
        assert!(run().is_ok());
        assert_eq!(start_calls.get(), 1);
    }

    fn assert_notice(action: Action, expected: NoticeLevel, prefix: &str) {
        let Action::Notice { level, text } = action else {
            panic!("expected notice: {prefix}");
        };
        assert_eq!(level, expected);
        assert!(text.starts_with(prefix), "unexpected notice: {text}");
    }

    #[test]
    fn invalid_config_and_disabled_features_stop_commands() {
        isolated_runtime(|root| {
            write_config(", invalid");
            for action in [open_mugge(), capture(), open_tasks(None)] {
                assert_notice(action, NoticeLevel::Error, "Could not load config:");
            }
            write_config(r#", "notes":{"enable":false,"directory":"unused"}"#);
            for action in [capture(), open_tasks(None)] {
                assert_notice(action, NoticeLevel::Warn, "Notes are disabled");
            }
            assert!(!root.join("unused").exists());
            let socket = root.join("run/mugge.sock");
            let _listener = UnixListener::bind(&socket).unwrap();
            assert_mugge(&socket);
            write_config(r#", "mugge":{"enable":false}"#);
            assert_notice(open_mugge(), NoticeLevel::Warn, "Mugge is disabled");
            assert!(matches!(capture(), Action::Prompt { .. }));
        });
    }

    fn editor_path(action: Action) -> PathBuf {
        let open = terminal(action);
        let TermKind::Editor {
            path: Some(path), ..
        } = open.kind
        else {
            panic!("expected editor with a file");
        };
        assert!(path.is_file());
        assert_eq!(path.parent(), Some(open.cwd.as_path()));
        path
    }

    #[test]
    fn note_commands_use_default_and_configured_directories() {
        isolated_runtime(|root| {
            let tasks = root.join("Documents/notes/tasks.org");
            assert_eq!(editor_path(open_tasks(None)), tasks);
            write_config("");
            assert_eq!(editor_path(open_tasks(None)), tasks);

            let dir = root.join("custom");
            write_config(&format!(
                r#", "notes":{{"enable":true,"directory":{dir:?}}}"#
            ));
            let Action::Prompt { run, .. } = capture() else {
                panic!("expected capture prompt");
            };
            let mut result = run("  test task  ".into());
            assert_notice(result.pop().unwrap(), NoticeLevel::Info, "Captured TODO");
            let path = editor_path(open_tasks(None));
            assert_eq!(path, dir.join("tasks.org"));
            let content = fs::read_to_string(path).unwrap();
            assert!(content.contains("** TODO test task\n"));
            for action in [open_today(None), open_tomorrow(None)] {
                assert!(editor_path(action).starts_with(dir.join("Backlog")));
            }
            assert!(editor_path(open_week(None)).starts_with(dir.join("Planning")));
        });
    }

    #[test]
    fn register_has_unique_bindings() {
        let mut r = Registry::new();
        register(&mut r);
    }

    #[test]
    fn mugge_dtach_argv_matches_contract() {
        let argv = mugge_dtach_argv(Path::new("/run/user/1000/mugge.sock"));
        assert_eq!(
            argv,
            vec![
                "dtach",
                "-a",
                "/run/user/1000/mugge.sock",
                "-e",
                "^\\",
                "-r",
                "ctrl_l"
            ]
        );
    }

    fn exit_status(code: i32) -> ExitStatus {
        ExitStatus::from_raw(code << 8)
    }

    struct FakeProcess {
        polls_before_exit: Option<usize>,
        exit_status: ExitStatus,
        polls: usize,
        kill_calls: Rc<Cell<usize>>,
        wait_calls: Rc<Cell<usize>>,
    }

    impl FakeProcess {
        fn exits_immediately(status: ExitStatus) -> Self {
            Self {
                polls_before_exit: Some(0),
                exit_status: status,
                polls: 0,
                kill_calls: Rc::new(Cell::new(0)),
                wait_calls: Rc::new(Cell::new(0)),
            }
        }

        fn blocks_forever(kill_calls: Rc<Cell<usize>>, wait_calls: Rc<Cell<usize>>) -> Self {
            Self {
                polls_before_exit: None,
                exit_status: exit_status(0),
                polls: 0,
                kill_calls,
                wait_calls,
            }
        }

        fn exits_after_polls(polls_before_exit: usize, status: ExitStatus) -> Self {
            Self {
                polls_before_exit: Some(polls_before_exit),
                exit_status: status,
                polls: 0,
                kill_calls: Rc::new(Cell::new(0)),
                wait_calls: Rc::new(Cell::new(0)),
            }
        }
    }

    impl RunningProcess for FakeProcess {
        fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
            self.polls += 1;
            match self.polls_before_exit {
                Some(required) if self.polls > required => Ok(Some(self.exit_status)),
                _ => Ok(None),
            }
        }

        fn kill(&mut self) -> io::Result<()> {
            self.kill_calls.set(self.kill_calls.get() + 1);
            self.polls_before_exit = Some(0);
            Ok(())
        }

        fn wait(&mut self) -> io::Result<ExitStatus> {
            self.wait_calls.set(self.wait_calls.get() + 1);
            Ok(self.exit_status)
        }
    }

    #[test]
    fn socket_ready_requires_listening_unix_socket() {
        isolated_runtime(|root| {
            let regular = root.join("regular-file");
            fs::write(&regular, "not-a-socket").unwrap();
            assert_eq!(socket_probe(&regular), SocketProbe::Missing);

            let stale = root.join("stale.sock");
            {
                let _listener = UnixListener::bind(&stale).unwrap();
            }
            assert_eq!(socket_probe(&stale), SocketProbe::Missing);

            let listening = root.join("listening.sock");
            let _listener = UnixListener::bind(&listening).unwrap();
            assert_eq!(socket_probe(&listening), SocketProbe::Ready);
        });
    }

    #[test]
    fn socket_probe_treats_full_accept_queue_as_busy_not_ready() {
        isolated_runtime(|root| {
            let path = root.join("full.sock");
            let listener = socket_with(
                AddressFamily::UNIX,
                SocketType::STREAM,
                SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
                None,
            )
            .unwrap();
            let addr = SocketAddrUnix::new(&path).unwrap();
            rustix::net::bind(&listener, &addr).unwrap();
            rustix::net::listen(&listener, 0).unwrap();

            let mut pending = Vec::new();
            let mut queue_full = false;
            for _ in 0..256 {
                let client = socket_with(
                    AddressFamily::UNIX,
                    SocketType::STREAM,
                    SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
                    None,
                )
                .unwrap();
                match connect(&client, &addr) {
                    Ok(()) | Err(Errno::INPROGRESS | Errno::ALREADY) => pending.push(client),
                    Err(Errno::AGAIN) => {
                        queue_full = true;
                        break;
                    }
                    Err(err) => panic!("unexpected connect error: {err}"),
                }
            }

            assert!(queue_full, "failed to fill unix socket accept queue");
            assert_eq!(socket_probe(&path), SocketProbe::Busy);
            assert_ne!(socket_probe(&path), SocketProbe::Ready);
            drop(pending);
        });
    }

    #[test]
    fn ensure_socket_does_not_start_service_when_ready() {
        let start_calls = Cell::new(0usize);
        let result = ensure_mugge_socket_with(
            Path::new("/tmp/mugge.sock"),
            || {
                start_calls.set(start_calls.get() + 1);
                Ok(Box::new(FakeProcess::exits_immediately(exit_status(0))))
            },
            |_| SocketProbe::Ready,
            |_| {},
            Duration::from_secs(10),
            Duration::from_millis(50),
        );

        assert!(result.is_ok());
        assert_eq!(start_calls.get(), 0);
    }

    #[test]
    fn ensure_socket_recovers_when_busy_listener_accepts_again() {
        let start_calls = Cell::new(0usize);
        let checks = Cell::new(0usize);
        let elapsed = Cell::new(Duration::ZERO);
        let start = Instant::now();
        let result = ensure_mugge_socket_with_clock(
            Path::new("/tmp/mugge.sock"),
            || {
                start_calls.set(start_calls.get() + 1);
                Ok(Box::new(FakeProcess::exits_immediately(exit_status(0))))
            },
            |_| {
                checks.set(checks.get() + 1);
                if checks.get() >= 3 {
                    SocketProbe::Ready
                } else {
                    SocketProbe::Busy
                }
            },
            |d| elapsed.set(elapsed.get().saturating_add(d)),
            || start + elapsed.get(),
            Duration::from_millis(100),
            Duration::from_millis(10),
        );

        assert!(result.is_ok());
        assert_eq!(start_calls.get(), 0);
        assert!(checks.get() >= 3);
    }

    #[test]
    fn ensure_socket_times_out_when_listener_stays_busy_without_start() {
        let start_calls = Cell::new(0usize);
        let elapsed = Cell::new(Duration::ZERO);
        let start = Instant::now();
        let result = ensure_mugge_socket_with_clock(
            Path::new("/tmp/mugge.sock"),
            || {
                start_calls.set(start_calls.get() + 1);
                Ok(Box::new(FakeProcess::exits_immediately(exit_status(0))))
            },
            |_| SocketProbe::Busy,
            |d| elapsed.set(elapsed.get().saturating_add(d)),
            || start + elapsed.get(),
            Duration::from_millis(30),
            Duration::from_millis(10),
        );

        let err = result.expect_err("busy listener should time out");
        assert!(err.contains("remained busy"), "unexpected error: {err}");
        assert_eq!(start_calls.get(), 0);
    }

    #[test]
    fn ensure_socket_times_out_when_service_never_creates_socket() {
        let start_calls = Cell::new(0usize);
        let sleeps = Cell::new(0usize);
        let elapsed = Cell::new(Duration::ZERO);
        let start = Instant::now();
        let result = ensure_mugge_socket_with_clock(
            Path::new("/tmp/mugge.sock"),
            || {
                start_calls.set(start_calls.get() + 1);
                Ok(Box::new(FakeProcess::exits_immediately(exit_status(0))))
            },
            |_| SocketProbe::Missing,
            |d| {
                sleeps.set(sleeps.get() + 1);
                elapsed.set(elapsed.get().saturating_add(d));
            },
            || start + elapsed.get(),
            Duration::from_millis(30),
            Duration::from_millis(10),
        );

        assert!(result.is_err());
        assert_eq!(start_calls.get(), 1);
        assert_eq!(sleeps.get(), 3);
    }

    #[test]
    fn ensure_socket_waits_until_socket_appears_after_start() {
        let start_calls = Cell::new(0usize);
        let checks = Cell::new(0usize);
        let elapsed = Cell::new(Duration::ZERO);
        let start = Instant::now();
        let result = ensure_mugge_socket_with_clock(
            Path::new("/tmp/mugge.sock"),
            || {
                start_calls.set(start_calls.get() + 1);
                Ok(Box::new(FakeProcess::exits_after_polls(1, exit_status(0))))
            },
            |_| {
                checks.set(checks.get() + 1);
                if checks.get() >= 3 {
                    SocketProbe::Ready
                } else {
                    SocketProbe::Missing
                }
            },
            |d| elapsed.set(elapsed.get().saturating_add(d)),
            || start + elapsed.get(),
            Duration::from_millis(100),
            Duration::from_millis(10),
        );

        assert!(result.is_ok());
        assert_eq!(start_calls.get(), 1);
        assert!(checks.get() >= 3);
    }

    #[test]
    fn ensure_socket_uses_single_deadline_for_start_and_wait() {
        let sleeps = Cell::new(0usize);
        let checks = Cell::new(0usize);
        let elapsed = Cell::new(Duration::ZERO);
        let start = Instant::now();
        let result = ensure_mugge_socket_with_clock(
            Path::new("/tmp/mugge.sock"),
            || Ok(Box::new(FakeProcess::exits_after_polls(2, exit_status(0)))),
            |_| {
                checks.set(checks.get() + 1);
                elapsed.set(elapsed.get().saturating_add(Duration::from_millis(7)));
                SocketProbe::Missing
            },
            |d| {
                sleeps.set(sleeps.get() + 1);
                elapsed.set(elapsed.get().saturating_add(d));
            },
            || start + elapsed.get(),
            Duration::from_millis(40),
            Duration::from_millis(10),
        );

        assert!(result.is_err());
        assert_eq!(sleeps.get(), 2);
        assert!(checks.get() >= 2);
    }

    #[test]
    fn ensure_socket_kills_blocked_start_command_on_timeout() {
        let kill_calls = Rc::new(Cell::new(0usize));
        let wait_calls = Rc::new(Cell::new(0usize));
        let elapsed = Cell::new(Duration::ZERO);
        let start = Instant::now();
        let result = ensure_mugge_socket_with_clock(
            Path::new("/tmp/mugge.sock"),
            {
                let kill_calls = Rc::clone(&kill_calls);
                let wait_calls = Rc::clone(&wait_calls);
                move || {
                    Ok(Box::new(FakeProcess::blocks_forever(
                        Rc::clone(&kill_calls),
                        Rc::clone(&wait_calls),
                    )))
                }
            },
            |_| SocketProbe::Missing,
            |d| elapsed.set(elapsed.get().saturating_add(d)),
            || start + elapsed.get(),
            Duration::from_millis(20),
            Duration::from_millis(10),
        );

        assert!(result.is_err());
        assert_eq!(kill_calls.get(), 1);
        assert_eq!(wait_calls.get(), 1);
    }
}
