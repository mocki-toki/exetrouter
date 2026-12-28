//! Persistent server paths. Command-line values override saved configuration.
use crate::Result;
use serde::{Deserialize, Serialize};
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf};

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelRule {
    pub downgrades: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ModelGuard {
    pub default: bool,
    pub monitor_unguarded: bool,
    pub verification_interval_seconds: u32,
    pub quarantine_seconds: u32,
    pub weekly_budget_percent: f64,
    /// Deprecated fixed-dollar override. Kept for existing configurations.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weekly_capacity_usd: Option<f64>,
    /// Converts ledger prices to Plus-equivalent capacity units.
    pub plus_weekly_capacity_usd: f64,
    pub models: std::collections::BTreeMap<String, ModelRule>,
}

impl Default for ModelGuard {
    fn default() -> Self {
        Self {
            default: false,
            monitor_unguarded: false,
            verification_interval_seconds: 3600,
            quarantine_seconds: 900,
            weekly_budget_percent: 2.0,
            weekly_capacity_usd: None,
            plus_weekly_capacity_usd: 100.0,
            models: Default::default(),
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub db: Option<PathBuf>,
    pub key: Option<PathBuf>,
    pub oauth_key: Option<PathBuf>,
    pub control_socket: Option<PathBuf>,
    pub gateway_uid: Option<u32>,
    pub listen: Option<std::net::SocketAddr>,
    #[serde(default)]
    pub fast_mode: bool,
    #[serde(default)]
    pub model_guard: ModelGuard,
    #[serde(default)]
    pub weekly_capacity: crate::weekly_capacity::Policy,
    #[serde(default)]
    pub routing_resources: Option<crate::platform::Resources>,
    #[serde(default)]
    pub platform_codex_fallback: Option<bool>,
}

pub fn path(explicit: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(path) = explicit.or_else(|| std::env::var_os("EXRD_CONFIG").map(Into::into)) {
        return Ok(path);
    }
    let system = PathBuf::from("/etc/exetrouter/config.json");
    if system.exists() {
        return Ok(system);
    }
    let root = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")));
    Ok(root.map_or(system, |root| root.join("exrd/config.json")))
}
pub fn load(path: &std::path::Path, required: bool) -> Result<Config> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(value) => value,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !required => {
            return Ok(Config::default())
        }
        Err(e) => return Err(e.into()),
    };
    if !metadata.is_file() || metadata.permissions().mode() & 0o022 != 0 {
        return Err(
            "server configuration must be a regular file, not writable by group or others".into(),
        );
    }
    let bytes = fs::read(path)?;
    let config: Config =
        serde_json::from_slice(&bytes).map_err(|_| "invalid server configuration")?;
    for value in [
        &config.db,
        &config.key,
        &config.oauth_key,
        &config.control_socket,
    ]
    .into_iter()
    .flatten()
    {
        if !value.is_absolute() {
            return Err("saved server paths must be absolute".into());
        }
    }
    validate_guard(&config.model_guard)?;
    config.weekly_capacity.validate()?;
    Ok(config)
}

pub(crate) fn validate_guard(guard: &ModelGuard) -> Result<()> {
    if (guard.default || guard.monitor_unguarded) && guard.models.is_empty() {
        return Err("configure model guard mappings before enabling verification".into());
    }
    if guard.verification_interval_seconds == 0
        || guard.quarantine_seconds == 0
        || !(0.0..=100.0).contains(&guard.weekly_budget_percent)
        || !guard.plus_weekly_capacity_usd.is_finite()
        || guard.plus_weekly_capacity_usd <= 0.0
        || guard
            .weekly_capacity_usd
            .is_some_and(|v| v <= 0.0 || !v.is_finite())
    {
        return Err("invalid model guard interval or budget".into());
    }
    for (model, rule) in &guard.models {
        if model.is_empty()
            || rule.downgrades.contains(model)
            || rule.downgrades.iter().any(String::is_empty)
        {
            return Err("invalid model guard mapping".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_guard_defaults_and_models_are_independent() {
        let parse = |value| serde_json::from_value::<Config>(value).unwrap().model_guard;
        let omitted = parse(serde_json::json!({}));
        assert!(!omitted.default && !omitted.monitor_unguarded && omitted.models.is_empty());
        let enabled = parse(serde_json::json!({"model_guard":{"default":true}}));
        assert!(enabled.default && enabled.models.is_empty());
        assert!(validate_guard(&enabled).is_err());
        let mapped = parse(
            serde_json::json!({"model_guard":{"monitor_unguarded":true,"models":{"requested":{"downgrades":["fallback"]}}}}),
        );
        assert!(!mapped.default && mapped.monitor_unguarded);
        assert_eq!(mapped.models["requested"].downgrades, ["fallback"]);
        validate_guard(&mapped).unwrap();
    }
}
