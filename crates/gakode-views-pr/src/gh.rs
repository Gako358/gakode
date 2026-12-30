use gakode_contracts::{Overview, ProjectState, ToolContent, ToolResult, ToolStatus};
use gakode_core::ProjectId;
use serde_json::Value;

pub fn gh_project(overview: &Overview, preferred: Option<&ProjectId>) -> Option<ProjectId> {
    if let Some(id) = preferred
        && project_ready_with_gh(overview, id)
    {
        return Some(id.clone());
    }
    overview
        .projects
        .iter()
        .find(|p| matches!(p.state, ProjectState::Ready) && has_gh_server(&p.mcp))
        .map(|p| p.id.clone())
}

fn project_ready_with_gh(overview: &Overview, id: &ProjectId) -> bool {
    overview
        .projects
        .iter()
        .any(|p| &p.id == id && matches!(p.state, ProjectState::Ready) && has_gh_server(&p.mcp))
}

fn has_gh_server(mcp: &[gakode_contracts::McpStatus]) -> bool {
    mcp.iter().any(|s| s.name == "gh" && s.ok)
}

pub fn parse_envelope_data(result: &ToolResult) -> Result<Value, String> {
    if result.status != ToolStatus::Ok {
        return Err(format!("tool status was {:?}", result.status));
    }
    let text = first_text(result).ok_or_else(|| "tool response had no text body".to_string())?;
    let envelope: Value =
        serde_json::from_str(text).map_err(|e| format!("invalid gh response JSON: {e}"))?;
    let status = envelope
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if status != "ok" {
        return Err(format!("gh tool returned status {status}"));
    }
    Ok(envelope.get("data").cloned().unwrap_or(Value::Null))
}

pub fn parse_log_text(result: &ToolResult) -> Result<String, String> {
    if result.status != ToolStatus::Ok {
        return Err(format!("tool status was {:?}", result.status));
    }
    let text = first_text(result).ok_or_else(|| "tool response had no text body".to_string())?;
    let envelope: Value =
        serde_json::from_str(text).map_err(|e| format!("invalid gh response JSON: {e}"))?;
    let status = envelope
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if status != "ok" {
        return Err(format!("gh tool returned status {status}"));
    }
    Ok(envelope
        .get("stdout")
        .and_then(|v| v.get("text"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string())
}

fn first_text(result: &ToolResult) -> Option<&str> {
    result.content.iter().find_map(|c| match c {
        ToolContent::Text { text } => Some(text.as_str()),
        ToolContent::Image { .. } => None,
    })
}

pub fn parse_repo_from_pr_url(text: &str) -> Option<(String, u64)> {
    let trimmed = text.trim();
    let parts: Vec<&str> = trimmed.split('/').collect();
    if parts.len() < 7 || parts[0] != "https:" || parts[2] != "github.com" || parts[5] != "pull" {
        return None;
    }
    let number = parts[6].parse::<u64>().ok()?;
    Some((format!("{}/{}", parts[3], parts[4]), number))
}

pub fn parse_number(text: &str) -> Option<u64> {
    let trimmed = text.trim();
    let raw = trimmed.strip_prefix('#').unwrap_or(trimmed);
    raw.parse::<u64>().ok()
}

pub fn parse_repo_from_remote_url(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if let Some(rest) = trimmed.strip_prefix("https://github.com/") {
        return parse_repo_path(rest);
    }
    if let Some(rest) = trimmed.strip_prefix("git@github.com:") {
        return parse_repo_path(rest);
    }
    None
}

fn parse_repo_path(rest: &str) -> Option<String> {
    let path = rest.strip_suffix(".git").unwrap_or(rest);
    let mut parts = path.split('/');
    let owner = parts.next()?;
    let repo = parts.next()?;
    if owner.is_empty() || repo.is_empty() {
        return None;
    }
    Some(format!("{owner}/{repo}"))
}

pub fn parse_job_id(link: &str) -> Option<u64> {
    let marker = "/job/";
    let (_, tail) = link.split_once(marker)?;
    let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<u64>().ok()
}
