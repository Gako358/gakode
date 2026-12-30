use gakode_contracts::{ModelInfo, ResolvedModel};
use gakode_core::config::{Config, ModelChoice, ModelRef};
use serde_json::Map;

use crate::error::PolicyError;

/// `allowed` is the profile's default model, every agent override's model, and the
/// profile's `extraModels`, in that order with duplicates removed (IF-06).
pub fn resolve_model(
    cfg: &Config,
    profile: &str,
    agent: &str,
    over: Option<&ModelRef>,
    variant: Option<&str>,
) -> Result<ModelChoice, PolicyError> {
    let prof = cfg
        .profiles
        .get(profile)
        .ok_or_else(|| PolicyError::UnknownProfile(profile.to_string()))?;

    let mut allowed: Vec<ModelRef> = vec![prof.default.model.clone()];
    for choice in prof.agents.values() {
        if !allowed.contains(&choice.model) {
            allowed.push(choice.model.clone());
        }
    }
    for model in &prof.extra_models {
        if !allowed.contains(model) {
            allowed.push(model.clone());
        }
    }

    if let Some(model) = over {
        if !allowed.contains(model) {
            let names = allowed
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            return Err(PolicyError::ModelNotAllowed {
                profile: profile.to_string(),
                model: model.to_string(),
                allowed: names,
            });
        }
        return Ok(ModelChoice {
            model: model.clone(),
            variant: variant.map(str::to_string),
        });
    }

    let mut choice = prof
        .agents
        .get(agent)
        .cloned()
        .unwrap_or_else(|| prof.default.clone());
    if let Some(variant) = variant {
        choice.variant = Some(variant.to_string());
    }
    Ok(choice)
}

/// A variant without its own configuration means `effort = <variant name>` (IF-02).
pub fn resolved(cfg: &Config, info: ModelInfo, choice: &ModelChoice) -> ResolvedModel {
    let (effort, extra) = match &choice.variant {
        Some(variant) => match cfg
            .models
            .get(&info.model.to_string())
            .and_then(|model| model.variants.get(variant))
        {
            Some(variant_cfg) => (variant_cfg.effort.clone(), variant_cfg.extra.clone()),
            None => (Some(variant.clone()), Map::new()),
        },
        None => (None, Map::new()),
    };
    ResolvedModel {
        info,
        variant: choice.variant.clone(),
        effort,
        extra,
    }
}
