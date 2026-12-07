//! `one-providers`: wire-format adapters, the provider registry, and the models.dev catalog.

pub mod anthropic;
pub mod chat;
pub mod common;
pub mod gemini;
pub mod models;
pub mod openai;
pub mod sse;

use chat::Quirks;
use one_auth::AuthStore;
use one_auth::chatgpt::ChatGptAuth;
use one_core::config::{Config, Paths};
use one_core::{ModelInfo, Provider};
use std::sync::Arc;

/// Wire format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Api {
    Responses,
    Anthropic,
    Gemini,
    Chat,
}

impl Api {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "responses" => Some(Api::Responses),
            "anthropic" | "messages" => Some(Api::Anthropic),
            "gemini" | "google" => Some(Api::Gemini),
            "chat" | "openai-compatible" | "chat-completions" => Some(Api::Chat),
            _ => None,
        }
    }

    /// From a models.dev `npm` package name.
    pub fn from_npm(npm: &str) -> Api {
        match npm {
            "@ai-sdk/openai" => Api::Responses,
            "@ai-sdk/anthropic" => Api::Anthropic,
            "@ai-sdk/google" => Api::Gemini,
            _ => Api::Chat,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthKind {
    ApiKey,
    ChatGpt,
}

/// A provider = adapter + base URL + auth + where its models are listed.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderSpec {
    pub id: String,
    pub name: String,
    pub api: Api,
    pub base_url: String,
    pub auth: AuthKind,
    /// Environment variables checked for the key, in order.
    pub key_envs: Vec<String>,
    /// Provider id in models.dev.
    pub catalog_id: String,
    pub quirks: Quirks,
    /// Models route to different APIs per models.dev (OpenCode Zen).
    pub per_model_routing: bool,
    /// Gateway: send the key as a bearer token on every API.
    pub gateway: bool,
}

impl ProviderSpec {
    pub fn key_env(&self) -> Option<&str> {
        self.key_envs.first().map(String::as_str)
    }
}

#[allow(clippy::too_many_arguments)]
fn spec(
    id: &str,
    name: &str,
    api: Api,
    base_url: &str,
    auth: AuthKind,
    key_envs: &[&str],
    catalog_id: &str,
    quirks: Quirks,
) -> ProviderSpec {
    ProviderSpec {
        id: id.into(),
        name: name.into(),
        api,
        base_url: base_url.into(),
        auth,
        key_envs: key_envs.iter().map(|s| s.to_string()).collect(),
        catalog_id: catalog_id.into(),
        quirks,
        per_model_routing: false,
        gateway: false,
    }
}

/// Built-in providers.
pub fn builtin() -> Vec<ProviderSpec> {
    use AuthKind::*;
    let mut v = vec![
        spec(
            "chatgpt",
            "ChatGPT plan",
            Api::Responses,
            "https://api.openai.com/v1",
            ChatGpt,
            &[],
            "openai",
            Quirks::Generic,
        ),
        spec(
            "openai",
            "OpenAI",
            Api::Responses,
            "https://api.openai.com/v1",
            ApiKey,
            &["OPENAI_API_KEY"],
            "openai",
            Quirks::Generic,
        ),
        spec(
            "anthropic",
            "Anthropic",
            Api::Anthropic,
            "https://api.anthropic.com/v1",
            ApiKey,
            &["ANTHROPIC_API_KEY"],
            "anthropic",
            Quirks::Generic,
        ),
        spec(
            "gemini",
            "Google Gemini",
            Api::Gemini,
            "https://generativelanguage.googleapis.com/v1beta",
            ApiKey,
            &[
                "GEMINI_API_KEY",
                "GOOGLE_API_KEY",
                "GOOGLE_GENERATIVE_AI_API_KEY",
            ],
            "google",
            Quirks::Generic,
        ),
        spec(
            "deepseek",
            "DeepSeek",
            Api::Chat,
            "https://api.deepseek.com",
            ApiKey,
            &["DEEPSEEK_API_KEY"],
            "deepseek",
            Quirks::DeepSeek,
        ),
        spec(
            "zai",
            "Z.ai (GLM)",
            Api::Chat,
            "https://api.z.ai/api/paas/v4",
            ApiKey,
            &["ZAI_API_KEY", "ZHIPU_API_KEY"],
            "zai",
            Quirks::Zai,
        ),
        spec(
            "zai-coding",
            "Z.ai GLM Coding Plan",
            Api::Chat,
            "https://api.z.ai/api/coding/paas/v4",
            ApiKey,
            &["ZAI_API_KEY", "ZHIPU_API_KEY"],
            "zai-coding-plan",
            Quirks::Zai,
        ),
        spec(
            "moonshot",
            "Moonshot (Kimi)",
            Api::Chat,
            "https://api.moonshot.ai/v1",
            ApiKey,
            &["MOONSHOT_API_KEY"],
            "moonshotai",
            Quirks::Moonshot,
        ),
        spec(
            "openrouter",
            "OpenRouter",
            Api::Chat,
            "https://openrouter.ai/api/v1",
            ApiKey,
            &["OPENROUTER_API_KEY"],
            "openrouter",
            Quirks::OpenRouter,
        ),
        spec(
            "opencode",
            "OpenCode Zen",
            Api::Chat,
            "https://opencode.ai/inference/openai/v1",
            ApiKey,
            &["OPENCODE_API_KEY"],
            "opencode",
            Quirks::Generic,
        ),
        spec(
            "opencode-go",
            "OpenCode Go",
            Api::Chat,
            "https://opencode.ai/inference/go/openai/v1",
            ApiKey,
            &["OPENCODE_API_KEY"],
            "opencode-go",
            Quirks::OpenCodeGo,
        ),
    ];
    for s in v.iter_mut().filter(|s| s.id.starts_with("opencode")) {
        s.per_model_routing = true;
        s.gateway = true;
    }
    v
}

/// Built-in providers plus the user's `[[providers]]` from config (which override by id).
pub fn all_specs(cfg: &Config) -> Vec<ProviderSpec> {
    let mut specs = builtin();
    for p in &cfg.providers {
        let mut s = spec(
            &p.id,
            &p.id,
            Api::parse(&p.api).unwrap_or(Api::Chat),
            &p.base_url,
            AuthKind::ApiKey,
            &[],
            &p.id,
            Quirks::Generic,
        );
        s.key_envs = p.key_env.iter().cloned().collect();
        match specs.iter_mut().find(|x| x.id == p.id) {
            Some(existing) => *existing = s,
            None => specs.push(s),
        }
    }
    specs
}

pub fn auth_store() -> AuthStore {
    AuthStore::new(Paths::get().config_dir.join("auth.json"))
}

fn api_key(store: &AuthStore, spec: &ProviderSpec) -> Option<String> {
    for env in &spec.key_envs {
        if let Ok(v) = std::env::var(env)
            && !v.trim().is_empty()
        {
            return Some(v);
        }
    }
    // Providers sharing an env var also share a stored key (zai / zai-coding, opencode / opencode-go).
    store.api_key(&spec.id, None).or_else(|| {
        builtin()
            .into_iter()
            .filter(|o| o.id != spec.id && !o.key_envs.is_empty() && o.key_envs == spec.key_envs)
            .find_map(|o| store.api_key(&o.id, None))
    })
}

pub fn has_credentials(store: &AuthStore, spec: &ProviderSpec) -> bool {
    match spec.auth {
        AuthKind::ChatGpt => store
            .load()
            .ok()
            .and_then(|f| f.chatgpt)
            .is_some_and(|c| c.signed_in()),
        AuthKind::ApiKey => api_key(store, spec).is_some(),
    }
}

/// Which provider to use when none is configured: the first one with credentials.
pub fn default_provider(specs: &[ProviderSpec], store: &AuthStore) -> Option<String> {
    specs
        .iter()
        .find(|s| has_credentials(store, s))
        .map(|s| s.id.clone())
}

/// Options for building a provider.
pub struct BuildOptions<'a> {
    pub provider: Option<&'a str>,
    pub model: Option<&'a str>,
}

fn plan_models_cache() -> std::path::PathBuf {
    Paths::get().cache_dir.join("chatgpt-models.json")
}

fn read_plan_cache() -> Option<Vec<openai::PlanModel>> {
    let bytes = std::fs::read(plan_models_cache()).ok()?;
    serde_json::from_slice::<Vec<openai::PlanModel>>(&bytes)
        .ok()
        .filter(|l| !l.is_empty())
}

async fn fetch_plan_models(
    base_url: &str,
    auth: &ChatGptAuth,
) -> anyhow::Result<Vec<openai::PlanModel>> {
    let token = auth.access_token().await?;
    let list = openai::list_plan_models(base_url, &token).await?;
    if let Ok(json) = serde_json::to_vec_pretty(&list) {
        let path = plan_models_cache();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = one_core::store::write_atomic(&path, &json);
    }
    Ok(list)
}

/// The ChatGPT plan's models, with the plan's context windows. The list is large and can take many
/// seconds to download, so by default the cached copy is used at once and refreshed in the
/// background; `fresh` fetches it now (falling back to the cache if that fails).
pub async fn chatgpt_models(
    spec: &ProviderSpec,
    auth: &ChatGptAuth,
    fresh: bool,
) -> anyhow::Result<Vec<openai::PlanModel>> {
    if !fresh && let Some(cached) = read_plan_cache() {
        let base = spec.base_url.clone();
        tokio::spawn(async move {
            let _ = fetch_plan_models(&base, &ChatGptAuth::new(auth_store())).await;
        });
        return Ok(cached);
    }
    match fetch_plan_models(&spec.base_url, auth).await {
        Ok(list) => Ok(list),
        Err(e) => read_plan_cache().ok_or(e),
    }
}

/// Where a given model is served: (api, base url).
pub fn route(
    spec: &ProviderSpec,
    model: Option<&models::ModelEntry>,
    model_id: &str,
) -> (Api, String) {
    if !spec.per_model_routing {
        return (spec.api, spec.base_url.clone());
    }
    let ov = model.and_then(|m| m.provider.as_ref());
    let api = ov
        .and_then(|o| o.npm.as_deref())
        .map(Api::from_npm)
        .unwrap_or_else(|| {
            // Fall back on the model family when models.dev has no override.
            if model_id.starts_with("gpt-") {
                Api::Responses
            } else if model_id.starts_with("claude-") {
                Api::Anthropic
            } else if model_id.starts_with("gemini-") {
                Api::Gemini
            } else {
                Api::Chat
            }
        });
    let base = ov.and_then(|o| o.api.clone()).unwrap_or_else(|| {
        let root = spec
            .base_url
            .split("/inference/")
            .next()
            .unwrap_or("https://opencode.ai");
        let prefix = if spec.id == "opencode-go" {
            "/inference/go"
        } else {
            "/inference"
        };
        match api {
            Api::Responses | Api::Chat => format!("{root}{prefix}/openai/v1"),
            Api::Anthropic => format!("{root}{prefix}/anthropic/v1"),
            Api::Gemini => format!("{root}{prefix}/google/v1beta"),
        }
    });
    (api, base)
}

/// Resolve config + flags into a ready provider.
pub async fn build(
    cfg: &Config,
    opts: BuildOptions<'_>,
    catalog: &models::Catalog,
) -> anyhow::Result<Arc<dyn Provider>> {
    let store = auth_store();
    let specs = all_specs(cfg);
    let id = opts
        .provider
        .map(String::from)
        .or_else(|| cfg.provider.clone())
        .or_else(|| default_provider(&specs, &store))
        .ok_or_else(|| {
            anyhow::anyhow!(
                "no provider is set up. Sign in with `one login chatgpt`, or set an API key (e.g. OPENAI_API_KEY) \
                 or run `one login <provider>`."
            )
        })?;
    let spec = specs
        .iter()
        .find(|s| s.id == id)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "unknown provider `{id}` (known: {})",
                specs
                    .iter()
                    .map(|s| s.id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })?
        .clone();
    let same_as_config =
        cfg.provider.as_deref() == Some(spec.id.as_str()) || opts.provider.is_none();
    let model_flag = opts.model.map(String::from).or_else(|| {
        if same_as_config {
            cfg.model.clone()
        } else {
            None
        }
    });

    if spec.auth == AuthKind::ChatGpt {
        let auth = ChatGptAuth::new(store);
        let plan_list = chatgpt_models(&spec, &auth, false).await;
        let model = match model_flag {
            Some(m) => m,
            None => plan_list
                .as_ref()
                .map_err(|e| anyhow::anyhow!("could not list the ChatGPT plan's models: {e:#}"))?
                .first()
                .map(|m| m.slug.clone())
                .ok_or_else(|| anyhow::anyhow!("the ChatGPT plan lists no models"))?,
        };
        let entry = catalog.find(&spec.catalog_id, &model);
        // Only the plan knows the plan's window; models.dev lists the (larger) API window, so it is
        // not used here. Without plan data the meter shows no window rather than a wrong one.
        let plan_window = plan_list
            .ok()
            .and_then(|l| l.into_iter().find(|m| m.slug == model))
            .and_then(|m| m.context_window);
        let info = ModelInfo {
            provider: spec.id.clone(),
            model: model.clone(),
            context_window: plan_window,
            pricing: None,
            plan: true,
        };
        let reasoning = entry.is_none_or(|e| e.reasoning);
        return Ok(Arc::new(openai::OpenAiResponses::new(
            info,
            &spec.base_url,
            openai::OpenAiAuth::ChatGpt(auth),
            cfg.effort.clone(),
            cfg.reasoning_summary,
            reasoning,
        )));
    }

    let key = api_key(&store, &spec).ok_or_else(|| {
        anyhow::anyhow!(
            "no API key for {}: set {} or run `one login {}`",
            spec.name,
            spec.key_env().unwrap_or("the key"),
            spec.id
        )
    })?;
    let model = match model_flag {
        Some(m) => m,
        None => catalog
            .default_model(&spec.catalog_id)
            .map(|m| m.id.clone())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "no model given for {}; pass --model (see `one models {}`)",
                    spec.id,
                    spec.id
                )
            })?,
    };
    let entry = catalog.find(&spec.catalog_id, &model);
    let info = ModelInfo {
        provider: spec.id.clone(),
        model: model.clone(),
        context_window: entry.and_then(|e| e.context_window()),
        pricing: entry.and_then(|e| e.pricing()),
        plan: false,
    };
    let reasoning = entry.is_none_or(|e| e.reasoning);
    let (api, base) = route(&spec, entry, &model);
    let effort = cfg.effort.clone();
    Ok(match api {
        Api::Responses => Arc::new(openai::OpenAiResponses::new(
            info,
            &base,
            openai::OpenAiAuth::ApiKey(key),
            effort,
            cfg.reasoning_summary,
            reasoning,
        )),
        Api::Anthropic => {
            let max = entry
                .and_then(|e| e.limit)
                .map(|l| l.output)
                .filter(|&o| o > 0)
                .unwrap_or(32_000);
            let mut p = anthropic::AnthropicMessages::new(info, &base, key, effort, reasoning, max);
            p.bearer = spec.gateway;
            Arc::new(p)
        }
        Api::Gemini => {
            let mut p = gemini::Gemini::new(info, &base, key, effort, reasoning);
            p.bearer = spec.gateway;
            Arc::new(p)
        }
        Api::Chat => Arc::new(chat::ChatCompletions::new(
            info,
            &base,
            key,
            spec.quirks,
            effort,
            reasoning,
        )),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zen_routes_per_model() {
        let specs = builtin();
        let zen = specs.iter().find(|s| s.id == "opencode").unwrap();
        let c = models::Catalog::parse(
            r#"{"opencode":{"models":{
              "claude-x":{"id":"claude-x","tool_call":true,"provider":{"npm":"@ai-sdk/anthropic","api":"https://opencode.ai/inference/anthropic/v1"}},
              "kimi":{"id":"kimi","tool_call":true}
            }}}"#,
        )
        .unwrap();
        assert_eq!(
            route(zen, c.model("opencode", "claude-x"), "claude-x"),
            (
                Api::Anthropic,
                "https://opencode.ai/inference/anthropic/v1".into()
            )
        );
        assert_eq!(
            route(zen, c.model("opencode", "kimi"), "kimi"),
            (Api::Chat, "https://opencode.ai/inference/openai/v1".into())
        );
        assert_eq!(
            route(zen, None, "gemini-9"),
            (
                Api::Gemini,
                "https://opencode.ai/inference/google/v1beta".into()
            )
        );
        let deepseek = specs.iter().find(|s| s.id == "deepseek").unwrap();
        assert_eq!(route(deepseek, None, "x").0, Api::Chat);
    }

    #[test]
    fn every_builtin_has_a_catalog_id_and_key_env() {
        for s in builtin() {
            assert!(!s.catalog_id.is_empty());
            assert!(
                s.auth == AuthKind::ChatGpt || !s.key_envs.is_empty(),
                "{}",
                s.id
            );
        }
    }
}
