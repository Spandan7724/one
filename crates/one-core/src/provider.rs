//! What the engine needs from a model provider. Wire formats live in `one-providers`.

use crate::transcript::Item;
use async_trait::async_trait;

/// Static facts about the active provider/model, used by the meter and the UI.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelInfo {
    /// Provider id, e.g. "openai", "chatgpt", "anthropic".
    pub provider: String,
    pub model: String,
    /// Context window in tokens, if known.
    pub context_window: Option<u64>,
    /// USD per million tokens, if known.
    pub pricing: Option<Pricing>,
    /// Billed through a subscription plan (cost is shown as "plan").
    pub plan: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Pricing {
    pub input: f64,
    pub output: f64,
    pub cache_read: Option<f64>,
    pub cache_write: Option<f64>,
}

impl Pricing {
    pub fn cost(&self, u: &Usage) -> f64 {
        let uncached = u
            .input_tokens
            .saturating_sub(u.cached_tokens + u.cache_write_tokens);
        let cached_rate = self.cache_read.unwrap_or(self.input);
        let write_rate = self.cache_write.unwrap_or(self.input);
        (uncached as f64 * self.input
            + u.cached_tokens as f64 * cached_rate
            + u.cache_write_tokens as f64 * write_rate
            + u.output_tokens as f64 * self.output)
            / 1_000_000.0
    }
}

/// Token usage for one model call. `input_tokens` includes cached tokens.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Usage {
    pub input_tokens: u64,
    pub cached_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
}

/// Everything sent on one call.
pub struct ModelRequest<'a> {
    pub system: &'a str,
    pub items: &'a [Item],
    /// Stable per session (used as a prompt-cache key where supported).
    pub session_id: &'a str,
    pub tool: &'a ToolSpec,
}

/// The single tool, described in provider-neutral terms.
#[derive(Debug, Clone)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// JSON Schema for the arguments.
    pub parameters: serde_json::Value,
}

/// Incremental output, for live display.
#[derive(Debug, Clone, PartialEq)]
pub enum Delta {
    Text(String),
    Reasoning(String),
    /// A tool call began (id, may be empty until known).
    CallStarted {
        id: String,
    },
    /// Raw argument JSON fragment.
    CallArgs {
        id: String,
        fragment: String,
    },
}

/// The result of a completed call: new transcript items (reasoning, assistant) and usage.
#[derive(Debug, Clone, Default)]
pub struct ModelResponse {
    pub items: Vec<Item>,
    pub usage: Usage,
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum ProviderError {
    /// The request itself was rejected (HTTP 400/422). Message from the API.
    #[error("request rejected: {message}")]
    Rejected { message: String },
    #[error("authentication failed: {0}")]
    Auth(String),
    #[error("rate limited: {message}")]
    RateLimited {
        message: String,
        retry_after_s: Option<u64>,
    },
    /// Network errors, 5xx, overloaded: worth retrying.
    #[error("temporary error: {0}")]
    Transient(String),
    #[error("{0}")]
    Other(String),
}

impl ProviderError {
    /// Does the rejection look like it is about reasoning blobs / signatures?
    pub fn mentions_reasoning(&self) -> bool {
        match self {
            ProviderError::Rejected { message } => {
                let m = message.to_lowercase();
                ["reasoning", "encrypted", "signature", "thinking", "thought"]
                    .iter()
                    .any(|k| m.contains(k))
            }
            _ => false,
        }
    }

    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            ProviderError::Transient(_) | ProviderError::RateLimited { .. }
        )
    }
}

#[async_trait]
pub trait Provider: Send + Sync {
    fn info(&self) -> ModelInfo;

    /// Stream one model call. `on_delta` gets incremental output; the full result is returned.
    async fn stream(
        &self,
        req: &ModelRequest<'_>,
        on_delta: &mut (dyn FnMut(Delta) + Send),
    ) -> Result<ModelResponse, ProviderError>;
}
