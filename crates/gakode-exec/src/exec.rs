use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gakode_contracts::{
    ExecOutput, ToolCall, ToolContent, ToolDisplay, ToolProgress, ToolResult, ToolSpec, ToolStatus,
    WorkerError,
};
use gakode_core::ChatId;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::jobs::Jobs;
use crate::process::{RunOutcome, run_capturing};
use crate::quote::{quote_shell, split_words};

const DEFAULT_TIMEOUT_MS: u64 = 60_000;
/// How often a running foreground call reports progress; throttled so the
/// channel is never spammed.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(300);

/// Own tool runner for `shell_command`, `git` and `bg_job` (IF-10).
pub struct Exec {
    root: PathBuf,
    shell: Vec<String>,
    output_bytes: usize,
    jobs: Jobs,
}

fn arg_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

fn arg_u64(args: &Value, key: &str, default: u64) -> u64 {
    args.get(key).and_then(Value::as_u64).unwrap_or(default)
}

fn tool_spec(name: &str, description: &str, input_schema: Value) -> ToolSpec {
    ToolSpec {
        name: format!("gakode__{name}"),
        description: description.to_string(),
        input_schema,
    }
}

/// `git`/`gh` only, and never a second command: the raw string must not
/// contain a newline, `;`, `&&` or `|`, and its first word must be exactly
/// `git` or `gh` (matching ECA's own git tool description).
fn validate_git_command(command: &str) -> Result<(), String> {
    if command.contains('\n')
        || command.contains(';')
        || command.contains("&&")
        || command.contains('|')
    {
        return Err(
            "git command must not contain a second command (no newline, ';', '&&' or '|')"
                .to_string(),
        );
    }
    match command.split_whitespace().next() {
        Some("git") | Some("gh") => Ok(()),
        _ => Err("git command must start with 'git' or 'gh'".to_string()),
    }
}

/// Ensures `path` is our own private directory (mode 0700, owned by us, not
/// a symlink), creating it if absent. A symlink planted at this path - even
/// one pointing at a real directory - is refused, never followed.
fn ensure_private_dir(path: &Path) -> bool {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return false;
            }
            if meta.uid() != rustix::process::getuid().as_raw() {
                return false;
            }
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).is_ok()
        }
        Err(_) => std::fs::DirBuilder::new().mode(0o700).create(path).is_ok(),
    }
}

/// Writes `data` to a fresh file at `path` (mode 0600). `create_new` refuses
/// a path that already exists, so a symlink planted at the exact (random)
/// name we generate is never followed.
fn save_full_output(path: &Path, data: &[u8]) -> bool {
    use std::io::Write;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .and_then(|mut f| f.write_all(data))
        .is_ok()
}

/// Cuts output over `max_bytes` out of the middle and saves the full bytes
/// to `/tmp/gakode/<id>.txt` (0700 dir, 0600 file), naming that path in the
/// cut marker.
fn truncate(data: Vec<u8>, max_bytes: usize, label: &str) -> (String, bool) {
    if data.len() <= max_bytes {
        return (String::from_utf8_lossy(&data).into_owned(), false);
    }
    let half = max_bytes / 2;
    let dir = Path::new("/tmp/gakode");
    let path = dir.join(format!("{}.txt", gakode_core::CallId::new().as_str()));
    let saved = ensure_private_dir(dir) && save_full_output(&path, &data);
    let head = String::from_utf8_lossy(&data[..half]).into_owned();
    let tail = String::from_utf8_lossy(&data[data.len() - half..]).into_owned();
    let omitted = data.len() - 2 * half;
    let marker = if saved {
        format!(
            "\n...{omitted} bytes of {label} omitted, full output at {}...\n",
            path.display()
        )
    } else {
        format!("\n...{omitted} bytes of {label} omitted...\n")
    };
    (format!("{head}{marker}{tail}"), true)
}

impl Exec {
    pub fn new(root: PathBuf, shell: Vec<String>, output_bytes: usize) -> Self {
        Self {
            jobs: Jobs::new(root.clone(), output_bytes),
            root,
            shell,
            output_bytes,
        }
    }

    pub fn specs(&self) -> Vec<ToolSpec> {
        vec![
            tool_spec(
                "shell_command",
                "Executes a shell command in the project root.",
                json!({
                    "type": "object",
                    "properties": {
                        "command": {"type": "string"},
                        "working_directory": {"type": "string"},
                        "timeout": {"type": "integer"},
                        "background": {"type": "string"}
                    },
                    "required": ["command"]
                }),
            ),
            tool_spec(
                "git",
                "Runs a git or gh command in the project root. Must start with 'git' or 'gh' and contain no second command.",
                json!({
                    "type": "object",
                    "properties": {
                        "command": {"type": "string"},
                        "operation": {"type": "string"},
                        "summary": {"type": "string"}
                    },
                    "required": ["command"]
                }),
            ),
            tool_spec(
                "bg_job",
                "Lists, reads the output of, or kills a background job.",
                json!({
                    "type": "object",
                    "properties": {
                        "action": {"type": "string", "enum": ["list", "read_output", "kill"]},
                        "job_id": {"type": "string"}
                    },
                    "required": ["action"]
                }),
            ),
        ]
    }

    pub fn handles(&self, name: &str) -> bool {
        matches!(
            name,
            "gakode__shell_command" | "gakode__git" | "gakode__bg_job"
        )
    }

    pub async fn call(
        &self,
        chat: &ChatId,
        call: &ToolCall,
        progress: mpsc::Sender<ToolProgress>,
        cancel: CancellationToken,
    ) -> ToolResult {
        match call.name.as_str() {
            "gakode__shell_command" => self.shell_command(chat, call, progress, cancel).await,
            "gakode__git" => self.git(call, progress, cancel).await,
            "gakode__bg_job" => self.bg_job(chat, call).await,
            other => ToolResult::error(format!("gakode-exec does not handle {other}")),
        }
    }

    pub async fn run(
        &self,
        argv: &[String],
        stdin: Option<String>,
        timeout: Duration,
        max_bytes: usize,
        cancel: CancellationToken,
    ) -> Result<ExecOutput, WorkerError> {
        let stdin_bytes = stdin.map(String::into_bytes);
        match run_capturing(
            argv,
            Some(&self.root),
            stdin_bytes.as_deref(),
            timeout,
            &cancel,
            None,
        )
        .await
        {
            RunOutcome::Exited {
                code,
                stdout,
                stderr,
            } => {
                let (stdout, out_cut) = truncate(stdout, max_bytes, "stdout");
                let (stderr, err_cut) = truncate(stderr, max_bytes, "stderr");
                Ok(ExecOutput {
                    exit_code: code,
                    stdout,
                    stderr,
                    truncated: out_cut || err_cut,
                })
            }
            // `ExecOutput` has no slot for partial output and `WorkerError`
            // is a fixed, data-less enum (IF-10): this public entry point
            // cannot carry what was captured before giving up. `run_tool`
            // calls `run_capturing` directly instead, precisely so the
            // shell_command/git tool results can still show it.
            RunOutcome::TimedOut { .. } => Err(WorkerError::Timeout),
            RunOutcome::Cancelled { .. } => Err(WorkerError::Cancelled),
            RunOutcome::SpawnFailed(err) => Err(WorkerError::Crashed {
                message: err.to_string(),
            }),
        }
    }

    pub async fn end_chat(&self, chat: &ChatId) {
        self.jobs.end_chat(chat).await;
    }

    fn script(&self, command: &str, working_directory: Option<&Path>) -> Vec<String> {
        let script = match working_directory {
            Some(dir) => format!("cd {} && {command}", quote_shell(&dir.to_string_lossy())),
            None => command.to_string(),
        };
        let mut argv = self.shell.clone();
        argv.push(script);
        argv
    }

    /// Resolves `dir` relative to the project root, giving a clear error if
    /// it does not exist rather than letting the shell's own `cd` fail.
    fn resolve_working_directory(&self, dir: &str) -> Result<PathBuf, String> {
        let resolved = self.root.join(dir);
        if !resolved.is_dir() {
            return Err(format!("working_directory '{dir}' does not exist"));
        }
        Ok(resolved)
    }

    /// Joins (possibly truncated) stdout and stderr into one text, with an
    /// optional trailing message (e.g. `"timed out"`) explaining why there
    /// is no exit code. The model needs to see how far a command came even
    /// when it was cut short, so this is used for the happy path and for a
    /// timed-out/cancelled call alike.
    fn build_output_text(&self, stdout: Vec<u8>, stderr: Vec<u8>, suffix: Option<&str>) -> String {
        let (stdout, _) = truncate(stdout, self.output_bytes, "stdout");
        let (stderr, _) = truncate(stderr, self.output_bytes, "stderr");
        let mut text = stdout;
        if !stderr.is_empty() {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&stderr);
        }
        match suffix {
            Some(suffix) => {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(suffix);
            }
            None if text.is_empty() => text = "(no output)".to_string(),
            None => {}
        }
        text
    }

    async fn run_tool(
        &self,
        argv: Vec<String>,
        timeout_ms: u64,
        cancel: CancellationToken,
        progress: mpsc::Sender<ToolProgress>,
    ) -> ToolResult {
        let start = Instant::now();
        let run_future = run_capturing(
            &argv,
            Some(&self.root),
            None,
            Duration::from_millis(timeout_ms),
            &cancel,
            None,
        );
        tokio::pin!(run_future);
        let mut ticker = tokio::time::interval(PROGRESS_INTERVAL);
        ticker.tick().await;
        let outcome = loop {
            tokio::select! {
                result = &mut run_future => break result,
                _ = ticker.tick() => {
                    let text = format!("running ({}s)", start.elapsed().as_secs());
                    let _ = progress.send(ToolProgress { text }).await;
                }
            }
        };
        let duration_ms = start.elapsed().as_millis() as u64;

        match outcome {
            RunOutcome::Exited {
                code,
                stdout,
                stderr,
            } => {
                let mut text = self.build_output_text(stdout, stderr, None);
                if code != Some(0) {
                    let shown = code.map_or_else(|| "unknown".to_string(), |c| c.to_string());
                    text.push_str(&format!("\n[exit code: {shown}]"));
                }
                ToolResult {
                    status: ToolStatus::Ok,
                    content: vec![ToolContent::Text { text }],
                    display: Some(ToolDisplay::Exec {
                        exit_code: code,
                        duration_ms,
                    }),
                }
            }
            RunOutcome::TimedOut { stdout, stderr } => {
                ToolResult::error(self.build_output_text(stdout, stderr, Some("timed out")))
            }
            RunOutcome::Cancelled { stdout, stderr } => ToolResult {
                status: ToolStatus::Cancelled,
                content: vec![ToolContent::Text {
                    text: self.build_output_text(stdout, stderr, Some("cancelled")),
                }],
                display: None,
            },
            RunOutcome::SpawnFailed(err) => ToolResult::error(err.to_string()),
        }
    }

    async fn shell_command(
        &self,
        chat: &ChatId,
        call: &ToolCall,
        progress: mpsc::Sender<ToolProgress>,
        cancel: CancellationToken,
    ) -> ToolResult {
        let Some(command) = arg_str(&call.args, "command") else {
            return ToolResult::error("command is required");
        };
        let timeout_ms = arg_u64(&call.args, "timeout", DEFAULT_TIMEOUT_MS);

        let resolved_wd = match arg_str(&call.args, "working_directory") {
            Some(dir) if !dir.is_empty() => match self.resolve_working_directory(dir) {
                Ok(path) => Some(path),
                Err(message) => return ToolResult::error(message),
            },
            _ => None,
        };
        let argv = self.script(command, resolved_wd.as_deref());

        if let Some(description) = arg_str(&call.args, "background") {
            let id = self
                .jobs
                .start(chat.clone(), argv, description.to_string())
                .await;
            let _ = progress
                .send(ToolProgress {
                    text: format!("started {id}"),
                })
                .await;
            return ToolResult::text(format!("Started background job {id}: {description}"));
        }

        self.run_tool(argv, timeout_ms, cancel, progress).await
    }

    async fn git(
        &self,
        call: &ToolCall,
        progress: mpsc::Sender<ToolProgress>,
        cancel: CancellationToken,
    ) -> ToolResult {
        let Some(command) = arg_str(&call.args, "command") else {
            return ToolResult::error("command is required");
        };
        if let Err(message) = validate_git_command(command) {
            return ToolResult::error(message);
        }
        let argv = match split_words(command) {
            Ok(argv) if !argv.is_empty() => argv,
            Ok(_) => return ToolResult::error("command is required"),
            Err(message) => return ToolResult::error(message),
        };
        self.run_tool(argv, DEFAULT_TIMEOUT_MS, cancel, progress)
            .await
    }

    async fn bg_job(&self, chat: &ChatId, call: &ToolCall) -> ToolResult {
        match arg_str(&call.args, "action").unwrap_or_default() {
            "list" => ToolResult::text(self.jobs.list(chat).await),
            "read_output" => {
                let Some(id) = arg_str(&call.args, "job_id") else {
                    return ToolResult::error("job_id is required");
                };
                match self.jobs.read_output(chat, id).await {
                    Some(text) => ToolResult::text(text),
                    None => ToolResult::error(format!("unknown job {id}")),
                }
            }
            "kill" => {
                let Some(id) = arg_str(&call.args, "job_id") else {
                    return ToolResult::error("job_id is required");
                };
                if self.jobs.kill(chat, id).await {
                    ToolResult::text(format!("killed {id}"))
                } else {
                    ToolResult::error(format!("unknown job {id}"))
                }
            }
            other => ToolResult::error(format!("unknown bg_job action {other}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_git_command_accepts_only_git_or_gh_with_no_second_command() {
        assert!(validate_git_command("git status").is_ok());
        assert!(validate_git_command("gh pr view 1").is_ok());
        assert!(validate_git_command("status").is_err());
        assert!(validate_git_command("gitx status").is_err());
        assert!(validate_git_command("git status; rm -rf /").is_err());
        assert!(validate_git_command("git status && rm -rf /").is_err());
        assert!(validate_git_command("git log | less").is_err());
        assert!(validate_git_command("git log\nrm -rf /").is_err());
    }

    #[test]
    fn ensure_private_dir_creates_0700_and_rejects_a_planted_symlink() {
        let base = std::env::temp_dir().join(format!("gakode-exec-dirtest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        assert!(ensure_private_dir(&base));
        let mode = std::fs::metadata(&base).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);

        let victim =
            base.with_file_name(format!("gakode-exec-dirtest-victim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&victim);
        std::fs::create_dir_all(&victim).unwrap();
        let planted = base.with_file_name(format!(
            "gakode-exec-dirtest-planted-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&planted);
        std::os::unix::fs::symlink(&victim, &planted).unwrap();
        assert!(
            !ensure_private_dir(&planted),
            "a symlink must never be treated as the private directory"
        );

        let _ = std::fs::remove_dir_all(&base);
        let _ = std::fs::remove_dir_all(&victim);
        let _ = std::fs::remove_file(&planted);
    }

    #[test]
    fn save_full_output_refuses_to_follow_a_planted_symlink() {
        let dir = std::env::temp_dir().join(format!("gakode-exec-filetest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, b"original").unwrap();
        let planted = dir.join("planted.txt");
        let _ = std::fs::remove_file(&planted);
        std::os::unix::fs::symlink(&victim, &planted).unwrap();

        assert!(!save_full_output(&planted, b"attacker data"));
        assert_eq!(std::fs::read(&victim).unwrap(), b"original");

        let fresh = dir.join("fresh.txt");
        assert!(save_full_output(&fresh, b"hello"));
        let mode = std::fs::metadata(&fresh).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
