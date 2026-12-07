//! `one-providers`: wire-format adapters, the provider registry, and the models.dev catalog.

pub mod common;
pub mod models;
pub mod openai;
pub mod sse;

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
            "gemini" => Some(Api::Gemini),
            "chat" | "openai-compatible" | "chat-completions" => Some(Api::Chat),
            _ => None,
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
    pub key_env: Option<String>,
    /// Provider id in models.dev.
    pub catalog_id: String,
}

fn spec(id: &str, name: &str, api: Api, base_url: &str, auth: AuthKind, key_env: Option<&str>, catalog_id: &str) -> ProviderSpec {
    ProviderSpec {
        id: id.into(),
        name: name.into(),
        api,
        base_url: base_url.into(),
        auth,
        key_env: key_env.map(String::from),
        catalog_id: catalog_id.into(),
    }
}

/// Built-in providers.
pub fn builtin() -> Vec<ProviderSpec> {
    vec![
        spec("chatgpt", "ChatGPT plan", Api::Responses, "https://api.openai.com/v1", AuthKind::ChatGpt, None, "openai"),
        spec("openai", "OpenAI", Api::Responses, "https://api.openai.com/v1", AuthKind::ApiKey, Some("OPENAI_API_KEY"), "openai"),
    ]
}

/// Built-in providers plus the user's `[[providers]]` from config (which override by id).
pub fn all_specs(cfg: &Config) -> Vec<ProviderSpec> {
    let mut specs = builtin();
    for p in &cfg.providers {
        let s = ProviderSpec {
            id: p.id.clone(),
            name: p.id.clone(),
            api: Api::parse(&p.api).unwrap_or(Api::Chat),
            base_url: p.base_url.clone(),
            auth: AuthKind::ApiKey,
            key_env: p.key_env.clone(),
            catalog_id: p.id.clone(),
        };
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

/// Which provider to use when none is configured: the first one with credentials.
pub fn default_provider(specs: &[ProviderSpec], store: &AuthStore) -> Option<String> {
    let chatgpt_ok = store.load().ok().and_then(|f| f.chatgpt).is_some_and(|c| c.signed_in());
    specs
        .iter()
        .find(|s| match s.auth {
            AuthKind::ChatGpt => chatgpt_ok,
            AuthKind::ApiKey => store.api_key(&s.id, s.key_env.as_deref()).is_some(),
        })
        .map(|s| s.id.clone())
}

/// Options for building a provider.
pub struct BuildOptions<'a> {
    pub provider: Option<&'a str>,
    pub model: Option<&'a str>,
}

/// Resolve config + flags into a ready provider.
pub async fn build(cfg: &Config, opts: BuildOptions<'_>, catalog: &models::Catalog) -> anyhow::Result<Arc<dyn Provider>> {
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
        .ok_or_else(|| anyhow::anyhow!("unknown provider `{id}` (known: {})", specs.iter().map(|s| s.id.as_str()).collect::<Vec<_>>().join(", ")))?
        .clone();
    let model_flag = opts.model.map(String::from).or_else(|| if cfg.provider.as_deref() == Some(&spec.id) || opts.provider.is_none() { cfg.model.clone() } else { None });

    match spec.auth {
        AuthKind::ChatGpt => {
            let auth = ChatGptAuth::new(store);
            let model = match model_flag {
                Some(m) => m,
                None => {
                    let token = auth.access_token().await?;
                    let list = openai::list_plan_models(&spec.base_url, &token).await?;
                    list.first().map(|m| m.slug.clone()).ok_or_else(|| anyhow::anyhow!("the ChatGPT plan lists no models"))?
                }
            };
            let entry = catalog.find(&spec.catalog_id, &model);
            let info = ModelInfo {
                provider: spec.id.clone(),
                model: model.clone(),
                context_window: entry.and_then(|e| e.context_window()),
                pricing: None,
                plan: true,
            };
            let reasoning = entry.is_none_or(|e| e.reasoning);
            Ok(Arc::new(openai::OpenAiResponses::new(
                info,
                &spec.base_url,
                openai::OpenAiAuth::ChatGpt(auth),
                cfg.effort.clone(),
                cfg.reasoning_summary,
                reasoning,
            )))
        }
        AuthKind::ApiKey => {
            let key = store.api_key(&spec.id, spec.key_env.as_deref()).ok_or_else(|| {
                anyhow::anyhow!(
                    "no API key for {}: set {} or run `one login {}`",
                    spec.name,
                    spec.key_env.as_deref().unwrap_or("the key"),
                    spec.id
                )
            })?;
            let model = match model_flag {
                Some(m) => m,
                None => catalog
                    .default_model(&spec.catalog_id)
                    .map(|m| m.id.clone())
                    .ok_or_else(|| anyhow::anyhow!("no model given for {}; pass --model", spec.id))?,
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
            match spec.api {
                Api::Responses => Ok(Arc::new(openai::OpenAiResponses::new(
                    info,
                    &spec.base_url,
                    openai::OpenAiAuth::ApiKey(key),
                    cfg.effort.clone(),
                    cfg.reasoning_summary,
                    reasoning,
                ))),
                other => anyhow::bail!("the {other:?} adapter is not implemented yet"),
            }
        }
    }
}
