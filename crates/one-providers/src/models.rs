//! Model catalog from models.dev (`https://models.dev/api.json`), cached in `~/.cache/one/models.json`.

use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const MODELS_DEV_URL: &str = "https://models.dev/api.json";
const MAX_AGE: Duration = Duration::from_secs(24 * 3600);

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Catalog {
    #[serde(flatten)]
    pub providers: BTreeMap<String, ProviderEntry>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ProviderEntry {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub env: Vec<String>,
    #[serde(default)]
    pub api: Option<String>,
    #[serde(default)]
    pub npm: Option<String>,
    #[serde(default)]
    pub models: BTreeMap<String, ModelEntry>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ModelEntry {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub reasoning: bool,
    #[serde(default)]
    pub tool_call: bool,
    #[serde(default)]
    pub attachment: bool,
    #[serde(default)]
    pub release_date: Option<String>,
    #[serde(default)]
    pub cost: Option<Cost>,
    #[serde(default)]
    pub limit: Option<Limit>,
    /// Per-model provider override (e.g. OpenCode Zen routes some models to other APIs).
    #[serde(default)]
    pub provider: Option<ModelProviderOverride>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ModelProviderOverride {
    #[serde(default)]
    pub npm: Option<String>,
    #[serde(default)]
    pub api: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
pub struct Cost {
    #[serde(default)]
    pub input: f64,
    #[serde(default)]
    pub output: f64,
    #[serde(default)]
    pub cache_read: Option<f64>,
    #[serde(default)]
    pub cache_write: Option<f64>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
pub struct Limit {
    #[serde(default)]
    pub context: u64,
    #[serde(default)]
    pub output: u64,
}

impl ModelEntry {
    pub fn pricing(&self) -> Option<one_core::Pricing> {
        self.cost.map(|c| one_core::Pricing {
            input: c.input,
            output: c.output,
            cache_read: c.cache_read,
            cache_write: c.cache_write,
        })
    }

    pub fn context_window(&self) -> Option<u64> {
        self.limit.map(|l| l.context).filter(|&c| c > 0)
    }
}

impl Catalog {
    pub fn parse(text: &str) -> anyhow::Result<Self> {
        Ok(serde_json::from_str(text)?)
    }

    pub fn model(&self, provider: &str, model: &str) -> Option<&ModelEntry> {
        self.providers.get(provider)?.models.get(model)
    }

    /// Look a model up under `provider` first, then anywhere (by id, ignoring a `vendor/` prefix).
    pub fn find(&self, provider: &str, model: &str) -> Option<&ModelEntry> {
        if let Some(m) = self.model(provider, model) {
            return Some(m);
        }
        let bare = model.rsplit('/').next().unwrap_or(model);
        self.providers
            .values()
            .find_map(|p| p.models.get(model).or_else(|| p.models.get(bare)))
    }

    /// The newest tool-calling model of a provider (used when none is configured).
    pub fn default_model(&self, provider: &str) -> Option<&ModelEntry> {
        self.providers
            .get(provider)?
            .models
            .values()
            .filter(|m| m.tool_call)
            .max_by(|a, b| {
                a.release_date
                    .cmp(&b.release_date)
                    .then_with(|| a.id.cmp(&b.id))
            })
    }

    /// Models of a provider that can call tools, newest first.
    pub fn tool_models(&self, provider: &str) -> Vec<&ModelEntry> {
        let mut v: Vec<&ModelEntry> = self
            .providers
            .get(provider)
            .map(|p| p.models.values().filter(|m| m.tool_call).collect())
            .unwrap_or_default();
        v.sort_by(|a, b| {
            b.release_date
                .cmp(&a.release_date)
                .then_with(|| a.id.cmp(&b.id))
        });
        v
    }
}

pub fn cache_path() -> PathBuf {
    one_core::config::Paths::get().cache_dir.join("models.json")
}

fn is_fresh(path: &Path) -> bool {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age < MAX_AGE)
}

/// Load the catalog without making startup wait on the network: any cache is used immediately
/// (a stale one is refreshed in the background for next time); with no cache, fetch briefly.
pub async fn load() -> Catalog {
    let path = cache_path();
    if let Some(c) = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| Catalog::parse(&t).ok())
    {
        if !is_fresh(&path) {
            tokio::spawn(async move {
                let _ = refresh(&path, Duration::from_secs(30)).await;
            });
        }
        return c;
    }
    refresh(&path, Duration::from_secs(4))
        .await
        .unwrap_or_default()
}

/// Fetch models.dev now and write the cache.
pub async fn refresh(path: &Path, timeout: Duration) -> anyhow::Result<Catalog> {
    let text = crate::common::http_client()
        .get(MODELS_DEV_URL)
        .timeout(timeout)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    let catalog = Catalog::parse(&text)?;
    one_core::store::write_atomic(path, text.as_bytes())?;
    Ok(catalog)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
      "openai": {"id":"openai","name":"OpenAI","env":["OPENAI_API_KEY"],"models":{
        "gpt-old":{"id":"gpt-old","name":"Old","tool_call":true,"reasoning":false,"release_date":"2024-01-01",
                   "cost":{"input":1,"output":2},"limit":{"context":128000,"output":4096}},
        "gpt-new":{"id":"gpt-new","name":"New","tool_call":true,"reasoning":true,"release_date":"2026-06-01",
                   "cost":{"input":1.25,"output":10,"cache_read":0.125},"limit":{"context":400000,"output":128000}},
        "embed":{"id":"embed","name":"E","tool_call":false,"release_date":"2026-09-01"}
      }},
      "openrouter": {"id":"openrouter","models":{"openai/gpt-x":{"id":"openai/gpt-x","tool_call":true}}}
    }"#;

    #[test]
    fn parses_and_queries() {
        let c = Catalog::parse(SAMPLE).unwrap();
        let m = c.model("openai", "gpt-new").unwrap();
        assert_eq!(m.context_window(), Some(400_000));
        assert_eq!(m.pricing().unwrap().cache_read, Some(0.125));
        assert_eq!(c.default_model("openai").unwrap().id, "gpt-new");
        assert_eq!(c.tool_models("openai").len(), 2);
        assert!(c.find("chatgpt", "gpt-new").is_some());
        assert!(c.find("x", "openai/gpt-old").is_some());
    }
}
