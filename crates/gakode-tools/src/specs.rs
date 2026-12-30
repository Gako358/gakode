use gakode_contracts::ToolSpec;
use serde_json::json;

pub const NAMES: &[&str] = &[
    "gakode__read_file",
    "gakode__write_file",
    "gakode__edit_file",
    "gakode__preview_file_change",
    "gakode__move_file",
    "gakode__grep",
    "gakode__directory_tree",
    "gakode__view_image",
];

pub fn all() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "gakode__read_file".into(),
            description: "Read a file's content as UTF-8 text, optionally a line range.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "line_offset": {"type": "integer"},
                    "limit": {"type": "integer"}
                },
                "required": ["path"]
            }),
        },
        ToolSpec {
            name: "gakode__write_file".into(),
            description: "Create a file or overwrite it completely.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "content": {"type": "string"}
                },
                "required": ["path", "content"]
            }),
        },
        ToolSpec {
            name: "gakode__edit_file".into(),
            description: "Replace original_content with new_content in a file.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "original_content": {"type": "string"},
                    "new_content": {"type": "string"},
                    "all_occurrences": {"type": "boolean"}
                },
                "required": ["path", "original_content", "new_content"]
            }),
        },
        ToolSpec {
            name: "gakode__preview_file_change".into(),
            description: "Preview an edit without applying it.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "original_content": {"type": "string"},
                    "new_content": {"type": "string"},
                    "all_occurrences": {"type": "boolean"}
                },
                "required": ["path", "original_content", "new_content"]
            }),
        },
        ToolSpec {
            name: "gakode__move_file".into(),
            description: "Move or rename a file or directory. Fails if destination exists.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "source": {"type": "string"},
                    "destination": {"type": "string"}
                },
                "required": ["source", "destination"]
            }),
        },
        ToolSpec {
            name: "gakode__grep".into(),
            description: "Search file contents with a regular expression.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "pattern": {"type": "string"},
                    "include": {"type": "string"},
                    "max_results": {"type": "integer"},
                    "output_mode": {"type": "string", "enum": ["files_with_matches", "content", "count"]}
                },
                "required": ["path", "pattern"]
            }),
        },
        ToolSpec {
            name: "gakode__directory_tree".into(),
            description: "Show a recursive tree of directories and files under a path.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "max_depth": {"type": "integer"}
                },
                "required": ["path"]
            }),
        },
        ToolSpec {
            name: "gakode__view_image".into(),
            description: "View an image file (png, jpg, jpeg, gif, webp).".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"}
                },
                "required": ["path"]
            }),
        },
    ]
}
