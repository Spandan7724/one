//! `~/.config/one/config.toml` and standard paths.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Config {
    /// Provider id ("chatgpt", "openai", "anthropic", "gemini", "deepseek", …).
    pub provider: Option<String>,
    pub model: Option<String>,
    /// Reasoning effort, passed through to providers that support it ("low", "medium", "high", …).
    pub effort: Option<String>,
    /// Ask providers for readable reasoning summaries.
    pub reasoning_summary: bool,
    /// Default bash timeout in seconds.
    pub bash_timeout_s: u64,
    /// Character budget for one tool result.
    pub output_limit: usize,
    /// Stop after this many model calls in one user turn (off by default).
    pub max_turns: Option<u64>,
    /// Extra or overridden providers (OpenAI-compatible endpoints).
    pub providers: Vec<CustomProvider>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CustomProvider {
    pub id: String,
    /// "chat" (Chat Completions), "responses", "anthropic" or "gemini".
    #[serde(default = "default_api")]
    pub api: String,
    pub base_url: String,
    /// Environment variable holding the API key.
    pub key_env: Option<String>,
    #[serde(default)]
    pub models: Vec<String>,
}

fn default_api() -> String {
    "chat".into()
}

impl Default for Config {
    fn default() -> Self {
        Self {
            provider: None,
            model: None,
            effort: None,
            reasoning_summary: true,
            bash_timeout_s: 120,
            output_limit: 40_000,
            max_turns: None,
            providers: vec![],
        }
    }
}

impl Config {
    pub fn load() -> anyhow::Result<Self> {
        let path = Paths::get().config_dir.join("config.toml");
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                toml::from_str(&text).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(anyhow::anyhow!("{}: {e}", path.display())),
        }
    }

    /// The user's prompt override, if present.
    pub fn prompt_override() -> Option<String> {
        std::fs::read_to_string(Paths::get().config_dir.join("prompt.md")).ok()
    }
}

/// Standard locations. `ONE_HOME` (if set) puts everything under one directory (useful for tests).
#[derive(Debug, Clone)]
pub struct Paths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
}

impl Paths {
    pub fn get() -> Self {
        if let Ok(home) = std::env::var("ONE_HOME") {
            let h = PathBuf::from(home);
            return Self {
                config_dir: h.join("config"),
                data_dir: h.join("data"),
                cache_dir: h.join("cache"),
            };
        }
        let d = directories::ProjectDirs::from("", "", "one");
        match d {
            Some(d) => Self {
                config_dir: d.config_dir().to_path_buf(),
                data_dir: d.data_dir().to_path_buf(),
                cache_dir: d.cache_dir().to_path_buf(),
            },
            None => {
                let h = PathBuf::from(".one");
                Self {
                    config_dir: h.join("config"),
                    data_dir: h.join("data"),
                    cache_dir: h.join("cache"),
                }
            }
        }
    }

    pub fn sessions_dir(&self) -> PathBuf {
        self.data_dir.join("sessions")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_config_uses_defaults() {
        let c: Config = toml::from_str("model = \"x\"\nbash_timeout_s = 30\n").unwrap();
        assert_eq!(c.model.as_deref(), Some("x"));
        assert_eq!(c.bash_timeout_s, 30);
        assert_eq!(c.output_limit, 40_000);
        assert!(c.reasoning_summary);
    }
}
