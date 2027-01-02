use gakode_contracts::{
    AgentDef, AgentMode, Chats, Priority, ServiceError, Settings, SpawnAgent, TaskBoard, TaskItem,
    TaskStatus, ToolCall, ToolContent, ToolCtx, ToolDisplay, ToolResult, ToolSpec, ToolStatus,
};
use gakode_core::ChatId;
use gakode_core::config::ModelRef;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub(crate) fn specs(settings: &Settings, agent: &AgentDef) -> Vec<ToolSpec> {
    vec![
        skill_spec(),
        spawn_agent_spec(settings, agent),
        ask_user_spec(),
        task_spec(),
        compact_chat_spec(),
    ]
}

pub(crate) fn denied(reason: Option<String>) -> ToolResult {
    ToolResult {
        status: ToolStatus::Denied,
        content: vec![ToolContent::Text {
            text: reason.unwrap_or_else(|| "denied".into()),
        }],
        display: None,
    }
}

pub(crate) fn cancelled() -> ToolResult {
    ToolResult {
        status: ToolStatus::Cancelled,
        content: Vec::new(),
        display: None,
    }
}

fn skill_spec() -> ToolSpec {
    ToolSpec {
        name: "gakode__skill".into(),
        description: "Load a named skill into context.".into(),
        input_schema: json!({
            "type": "object",
            "properties": { "name": { "type": "string" } },
            "required": ["name"]
        }),
    }
}

pub(crate) fn skill(ctx: &ToolCtx, call: &ToolCall) -> ToolResult {
    let Some(name) = call.args.get("name").and_then(Value::as_str) else {
        return ToolResult::error("missing name");
    };
    match ctx.settings.assets.skills.get(name) {
        Some(skill) => ToolResult::text(skill.body.clone()),
        None => ToolResult::error(format!("unknown skill: {name}")),
    }
}

fn ask_user_spec() -> ToolSpec {
    ToolSpec {
        name: "gakode__ask_user".into(),
        description: "Ask the user one question and wait for the answer. Ask several questions with one call each. Set multiple when more than one option may apply; the answer then lists every chosen option on its own line.".into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "question": { "type": "string" },
                "options": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": { "label": { "type": "string" }, "description": { "type": "string" } },
                        "required": ["label"]
                    }
                },
                "allowFreeform": { "type": "boolean" },
                "multiple": { "type": "boolean" }
            },
            "required": ["question"]
        }),
    }
}

fn spawn_agent_spec(settings: &Settings, agent: &AgentDef) -> ToolSpec {
    let mut names: Vec<&str> = settings
        .assets
        .agents
        .values()
        .filter(|a| {
            matches!(a.mode, AgentMode::Subagent) && a.spawnable_by.iter().any(|s| s == &agent.name)
        })
        .map(|a| a.name.as_str())
        .collect();
    names.sort_unstable();
    let description = if names.is_empty() {
        "Start a sub-agent. No sub-agents are available to this agent.".to_string()
    } else {
        format!("Start a sub-agent. Available agents: {}.", names.join(", "))
    };
    ToolSpec {
        name: "gakode__spawn_agent".into(),
        description,
        input_schema: json!({
            "type": "object",
            "properties": {
                "agent": { "type": "string" },
                "task": { "type": "string" },
                "activity": { "type": "string" },
                "chat_id": { "type": "string" },
                "model": { "type": "string" },
                "variant": { "type": "string" }
            },
            "required": ["agent", "task"]
        }),
    }
}

pub(crate) async fn spawn_agent(
    ctx: &ToolCtx,
    call: &ToolCall,
    chats: Option<Arc<dyn Chats>>,
    cancel: CancellationToken,
) -> ToolResult {
    let Some(agent_name) = call
        .args
        .get("agent")
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return ToolResult::error("missing agent");
    };
    let Some(task) = call
        .args
        .get("task")
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return ToolResult::error("missing task");
    };
    let Some(target) = ctx.settings.assets.agents.get(&agent_name) else {
        return ToolResult::error(format!("unknown agent: {agent_name}"));
    };
    if !matches!(target.mode, AgentMode::Subagent) {
        return denied(Some(format!("{agent_name} is not a sub-agent")));
    }
    if !target.spawnable_by.iter().any(|a| a == &ctx.agent) {
        return denied(Some(format!("{} may not start {agent_name}", ctx.agent)));
    }
    let Some(chats) = chats else {
        return ToolResult::error("chat service unavailable");
    };
    let activity = call
        .args
        .get("activity")
        .and_then(Value::as_str)
        .map(String::from);
    let chat_id = call
        .args
        .get("chat_id")
        .and_then(Value::as_str)
        .map(ChatId::from);
    let model = match call.args.get("model") {
        None => None,
        Some(value) => {
            let Some(model_ref) = value.as_str() else {
                return ToolResult::error(
                    "invalid model reference: expected provider/model string",
                );
            };
            let Some(model) = parse_model_ref(model_ref) else {
                return ToolResult::error(format!(
                    "invalid model reference: {model_ref} (expected provider/model)"
                ));
            };
            Some(model)
        }
    };
    let variant = call
        .args
        .get("variant")
        .and_then(Value::as_str)
        .map(String::from);
    let spawn = SpawnAgent {
        agent: agent_name,
        task,
        activity,
        chat_id,
        model,
        variant,
        call: Some(call.id.clone()),
    };
    match chats.run_subagent(ctx, spawn, cancel).await {
        Ok(report) => ToolResult {
            status: report.status,
            content: vec![ToolContent::Text {
                text: format!(
                    "Subagent chat_id: {}\n\n{}",
                    report.chat.as_str(),
                    report.text
                ),
            }],
            display: Some(ToolDisplay::Agent { chat: report.chat }),
        },
        // The chat service answers Denied with the allowed models (IF-07); that must stay a
        // Denied result, not a generic Error, so the view can show it as a denial.
        Err(ServiceError::Denied { message }) => denied(Some(message)),
        Err(e) => ToolResult::error(format!("spawn_agent failed: {e:?}")),
    }
}

fn parse_model_ref(s: &str) -> Option<ModelRef> {
    let (provider, model) = s.split_once('/')?;
    if provider.is_empty() || model.is_empty() {
        return None;
    }
    Some(ModelRef {
        provider: provider.to_string(),
        model: model.to_string(),
    })
}

fn compact_chat_spec() -> ToolSpec {
    ToolSpec {
        name: "gakode__compact_chat".into(),
        description: "Request a compaction of this chat's history.".into(),
        input_schema: json!({
            "type": "object",
            "properties": { "summary": { "type": "string" } },
            "required": ["summary"]
        }),
    }
}

pub(crate) async fn compact_chat(
    ctx: &ToolCtx,
    call: &ToolCall,
    chats: Option<Arc<dyn Chats>>,
) -> ToolResult {
    let Some(summary) = call
        .args
        .get("summary")
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return ToolResult::error("missing summary");
    };
    let Some(chats) = chats else {
        return ToolResult::error("chat service unavailable");
    };
    match chats.request_compaction(&ctx.chat, summary).await {
        Ok(()) => ToolResult::text("compaction requested"),
        Err(e) => ToolResult::error(format!("{e:?}")),
    }
}

fn task_spec() -> ToolSpec {
    let item = json!({
        "type": "object",
        "properties": {
            "subject": { "type": "string" },
            "description": { "type": "string" },
            "priority": { "type": "string", "enum": ["high", "medium", "low"] },
            "blocked_by": { "type": "array", "items": { "type": "integer" } }
        }
    });
    ToolSpec {
        name: "gakode__task".into(),
        description: "Read or change the chat's task board.".into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "op": {
                    "type": "string",
                    "enum": ["read", "plan", "add", "update", "start", "complete", "delete", "clear"]
                },
                "task": item,
                "tasks": { "type": "array", "items": item },
                "id": { "type": "integer" },
                "ids": { "type": "array", "items": { "type": "integer" } },
                "active_summary": { "type": "string" }
            },
            "required": ["op"]
        }),
    }
}

pub(crate) async fn task(
    ctx: &ToolCtx,
    call: &ToolCall,
    chats: Option<Arc<dyn Chats>>,
) -> ToolResult {
    let Some(chats) = chats else {
        return ToolResult::error("chat service unavailable");
    };
    let Some(op) = call.args.get("op").and_then(Value::as_str) else {
        return ToolResult::error("missing op");
    };
    let mut board = match chats.tasks(&ctx.chat).await {
        Ok(b) => b,
        Err(e) => return ToolResult::error(format!("{e:?}")),
    };
    let mut note = String::new();
    match op {
        "read" => {}
        "plan" => {
            let items = call
                .args
                .get("tasks")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            board.tasks = items
                .iter()
                .enumerate()
                .map(|(i, item)| task_item_from_json(i as u32 + 1, item))
                .collect();
            if let Some(s) = call.args.get("active_summary").and_then(Value::as_str) {
                board.active_summary = Some(s.to_string());
            }
        }
        "add" => {
            let Some(item) = call.args.get("task") else {
                return ToolResult::error("missing task");
            };
            let id = board.tasks.iter().map(|t| t.id).max().unwrap_or(0) + 1;
            board.tasks.push(task_item_from_json(id, item));
        }
        "update" => {
            let Some(id) = call.args.get("id").and_then(Value::as_u64) else {
                return ToolResult::error("missing id");
            };
            let Some(item) = call.args.get("task") else {
                return ToolResult::error("missing task");
            };
            match board.tasks.iter_mut().find(|t| t.id as u64 == id) {
                Some(t) => apply_task_fields(t, item),
                None => return ToolResult::error(format!("unknown task id: {id}")),
            }
        }
        "start" => {
            let Some(id) = call.args.get("id").and_then(Value::as_u64) else {
                return ToolResult::error("missing id");
            };
            let id = id as u32;
            if !board.tasks.iter().any(|t| t.id == id) {
                return ToolResult::error(format!("unknown task id: {id}"));
            }
            let blocked = {
                let t = board.tasks.iter().find(|t| t.id == id).unwrap();
                t.blocked_by.iter().any(|b| {
                    board
                        .tasks
                        .iter()
                        .any(|o| o.id == *b && !matches!(o.status, TaskStatus::Done))
                })
            };
            if blocked {
                note = format!("task {id} is blocked");
            } else if let Some(t) = board.tasks.iter_mut().find(|t| t.id == id) {
                t.status = TaskStatus::InProgress;
            }
        }
        "complete" => {
            for id in task_ids(call) {
                if let Some(t) = board.tasks.iter_mut().find(|t| t.id == id) {
                    t.status = TaskStatus::Done;
                }
            }
        }
        "delete" => {
            let ids = task_ids(call);
            board.tasks.retain(|t| !ids.contains(&t.id));
        }
        "clear" => {
            board.tasks.clear();
            board.active_summary = None;
        }
        other => return ToolResult::error(format!("unknown task op: {other}")),
    }
    let text = board_text(&board, &note);
    if let Err(e) = chats.set_tasks(&ctx.chat, board).await {
        return ToolResult::error(format!("{e:?}"));
    }
    ToolResult::text(text)
}

fn task_ids(call: &ToolCall) -> Vec<u32> {
    if let Some(arr) = call.args.get("ids").and_then(Value::as_array) {
        arr.iter()
            .filter_map(Value::as_u64)
            .map(|v| v as u32)
            .collect()
    } else if let Some(id) = call.args.get("id").and_then(Value::as_u64) {
        vec![id as u32]
    } else {
        Vec::new()
    }
}

fn task_item_from_json(id: u32, v: &Value) -> TaskItem {
    TaskItem {
        id,
        subject: v
            .get("subject")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        description: v
            .get("description")
            .and_then(Value::as_str)
            .map(String::from),
        priority: parse_priority(v.get("priority").and_then(Value::as_str)),
        status: TaskStatus::Pending,
        blocked_by: v
            .get("blocked_by")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_u64)
                    .map(|x| x as u32)
                    .collect()
            })
            .unwrap_or_default(),
    }
}

fn apply_task_fields(t: &mut TaskItem, v: &Value) {
    if let Some(s) = v.get("subject").and_then(Value::as_str) {
        t.subject = s.to_string();
    }
    if let Some(d) = v.get("description").and_then(Value::as_str) {
        t.description = Some(d.to_string());
    }
    if let Some(p) = v.get("priority").and_then(Value::as_str) {
        t.priority = parse_priority(Some(p));
    }
    if let Some(s) = v.get("status").and_then(Value::as_str)
        && let Some(status) = parse_status(s)
    {
        t.status = status;
    }
    if let Some(b) = v.get("blocked_by").and_then(Value::as_array) {
        t.blocked_by = b
            .iter()
            .filter_map(Value::as_u64)
            .map(|x| x as u32)
            .collect();
    }
}

fn parse_priority(s: Option<&str>) -> Priority {
    match s.map(str::to_lowercase).as_deref() {
        Some("high") => Priority::High,
        Some("low") => Priority::Low,
        _ => Priority::Medium,
    }
}

fn parse_status(s: &str) -> Option<TaskStatus> {
    match s.to_lowercase().as_str() {
        "pending" => Some(TaskStatus::Pending),
        "in_progress" | "inprogress" => Some(TaskStatus::InProgress),
        "done" => Some(TaskStatus::Done),
        _ => None,
    }
}

fn board_text(board: &TaskBoard, note: &str) -> String {
    let mut out = String::new();
    if !note.is_empty() {
        out.push_str(note);
        out.push_str("\n\n");
    }
    if let Some(s) = &board.active_summary {
        out.push_str(&format!("Active: {s}\n"));
    }
    if board.tasks.is_empty() {
        out.push_str("(no tasks)");
    }
    for t in &board.tasks {
        out.push_str(&format!(
            "[{}] #{} {} ({:?})\n",
            status_mark(&t.status),
            t.id,
            t.subject,
            t.priority
        ));
    }
    out
}

fn status_mark(s: &TaskStatus) -> &'static str {
    match s {
        TaskStatus::Pending => " ",
        TaskStatus::InProgress => "~",
        TaskStatus::Done => "x",
    }
}
