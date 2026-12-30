use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use gakode_contracts::{AgentDef, AgentMode, Assets, CommandDef, Settings, SkillDef};
use gakode_core::config::Config;

use crate::approvals::Approvals;
use crate::error::PolicyError;

/// Loads `config.json`, then every agent, skill and command file it points at, compiling
/// every approval regex along the way so a bad pattern fails at load time (IF-06).
pub fn load_settings(path: &Path) -> Result<Settings, String> {
    let config = Config::load(path).map_err(|e| e.to_string())?;
    let assets = load_assets(&config).map_err(|e| e.to_string())?;
    Approvals::new(&config.approval).map_err(|e| e.to_string())?;
    Ok(Settings { config, assets })
}

fn load_assets(config: &Config) -> Result<Assets, PolicyError> {
    let mut agents = BTreeMap::new();
    for dir in &config.agents_dirs {
        scan_agents(dir, &mut agents)?;
    }

    let mut skills = BTreeMap::new();
    for dir in &config.skills_dirs {
        scan_skills(dir, &mut skills)?;
    }
    if let Some(review_file) = &config.review_standards_file {
        let body = read_to_string(review_file)?;
        skills.insert(
            "review-standards".to_string(),
            SkillDef {
                name: "review-standards".to_string(),
                description:
                    "Review conventions learned from engineers' pull request comments, per repository."
                        .to_string(),
                body,
            },
        );
    }

    let mut commands = BTreeMap::new();
    for dir in &config.commands_dirs {
        scan_commands(dir, &mut commands)?;
    }

    Ok(Assets {
        agents,
        skills,
        commands,
    })
}

// Later directories win: entries scanned later simply overwrite earlier ones with the
// same name.
fn scan_agents(dir: &Path, out: &mut BTreeMap<String, AgentDef>) -> Result<(), PolicyError> {
    for (name, path) in markdown_files(dir)? {
        out.insert(name.clone(), parse_agent_file(&path, name)?);
    }
    Ok(())
}

fn scan_commands(dir: &Path, out: &mut BTreeMap<String, CommandDef>) -> Result<(), PolicyError> {
    for (name, path) in markdown_files(dir)? {
        out.insert(name.clone(), parse_command_file(&path, name)?);
    }
    Ok(())
}

fn scan_skills(dir: &Path, out: &mut BTreeMap<String, SkillDef>) -> Result<(), PolicyError> {
    for entry in read_dir(dir)? {
        let dir_path = entry.path();
        if !dir_path.is_dir() {
            continue;
        }
        let skill_file = dir_path.join("SKILL.md");
        if !skill_file.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        out.insert(name.clone(), parse_skill_file(&skill_file, name)?);
    }
    Ok(())
}

fn markdown_files(dir: &Path) -> Result<Vec<(String, PathBuf)>, PolicyError> {
    let mut found = Vec::new();
    for entry in read_dir(dir)? {
        let path = entry.path();
        if !path.is_file() || path.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        let Some(name) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        found.push((name.to_string(), path));
    }
    Ok(found)
}

fn read_dir(dir: &Path) -> Result<Vec<fs::DirEntry>, PolicyError> {
    let entries =
        fs::read_dir(dir).map_err(|e| PolicyError::Io(dir.to_path_buf(), e.to_string()))?;
    entries
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| PolicyError::Io(dir.to_path_buf(), e.to_string()))
}

fn read_to_string(path: &Path) -> Result<String, PolicyError> {
    fs::read_to_string(path).map_err(|e| PolicyError::Io(path.to_path_buf(), e.to_string()))
}

#[derive(Debug)]
enum FrontValue {
    Scalar(String),
    List(Vec<String>),
}

// A small own front matter parser: scalars, inline `[a, b]` lists and block `- item`
// lists, delimited by a `---` line at the top and another that closes it.
fn parse_front_matter(
    content: &str,
) -> Result<(BTreeMap<String, FrontValue>, String), PolicyError> {
    let lines: Vec<&str> = content.split('\n').collect();
    if lines.first().map(|l| l.trim()) != Some("---") {
        return Ok((BTreeMap::new(), content.to_string()));
    }

    let mut map = BTreeMap::new();
    let mut i = 1;
    let mut end = None;
    while i < lines.len() {
        let line = lines[i];
        if line.trim() == "---" {
            end = Some(i);
            break;
        }
        let Some((key, value)) = line.split_once(':') else {
            return Err(PolicyError::FrontMatter(format!(
                "invalid front matter line: {line:?}"
            )));
        };
        let key = key.trim().to_string();
        let value = value.trim();

        if value.is_empty() {
            let mut items = Vec::new();
            let mut j = i + 1;
            while j < lines.len() {
                let Some(item) = lines[j].trim_start().strip_prefix("- ") else {
                    break;
                };
                items.push(unquote(item));
                j += 1;
            }
            map.insert(key, FrontValue::List(items));
            i = j;
            continue;
        }

        if let Some(inner) = value.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
            let items = inner
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(unquote)
                .collect();
            map.insert(key, FrontValue::List(items));
        } else {
            map.insert(key, FrontValue::Scalar(unquote(value)));
        }
        i += 1;
    }

    let Some(end) = end else {
        return Err(PolicyError::FrontMatter(
            "front matter is missing a closing ---".to_string(),
        ));
    };
    Ok((map, lines[end + 1..].join("\n")))
}

fn unquote(value: &str) -> String {
    let value = value.trim();
    let bytes = value.as_bytes();
    if bytes.len() >= 2 {
        let (first, last) = (bytes[0], bytes[bytes.len() - 1]);
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
            return value[1..value.len() - 1].to_string();
        }
    }
    value.to_string()
}

fn as_list(value: FrontValue) -> Vec<String> {
    match value {
        FrontValue::List(items) => items,
        FrontValue::Scalar(item) => vec![item],
    }
}

fn as_scalar(key: &str, name: &str, value: FrontValue) -> Result<String, PolicyError> {
    match value {
        FrontValue::Scalar(s) => Ok(s),
        FrontValue::List(_) => Err(PolicyError::FrontMatter(format!(
            "{name}: {key} must be a single value"
        ))),
    }
}

// A tool name without `__` means `gakode__<name>` (IF-06).
fn normalize_tool_name(name: String) -> String {
    if name.contains("__") {
        name
    } else {
        format!("gakode__{name}")
    }
}

fn parse_agent_file(path: &Path, name: String) -> Result<AgentDef, PolicyError> {
    let content = read_to_string(path)?;
    let (front, body) = parse_front_matter(&content)?;

    let mut mode = AgentMode::Primary;
    let mut description = String::new();
    let mut disabled_tools = Vec::new();
    let mut spawnable_by = Vec::new();

    for (key, value) in front {
        match key.as_str() {
            "mode" => {
                let raw = as_scalar(&key, &name, value)?;
                mode = match raw.to_ascii_lowercase().as_str() {
                    "primary" => AgentMode::Primary,
                    "subagent" => AgentMode::Subagent,
                    other => {
                        return Err(PolicyError::FrontMatter(format!(
                            "{name}: unknown mode {other:?}"
                        )));
                    }
                };
            }
            "description" => description = as_scalar(&key, &name, value)?,
            "disabledTools" => {
                disabled_tools = as_list(value)
                    .into_iter()
                    .map(normalize_tool_name)
                    .collect();
            }
            "spawnableBy" => spawnable_by = as_list(value),
            "model" | "variant" => return Err(PolicyError::ModelInFrontMatter(name)),
            // The name is already derived from the file path; a redundant front matter
            // "name" key (as in a skill's own SKILL.md convention) is accepted.
            "name" => {}
            other => return Err(PolicyError::UnknownFrontMatterKey(name, other.to_string())),
        }
    }

    Ok(AgentDef {
        name,
        mode,
        description,
        disabled_tools,
        spawnable_by,
        prompt: body.trim().to_string(),
    })
}

fn parse_skill_file(path: &Path, name: String) -> Result<SkillDef, PolicyError> {
    let content = read_to_string(path)?;
    let (front, body) = parse_front_matter(&content)?;

    let mut description = String::new();
    for (key, value) in front {
        match key.as_str() {
            "description" => description = as_scalar(&key, &name, value)?,
            "model" | "variant" => return Err(PolicyError::ModelInFrontMatter(name)),
            "name" => {}
            other => return Err(PolicyError::UnknownFrontMatterKey(name, other.to_string())),
        }
    }

    Ok(SkillDef {
        name,
        description,
        body: body.trim().to_string(),
    })
}

fn parse_command_file(path: &Path, name: String) -> Result<CommandDef, PolicyError> {
    let content = read_to_string(path)?;
    let (front, body) = parse_front_matter(&content)?;

    let mut description = String::new();
    for (key, value) in front {
        match key.as_str() {
            "description" => description = as_scalar(&key, &name, value)?,
            "model" | "variant" => return Err(PolicyError::ModelInFrontMatter(name)),
            "name" => {}
            other => return Err(PolicyError::UnknownFrontMatterKey(name, other.to_string())),
        }
    }

    Ok(CommandDef {
        name,
        description,
        body: body.trim().to_string(),
    })
}
