use std::path::Path;

use gakode_contracts::{ToolContent, ToolDisplay, ToolResult, ToolStatus};
use serde::Deserialize;
use serde_json::Value;

use crate::guard::Guard;

#[derive(Deserialize)]
struct ReadFileArgs {
    path: String,
    #[serde(default)]
    line_offset: usize,
    #[serde(default = "default_limit")]
    limit: usize,
}
fn default_limit() -> usize {
    2000
}

#[derive(Deserialize)]
struct WriteFileArgs {
    path: String,
    content: String,
}

#[derive(Deserialize)]
struct EditArgs {
    path: String,
    original_content: String,
    new_content: String,
    #[serde(default)]
    all_occurrences: bool,
}

#[derive(Deserialize)]
struct MoveArgs {
    source: String,
    destination: String,
}

fn read_bytes(guard: &Guard, confine: bool, path: &Path) -> Result<Vec<u8>, String> {
    if confine {
        guard.read_bytes(path).map_err(|e| e.to_string())
    } else {
        std::fs::read(guard.resolve(path)).map_err(|e| e.to_string())
    }
}

/// Reads `path` as UTF-8 text, for both values of `confine`, with relative paths resolved
/// against the project root (never the process's own working directory).
fn read_text(guard: &Guard, confine: bool, path: &Path) -> Result<String, String> {
    let bytes = read_bytes(guard, confine, path)?;
    String::from_utf8(bytes).map_err(|_| "binary file, use view_image for images".to_string())
}

fn diff(old: &str, new: &str, path: &str) -> String {
    similar::TextDiff::from_lines(old, new)
        .unified_diff()
        .header(path, path)
        .to_string()
}

pub fn read_file(
    guard: &Guard,
    confine: bool,
    args: &Value,
    output_bytes: usize,
    call_id: &str,
) -> ToolResult {
    let a: ReadFileArgs = match serde_json::from_value(args.clone()) {
        Ok(v) => v,
        Err(e) => return ToolResult::error(format!("invalid arguments: {e}")),
    };
    let path = Path::new(&a.path);
    let text = match read_text(guard, confine, path) {
        Ok(t) => t,
        Err(e) => return ToolResult::error(format!("{}: {e}", a.path)),
    };
    let lines: Vec<&str> = text.lines().collect();
    let start = a.line_offset.min(lines.len());
    let end = start.saturating_add(a.limit).min(lines.len());
    let slice = lines[start..end].join("\n");
    ToolResult::text(crate::output::limit_output(slice, output_bytes, call_id))
}

pub fn write_file(guard: &Guard, confine: bool, args: &Value) -> ToolResult {
    let a: WriteFileArgs = match serde_json::from_value(args.clone()) {
        Ok(v) => v,
        Err(e) => return ToolResult::error(format!("invalid arguments: {e}")),
    };
    let path = Path::new(&a.path);
    let old = read_text(guard, confine, path).unwrap_or_default();
    if let Err(e) = guard.atomic_write(path, a.content.as_bytes(), confine, true) {
        return ToolResult::error(format!("{}: {e}", a.path));
    }
    let unified = diff(&old, &a.content, &a.path);
    ToolResult {
        status: ToolStatus::Ok,
        content: vec![ToolContent::Text {
            text: format!("wrote {}", a.path),
        }],
        display: Some(ToolDisplay::Diff {
            path: a.path,
            unified,
        }),
    }
}

fn apply_edit(old: &str, a: &EditArgs) -> Result<String, String> {
    if a.original_content.is_empty() {
        return Err(format!("original_content is required for {}", a.path));
    }
    let count = old.matches(a.original_content.as_str()).count();
    if count == 0 {
        return Err(format!("original_content not found in {}", a.path));
    }
    if count > 1 && !a.all_occurrences {
        return Err(format!(
            "original_content matches {count} times in {}; pass all_occurrences to replace all",
            a.path
        ));
    }
    Ok(if a.all_occurrences {
        old.replace(&a.original_content, &a.new_content)
    } else {
        old.replacen(&a.original_content, &a.new_content, 1)
    })
}

pub fn edit_file(guard: &Guard, confine: bool, args: &Value, write: bool) -> ToolResult {
    let a: EditArgs = match serde_json::from_value(args.clone()) {
        Ok(v) => v,
        Err(e) => return ToolResult::error(format!("invalid arguments: {e}")),
    };
    let path = Path::new(&a.path);
    let old = match read_text(guard, confine, path) {
        Ok(t) => t,
        Err(e) => return ToolResult::error(format!("{}: {e}", a.path)),
    };
    let new_text = match apply_edit(&old, &a) {
        Ok(t) => t,
        Err(e) => return ToolResult::error(e),
    };
    let unified = diff(&old, &new_text, &a.path);
    if write {
        // The file already exists (its content was just read above), so no parent directory
        // needs creating.
        if let Err(e) = guard.atomic_write(path, new_text.as_bytes(), confine, false) {
            return ToolResult::error(format!("{}: {e}", a.path));
        }
    }
    let note = if write {
        format!("edited {}", a.path)
    } else {
        format!("preview of {}", a.path)
    };
    ToolResult {
        status: ToolStatus::Ok,
        content: vec![ToolContent::Text { text: note }],
        display: Some(ToolDisplay::Diff {
            path: a.path,
            unified,
        }),
    }
}

pub fn preview_write(guard: &Guard, confine: bool, args: &Value) -> Option<ToolDisplay> {
    let a: WriteFileArgs = serde_json::from_value(args.clone()).ok()?;
    let path = Path::new(&a.path);
    let old = read_text(guard, confine, path).unwrap_or_default();
    Some(ToolDisplay::Diff {
        unified: diff(&old, &a.content, &a.path),
        path: a.path,
    })
}

pub fn preview_edit(guard: &Guard, confine: bool, args: &Value) -> Option<ToolDisplay> {
    let a: EditArgs = serde_json::from_value(args.clone()).ok()?;
    let path = Path::new(&a.path);
    let old = read_text(guard, confine, path).ok()?;
    let new_text = apply_edit(&old, &a).ok()?;
    Some(ToolDisplay::Diff {
        unified: diff(&old, &new_text, &a.path),
        path: a.path,
    })
}

pub fn move_file(guard: &Guard, confine: bool, args: &Value) -> ToolResult {
    let a: MoveArgs = match serde_json::from_value(args.clone()) {
        Ok(v) => v,
        Err(e) => return ToolResult::error(format!("invalid arguments: {e}")),
    };
    let src = Path::new(&a.source);
    let dst = Path::new(&a.destination);
    match guard.rename(src, dst, confine) {
        Ok(()) => ToolResult::text(format!("moved {} to {}", a.source, a.destination)),
        Err(e) => ToolResult::error(e.to_string()),
    }
}
