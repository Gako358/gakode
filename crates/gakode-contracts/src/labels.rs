//! One-line ECA-style labels for every tool call.

use std::path::Path;

use serde_json::Value;

use crate::ToolCall;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    Preparing,
    Calling,
    Called,
    Rejected,
}

/// The bare tool name when the server part is empty, `gakode` or `mcp__gakode`.
pub fn own_tool(name: &str) -> Option<&str> {
    match name.rsplit_once("__") {
        None => Some(name),
        Some(("", tool)) | Some(("gakode", tool)) | Some(("mcp__gakode", tool)) => Some(tool),
        Some(_) => None,
    }
}

pub fn tool_label(call: &ToolCall, phase: Phase) -> String {
    let label = own_tool(&call.name)
        .and_then(|tool| own_label(tool, &call.args))
        .unwrap_or_else(|| generic_label(&call.name, phase));
    clip(&label)
}

fn own_label(tool: &str, args: &Value) -> Option<String> {
    Some(match tool {
        "read_file" => read_file_label(args),
        "write_file" => file_label(args, "Writing file"),
        "edit_file" => file_label(args, "Editing file"),
        "preview_file_change" => file_label(args, "Previewing file change"),
        "move_file" => move_file_label(args),
        "grep" => grep_label(args),
        "directory_tree" => path_label(args, "Listing", "Listing files"),
        "view_image" => view_image_label(args),
        "shell_command" | "git" => command_label(args),
        "bg_job" => bg_job_label(args),
        "skill" => skill_label(args),
        "spawn_agent" => spawn_agent_label(args),
        "ask_user" => ask_user_label(args),
        "task" => task_label(args),
        "compact_chat" => "Compacting chat".to_string(),
        _ => return None,
    })
}

fn str_arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

fn file_name(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|f| f.to_str())
        .unwrap_or(path)
}

fn read_file_label(args: &Value) -> String {
    let Some(path) = str_arg(args, "path") else {
        return "Reading file".into();
    };
    format!("Reading {}{}", file_name(path), read_range(args))
}

fn read_range(args: &Value) -> String {
    let offset = args.get("line_offset").and_then(Value::as_u64).unwrap_or(0);
    match args.get("limit").and_then(Value::as_u64) {
        Some(limit) => format!(" ({}-{})", offset, offset.saturating_add(limit)),
        None if offset != 0 => format!(" ({offset}-)"),
        None => String::new(),
    }
}

fn file_label(args: &Value, prefix: &str) -> String {
    match str_arg(args, "path") {
        Some(path) => format!("{prefix} {}", file_name(path)),
        None => prefix.to_string(),
    }
}

fn view_image_label(args: &Value) -> String {
    match str_arg(args, "path") {
        Some(path) => format!("Viewing {}", file_name(path)),
        None => "Viewing image".to_string(),
    }
}

fn move_file_label(args: &Value) -> String {
    match (str_arg(args, "source"), str_arg(args, "destination")) {
        (Some(source), Some(destination)) => format!("Moving {source} to {destination}"),
        _ => "Moving file".to_string(),
    }
}

fn grep_label(args: &Value) -> String {
    match (str_arg(args, "pattern"), str_arg(args, "path")) {
        (Some(pattern), Some(path)) => format!("Searching for {pattern} in {path}"),
        _ => "Searching".to_string(),
    }
}

fn path_label(args: &Value, prefix: &str, missing: &str) -> String {
    match str_arg(args, "path") {
        Some(path) => format!("{prefix} {path}"),
        None => missing.to_string(),
    }
}

fn command_label(args: &Value) -> String {
    match str_arg(args, "command") {
        Some(command) => format!("$ {command}"),
        None => "Running command".to_string(),
    }
}

fn bg_job_label(args: &Value) -> String {
    match str_arg(args, "action") {
        Some("list") => "Listing background jobs".to_string(),
        Some("read_output") => match str_arg(args, "job_id") {
            Some(id) => format!("Reading output of {id}"),
            None => "Background job".to_string(),
        },
        Some("kill") => match str_arg(args, "job_id") {
            Some(id) => format!("Stopping {id}"),
            None => "Background job".to_string(),
        },
        _ => "Background job".to_string(),
    }
}

fn skill_label(args: &Value) -> String {
    match str_arg(args, "name") {
        Some(name) => format!("Loading skill {name}"),
        None => "Loading skill".to_string(),
    }
}

fn spawn_agent_label(args: &Value) -> String {
    let Some(agent) = str_arg(args, "agent") else {
        return "Spawning agent".to_string();
    };
    match str_arg(args, "activity").or_else(|| str_arg(args, "task")) {
        Some(detail) => format!("{agent}: {}", truncate_chars(detail, 40)),
        None => agent.to_string(),
    }
}

fn truncate_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

fn ask_user_label(args: &Value) -> String {
    match str_arg(args, "question") {
        Some(question) => format!("Q: {question}"),
        None => "Asking a question".to_string(),
    }
}

fn task_label(args: &Value) -> String {
    let Some(op) = str_arg(args, "op") else {
        return "Updating tasks".to_string();
    };
    match op {
        "read" => "Reading tasks".to_string(),
        "plan" => match args.get("tasks").and_then(Value::as_array) {
            Some(tasks) => format!("Planning {} tasks", tasks.len()),
            None => "Updating tasks".to_string(),
        },
        "add" => match args
            .get("task")
            .and_then(|t| t.get("subject"))
            .and_then(Value::as_str)
        {
            Some(subject) => format!("Adding task {subject}"),
            None => "Updating tasks".to_string(),
        },
        "update" => match args.get("id").and_then(Value::as_u64) {
            Some(id) => format!("Updating task {id}"),
            None => "Updating tasks".to_string(),
        },
        "start" => match args.get("id").and_then(Value::as_u64) {
            Some(id) => format!("Starting task {id}"),
            None => "Updating tasks".to_string(),
        },
        "complete" => match task_ids(args) {
            Some(ids) => format!("Completing task {ids}"),
            None => "Updating tasks".to_string(),
        },
        "delete" => match task_ids(args) {
            Some(ids) => format!("Deleting task {ids}"),
            None => "Updating tasks".to_string(),
        },
        "clear" => "Clearing tasks".to_string(),
        _ => "Updating tasks".to_string(),
    }
}

fn task_ids(args: &Value) -> Option<String> {
    if let Some(arr) = args.get("ids").and_then(Value::as_array) {
        let ids: Vec<String> = arr
            .iter()
            .filter_map(Value::as_u64)
            .map(|id| id.to_string())
            .collect();
        if ids.is_empty() {
            None
        } else {
            Some(ids.join(", "))
        }
    } else {
        args.get("id")
            .and_then(Value::as_u64)
            .map(|id| id.to_string())
    }
}

fn generic_label(name: &str, phase: Phase) -> String {
    let prefix = match phase {
        Phase::Preparing => "Preparing tool:",
        Phase::Calling => "Calling tool:",
        Phase::Called => "Called tool:",
        Phase::Rejected => "Rejected tool:",
    };
    format!("{prefix} {name}")
}

/// Always one line, at most 200 characters, ending in `…` when cut; the
/// caller (the transcript) is responsible for further sanitizing.
fn clip(label: &str) -> String {
    let mut line = match label.split_once('\n') {
        Some((first, _)) => format!("{first} …"),
        None => label.to_string(),
    };
    const MAX: usize = 200;
    if line.chars().count() > MAX {
        let truncated: String = line.chars().take(MAX - 1).collect();
        line = format!("{truncated}…");
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use gakode_core::CallId;
    use serde_json::json;

    fn call(name: &str, args: Value) -> ToolCall {
        ToolCall {
            id: CallId::new(),
            provider_id: "p".into(),
            name: name.into(),
            args,
        }
    }

    const OWN_TOOLS: &[&str] = &[
        "read_file",
        "write_file",
        "edit_file",
        "preview_file_change",
        "move_file",
        "grep",
        "directory_tree",
        "view_image",
        "shell_command",
        "git",
        "bg_job",
        "skill",
        "spawn_agent",
        "ask_user",
        "task",
        "compact_chat",
    ];

    fn full_args(tool: &str) -> Value {
        match tool {
            "read_file" | "write_file" | "edit_file" | "preview_file_change" | "view_image" => {
                json!({"path": "src/lib.rs"})
            }
            "move_file" => json!({"source": "a.rs", "destination": "b.rs"}),
            "grep" => json!({"pattern": "foo", "path": "src"}),
            "directory_tree" => json!({"path": "src"}),
            "shell_command" | "git" => json!({"command": "git status"}),
            "bg_job" => json!({"action": "list"}),
            "skill" => json!({"name": "backend"}),
            "spawn_agent" => json!({"agent": "reviewer", "task": "check the diff"}),
            "ask_user" => json!({"question": "Proceed?"}),
            "task" => json!({"op": "read"}),
            "compact_chat" => json!({"summary": "s"}),
            other => panic!("unexpected tool: {other}"),
        }
    }

    #[test]
    fn every_own_tool_has_a_label() {
        for tool in OWN_TOOLS {
            let c = call(&format!("gakode__{tool}"), full_args(tool));
            let label = tool_label(&c, Phase::Calling);
            assert!(
                !label.starts_with("Calling tool:"),
                "{tool} fell back to the generic label: {label}"
            );
        }
    }

    #[test]
    fn labels_show_file_names_and_read_ranges() {
        let c = call(
            "gakode__read_file",
            json!({"path": "home/module/home-module.nix", "line_offset": 265, "limit": 60}),
        );
        assert_eq!(
            tool_label(&c, Phase::Calling),
            "Reading home-module.nix (265-325)"
        );

        let c = call(
            "gakode__read_file",
            json!({"path": "home-module.nix", "line_offset": 265}),
        );
        assert_eq!(
            tool_label(&c, Phase::Calling),
            "Reading home-module.nix (265-)"
        );

        let c = call("gakode__read_file", json!({"path": "home-module.nix"}));
        assert_eq!(tool_label(&c, Phase::Calling), "Reading home-module.nix");
    }

    #[test]
    fn labels_stay_on_one_line_and_are_clipped() {
        let c = call(
            "gakode__ask_user",
            json!({"question": "first line\nsecond line"}),
        );
        assert_eq!(tool_label(&c, Phase::Calling), "Q: first line …");

        let long = "x".repeat(250);
        let c = call("gakode__shell_command", json!({"command": long}));
        let label = tool_label(&c, Phase::Calling);
        assert_eq!(label.chars().count(), 200);
        assert!(label.ends_with('…'));
    }

    #[test]
    fn labels_use_a_generic_phrase_without_arguments() {
        let cases: &[(&str, Value, &str)] = &[
            ("read_file", json!({}), "Reading file"),
            ("write_file", json!({}), "Writing file"),
            ("edit_file", json!({}), "Editing file"),
            ("preview_file_change", json!({}), "Previewing file change"),
            ("move_file", json!({}), "Moving file"),
            ("grep", json!({}), "Searching"),
            ("directory_tree", json!({}), "Listing files"),
            ("view_image", json!({}), "Viewing image"),
            ("shell_command", json!({}), "Running command"),
            ("git", json!({}), "Running command"),
            ("bg_job", json!({}), "Background job"),
            ("skill", json!({}), "Loading skill"),
            ("spawn_agent", json!({}), "Spawning agent"),
            ("ask_user", json!({}), "Asking a question"),
            ("task", json!({}), "Updating tasks"),
            ("compact_chat", json!({}), "Compacting chat"),
        ];
        for (tool, args, expected) in cases {
            let c = call(&format!("gakode__{tool}"), args.clone());
            assert_eq!(&tool_label(&c, Phase::Calling), expected, "tool: {tool}");
        }
    }

    #[test]
    fn other_tools_follow_the_phase() {
        let c = call("other__frobnicate", json!({}));
        assert_eq!(
            tool_label(&c, Phase::Preparing),
            "Preparing tool: other__frobnicate"
        );
        assert_eq!(
            tool_label(&c, Phase::Calling),
            "Calling tool: other__frobnicate"
        );
        assert_eq!(
            tool_label(&c, Phase::Called),
            "Called tool: other__frobnicate"
        );
        assert_eq!(
            tool_label(&c, Phase::Rejected),
            "Rejected tool: other__frobnicate"
        );
    }
}
