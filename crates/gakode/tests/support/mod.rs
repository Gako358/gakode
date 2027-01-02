// Shared scaffolding for the end-to-end tests: temporary XDG directories, a fake local HTTP
// model server speaking the Anthropic Messages SSE shape, and a daemon subprocess started
// unjailed. Nothing here touches the real daemon, systemd unit, state or accounts.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gakode_contracts::{
    ChatSummary, ClientRequest, ClientResponse, NewChat, OpenMode, Part, ProjectSummary, Push,
    TermFrame, TermKind, TermOpen, Terminals,
};
use gakode_core::{ChatId, InputEvent, Key, KeyCode, Mods, Paths, ProjectId, TermId};
use gakode_term::TermService;
use gakode_tui::{Client, ClientError};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::time::Instant;

static COUNTER: AtomicU64 = AtomicU64::new(0);

pub fn gakode_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_gakode"))
}

pub fn hang_entered_marker(cancel_marker: &Path) -> PathBuf {
    cancel_marker.with_extension("entered")
}

pub async fn wait_for_marker(path: &Path, deadline: Instant, expected: &str) {
    let mut poll = tokio::time::interval(Duration::from_millis(10));
    loop {
        let present = path.exists();
        assert!(Instant::now() < deadline, "{expected}: {}", path.display());
        if present {
            return;
        }
        poll.tick().await;
    }
}

pub fn fake_mcp_server_exe() -> PathBuf {
    let gakode = gakode_exe();
    let mut candidates = Vec::new();
    if let Some(dir) = gakode.parent() {
        candidates.push(dir.join("fake_mcp_server"));
        if let Some(parent) = dir.parent() {
            candidates.push(parent.join("fake_mcp_server"));
        }
    }
    for candidate in candidates {
        if candidate.exists() {
            return candidate;
        }
    }
    panic!(
        "fake_mcp_server binary not found beside {} (run workspace `cargo build` first)",
        gakode.display()
    );
}

/// A unique `sleep` duration (seconds, with a nanosecond-derived fraction) so
/// `pgrep -f "sleep <this>"` cannot match a leftover process from another run.
pub fn unique_sleep_seconds() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock")
        .subsec_nanos();
    format!("3600.{nanos:09}")
}

pub struct Env {
    pub root: PathBuf,
    pub paths: Paths,
    daemon: Option<Child>,
}

impl Env {
    pub async fn new(model_server: SocketAddr) -> Self {
        Self::build(model_server, "lead", "allow", None).await
    }

    /// Like `new`, but with a default agent that has no disabled tools and an approval rule
    /// that actually asks (rather than auto-allowing everything), for tests that drive the
    /// real program through a pseudo terminal and need an approval to genuinely appear.
    pub async fn new_for_screen_test(model_server: SocketAddr) -> Self {
        Self::build(model_server, "test-lead", "ask", None).await
    }

    pub async fn new_with_mcp_cancel_marker(model_server: SocketAddr, marker: PathBuf) -> Self {
        Self::build(model_server, "lead", "allow", Some(marker)).await
    }

    async fn build(
        model_server: SocketAddr,
        default_agent: &str,
        approval_by_default: &str,
        mcp_cancel_marker: Option<PathBuf>,
    ) -> Self {
        let suffix = format!(
            "{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let root = std::env::temp_dir().join(format!("gakode-e2e-{suffix}"));
        for sub in ["config", "state", "run", "cache", "project"] {
            std::fs::create_dir_all(root.join(sub)).expect("create temp xdg dir");
        }
        // CARGO_MANIFEST_DIR is crates/gakode; the repository root is two levels up.
        let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("repository root")
            .to_path_buf();
        write_config(
            &root,
            &repo_root,
            model_server,
            default_agent,
            approval_by_default,
            mcp_cancel_marker.as_deref(),
        );
        write_credentials(&root);
        write_test_agents(&root);
        std::fs::write(root.join("project/flake.nix"), "{ outputs = _: { }; }\n")
            .expect("seed project flake.nix");

        // Built directly (matching Paths::from_env's XDG layout) instead of through XDG_* env
        // vars, which would need an unsafe std::env::set_var the workspace forbids; every
        // subprocess still gets its own XDG_* environment explicitly via `xdg_envs()`.
        let paths = Paths {
            config_file: root.join("config/gakode/config.json"),
            state_dir: root.join("state/gakode"),
            runtime_dir: root.join("run/gakode"),
        };
        paths.ensure().expect("ensure xdg dirs");

        Env {
            root,
            paths,
            daemon: None,
        }
    }

    pub fn project_root(&self) -> PathBuf {
        self.root.join("project")
    }

    pub fn xdg_envs(&self) -> [(&'static str, PathBuf); 4] {
        [
            ("XDG_CONFIG_HOME", self.root.join("config")),
            ("XDG_STATE_HOME", self.root.join("state")),
            ("XDG_RUNTIME_DIR", self.root.join("run")),
            ("XDG_CACHE_HOME", self.root.join("cache")),
        ]
    }

    pub fn xdg_env_map(&self) -> BTreeMap<String, String> {
        self.xdg_envs()
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.display().to_string()))
            .collect()
    }

    /// Runs on a blocking thread, so it never starves this test's own tokio tasks (e.g. a
    /// locally spawned fake daemon) while the subprocess is waiting on them.
    pub async fn run_cli(&self, args: &[&str]) -> std::process::Output {
        let mut cmd = Command::new(gakode_exe());
        cmd.args(args);
        for (key, value) in self.xdg_envs() {
            cmd.env(key, value);
        }
        tokio::task::spawn_blocking(move || cmd.output().expect("run gakode"))
            .await
            .expect("spawn_blocking join")
    }

    /// Spawns the real `gakode` binary with no subcommand (the attach path), detached from a
    /// tty, so it has to start the daemon itself through `start.rs` exactly like a user's first
    /// invocation would. The daemon it starts outlives this child (its own process group).
    pub fn spawn_cli_attach(&self) -> Child {
        let mut cmd = Command::new(gakode_exe());
        for (key, value) in self.xdg_envs() {
            cmd.env(key, value);
        }
        cmd.env("GAKODE_LOG", "warn")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn gakode (attach)")
    }

    pub async fn start_daemon(&mut self) {
        let child = Command::new(gakode_exe())
            .arg("daemon")
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("XDG_RUNTIME_DIR", self.root.join("run"))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env("GAKODE_LOG", "warn")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn gakode daemon");
        self.daemon = Some(child);
        wait_for_socket(&self.paths.socket(), Duration::from_secs(15)).await;
    }

    pub fn daemon_pid(&self) -> u32 {
        self.daemon.as_ref().expect("daemon running").id()
    }

    /// Simulates `kill -9` of the daemon without waiting on the child handle, so the process
    /// disappears exactly like an operator kill would.
    pub fn kill_daemon_hard(&mut self) {
        let pid = self.daemon_pid();
        let _ = Command::new("kill").args(["-9", &pid.to_string()]).status();
        if let Some(mut child) = self.daemon.take() {
            let _ = child.wait();
        }
    }

    pub async fn connect(&self) -> Client {
        connect_with_retry(&self.paths, Duration::from_secs(15)).await
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        if let Some(mut child) = self.daemon.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

pub async fn wait_for_socket(socket: &Path, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while !socket.exists() {
        if Instant::now() >= deadline {
            panic!("daemon socket {} did not appear in time", socket.display());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // The socket file can exist slightly before the listener accepts connections.
    tokio::time::sleep(Duration::from_millis(50)).await;
}

pub async fn connect_with_retry(paths: &Paths, timeout: Duration) -> Client {
    let deadline = Instant::now() + timeout;
    loop {
        match Client::connect(paths).await {
            Ok(client) => return client,
            Err(ClientError::NotRunning) if Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(err) => panic!("connect failed: {err:?}"),
        }
    }
}

pub async fn request(client: &Client, req: ClientRequest) -> gakode_contracts::ClientResponse {
    client.request(req).await.expect("request succeeds")
}

/// Blocks on a client's push stream until an `Overview` push shows a project matching `pred`,
/// or `timeout` elapses.
pub async fn wait_for_project(
    pushes: &mut mpsc::Receiver<Push>,
    project: &ProjectId,
    timeout: Duration,
    mut pred: impl FnMut(&ProjectSummary) -> bool,
) {
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            panic!("timed out waiting for project {project}");
        }
        let push = tokio::time::timeout(remaining, pushes.recv())
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for project {project}"))
            .expect("pushes channel open");
        if let Push::Overview { overview } = push
            && let Some(summary) = overview.projects.iter().find(|p| &p.id == project)
            && pred(summary)
        {
            return;
        }
    }
}

/// Blocks on a client's push stream until an `Overview` push shows a chat matching `pred`, or
/// `timeout` elapses.
pub async fn wait_for_chat(
    pushes: &mut mpsc::Receiver<Push>,
    chat: &ChatId,
    timeout: Duration,
    mut pred: impl FnMut(&ChatSummary) -> bool,
) {
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            panic!("timed out waiting for chat {chat}");
        }
        let push = tokio::time::timeout(remaining, pushes.recv())
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for chat {chat}"))
            .expect("pushes channel open");
        if let Push::Overview { overview } = push
            && let Some(summary) = overview.chats.iter().find(|c| &c.id == chat)
            && pred(summary)
        {
            return;
        }
    }
}

pub async fn open_unjailed_project(
    client: &Client,
    pushes: &mut mpsc::Receiver<Push>,
    root: PathBuf,
) -> ProjectId {
    let response = request(
        client,
        ClientRequest::ProjectOpen {
            root,
            mode: OpenMode::Unjailed { confirmed: true },
        },
    )
    .await;
    let project = match response {
        ClientResponse::Project { id } => id,
        other => panic!("expected Project id, got {other:?}"),
    };
    wait_for_project(pushes, &project, Duration::from_secs(20), |summary| {
        matches!(summary.state, gakode_contracts::ProjectState::Ready)
    })
    .await;
    project
}

pub async fn create_chat(client: &Client, project: &ProjectId, profile: &str) -> ChatId {
    create_chat_with_agent(client, project, None, profile).await
}

pub async fn create_chat_with_agent(
    client: &Client,
    project: &ProjectId,
    agent: Option<&str>,
    profile: &str,
) -> ChatId {
    let response = request(
        client,
        ClientRequest::ChatCreate {
            new: NewChat {
                project: project.clone(),
                agent: agent.map(str::to_string),
                profile: Some(profile.to_string()),
                title: None,
            },
        },
    )
    .await;
    match response {
        ClientResponse::Chat { id } => id,
        other => panic!("expected Chat id, got {other:?}"),
    }
}

pub async fn send_text(client: &Client, chat: &ChatId, text: &str) {
    request(
        client,
        ClientRequest::ChatSend {
            chat: chat.clone(),
            input: vec![Part::Text {
                text: text.to_string(),
            }],
        },
    )
    .await;
}

/// Blocks on a client's push stream until an `Overview` push satisfies `pred`, or `timeout`
/// elapses.
pub async fn wait_for_overview(
    pushes: &mut mpsc::Receiver<Push>,
    timeout: Duration,
    mut pred: impl FnMut(&gakode_contracts::Overview) -> bool,
) {
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            panic!("timed out waiting for an overview condition");
        }
        let push = tokio::time::timeout(remaining, pushes.recv())
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for an overview condition"))
            .expect("pushes channel open");
        if let Push::Overview { overview } = push
            && pred(&overview)
        {
            return;
        }
    }
}

fn write_credentials(root: &Path) {
    let body = serde_json::json!({
        "version": 1,
        "providers": {
            "github-copilot": { "githubToken": "test-github-token" },
            "anthropic": { "apiKey": "test-anthropic-key" },
            "test": { "apiKey": "test-fake-api-key" }
        }
    });
    let dir = root.join("state/gakode");
    std::fs::create_dir_all(&dir).expect("create state dir");
    std::fs::write(
        dir.join("credentials.json"),
        serde_json::to_vec_pretty(&body).unwrap(),
    )
    .expect("write credentials.json");
}

/// A primary agent with no disabled tools and a sub-agent it may spawn, isolated from the real
/// `assets/agents` policy (e.g. the real `lead` disables `write_file`/`shell_command`, and the
/// real `explorer` may only be spawned by `lead`/`architect`/`designer`) so tests that need to
/// exercise every tool kind do not depend on that policy's specifics.
fn write_test_agents(root: &Path) {
    let dir = root.join("agents");
    std::fs::create_dir_all(&dir).expect("create test agents dir");
    std::fs::write(
        dir.join("test-lead.md"),
        "---\nmode: primary\ndescription: test fixture lead agent\n---\nTest fixture primary agent.\n",
    )
    .expect("write test-lead.md");
    std::fs::write(
        dir.join("test-explorer.md"),
        "---\nmode: subagent\ndescription: test fixture sub-agent\nspawnableBy:\n  - test-lead\n---\nTest fixture sub-agent.\n",
    )
    .expect("write test-explorer.md");
}

fn write_config(
    root: &Path,
    repo_root: &Path,
    model_server: SocketAddr,
    default_agent: &str,
    approval_by_default: &str,
    mcp_cancel_marker: Option<&Path>,
) {
    let agents_dir = repo_root.join("assets/agents");
    let test_agents_dir = root.join("agents");
    let skills_dir = repo_root.join("assets/skills");
    let agents_file = repo_root.join("assets/AGENTS.md");
    let agents_jailed = repo_root.join("assets/AGENTS-jail.md");
    let agents_unjailed = repo_root.join("assets/AGENTS-unjailed.md");
    let base_url = format!("http://{model_server}");
    let mcp = match mcp_cancel_marker {
        Some(marker) => serde_json::json!({
            "fake": {
                "command": [fake_mcp_server_exe()],
                "env": {
                    "GAKODE_TEST_HANG_ENTERED": hang_entered_marker(marker),
                    "GAKODE_TEST_CANCEL_MARKER": marker
                }
            }
        }),
        None => serde_json::json!({}),
    };
    let body = serde_json::json!({
        "schemaVersion": 1,
        "defaultAgent": default_agent,
        "defaultProfile": "test",
        "agentsFile": agents_file,
        "agentsFileJailed": agents_jailed,
        "agentsFileUnjailed": agents_unjailed,
        "agentsDirs": [agents_dir, test_agents_dir],
        "skillsDirs": [skills_dir],
        "commandsDirs": [],
        "reviewStandardsFile": null,
        "worker": null,
        "jail": { "enable": false, "launcher": "" },
        "providers": {
            "test": { "kind": "anthropic", "baseUrl": base_url, "apiKeyFile": null }
        },
        "models": {
            "test/test-model": {
                "contextTokens": 200000, "maxOutputTokens": 4096, "price": null, "variants": {}
            }
        },
        "profiles": {
            "test": {
                "default": { "model": "test/test-model", "variant": null },
                "agents": {}, "extraModels": []
            },
            "private": {
                "default": { "model": "test/test-model", "variant": null },
                "agents": {}, "extraModels": []
            }
        },
        "approval": { "byDefault": approval_by_default, "deny": {}, "ask": {}, "allow": {} },
        "hooks": {},
        "mcp": mcp,
        "projects": { "discover": [], "settings": {} },
        "notifications": {
            "approval": true, "question": true, "finished": true, "failed": true, "minTurnSeconds": 20
        },
        "keys": { "terminalLeader": "C-SPC" },
        "limits": { "maxParallelAgents": 64, "toolOutputBytes": 50000 }
    });
    let dir = root.join("config/gakode");
    std::fs::create_dir_all(&dir).expect("create config dir");
    std::fs::write(
        dir.join("config.json"),
        serde_json::to_vec_pretty(&body).unwrap(),
    )
    .expect("write config.json");
}

/// One recorded HTTP request to the fake model server, with its timing so tests can prove two
/// calls genuinely overlapped rather than ran one after another.
#[derive(Clone)]
pub struct RequestRecord {
    pub body: String,
    pub started_at: Instant,
    pub finished_at: Instant,
}

#[derive(Clone, Default)]
pub struct RequestLog(Arc<Mutex<Vec<RequestRecord>>>);

impl RequestLog {
    fn push(&self, record: RequestRecord) {
        self.0.lock().expect("request log lock").push(record);
    }

    pub fn snapshot(&self) -> Vec<RequestRecord> {
        self.0.lock().expect("request log lock").clone()
    }

    /// Requests that did not offer `gakode__spawn_agent`: the shape of a sub-agent's own turn,
    /// since the gateway strips that tool for sub-agent chats.
    pub fn subagent_shaped(&self) -> Vec<RequestRecord> {
        self.snapshot()
            .into_iter()
            .filter(|r| !r.body.contains("gakode__spawn_agent"))
            .collect()
    }

    pub fn any_contains(&self, needle: &str) -> bool {
        self.snapshot().iter().any(|r| r.body.contains(needle))
    }
}

/// A minimal Anthropic-Messages-shaped SSE server for the native engine. It inspects the tools
/// list and the last message of each request to decide the step: a lead turn's first step (no
/// tool results yet: ask for tools), a lead turn's later step (tool results came back: answer
/// with text) or a sub-agent turn (no `spawn_agent` tool offered: answer with text, after a
/// short delay so two parallel sub-agent calls are observably concurrent and a cancel can land
/// mid-flight). Every request is recorded in the returned [`RequestLog`].
pub async fn spawn_fake_model_server() -> (SocketAddr, RequestLog) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let log = RequestLog::default();
    let log_for_task = log.clone();
    tokio::spawn(async move {
        loop {
            let (socket, _) = match listener.accept().await {
                Ok(pair) => pair,
                Err(_) => return,
            };
            tokio::spawn(handle_connection(socket, log_for_task.clone()));
        }
    });
    (addr, log)
}

async fn handle_connection(mut socket: TcpStream, log: RequestLog) {
    let started_at = Instant::now();
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = Vec::new();
    let body = loop {
        let n = match socket.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        total.extend_from_slice(&buf[..n]);
        if let Some(body) = split_body(&total) {
            break body;
        }
    };
    let text = String::from_utf8_lossy(&body).into_owned();
    if text.contains("SLOW_TURN") {
        // Long enough for a test to land a `kill -9` of the daemon mid-turn.
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    let has_spawn_agent = text.contains("gakode__spawn_agent");
    if !has_spawn_agent {
        // A sub-agent's own turn: delay long enough that two parallel sub-agents are
        // observably concurrent, and long enough to cancel mid-flight.
        tokio::time::sleep(Duration::from_millis(1200)).await;
    }
    let sse = render_response(&text);
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
        sse.len(),
        sse
    );
    let _ = socket.write_all(response.as_bytes()).await;
    let _ = socket.shutdown().await;
    log.push(RequestRecord {
        body: text,
        started_at,
        finished_at: Instant::now(),
    });
}

fn split_body(buf: &[u8]) -> Option<Vec<u8>> {
    let text = String::from_utf8_lossy(buf);
    let header_end = text.find("\r\n\r\n")?;
    let headers = &text[..header_end];
    let content_length: usize = headers
        .lines()
        .find_map(|line| {
            line.to_ascii_lowercase()
                .starts_with("content-length")
                .then(|| line.to_string())
        })
        .and_then(|line| line.split(':').nth(1).map(|v| v.trim().to_string()))
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let body_start = header_end + 4;
    if buf.len() - body_start.min(buf.len()) < content_length {
        return None;
    }
    Some(buf[body_start..body_start + content_length].to_vec())
}

/// Reads the value following `key=` up to the next whitespace or quote, as embedded by a test
/// into the chat text it sends (e.g. `"CANCEL_TEST dur=3600.123"` -> `extract_arg(body, "dur=")`
/// -> `Some("3600.123")`).
fn extract_arg(body: &str, key: &str) -> Option<String> {
    let start = body.find(key)? + key.len();
    let rest = &body[start..];
    let end = rest
        .find(|c: char| c.is_whitespace() || c == '"' || c == '\\')
        .unwrap_or(rest.len());
    Some(rest[..end].to_string())
}

fn render_response(request_body: &str) -> String {
    let has_tool_result = request_body.contains("\"tool_result\"");
    let has_spawn_agent = request_body.contains("gakode__spawn_agent");

    if request_body.contains("CONTINUE_TEST") {
        return text_response("ok");
    }
    if request_body.contains("SLOW_TURN") {
        return text_response("ok");
    }
    // Checked before SCREEN_TEXT_TEST: a later message in the same chat still carries the
    // whole history, including the earlier SCREEN_TEXT_TEST text, in the same request body.
    if request_body.contains("SCREEN_TOOL_TEST") {
        return if has_tool_result {
            text_response("done with the command")
        } else {
            tool_use_response(&[(
                "screen_call",
                "gakode__shell_command",
                r#"{"command":"touch screen-test.marker"}"#,
            )])
        };
    }
    if request_body.contains("SCREEN_TEXT_TEST") {
        return text_response("Hello from the fake model!");
    }
    if request_body.contains("CRASH_TOOL_TEST") {
        return if has_tool_result {
            text_response("continued after the crash")
        } else {
            tool_use_response(&[(
                "crash_call",
                "gakode__shell_command",
                r#"{"command":"sleep 5"}"#,
            )])
        };
    }
    if request_body.contains("DENY_MODEL_TEST") {
        return if has_tool_result {
            text_response("acknowledged")
        } else {
            tool_use_response(&[(
                "spawn_denied",
                "gakode__spawn_agent",
                r#"{"agent":"explorer","task":"x","model":"github-copilot/some-model"}"#,
            )])
        };
    }
    if request_body.contains("CANCEL_MCP_TEST_FOLLOWUP") {
        return text_response("follow up done after mcp cancel");
    }
    if request_body.contains("CANCEL_MCP_TEST") {
        return if has_tool_result {
            text_response("cancelled the mcp call")
        } else {
            tool_use_response(&[("cancel_mcp_call", "fake__hang", r#"{}"#)])
        };
    }
    if request_body.contains("CANCEL_TEST_FOLLOWUP") {
        return text_response("follow up done");
    }
    if request_body.contains("CANCEL_TEST") {
        let dur = extract_arg(request_body, "dur=").unwrap_or_else(unique_sleep_seconds);
        return tool_use_response(&[(
            "cancel_call",
            "gakode__shell_command",
            &format!(r#"{{"command":"sleep {dur}"}}"#),
        )]);
    }
    if request_body.contains("CANCEL_SUBAGENT_TEST") {
        return if has_tool_result {
            text_response("acknowledged the cancelled sub-agent")
        } else {
            tool_use_response(&[(
                "cancel_subagent_call",
                "gakode__spawn_agent",
                r#"{"agent":"explorer","task":"a sub-agent that should get cancelled"}"#,
            )])
        };
    }

    if request_body.contains("SHIPPED_LEAD_WORKFLOW ship-a") && !has_spawn_agent {
        return if has_tool_result {
            text_response("child-a-done-sentinel")
        } else {
            tool_use_response(&[
                (
                    "ship_a_read",
                    "gakode__read_file",
                    r#"{"path":"README.md"}"#,
                ),
                (
                    "ship_a_edit",
                    "gakode__edit_file",
                    r#"{"path":"NOTES.md","original_content":"sentinel-cafe\n","new_content":"updated\n","all_occurrences":false}"#,
                ),
            ])
        };
    }
    if request_body.contains("SHIPPED_LEAD_WORKFLOW ship-b") && !has_spawn_agent {
        return if has_tool_result {
            text_response("child-b-done-sentinel")
        } else {
            tool_use_response(&[(
                "ship_b_shell",
                "gakode__shell_command",
                r#"{"command":"touch shell-effect.marker"}"#,
            )])
        };
    }
    if request_body.contains("SHIPPED_LEAD_WORKFLOW") && has_spawn_agent {
        return if has_tool_result {
            text_response("delegated workflow complete")
        } else {
            tool_use_response(&[
                (
                    "spawn_agent_a",
                    "gakode__spawn_agent",
                    r#"{"agent":"implementor","task":"SHIPPED_LEAD_WORKFLOW ship-a"}"#,
                ),
                (
                    "spawn_agent_b",
                    "gakode__spawn_agent",
                    r#"{"agent":"implementor","task":"SHIPPED_LEAD_WORKFLOW ship-b"}"#,
                ),
            ])
        };
    }

    if !has_spawn_agent {
        return text_response("sub-agent report: ok");
    }
    if has_tool_result {
        return text_response("Read, edited and ran the command; both sub-agents reported back.");
    }
    // Plain relative paths: the worker's cwd is the project root (gakode-projects' launcher
    // calls `current_dir`) and the unconfined fs tools resolve relative paths against the
    // project root too (`Guard::resolve`), so there is no need to route through an absolute
    // path or an explicit `working_directory`.
    tool_use_response(&[
        ("read_call", "gakode__read_file", r#"{"path":"README.md"}"#),
        (
            "edit_call",
            "gakode__edit_file",
            r#"{"path":"NOTES.md","original_content":"sentinel-cafe\n","new_content":"updated\n","all_occurrences":false}"#,
        ),
        (
            "shell_call",
            "gakode__shell_command",
            r#"{"command":"touch shell-effect.marker"}"#,
        ),
        (
            "spawn_agent_a",
            "gakode__spawn_agent",
            r#"{"agent":"test-explorer","task":"look at a"}"#,
        ),
        (
            "spawn_agent_b",
            "gakode__spawn_agent",
            r#"{"agent":"test-explorer","task":"look at b"}"#,
        ),
    ])
}

fn text_response(text: &str) -> String {
    let mut out = String::new();
    push_event(
        &mut out,
        "message_start",
        &serde_json::json!({
            "type": "message_start",
            "message": {
                "id": "msg_1", "type": "message", "role": "assistant", "content": [],
                "model": "test-model", "stop_reason": null, "stop_sequence": null,
                "usage": { "input_tokens": 10, "output_tokens": 0 }
            }
        }),
    );
    push_event(
        &mut out,
        "content_block_start",
        &serde_json::json!({
            "type": "content_block_start", "index": 0,
            "content_block": { "type": "text", "text": "" }
        }),
    );
    push_event(
        &mut out,
        "content_block_delta",
        &serde_json::json!({
            "type": "content_block_delta", "index": 0,
            "delta": { "type": "text_delta", "text": text }
        }),
    );
    push_event(
        &mut out,
        "content_block_stop",
        &serde_json::json!({ "type": "content_block_stop", "index": 0 }),
    );
    push_event(
        &mut out,
        "message_delta",
        &serde_json::json!({
            "type": "message_delta",
            "delta": { "stop_reason": "end_turn", "stop_sequence": null },
            "usage": { "output_tokens": 5 }
        }),
    );
    push_event(
        &mut out,
        "message_stop",
        &serde_json::json!({ "type": "message_stop" }),
    );
    out
}

fn tool_use_response(calls: &[(&str, &str, &str)]) -> String {
    let mut out = String::new();
    push_event(
        &mut out,
        "message_start",
        &serde_json::json!({
            "type": "message_start",
            "message": {
                "id": "msg_1", "type": "message", "role": "assistant", "content": [],
                "model": "test-model", "stop_reason": null, "stop_sequence": null,
                "usage": { "input_tokens": 10, "output_tokens": 0 }
            }
        }),
    );
    for (index, (id, name, args)) in calls.iter().enumerate() {
        push_event(
            &mut out,
            "content_block_start",
            &serde_json::json!({
                "type": "content_block_start", "index": index,
                "content_block": { "type": "tool_use", "id": id, "name": name, "input": {} }
            }),
        );
        push_event(
            &mut out,
            "content_block_delta",
            &serde_json::json!({
                "type": "content_block_delta", "index": index,
                "delta": { "type": "input_json_delta", "partial_json": args }
            }),
        );
        push_event(
            &mut out,
            "content_block_stop",
            &serde_json::json!({ "type": "content_block_stop", "index": index }),
        );
    }
    push_event(
        &mut out,
        "message_delta",
        &serde_json::json!({
            "type": "message_delta",
            "delta": { "stop_reason": "tool_use", "stop_sequence": null },
            "usage": { "output_tokens": 30 }
        }),
    );
    push_event(
        &mut out,
        "message_stop",
        &serde_json::json!({ "type": "message_stop" }),
    );
    out
}

fn push_event(out: &mut String, event: &str, data: &serde_json::Value) {
    out.push_str("event: ");
    out.push_str(event);
    out.push_str("\ndata: ");
    out.push_str(&data.to_string());
    out.push_str("\n\n");
}

/// Opens the real `gakode` binary (no subcommand: the attach path) inside its own PTY via
/// `gakode_term::TermService`, so a test can drive the actual program with real terminal bytes
/// and read back what it actually renders, the same as a user's own terminal would. `SHELL` is
/// pinned to a plain POSIX shell: the real one on this machine can be an interactive shell
/// (e.g. fish) whose own non-interactive startup behaviour would otherwise leak into a nested
/// "SPC t n" terminal this test opens inside the real program.
pub async fn open_screen(service: &TermService, env: &Env, cols: u16, rows: u16) -> TermId {
    let mut vars = env.xdg_env_map();
    vars.insert("SHELL".to_string(), "/bin/sh".to_string());
    service
        .open(
            TermOpen {
                project: None,
                cwd: env.root.clone(),
                kind: TermKind::Command {
                    argv: vec![gakode_exe().display().to_string()],
                },
                title: None,
                cols,
                rows,
            },
            vars,
        )
        .await
        .expect("open gakode inside a pty")
}

/// Adds `root` as a project through "SPC p r", then opens it unjailed through the documented
/// confirmation ("SPC e E", then `y`). Leaves the screen on the project's own pane, ready.
pub async fn open_project_unjailed(service: &TermService, term: &TermId, root: &Path) {
    let root_text = root.display().to_string();

    send_keys(service, term, &["SPC", "p", "r"]).await;
    wait_for_screen(service, term, Duration::from_secs(5), |s| {
        s.contains("Add project directory")
    })
    .await;
    type_line(service, term, &root_text).await;
    wait_for_screen(service, term, Duration::from_secs(10), |s| {
        project_ready_mode(s, &root_text).is_some()
    })
    .await;

    // The confirmed open shows the project's pane again in whichever pane has focus when its
    // response arrives. Confirming from another view makes that visible, so a late response
    // cannot replace a view the caller opens next. A new chat needs no MCP server and still
    // carries the project in its own view spec, so "e E" resolves a project from it.
    send_keys(service, term, &["SPC", "e", "n"]).await;
    wait_for_screen(service, term, Duration::from_secs(5), |s| {
        s.contains("i: write a message")
    })
    .await;

    send_keys(service, term, &["SPC", "e", "E"]).await;
    wait_for_screen(service, term, Duration::from_secs(5), |s| {
        s.contains("unjailed?")
    })
    .await;

    send_keys(service, term, &["y"]).await;
    wait_for_screen(service, term, Duration::from_secs(5), |s| {
        project_ready_mode(s, &root_text) == Some(ProjectMode::Unjailed) && !s.contains("unjailed?")
    })
    .await;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ProjectMode {
    Jailed,
    Unjailed,
}

fn has_token(line: &str, token: &str) -> bool {
    line.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|part| part == token)
}

fn project_ready_mode(screen: &str, root_text: &str) -> Option<ProjectMode> {
    if !screen.contains(root_text) {
        return None;
    }
    screen.lines().find_map(|line| {
        if !has_token(line, "ready") {
            return None;
        }
        if has_token(line, "unjailed") {
            return Some(ProjectMode::Unjailed);
        }
        if has_token(line, "jailed") {
            return Some(ProjectMode::Jailed);
        }
        None
    })
}

/// Sends each token (parsed the same way as a `Binding`'s `keys`, e.g. "SPC", "e", "y", "RET")
/// as its own key press, in order. A short pause follows each one: sent back to back with no
/// pause at all, bytes can arrive at the real program faster than a human ever types, which
/// this pty-in-pty setup does not always keep up with losslessly.
pub async fn send_keys(service: &TermService, id: &TermId, keys: &[&str]) {
    for token in keys {
        let key = Key::from_str(token).unwrap_or_else(|e| panic!("invalid key token {token}: {e}"));
        service
            .input(id, InputEvent::Key { key })
            .await
            .expect("send a key to the pty");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Types plain characters one at a time, as a real keyboard would (no Enter, same pacing as
/// `send_keys`).
pub async fn type_chars(service: &TermService, id: &TermId, text: &str) {
    for c in text.chars() {
        let key = Key {
            code: KeyCode::Char(c),
            mods: Mods::default(),
        };
        service
            .input(id, InputEvent::Key { key })
            .await
            .expect("type a character");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Types `text` then presses Enter, for a plain (non-modal) text prompt such as the "Add
/// project directory" float.
pub async fn type_line(service: &TermService, id: &TermId, text: &str) {
    type_chars(service, id, text).await;
    send_keys(service, id, &["RET"]).await;
}

fn screen_text(frame: &TermFrame) -> String {
    frame
        .changed
        .iter()
        .map(|row| row.runs.iter().map(|r| r.text.as_str()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Polls the terminal's full screen content until it satisfies `pred`, or `timeout` elapses.
/// Waits on the terminal's own revision-change notification between polls. `gakode`'s own
/// render loop draws the state as of the *start* of each iteration and only wakes on its next
/// input, push or response, so the redraw that reflects the very last key of a sequence does
/// not appear until something wakes it again; this sends a semantically inert mouse-move
/// after a short quiet period to flush that pending redraw without affecting any view's state.
pub async fn wait_for_screen(
    service: &TermService,
    id: &TermId,
    timeout: Duration,
    mut pred: impl FnMut(&str) -> bool,
) -> String {
    let mut rev = service.revision(id).expect("terminal exists");
    let deadline = Instant::now() + timeout;
    loop {
        let frame = service.frame(id, None).expect("terminal exists");
        let text = screen_text(&frame);
        if pred(&text) {
            return text;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            panic!("timed out waiting for the expected screen content, last seen:\n{text}");
        }
        let flush_wait = remaining.min(Duration::from_millis(150));
        if tokio::time::timeout(flush_wait, rev.changed())
            .await
            .is_err()
        {
            let _ = service
                .input(
                    id,
                    InputEvent::Mouse {
                        kind: gakode_core::MouseKind::Move,
                        button: gakode_core::MouseButton::None,
                        // 1-based, matching the SGR mouse protocol's own minimum: 0 underflows
                        // crossterm's own coordinate parsing on the other end.
                        row: 1,
                        col: 1,
                        mods: Mods::default(),
                    },
                )
                .await;
        }
    }
}

/// Finds an `stty size` line ("ROWS COLS") anywhere in the screen text, if one is present.
/// After a window split, both panes' content for the same terminal row ends up in the same
/// line of text (they are adjacent cells of the same physical row, not separate lines), with
/// a pane border directly attached to its neighbour's content with no space in between; so
/// this looks for an isolated pair of plain-digit tokens, not for the whole line to be
/// exactly two numbers.
pub fn find_stty_size(text: &str) -> Option<(u32, u32)> {
    fn is_digits(t: &str) -> bool {
        !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit())
    }

    text.lines().find_map(|line| {
        let tokens: Vec<&str> = line
            .split(|c: char| c.is_whitespace() || c == '\u{2502}')
            .filter(|t| !t.is_empty())
            .collect();
        (0..tokens.len().saturating_sub(1)).find_map(|i| {
            if !is_digits(tokens[i]) || !is_digits(tokens[i + 1]) {
                return None;
            }
            if i > 0 && is_digits(tokens[i - 1]) {
                return None;
            }
            if i + 2 < tokens.len() && is_digits(tokens[i + 2]) {
                return None;
            }
            Some((tokens[i].parse().ok()?, tokens[i + 1].parse().ok()?))
        })
    })
}
