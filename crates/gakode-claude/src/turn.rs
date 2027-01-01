use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gakode_contracts::{
    COMPACT_PROMPT, Message, ModelError, ModelErrorKind, Part, Role, ToolGateway, TurnEvent,
    TurnInput, TurnOutcome, Usage,
};
use gakode_core::Paths;
use gakode_core::config::ProviderConfig;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::call_registry::CallRegistry;
use crate::command::{self, CommandSpec};
use crate::mcp_config;
use crate::mcp_server::{self, GakodeMcpHandler};
use crate::process;
use crate::protocol::{self, InLine, McpServerStatus, OutLine, WireBlock};

/// Deliberately generous so a slow but working start is never mistaken for a
/// hang (IF-05: "init that never comes"). Shrunk under `cfg(test)` so
/// the in-crate unit test below does not have to wait a real minute.
#[cfg(not(test))]
const INIT_TIMEOUT: Duration = Duration::from_secs(60);
#[cfg(test)]
const INIT_TIMEOUT: Duration = Duration::from_millis(200);

enum InitFailure {
    Cancelled,
    /// claude's stdout gave EOF or an I/O error before init: the process
    /// itself ended (or is ending), so a failure here should also carry its
    /// stderr (see `TurnError`/`finish`).
    Exited(String),
    Protocol(String),
}

/// Distinguishes a failure caused by claude's own process ending
/// (`Exited`, whose message should be enriched with its last stderr line by
/// `finish`) from any other failure (`Other`, e.g. a protocol violation or a
/// local I/O error, where the process may still be alive and stderr would be
/// misleading or empty).
enum TurnError {
    Exited(String),
    Other(String),
}

impl TurnError {
    fn into_message(self, stderr: &[u8]) -> String {
        match self {
            TurnError::Exited(message) => match last_stderr_line(stderr) {
                Some(line) => format!("{message}: {line}"),
                None => message,
            },
            TurnError::Other(message) => message,
        }
    }
}

fn program_for(settings: &gakode_contracts::Settings, provider: &str) -> Option<String> {
    let cfg = settings.config.providers.get(provider)?;
    match cfg {
        ProviderConfig::ClaudeCode { program } => {
            Some(crate::resolve_program(program, option_env!("GAKODE_BUNDLED_CLAUDE")).to_string())
        }
        _ => None,
    }
}

fn session_id(engine_state: &Option<Value>) -> Option<String> {
    engine_state
        .as_ref()?
        .get("session_id")?
        .as_str()
        .map(str::to_owned)
}

fn chat_bridge_dir(paths: &Paths, chat: &str) -> PathBuf {
    paths.runtime_dir.join("bridge").join(chat)
}

async fn prepare_dir(dir: &Path, empty: bool) -> std::io::Result<()> {
    if empty {
        let _ = tokio::fs::remove_dir_all(dir).await;
    }
    tokio::fs::create_dir_all(dir).await?;
    tokio::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).await
}

/// Creates `path` with mode 0600 from the start: a plain `write` followed by
/// `set_permissions` leaves the file at the default (group/world readable)
/// mode for a moment, which is what this must avoid for a prompt or an MCP
/// config file.
async fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .await?;
    file.write_all(bytes).await?;
    file.flush().await
}

fn valid_init(tools: &[String], servers: &[McpServerStatus], expect_gateway: bool) -> bool {
    if expect_gateway {
        tools.iter().all(|t| t.starts_with(protocol::MCP_PREFIX))
            && servers.len() == 1
            && servers[0].name == protocol::MCP_SERVER_NAME
            && servers[0].status == "connected"
    } else {
        tools.is_empty() && servers.is_empty()
    }
}

fn check_init(
    tools: &[String],
    servers: &[McpServerStatus],
    expect_gateway: bool,
) -> Result<(), String> {
    if valid_init(tools, servers, expect_gateway) {
        Ok(())
    } else {
        Err(format!(
            "claude reported tools or MCP servers outside gakode: {tools:?} {servers:?}"
        ))
    }
}

struct Spawned {
    child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    stderr: JoinHandle<Vec<u8>>,
}

fn read_stderr(stderr: ChildStderr) -> JoinHandle<Vec<u8>> {
    tokio::spawn(async move {
        let mut buf = Vec::new();
        let mut stderr = stderr;
        let _ = stderr.read_to_end(&mut buf).await;
        buf
    })
}

async fn spawn(spec: &CommandSpec<'_>) -> Result<Spawned, String> {
    let mut cmd = command::build(spec);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to start {}: {e}", spec.program))?;
    let stdin = child.stdin.take().ok_or("claude gave no stdin")?;
    let stdout = child.stdout.take().ok_or("claude gave no stdout")?;
    let stderr_pipe = child.stderr.take().ok_or("claude gave no stderr")?;
    Ok(Spawned {
        child,
        stdin,
        lines: BufReader::new(stdout).lines(),
        stderr: read_stderr(stderr_pipe),
    })
}

fn last_stderr_line(bytes: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(bytes);
    text.lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .map(|l| l.trim().to_string())
}

/// Ends the process (its whole group, per `process::terminate`) and, only
/// for a failure tagged `TurnError::Exited` (claude's own stdout gave EOF or
/// an I/O error, meaning the process ended or is ending), appends its last
/// non-blank stderr line (IF-05, S-3: a claude that is missing or exits
/// before sending a result gives `Failed` with that line).
async fn finish<T>(mut proc: Spawned, result: Result<T, TurnError>) -> Result<T, String> {
    process::terminate(&mut proc.child).await;
    let stderr_bytes = proc.stderr.await.unwrap_or_default();
    result.map_err(|e| e.into_message(&stderr_bytes))
}

async fn wait_for_init(
    lines: &mut Lines<BufReader<ChildStdout>>,
    cancel: &CancellationToken,
    registry: &CallRegistry,
    expect_gateway: bool,
) -> Result<(), InitFailure> {
    let mut initialized = false;
    loop {
        let line = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(InitFailure::Cancelled),
            _ = registry.wait_premature() => {
                return Err(InitFailure::Protocol(
                    "a tool call arrived before init was accepted".to_string(),
                ));
            }
            line = lines.next_line() => line,
        };
        let text = match line {
            Ok(Some(text)) => text,
            Ok(None) => {
                return Err(InitFailure::Exited("claude exited before init".to_string()));
            }
            Err(e) => {
                return Err(InitFailure::Exited(format!("reading claude stdout: {e}")));
            }
        };
        match serde_json::from_str::<OutLine>(&text) {
            Ok(OutLine::System {
                subtype,
                tools,
                mcp_servers,
                ..
            }) if subtype == "init" => {
                check_init(&tools, &mcp_servers, expect_gateway).map_err(InitFailure::Protocol)?;
                initialized = true;
            }
            // The handshake's own result must be consumed here, or `exchange`
            // would take it for the end of the turn.
            Ok(OutLine::Result { subtype, .. }) if initialized => {
                return if subtype == "success" {
                    Ok(())
                } else {
                    Err(InitFailure::Protocol(format!("claude result: {subtype}")))
                };
            }
            Ok(OutLine::System { .. } | OutLine::Other) => {}
            Ok(_) => {
                return Err(InitFailure::Protocol(
                    "claude produced output before the handshake finished".to_string(),
                ));
            }
            Err(e) => {
                return Err(InitFailure::Protocol(format!(
                    "could not parse claude output: {e}"
                )));
            }
        }
    }
}

async fn wait_for_init_bounded(
    lines: &mut Lines<BufReader<ChildStdout>>,
    cancel: &CancellationToken,
    registry: &CallRegistry,
    expect_gateway: bool,
) -> Result<(), InitFailure> {
    match tokio::time::timeout(
        INIT_TIMEOUT,
        wait_for_init(lines, cancel, registry, expect_gateway),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => Err(InitFailure::Protocol(format!(
            "claude did not send init within {INIT_TIMEOUT:?}"
        ))),
    }
}

/// Gets claude to report init, and checks it, before any project text is sent.
async fn handshake(
    proc: &mut Spawned,
    cancel: &CancellationToken,
    registry: &CallRegistry,
    expect_gateway: bool,
) -> Result<(), InitFailure> {
    write_line(&mut proc.stdin, &protocol::handshake_line())
        .await
        .map_err(|e| InitFailure::Exited(format!("claude did not accept the handshake: {e}")))?;
    wait_for_init_bounded(&mut proc.lines, cancel, registry, expect_gateway).await
}

fn input_blocks(system: &str, history: &[Message], resuming: bool) -> Vec<WireBlock> {
    let mut blocks = vec![WireBlock::Text {
        text: protocol::system_prompt(system),
    }];

    if resuming {
        blocks.extend(
            history
                .last()
                .map(protocol::message_to_blocks)
                .unwrap_or_default(),
        );
    } else {
        blocks.extend(history.iter().flat_map(protocol::message_to_blocks));
    }
    blocks
}

fn compact_input_blocks(system: &str, history: &[Message], resuming: bool) -> Vec<WireBlock> {
    let mut blocks = input_blocks(system, history, resuming);
    if !matches!(blocks.last(), Some(WireBlock::Text { text }) if text == COMPACT_PROMPT) {
        blocks.push(WireBlock::Text {
            text: COMPACT_PROMPT.to_string(),
        });
    }
    blocks
}

async fn write_input_line(stdin: &mut ChildStdin, blocks: Vec<WireBlock>) -> Result<(), String> {
    write_line(stdin, &protocol::input_line(blocks)).await
}

async fn write_line(stdin: &mut ChildStdin, line: &InLine) -> Result<(), String> {
    let mut text = serde_json::to_string(line).map_err(|e| e.to_string())?;
    text.push('\n');
    stdin
        .write_all(text.as_bytes())
        .await
        .map_err(|e| e.to_string())
}

async fn to_gakode_message(
    role: Role,
    message: crate::protocol::WireMessage,
    registry: &CallRegistry,
) -> Option<Message> {
    let mut parts = Vec::with_capacity(message.content.len());
    for block in message.content {
        match block {
            WireBlock::Text { text } => parts.push(Part::Text { text }),
            WireBlock::Thinking { thinking } => parts.push(Part::Reasoning {
                text: thinking,
                opaque: None,
            }),
            WireBlock::Image { source } => parts.push(protocol::image_part(source)),
            WireBlock::ToolUse { id, name, input } => {
                let bare = protocol::strip_prefix(&name).to_string();
                let call_id = registry.match_use(&bare, &input, &id).await;
                parts.push(protocol::tool_use_to_part(call_id, &id, &name, input));
            }
            WireBlock::ToolResult { tool_use_id, .. } => {
                let (call_id, result) = registry.take_result(&tool_use_id).await;
                parts.push(protocol::tool_output_part(call_id, &tool_use_id, result));
            }
            WireBlock::Other => {}
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(Message { role, parts })
    }
}

struct TurnFiles {
    socket: Option<PathBuf>,
    prompt: PathBuf,
    mcp_config: Option<PathBuf>,
}

impl Drop for TurnFiles {
    fn drop(&mut self) {
        if let Some(socket) = &self.socket {
            let _ = std::fs::remove_file(socket);
        }
        let _ = std::fs::remove_file(&self.prompt);
        if let Some(mcp_config) = &self.mcp_config {
            let _ = std::fs::remove_file(mcp_config);
        }
    }
}

pub async fn run_turn(
    paths: &Paths,
    self_exe: &Path,
    input: TurnInput,
    gateway: Arc<dyn ToolGateway>,
    events: mpsc::Sender<TurnEvent>,
    cancel: CancellationToken,
) -> TurnOutcome {
    match run_turn_inner(paths, self_exe, &input, &gateway, &events, &cancel).await {
        Ok(outcome) => outcome,
        Err(message) => {
            let _ = events
                .send(TurnEvent::Notice {
                    text: message.clone(),
                })
                .await;
            TurnOutcome::Failed { message }
        }
    }
}

async fn run_turn_inner(
    paths: &Paths,
    self_exe: &Path,
    input: &TurnInput,
    gateway: &Arc<dyn ToolGateway>,
    events: &mpsc::Sender<TurnEvent>,
    cancel: &CancellationToken,
) -> Result<TurnOutcome, String> {
    let resume = session_id(&input.engine_state);
    let first = attempt_turn(
        paths,
        self_exe,
        input,
        gateway,
        events,
        cancel,
        resume.as_deref(),
    )
    .await;
    match first {
        // IF-05 only promises a resume when `engine_state` is present; if claude
        // no longer knows that session, fall back once to a fresh one with the
        // whole history, the same as if there had been no engine_state at all.
        Err(message) if resume.is_some() => {
            let _ = events
                .send(TurnEvent::Notice {
                    text: format!(
                        "claude did not resume ({message}); retrying with the whole history"
                    ),
                })
                .await;
            attempt_turn(paths, self_exe, input, gateway, events, cancel, None).await
        }
        other => other,
    }
}

async fn attempt_turn(
    paths: &Paths,
    self_exe: &Path,
    input: &TurnInput,
    gateway: &Arc<dyn ToolGateway>,
    events: &mpsc::Sender<TurnEvent>,
    cancel: &CancellationToken,
    resume: Option<&str>,
) -> Result<TurnOutcome, String> {
    let program = program_for(&input.ctx.settings, &input.model.info.model.provider)
        .ok_or_else(|| "no claude-code provider is configured for this model".to_string())?;

    let cwd = paths.claude_cwd(&input.ctx.chat);
    prepare_dir(&cwd, true).await.map_err(|e| e.to_string())?;
    // A directory per chat (not one shared one for every chat's turns) so a
    // crash leaves at most this chat's own stale sockets/files behind, and
    // the next turn for this chat clears them by starting here.
    let bridge_dir = chat_bridge_dir(paths, input.ctx.chat.as_str());
    prepare_dir(&bridge_dir, true)
        .await
        .map_err(|e| e.to_string())?;

    let turn = input.ctx.turn.as_str();
    let socket_path = bridge_dir.join(format!("{turn}.sock"));
    let prompt_path = bridge_dir.join(format!("{turn}.prompt"));
    let mcp_config_path = bridge_dir.join(format!("{turn}.mcp.json"));
    let files = TurnFiles {
        socket: Some(socket_path.clone()),
        prompt: prompt_path.clone(),
        mcp_config: Some(mcp_config_path.clone()),
    };

    write_private(&prompt_path, protocol::startup_prompt().as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    let config_json = mcp_config::render(self_exe, &socket_path);
    write_private(&mcp_config_path, config_json.to_string().as_bytes())
        .await
        .map_err(|e| e.to_string())?;

    let spec = CommandSpec {
        program: &program,
        cwd: &cwd,
        prompt_file: &prompt_path,
        model: &input.model.info.model.model,
        resume,
        mcp_config: Some(&mcp_config_path),
        effort: input.model.effort.as_deref(),
    };
    let mut proc = spawn(&spec).await?;

    let ready = Arc::new(AtomicBool::new(false));
    let registry = Arc::new(CallRegistry::new());
    // rmcp runs handlers detached, so a call can outlive this function when
    // claude exits early; this guard cancels it regardless, closing the
    // restart path a dropped-but-uncancelled turn token would otherwise leave.
    let calls_cancel = cancel.child_token();
    let _calls_guard = calls_cancel.clone().drop_guard();
    let handler = GakodeMcpHandler::new(
        input.tools.clone(),
        gateway.clone(),
        Arc::new(input.ctx.clone()),
        calls_cancel,
        ready.clone(),
        registry.clone(),
    );
    let server_cancel = CancellationToken::new();
    let mut server_task = tokio::spawn(mcp_server::serve(
        socket_path.clone(),
        handler,
        server_cancel.clone(),
    ));

    let outcome_result: Result<TurnOutcome, TurnError> =
        match handshake(&mut proc, cancel, &registry, true).await {
            Err(InitFailure::Cancelled) => Ok(TurnOutcome::Cancelled),
            Err(InitFailure::Exited(message)) => Err(TurnError::Exited(message)),
            Err(InitFailure::Protocol(message)) => Err(TurnError::Other(message)),
            Ok(()) => {
                ready.store(true, Ordering::SeqCst);
                exchange(
                    &mut proc.stdin,
                    &mut proc.lines,
                    input,
                    resume.is_some(),
                    &registry,
                    events,
                    cancel,
                )
                .await
            }
        };

    // A call already dispatched to the gateway shares this turn's `cancel`
    // token, so give it this same grace period to resolve on its own before
    // the connection is forced down (Required behaviour, Cancellation row:
    // "every started call still gets a result").
    if matches!(outcome_result, Ok(TurnOutcome::Cancelled)) {
        tokio::select! {
            _ = &mut server_task => {}
            _ = tokio::time::sleep(Duration::from_secs(2)) => {
                server_cancel.cancel();
                let _ = (&mut server_task).await;
            }
        }
    } else {
        server_cancel.cancel();
        let _ = server_task.await;
    }

    let outcome_result = finish(proc, outcome_result).await;
    drop(files);
    outcome_result
}

async fn exchange(
    stdin: &mut ChildStdin,
    lines: &mut Lines<BufReader<ChildStdout>>,
    input: &TurnInput,
    resuming: bool,
    registry: &CallRegistry,
    events: &mpsc::Sender<TurnEvent>,
    cancel: &CancellationToken,
) -> Result<TurnOutcome, TurnError> {
    write_input_line(stdin, input_blocks(&input.system, &input.history, resuming))
        .await
        .map_err(TurnError::Other)?;

    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return Ok(TurnOutcome::Cancelled),
            line = lines.next_line() => {
                let text = match line {
                    Ok(Some(text)) => text,
                    Ok(None) => return Err(TurnError::Exited("claude exited without a result".to_string())),
                    Err(e) => return Err(TurnError::Exited(format!("reading claude stdout: {e}"))),
                };
                match serde_json::from_str::<OutLine>(&text) {
                    Ok(OutLine::Assistant { message }) => {
                        if let Some(msg) = to_gakode_message(Role::Assistant, message, registry).await {
                            let _ = events.send(TurnEvent::Committed { message: msg }).await;
                        }
                    }
                    Ok(OutLine::User { message }) => {
                        if let Some(msg) = to_gakode_message(Role::User, message, registry).await {
                            let _ = events.send(TurnEvent::Committed { message: msg }).await;
                        }
                    }
                    Ok(OutLine::Result { subtype, session_id: session, total_cost_usd, usage }) => {
                        let _ = events.send(TurnEvent::Usage {
                            usage: Usage {
                                input: usage.input_tokens,
                                output: usage.output_tokens,
                                cache_read: usage.cache_read_input_tokens,
                                cache_write: usage.cache_creation_input_tokens,
                            },
                            cost_usd: total_cost_usd,
                            context_tokens: None,
                        }).await;
                        if let Some(id) = session {
                            let _ = events.send(TurnEvent::EngineState {
                                state: serde_json::json!({"session_id": id}),
                            }).await;
                        }
                        return if subtype == "success" {
                            Ok(TurnOutcome::Completed)
                        } else {
                            Err(TurnError::Other(format!("claude result: {subtype}")))
                        };
                    }
                    // claude reports init again for every user message.
                    Ok(OutLine::System { subtype, tools, mcp_servers, .. }) if subtype == "init" => {
                        check_init(&tools, &mcp_servers, true).map_err(TurnError::Other)?;
                    }
                    Ok(OutLine::System { .. } | OutLine::Other) => {}
                    Err(e) => return Err(TurnError::Other(format!("could not parse claude output: {e}"))),
                }
            }
        }
    }
}

pub async fn compact(
    paths: &Paths,
    self_exe: &Path,
    input: TurnInput,
    cancel: CancellationToken,
) -> Result<String, ModelError> {
    compact_retrying(paths, self_exe, &input, &cancel)
        .await
        .map_err(|message| ModelError {
            kind: ModelErrorKind::InvalidRequest,
            status: None,
            message,
        })
}

async fn compact_retrying(
    paths: &Paths,
    self_exe: &Path,
    input: &TurnInput,
    cancel: &CancellationToken,
) -> Result<String, String> {
    let resume = session_id(&input.engine_state);
    let first = attempt_compact(paths, self_exe, input, cancel, resume.as_deref()).await;
    match first {
        Err(message) if resume.is_some() => {
            attempt_compact(paths, self_exe, input, cancel, None).await.map_err(|retry_message| {
                format!("claude did not resume to compact ({message}); retry with the whole history also failed: {retry_message}")
            })
        }
        other => other,
    }
}

async fn attempt_compact(
    paths: &Paths,
    self_exe: &Path,
    input: &TurnInput,
    cancel: &CancellationToken,
    resume: Option<&str>,
) -> Result<String, String> {
    let _ = self_exe;
    let program = program_for(&input.ctx.settings, &input.model.info.model.provider)
        .ok_or_else(|| "no claude-code provider is configured for this model".to_string())?;
    let cwd = paths.claude_cwd(&input.ctx.chat);
    prepare_dir(&cwd, true).await.map_err(|e| e.to_string())?;
    let bridge_dir = chat_bridge_dir(paths, input.ctx.chat.as_str());
    prepare_dir(&bridge_dir, true)
        .await
        .map_err(|e| e.to_string())?;
    let turn = input.ctx.turn.as_str();
    let prompt_path = bridge_dir.join(format!("{turn}.compact.prompt"));
    let files = TurnFiles {
        socket: None,
        prompt: prompt_path.clone(),
        mcp_config: None,
    };
    write_private(&prompt_path, protocol::startup_prompt().as_bytes())
        .await
        .map_err(|e| e.to_string())?;

    let spec = CommandSpec {
        program: &program,
        cwd: &cwd,
        prompt_file: &prompt_path,
        model: &input.model.info.model.model,
        resume,
        mcp_config: None,
        effort: input.model.effort.as_deref(),
    };
    let mut proc = spawn(&spec).await?;

    let result = match handshake(&mut proc, cancel, &CallRegistry::new(), false).await {
        Err(InitFailure::Cancelled) => Err(TurnError::Other("cancelled".to_string())),
        Err(InitFailure::Exited(message)) => Err(TurnError::Exited(message)),
        Err(InitFailure::Protocol(message)) => Err(TurnError::Other(message)),
        Ok(()) => {
            compact_exchange(
                &mut proc.stdin,
                &mut proc.lines,
                input,
                resume.is_some(),
                cancel,
            )
            .await
        }
    };

    let result = finish(proc, result).await;
    drop(files);
    result
}

async fn compact_exchange(
    stdin: &mut ChildStdin,
    lines: &mut Lines<BufReader<ChildStdout>>,
    input: &TurnInput,
    resuming: bool,
    cancel: &CancellationToken,
) -> Result<String, TurnError> {
    write_input_line(
        stdin,
        compact_input_blocks(&input.system, &input.history, resuming),
    )
    .await
    .map_err(TurnError::Other)?;
    let mut summary = String::new();
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(TurnError::Other("cancelled".to_string())),
            line = lines.next_line() => {
                let text = match line {
                    Ok(Some(text)) => text,
                    Ok(None) => return Err(TurnError::Exited("claude exited before a result".to_string())),
                    Err(e) => return Err(TurnError::Exited(format!("reading claude stdout: {e}"))),
                };
                match serde_json::from_str::<OutLine>(&text) {
                    Ok(OutLine::Assistant { message }) => {
                        for block in message.content {
                            if let WireBlock::Text { text } = block {
                                summary.push_str(&text);
                            }
                        }
                    }
                    Ok(OutLine::Result { subtype, .. }) => {
                        return if subtype == "success" {
                            Ok(summary)
                        } else {
                            Err(TurnError::Other(format!("claude result: {subtype}")))
                        };
                    }
                    Ok(_) => {}
                    Err(e) => return Err(TurnError::Other(format!("could not parse claude output: {e}"))),
                }
            }
        }
    }
}

/// Used by `gakode doctor --probe`: a short, real turn that confirms the init
/// handshake and the tool-list check before any project content would ever be
/// sent (R-4). It offers no tools, so a failure here is diagnostic only.
pub async fn probe_turn(program: &str, paths: &Paths) -> Result<(), String> {
    let cwd = paths.state_dir.join("claude-probe");
    prepare_dir(&cwd, true).await.map_err(|e| e.to_string())?;
    let prompt_path = cwd.join("system.prompt");
    write_private(
        &prompt_path,
        protocol::system_prompt("You are gakode's doctor probe. Reply with the single word ok.")
            .as_bytes(),
    )
    .await
    .map_err(|e| e.to_string())?;
    let spec = CommandSpec {
        program,
        cwd: &cwd,
        prompt_file: &prompt_path,
        model: "claude-haiku-4-5-20251001",
        resume: None,
        mcp_config: None,
        effort: None,
    };
    let mut proc = spawn(&spec).await?;
    let cancel = CancellationToken::new();

    let registry = CallRegistry::new();
    match handshake(&mut proc, &cancel, &registry, false).await {
        Err(InitFailure::Exited(message)) => {
            return finish(proc, Err(TurnError::Exited(message))).await;
        }
        Err(InitFailure::Protocol(message)) => {
            return finish(proc, Err(TurnError::Other(message))).await;
        }
        Err(InitFailure::Cancelled) | Ok(()) => {}
    }

    let ping = vec![WireBlock::Text {
        text: "ping".to_string(),
    }];
    if let Err(e) = write_input_line(&mut proc.stdin, ping).await {
        return finish(proc, Err(TurnError::Other(e))).await;
    }

    let result = loop {
        match proc.lines.next_line().await {
            Ok(Some(text)) => match serde_json::from_str::<OutLine>(&text) {
                Ok(OutLine::Result { subtype, .. }) => {
                    break if subtype == "success" {
                        Ok(())
                    } else {
                        Err(TurnError::Other(format!("claude result: {subtype}")))
                    };
                }
                Ok(_) => {}
                Err(e) => {
                    break Err(TurnError::Other(format!(
                        "could not parse claude output: {e}"
                    )));
                }
            },
            Ok(None) => {
                break Err(TurnError::Exited(
                    "claude exited before a result".to_string(),
                ));
            }
            Err(e) => break Err(TurnError::Exited(format!("reading claude stdout: {e}"))),
        }
    };
    finish(proc, result).await
}

#[cfg(test)]
mod tests {
    use tokio::process::Command;

    use super::*;

    #[tokio::test]
    async fn write_private_never_creates_a_world_or_group_readable_file() {
        let dir = std::env::temp_dir().join(format!("gc-wp-{}", std::process::id()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let path = dir.join("secret");

        write_private(&path, b"shh").await.unwrap();

        let mode = tokio::fs::metadata(&path)
            .await
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[tokio::test]
    async fn init_that_never_comes_has_a_time_limit() {
        let mut child = Command::new("sleep")
            .arg("5")
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("the dev shell must have `sleep` on PATH");
        let stdout = child.stdout.take().unwrap();
        let mut lines = BufReader::new(stdout).lines();
        let cancel = CancellationToken::new();
        let registry = CallRegistry::new();

        let result = wait_for_init_bounded(&mut lines, &cancel, &registry, true).await;
        assert!(matches!(result, Err(InitFailure::Protocol(_))));

        let _ = child.start_kill();
        let _ = child.wait().await;
    }

    fn text_message(role: Role, text: &str) -> Message {
        Message {
            role,
            parts: vec![Part::Text {
                text: text.to_string(),
            }],
        }
    }

    #[test]
    fn resumed_turn_restores_current_system_context_with_only_last_history_message() {
        let history = vec![
            text_message(Role::User, "older user"),
            text_message(Role::Assistant, "older assistant"),
            text_message(Role::User, "latest user"),
        ];

        let blocks = input_blocks("current system", &history, true);

        let Some(WireBlock::Text { text: system }) = blocks.first() else {
            panic!("expected system prompt as first block");
        };
        assert!(system.contains("current system"));

        let payload_texts: Vec<&str> = blocks
            .iter()
            .skip(1)
            .filter_map(|block| match block {
                WireBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(payload_texts, vec!["latest user"]);
    }

    #[test]
    fn compact_payload_always_ends_with_compact_prompt_even_for_ordinary_history() {
        let history = vec![
            text_message(Role::User, "first user"),
            text_message(Role::Assistant, "assistant reply"),
            text_message(Role::User, "ordinary follow-up"),
        ];

        let blocks = compact_input_blocks("current system", &history, false);

        let Some(WireBlock::Text { text }) = blocks.last() else {
            panic!("expected a text block at end of compact payload");
        };
        assert_eq!(text, COMPACT_PROMPT);

        let payload_texts: Vec<&str> = blocks
            .iter()
            .filter_map(|block| match block {
                WireBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(payload_texts.contains(&"ordinary follow-up"));
    }
}
