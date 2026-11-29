//! The model registry from `arena.toml`.

use std::{collections::BTreeMap, path::Path};

use serde::Deserialize;
use toml::{Table, Value};

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelConfig {
    pub backend: Backend,
    pub base_url: String,
    pub model: String,
    #[serde(default)]
    pub temperature: f32,
    #[serde(default)]
    pub json_schema: bool,
    #[serde(default)]
    pub tool_calls: bool,
    #[serde(default = "default_context")]
    pub max_context: u32,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
    #[serde(default)]
    pub thinking: bool,
    pub seed: Option<u64>,
    /// Ceiling for a whole call, including loading the model.
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub stream: bool,
    /// Streaming only: longest silence allowed once text has started arriving.
    #[serde(default = "default_idle_timeout")]
    pub idle_timeout_secs: u64,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Backend {
    OpenaiCompatible,
}

fn default_context() -> u32 {
    32_768
}
fn default_max_tokens() -> u32 {
    8_192
}
fn default_timeout() -> u64 {
    600
}
fn default_idle_timeout() -> u64 {
    60
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchedulerConfig {
    pub slots: usize,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self { slots: 1 }
    }
}

/// Limits for one run.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BudgetConfig {
    pub max_tokens: u64,
    pub max_llm_steps: u32,
    pub max_revisions: u8,
}

impl Default for BudgetConfig {
    fn default() -> Self {
        Self {
            max_tokens: 200_000,
            max_llm_steps: 20,
            max_revisions: 3,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read {path}: {source}")]
    Read {
        path: String,
        source: std::io::Error,
    },
    #[error("invalid config: {0}")]
    Toml(#[from] toml::de::Error),
    #[error("no model named {0:?} in [models]")]
    UnknownModel(String),
    #[error("model {0:?} inherits from itself")]
    InheritanceCycle(String),
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    models: BTreeMap<String, Table>,
    #[serde(default)]
    pub scheduler: SchedulerConfig,
    #[serde(default)]
    pub budget: BudgetConfig,
    #[serde(skip)]
    base_url_override: Option<String>,
}

impl Config {
    /// Loads the file; `ARENA_LLM_BASE_URL` overrides every model's `base_url`.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.display().to_string(),
            source,
        })?;
        Self::parse(&text, std::env::var("ARENA_LLM_BASE_URL").ok())
    }

    pub fn parse(text: &str, base_url_override: Option<String>) -> Result<Self, ConfigError> {
        let mut config: Config = toml::from_str(text)?;
        config.base_url_override = base_url_override.filter(|url| !url.is_empty());
        Ok(config)
    }

    pub fn has_model(&self, name: &str) -> bool {
        self.models.contains_key(name)
    }

    /// Resolves `inherits`, nearest definition winning.
    pub fn model(&self, name: &str) -> Result<ModelConfig, ConfigError> {
        let mut merged = Table::new();
        let mut next = Some(name.to_owned());
        let mut seen = Vec::new();
        while let Some(current) = next.take() {
            if seen.contains(&current) {
                return Err(ConfigError::InheritanceCycle(current));
            }
            let table = self
                .models
                .get(&current)
                .ok_or_else(|| ConfigError::UnknownModel(current.clone()))?;
            for (key, value) in table {
                if key != "inherits" {
                    merged.entry(key.clone()).or_insert_with(|| value.clone());
                }
            }
            next = table
                .get("inherits")
                .and_then(Value::as_str)
                .map(str::to_owned);
            seen.push(current);
        }
        if let Some(url) = &self.base_url_override {
            merged.insert("base_url".into(), Value::String(url.clone()));
        }
        Ok(Value::Table(merged).try_into()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOML: &str = r#"
        [models.default]
        backend = "openai_compatible"
        base_url = "http://a/v1"
        model = "big"
        temperature = 0.2
        json_schema = true

        [models.reviewer]
        inherits = "default"
        model = "other"
        temperature = 0.0

        [models.loop]
        inherits = "loop"
    "#;

    #[test]
    fn inherits_and_overrides() {
        let m = Config::parse(TOML, None)
            .unwrap()
            .model("reviewer")
            .unwrap();
        assert_eq!((m.model.as_str(), m.temperature), ("other", 0.0));
        assert!(m.json_schema);
        assert_eq!(m.base_url, "http://a/v1");
    }

    #[test]
    fn env_override_wins() {
        let config = Config::parse(TOML, Some("http://b/v1".into())).unwrap();
        assert_eq!(config.model("reviewer").unwrap().base_url, "http://b/v1");
    }

    #[test]
    fn reports_cycles_and_unknown_names() {
        let config = Config::parse(TOML, None).unwrap();
        assert!(matches!(
            config.model("loop"),
            Err(ConfigError::InheritanceCycle(_))
        ));
        assert!(matches!(
            config.model("nope"),
            Err(ConfigError::UnknownModel(_))
        ));
    }
}
