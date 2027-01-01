// Test fixture for crates/gakode-claude/tests/*: stands in for the real `claude`
// program. Behaviour is selected by the `--model` value the engine passes,
// since workspace lints forbid the unsafe env::set_var a FAKE_CLAUDE_MODE
// variable would need. A `<system-prompt-file>.marker` sibling file records
// what stdin content, if any, this process received.
use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.get(1).map(String::as_str) == Some("--grandchild") {
        let _ready = UnixStream::connect(&args[2]).unwrap();
        thread::sleep(Duration::from_secs(100));
        return;
    }
    if args.get(1).map(String::as_str) == Some("auth") {
        return;
    }
    if args.iter().any(|a| a == "--version") {
        println!("1.2.3 (fake-claude)");
        return;
    }
    if args.iter().any(|a| a == "--help") {
        println!(
            "Usage: claude [options]\n-p --input-format --output-format --verbose \
             --include-partial-messages --system-prompt-file --model --resume --mcp-config \
             --strict-mcp-config --tools --setting-sources --allowedTools --effort"
        );
        return;
    }

    let mode = arg_value(&args, "--model").unwrap_or_default();
    let resume = arg_value(&args, "--resume");
    let mcp_config = arg_value(&args, "--mcp-config").map(PathBuf::from);
    let prompt_file = arg_value(&args, "--system-prompt-file");
    let marker = prompt_file
        .as_deref()
        .map(|p| PathBuf::from(format!("{p}.marker")));
    let session_id = "fake-session-1";

    match mode.as_str() {
        "gakode-test-extra-tool" => {
            emit_init(json!({
                "type": "system", "subtype": "init", "session_id": session_id,
                "tools": ["mcp__gakode__read_file", "Bash"],
                "mcp_servers": [{"name": "gakode", "status": "connected"}],
            }));
            let mut line = String::new();
            let got_input = io::stdin()
                .lock()
                .read_line(&mut line)
                .map(|n| n > 0)
                .unwrap_or(false);
            if got_input {
                write_marker(&marker, &format!("unexpected-input:{line}"));
            }
        }
        "gakode-test-sentinel-invalid-init" => {
            read_handshake();
            let mut probe = UnixStream::connect(fixture_socket(&marker)).unwrap();
            let mut request = [0];
            probe.read_exact(&mut request).unwrap();
            assert_eq!(&request, b"?");
            // The pipe stays open. Capture even partial lines before the
            // invalid init can cause the engine to terminate this process.
            let stdin = io::stdin();
            let available = rustix::io::ioctl_fionread(&stdin).unwrap();
            let mut bytes = vec![0; available as usize];
            stdin.lock().read_exact(&mut bytes).unwrap();
            write_marker_json(
                &marker,
                startup_snapshot_json(
                    &args,
                    prompt_file.as_deref(),
                    &String::from_utf8_lossy(&bytes),
                ),
            );
            emit(&json!({
                "type": "system", "subtype": "init", "session_id": session_id,
                "tools": ["mcp__gakode__read_file", "Bash"],
                "mcp_servers": [{"name": "gakode", "status": "connected"}],
            }));
        }
        "gakode-test-sentinel-valid" => {
            emit_init(json!({
                "type": "system", "subtype": "init", "session_id": session_id,
                "tools": ["mcp__gakode__read_file"],
                "mcp_servers": [{"name": "gakode", "status": "connected"}],
            }));
            let stdin_line = read_one_stdin_line(&None);
            write_marker_json(
                &marker,
                startup_snapshot_json(&args, prompt_file.as_deref(), &stdin_line),
            );
            emit(
                &json!({"type": "result", "subtype": "success", "session_id": session_id,
                "total_cost_usd": 0.0, "usage": {}}),
            );
        }
        "gakode-test-premature-call" => {
            if let Some(path) = &mcp_config {
                call_tool_raw(path, "read_file", json!({"path": "/x"}));
            }
            thread::sleep(Duration::from_millis(500));
        }
        "gakode-test-tool-call" => {
            emit_init(json!({
                "type": "system", "subtype": "init", "session_id": session_id,
                "tools": ["mcp__gakode__shell_command"],
                "mcp_servers": [{"name": "gakode", "status": "connected"}],
            }));
            read_one_stdin_line(&marker);
            if let Some(path) = &mcp_config {
                call_tool_raw(path, "shell_command", json!({"command": "sleep 5"}));
            }
            emit(
                &json!({"type": "result", "subtype": "success", "session_id": session_id,
                "total_cost_usd": 0.0, "usage": {}}),
            );
        }
        "gakode-test-crash-with-stderr" => {
            eprintln!("fake-claude: simulated crash, no API key configured");
        }
        "gakode-test-exit-during-call" => {
            emit_init(json!({
                "type": "system", "subtype": "init", "session_id": session_id,
                "tools": ["mcp__gakode__shell_command"],
                "mcp_servers": [{"name": "gakode", "status": "connected"}],
            }));
            read_one_stdin_line(&marker);
            if let Some(path) = mcp_config.clone() {
                thread::spawn(move || {
                    call_tool_raw(&path, "shell_command", json!({"command": "sleep 5"}));
                });
            }
            let mut probe = UnixStream::connect(fixture_socket(&marker)).unwrap();
            let mut byte = [0u8; 1];
            let _ = probe.read_exact(&mut byte);
        }
        "gakode-test-orphan-child" => {
            emit_init(json!({
                "type": "system", "subtype": "init", "session_id": session_id,
                "tools": ["mcp__gakode__read_file"],
                "mcp_servers": [{"name": "gakode", "status": "connected"}],
            }));
            read_one_stdin_line(&marker);
            std::process::Command::new(env::current_exe().unwrap())
                .arg("--grandchild")
                .arg(fixture_socket(&marker))
                .status()
                .unwrap();
        }
        "gakode-test-stale-resume" => {
            if resume.is_some() {
                // Simulate claude no longer knowing this session: exit at once,
                // before even reporting init.
                return;
            }
            emit_init(json!({
                "type": "system", "subtype": "init", "session_id": session_id,
                "tools": ["mcp__gakode__read_file"],
                "mcp_servers": [{"name": "gakode", "status": "connected"}],
            }));
            let received = read_one_stdin_line(&marker);
            write_marker(&marker, &format!("resume={resume:?} received={received}"));
            emit(
                &json!({"type": "result", "subtype": "success", "session_id": session_id,
                "total_cost_usd": 0.0, "usage": {}}),
            );
        }
        "gakode-test-compact" => {
            emit_init(json!({
                "type": "system", "subtype": "init", "session_id": session_id,
                "tools": [], "mcp_servers": [],
            }));
            let received = read_one_stdin_line(&marker);
            write_marker(&marker, &format!("resume={resume:?} received={received}"));
            emit(&json!({
                "type": "assistant",
                "message": {"role": "assistant", "content": [{"type": "text", "text": "the summary"}]},
            }));
            emit(
                &json!({"type": "result", "subtype": "success", "session_id": session_id,
                "total_cost_usd": 0.0, "usage": {}}),
            );
        }
        _ => {
            let init = json!({
                "type": "system", "subtype": "init", "session_id": session_id,
                "tools": ["mcp__gakode__read_file"],
                "mcp_servers": [{"name": "gakode", "status": "connected"}],
            });
            emit_init(init.clone());
            let received = read_one_stdin_line(&marker);
            let prompt = prompt_file
                .as_deref()
                .and_then(|p| fs::read_to_string(p).ok())
                .unwrap_or_default();
            write_marker(
                &marker,
                &format!("resume={resume:?} received={received} prompt={prompt}"),
            );
            emit(&init);
            emit(&json!({"type": "stream_event", "event": {"type": "message_start"}}));
            emit(&json!({
                "type": "assistant",
                "message": {"role": "assistant", "content": [{"type": "text", "text": "ok"}]},
            }));
            emit(
                &json!({"type": "result", "subtype": "success", "session_id": session_id,
                "total_cost_usd": 0.0001, "usage": {"input_tokens": 1, "output_tokens": 1,
                "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0}}),
            );
        }
    }
}

fn arg_value(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn emit(v: &Value) {
    let mut out = io::stdout();
    let _ = writeln!(out, "{v}");
    let _ = out.flush();
}

/// Like the real program, which reports init only once a user message arrives.
fn emit_init(init: Value) {
    read_handshake();
    emit(&init);
    emit(
        &json!({"type": "result", "subtype": "success", "session_id": init["session_id"],
        "total_cost_usd": 0, "usage": {}}),
    );
}

/// Reads byte by byte, so nothing after the handshake is buffered out of sight
/// of the premature-stdin probe.
fn read_handshake() {
    let stdin = io::stdin();
    let mut line = Vec::new();
    let mut byte = [0u8];
    while rustix::io::read(&stdin, &mut byte).unwrap() == 1 && byte != *b"\n" {
        line.push(byte[0]);
    }
    let line: Value = serde_json::from_slice(&line).unwrap();
    assert_eq!(line["shouldQuery"], false, "unexpected handshake: {line}");
}

fn read_one_stdin_line(marker: &Option<PathBuf>) -> String {
    let mut line = String::new();
    let n = io::stdin().lock().read_line(&mut line).unwrap_or(0);
    if n > 0 {
        write_marker(marker, &format!("stdin:{line}"));
    }
    line
}

fn write_marker(marker: &Option<PathBuf>, content: &str) {
    if let Some(path) = marker {
        let _ = fs::write(path, content);
    }
}

fn fixture_socket(marker: &Option<PathBuf>) -> PathBuf {
    let chat = marker.as_ref().unwrap().parent().unwrap();
    chat.parent().unwrap().join("fixture.sock")
}

fn write_marker_json(marker: &Option<PathBuf>, value: Value) {
    fs::write(marker.as_ref().unwrap(), value.to_string()).unwrap();
}

fn startup_snapshot_json(args: &[String], prompt_file: Option<&str>, stdin: &str) -> Value {
    let prompt = fs::read_to_string(prompt_file.unwrap()).unwrap();
    json!({
        "args": args,
        "prompt": prompt,
        "stdin": stdin,
    })
}

fn call_tool_raw(mcp_config_path: &Path, name: &str, arguments: Value) {
    let Ok(text) = fs::read_to_string(mcp_config_path) else {
        return;
    };
    let Ok(config): Result<Value, _> = serde_json::from_str(&text) else {
        return;
    };
    let Some(socket) = config["mcpServers"]["gakode"]["args"]
        .get(1)
        .and_then(Value::as_str)
    else {
        return;
    };
    let mut attempts = 0;
    let mut stream = loop {
        match UnixStream::connect(socket) {
            Ok(stream) => break stream,
            Err(_) if attempts < 40 => {
                attempts += 1;
                thread::sleep(Duration::from_millis(25));
            }
            Err(_) => return,
        }
    };
    let init = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-11-25", "capabilities": {},
        "clientInfo": {"name": "fake-claude", "version": "0"}}});
    let _ = writeln!(stream, "{init}");
    let Ok(clone) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(clone);
    let mut reply = String::new();
    let _ = reader.read_line(&mut reply);
    let initialized = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
    let _ = writeln!(stream, "{initialized}");
    let call = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": {"name": name, "arguments": arguments}});
    let _ = writeln!(stream, "{call}");
    let mut result = String::new();
    let _ = reader.read_line(&mut result);
}
