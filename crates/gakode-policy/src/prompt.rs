use std::path::Path;

use gakode_contracts::{AgentDef, ContextFile, Settings};

use crate::error::PolicyError;

pub struct PromptInput<'a> {
    pub settings: &'a Settings,
    pub agent: &'a AgentDef,
    pub jailed: bool,
    pub root: &'a Path,
    pub profile: &'a str,
    pub date: &'a str,
    pub project_files: &'a [ContextFile],
}

/// Prompt order (IF-06): agent body, global AGENTS.md, jailed or unjailed text, project
/// AGENTS.md, skill list, environment.
pub fn system_prompt(p: &PromptInput<'_>) -> Result<String, PolicyError> {
    let config = &p.settings.config;
    let mut sections = vec![p.agent.prompt.clone()];

    sections.push(read_to_string(&config.agents_file)?);

    let jailed_file = if p.jailed {
        &config.agents_file_jailed
    } else {
        &config.agents_file_unjailed
    };
    sections.push(read_to_string(jailed_file)?);

    for file in p.project_files {
        sections.push(format!("# {}\n\n{}", file.path, file.text));
    }

    if let Some(skills) = skill_list(p.settings) {
        sections.push(skills);
    }

    sections.push(environment(p));

    Ok(sections.join("\n\n"))
}

fn read_to_string(path: &Path) -> Result<String, PolicyError> {
    std::fs::read_to_string(path).map_err(|e| PolicyError::Io(path.to_path_buf(), e.to_string()))
}

fn skill_list(settings: &Settings) -> Option<String> {
    if settings.assets.skills.is_empty() {
        return None;
    }
    let mut lines = vec!["## Skills".to_string()];
    for skill in settings.assets.skills.values() {
        lines.push(format!("- {}: {}", skill.name, skill.description));
    }
    if let Some(path) = &settings.config.review_standards_file {
        lines.push(format!(
            "Learned review standards file: `{}`",
            path.display()
        ));
    }
    Some(lines.join("\n"))
}

fn environment(p: &PromptInput<'_>) -> String {
    format!(
        "## Environment\nRoot: {}\nOS: {}\nDate: {}\nProfile: {}",
        p.root.display(),
        std::env::consts::OS,
        p.date,
        p.profile
    )
}
