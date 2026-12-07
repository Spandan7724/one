//! OpenAI Responses API (`POST /v1/responses`, SSE). Used with an API key or a ChatGPT plan token.

use crate::common::{self, call_arguments, call_from_arguments};
use crate::sse;
use async_trait::async_trait;
use futures::StreamExt;
use one_auth::chatgpt::ChatGptAuth;
use one_core::{
    Delta, Item, ModelInfo, ModelRequest, ModelResponse, Opaque, Provider, ProviderError, Usage,
};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};

/// Marker for reasoning blobs this adapter can send back.
pub const OPAQUE_PROVIDER: &str = "openai";

#[derive(Clone)]
pub enum OpenAiAuth {
    ApiKey(String),
    ChatGpt(ChatGptAuth),
}

pub struct OpenAiResponses {
    pub info: ModelInfo,
    pub base_url: String,
    pub auth: OpenAiAuth,
    pub effort: Option<String>,
    pub reasoning_summary: bool,
    /// Whether to send the `reasoning` parameter (turned off if the model rejects it).
    reasoning_param: AtomicBool,
    /// Whether to send `prompt_cache_options` (turned off if the endpoint rejects it).
    cache_options: AtomicBool,
    client: reqwest::Client,
}

impl OpenAiResponses {
    pub fn new(
        info: ModelInfo,
        base_url: &str,
        auth: OpenAiAuth,
        effort: Option<String>,
        reasoning_summary: bool,
        reasoning: bool,
    ) -> Self {
        let api_key = matches!(auth, OpenAiAuth::ApiKey(_));
        Self {
            info,
            base_url: base_url.trim_end_matches('/').to_string(),
            auth,
            effort,
            reasoning_summary,
            reasoning_param: AtomicBool::new(reasoning),
            // The ChatGPT plan endpoint rejects `prompt_cache_options` (and reports no caching at all).
            cache_options: AtomicBool::new(api_key),
            client: common::http_client(),
        }
    }

    pub fn build_body(&self, req: &ModelRequest<'_>) -> Value {
        // The system prompt goes first in `input` as a developer message rather than in `instructions`:
        // on current models `instructions` is placed after the input and never cached, while a leading
        // developer message is part of the cacheable prefix.
        let mut input = vec![json!({
            "role": "developer",
            "content": [{"type": "input_text", "text": req.system}],
        })];
        input.extend(build_input(req.items));
        let mut body = json!({
            "model": self.info.model,
            "input": input,
            "tools": [{
                "type": "function",
                "name": req.tool.name,
                "description": req.tool.description,
                "parameters": req.tool.parameters,
                "strict": false,
            }],
            "tool_choice": "auto",
            "parallel_tool_calls": true,
            "store": false,
            "stream": true,
            "prompt_cache_key": req.session_id,
        });
        if self.cache_options.load(Ordering::Relaxed) {
            body["prompt_cache_options"] = json!({"mode": "implicit"});
        }
        if self.reasoning_param.load(Ordering::Relaxed) {
            let mut r = serde_json::Map::new();
            if let Some(e) = &self.effort {
                r.insert("effort".into(), json!(e));
            }
            if self.reasoning_summary {
                r.insert("summary".into(), json!("auto"));
            }
            body["reasoning"] = Value::Object(r);
            body["include"] = json!(["reasoning.encrypted_content"]);
        }
        body
    }

    async fn bearer(&self, force_refresh: bool) -> Result<String, ProviderError> {
        match &self.auth {
            OpenAiAuth::ApiKey(k) => Ok(k.clone()),
            OpenAiAuth::ChatGpt(a) => {
                let r = if force_refresh {
                    a.force_refresh().await
                } else {
                    a.access_token().await
                };
                r.map_err(|e| ProviderError::Auth(e.to_string()))
            }
        }
    }

    async fn send(&self, body: &Value) -> Result<reqwest::Response, ProviderError> {
        let mut refreshed = false;
        loop {
            let token = self.bearer(refreshed).await?;
            let resp = self
                .client
                .post(format!("{}/responses", self.base_url))
                .bearer_auth(token)
                .header("Accept", "text/event-stream")
                .json(body)
                .send()
                .await
                .map_err(common::network_error)?;
            let status = resp.status().as_u16();
            if resp.status().is_success() {
                return Ok(resp);
            }
            let retry_after = common::retry_after(resp.headers());
            let text = resp.text().await.unwrap_or_default();
            if status == 401 && !refreshed && matches!(self.auth, OpenAiAuth::ChatGpt(_)) {
                refreshed = true;
                continue;
            }
            return Err(explain(common::classify_http(status, &text, retry_after)));
        }
    }
}

/// Make plan-specific errors actionable.
fn explain(e: ProviderError) -> ProviderError {
    let hint = |m: &str| -> Option<&'static str> {
        if m.contains("subscription_sharing_usage_limit_exceeded") {
            Some(
                "ChatGPT plan usage limit reached (shared across apps); wait for it to reset or use an API key",
            )
        } else if m.contains("subscription_sharing_user_not_eligible") {
            Some("this ChatGPT account is not eligible for plan usage in other apps")
        } else if m.contains("chatpass_v2_scope_not_authorized")
            || m.contains("subscription_sharing_invalid_user")
        {
            Some("plan usage was not authorized; run `one login chatgpt` again")
        } else {
            None
        }
    };
    match e {
        ProviderError::Other(m) | ProviderError::Auth(m) if hint(&m).is_some() => {
            ProviderError::Other(format!("{} [{m}]", hint(&m).unwrap()))
        }
        other => other,
    }
}

/// Map our transcript to Responses `input` items.
pub fn build_input(items: &[Item]) -> Vec<Value> {
    let mut out = Vec::new();
    for item in items {
        match item {
            Item::User { text, images, .. } => {
                if images.is_empty() {
                    out.push(json!({"role": "user", "content": text}));
                } else {
                    let mut content = vec![];
                    if !text.is_empty() {
                        content.push(json!({"type": "input_text", "text": text}));
                    }
                    for img in images {
                        match common::load_image(&img.path) {
                            Ok((mime, data)) => content.push(json!({
                                "type": "input_image",
                                "image_url": format!("data:{mime};base64,{data}"),
                            })),
                            Err(e) => content.push(json!({"type": "input_text", "text": format!("[image not loaded: {e}]")})),
                        }
                    }
                    out.push(json!({"role": "user", "content": content}));
                }
            }
            Item::Assistant { text, calls, .. } => {
                if !text.is_empty() {
                    out.push(json!({
                        "type": "message",
                        "role": "assistant",
                        "content": [{"type": "output_text", "text": text}],
                    }));
                }
                for c in calls {
                    out.push(json!({
                        "type": "function_call",
                        "call_id": c.id,
                        "name": "bash",
                        "arguments": call_arguments(c).to_string(),
                    }));
                }
            }
            Item::Reasoning {
                summary, opaque, ..
            } => {
                // Only blobs from this API family can be sent back; others are skipped.
                let Some(o) = opaque.as_ref().filter(|o| o.provider == OPAQUE_PROVIDER) else {
                    continue;
                };
                let Some(enc) = o.data.as_str() else { continue };
                let summary: Vec<Value> = if summary.is_empty() {
                    vec![]
                } else {
                    vec![json!({"type": "summary_text", "text": summary})]
                };
                out.push(
                    json!({"type": "reasoning", "summary": summary, "encrypted_content": enc}),
                );
            }
            Item::Tool { call_id, text, .. } => {
                out.push(
                    json!({"type": "function_call_output", "call_id": call_id, "output": text}),
                );
            }
            Item::Note { text, .. } => {
                out.push(json!({"role": "developer", "content": text}));
            }
        }
    }
    out
}

/// Accumulates a streamed response.
#[derive(Default)]
pub struct StreamState {
    reasoning: Vec<Item>,
    text: String,
    calls: Vec<one_core::Call>,
    usage: Usage,
    done: bool,
    model: String,
    saw_summary_part: bool,
}

impl StreamState {
    pub fn new(model: &str) -> Self {
        Self {
            model: model.into(),
            ..Default::default()
        }
    }

    /// Handle one event. Returns an error for failure events.
    pub fn handle(
        &mut self,
        ev: &Value,
        on_delta: &mut (dyn FnMut(Delta) + Send),
    ) -> Result<(), ProviderError> {
        let ty = ev.get("type").and_then(Value::as_str).unwrap_or("");
        match ty {
            "response.output_text.delta" => {
                if let Some(d) = ev.get("delta").and_then(Value::as_str) {
                    on_delta(Delta::Text(d.to_string()));
                }
            }
            "response.reasoning_summary_part.added" => {
                if self.saw_summary_part {
                    on_delta(Delta::Reasoning("\n\n".into()));
                }
                self.saw_summary_part = true;
            }
            "response.reasoning_summary_text.delta" => {
                if let Some(d) = ev.get("delta").and_then(Value::as_str) {
                    on_delta(Delta::Reasoning(d.to_string()));
                }
            }
            "response.output_item.added" => {
                let item = &ev["item"];
                if item.get("type").and_then(Value::as_str) == Some("function_call") {
                    let id = item
                        .get("call_id")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    on_delta(Delta::CallStarted { id: id.to_string() });
                }
            }
            "response.function_call_arguments.delta" => {
                if let Some(d) = ev.get("delta").and_then(Value::as_str) {
                    let id = ev
                        .get("item_id")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    on_delta(Delta::CallArgs {
                        id: id.to_string(),
                        fragment: d.to_string(),
                    });
                }
            }
            "response.output_item.done" => self.add_output_item(&ev["item"]),
            "response.completed" | "response.incomplete" => {
                let resp = &ev["response"];
                // If no per-item events arrived, take the items from the final response.
                if self.reasoning.is_empty()
                    && self.text.is_empty()
                    && self.calls.is_empty()
                    && let Some(output) = resp.get("output").and_then(Value::as_array)
                {
                    for item in output {
                        self.add_output_item(item);
                    }
                }
                self.usage = parse_usage(&resp["usage"]);
                if ty == "response.incomplete" {
                    let reason = resp["incomplete_details"]["reason"]
                        .as_str()
                        .unwrap_or("unknown");
                    if !self.text.is_empty() {
                        self.text.push('\n');
                    }
                    self.text
                        .push_str(&format!("[response incomplete: {reason}]"));
                }
                self.done = true;
            }
            "response.failed" => {
                let err = &ev["response"]["error"];
                return Err(failure(err));
            }
            "error" => return Err(failure(ev)),
            _ => {}
        }
        Ok(())
    }

    fn add_output_item(&mut self, item: &Value) {
        match item.get("type").and_then(Value::as_str) {
            Some("message") => {
                for part in item["content"].as_array().into_iter().flatten() {
                    let t = part
                        .get("text")
                        .or_else(|| part.get("refusal"))
                        .and_then(Value::as_str);
                    if let Some(t) = t {
                        self.text.push_str(t);
                    }
                }
            }
            Some("function_call") => {
                let id = item
                    .get("call_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let args = item
                    .get("arguments")
                    .and_then(Value::as_str)
                    .unwrap_or("{}");
                self.calls.push(call_from_arguments(id, args));
            }
            Some("reasoning") => {
                let summary: Vec<&str> = item["summary"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|s| s.get("text").and_then(Value::as_str))
                    .collect();
                let opaque = item
                    .get("encrypted_content")
                    .and_then(Value::as_str)
                    .map(|enc| Opaque {
                        provider: OPAQUE_PROVIDER.into(),
                        model: self.model.clone(),
                        data: Value::String(enc.to_string()),
                    });
                if opaque.is_some() || !summary.is_empty() {
                    self.reasoning.push(Item::Reasoning {
                        id: None,
                        summary: summary.join("\n\n"),
                        opaque,
                    });
                }
            }
            _ => {}
        }
    }

    pub fn is_done(&self) -> bool {
        self.done
    }

    pub fn finish(self) -> ModelResponse {
        let mut items = self.reasoning;
        if !self.text.is_empty() || !self.calls.is_empty() {
            items.push(Item::assistant(self.text, self.calls));
        }
        ModelResponse {
            items,
            usage: self.usage,
        }
    }
}

fn failure(err: &Value) -> ProviderError {
    let code = err.get("code").and_then(Value::as_str).unwrap_or("");
    let message = err
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("response failed");
    let msg = if code.is_empty() {
        message.to_string()
    } else {
        format!("{message} ({code})")
    };
    match code {
        "rate_limit_exceeded" => ProviderError::RateLimited {
            message: msg,
            retry_after_s: None,
        },
        "server_error" | "server_is_overloaded" | "slow_down" => ProviderError::Transient(msg),
        "invalid_prompt" | "context_length_exceeded" | "invalid_request_error" => {
            ProviderError::Rejected { message: msg }
        }
        c if c.starts_with("subscription_sharing") => explain(ProviderError::Other(msg)),
        _ if err.get("type").and_then(Value::as_str) == Some("invalid_request_error") => {
            ProviderError::Rejected { message: msg }
        }
        _ => ProviderError::Other(msg),
    }
}

pub fn parse_usage(u: &Value) -> Usage {
    let n = |v: &Value| v.as_u64().unwrap_or(0);
    Usage {
        input_tokens: n(&u["input_tokens"]),
        cached_tokens: n(&u["input_tokens_details"]["cached_tokens"]),
        cache_write_tokens: n(&u["input_tokens_details"]["cache_write_tokens"]),
        output_tokens: n(&u["output_tokens"]),
        reasoning_tokens: n(&u["output_tokens_details"]["reasoning_tokens"]),
    }
}

#[async_trait]
impl Provider for OpenAiResponses {
    fn info(&self) -> ModelInfo {
        self.info.clone()
    }

    async fn stream(
        &self,
        req: &ModelRequest<'_>,
        on_delta: &mut (dyn FnMut(Delta) + Send),
    ) -> Result<ModelResponse, ProviderError> {
        let mut retried_without_reasoning = false;
        let mut retried_without_cache_options = false;
        let resp = loop {
            let body = self.build_body(req);
            match self.send(&body).await {
                Err(ProviderError::Rejected { message })
                    if !retried_without_reasoning
                        && self.reasoning_param.load(Ordering::Relaxed)
                        && is_reasoning_param_error(&message) =>
                {
                    // The model does not take the reasoning parameter: drop it for this session.
                    self.reasoning_param.store(false, Ordering::Relaxed);
                    retried_without_reasoning = true;
                }
                Err(ProviderError::Rejected { message })
                    if !retried_without_cache_options
                        && self.cache_options.load(Ordering::Relaxed)
                        && message.contains("prompt_cache_options") =>
                {
                    // Older endpoint or model: caching is still automatic without the option.
                    self.cache_options.store(false, Ordering::Relaxed);
                    retried_without_cache_options = true;
                }
                other => break other?,
            }
        };
        let mut state = StreamState::new(&self.info.model);
        let mut events = std::pin::pin!(sse::events(resp.bytes_stream()));
        while let Some(ev) = events.next().await {
            let ev = ev.map_err(common::network_error)?;
            if ev.data == "[DONE]" {
                break;
            }
            let Ok(v) = serde_json::from_str::<Value>(&ev.data) else {
                continue;
            };
            state.handle(&v, on_delta)?;
            if state.is_done() {
                break;
            }
        }
        if !state.is_done() {
            return Err(ProviderError::Transient(
                "the stream ended before the response completed".into(),
            ));
        }
        Ok(state.finish())
    }
}

fn is_reasoning_param_error(message: &str) -> bool {
    let m = message.to_lowercase();
    (m.contains("reasoning.effort")
        || m.contains("reasoning.summary")
        || m.contains("'reasoning'")
        || m.contains("reasoning is not supported"))
        && (m.contains("unsupported") || m.contains("not supported"))
}

/// A model listed for a ChatGPT plan account.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PlanModel {
    pub slug: String,
    pub display_name: String,
    /// The window the plan allows for this model (can be smaller than the API's).
    pub context_window: Option<u64>,
}

/// `GET /v1/models` with a plan token: keep entries with `visibility == "list"`.
pub async fn list_plan_models(base_url: &str, token: &str) -> anyhow::Result<Vec<PlanModel>> {
    let v: Value = common::http_client()
        .get(format!("{}/models", base_url.trim_end_matches('/')))
        .bearer_auth(token)
        .timeout(std::time::Duration::from_secs(60))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(parse_plan_models(&v))
}

pub fn parse_plan_models(v: &Value) -> Vec<PlanModel> {
    let list = v
        .get("models")
        .or_else(|| v.get("data"))
        .and_then(Value::as_array);
    list.into_iter()
        .flatten()
        .filter(|m| {
            m.get("visibility")
                .and_then(Value::as_str)
                .is_none_or(|v| v == "list")
        })
        .filter(|m| m.get("supported_in_api").and_then(Value::as_bool) != Some(false))
        .filter_map(|m| {
            let slug = m
                .get("slug")
                .or_else(|| m.get("id"))
                .and_then(Value::as_str)?
                .to_string();
            let display_name = m
                .get("display_name")
                .and_then(Value::as_str)
                .unwrap_or(&slug)
                .to_string();
            let positive = |k: &str| m.get(k).and_then(Value::as_u64).filter(|&n| n > 0);
            let context_window =
                positive("context_window").or_else(|| positive("max_context_window"));
            Some(PlanModel {
                slug,
                display_name,
                context_window,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use one_core::{Call, ImageRef, ToolSpec};

    fn provider() -> OpenAiResponses {
        let info = ModelInfo {
            provider: "openai".into(),
            model: "gpt-test".into(),
            context_window: None,
            pricing: None,
            plan: false,
        };
        OpenAiResponses::new(
            info,
            "https://api.openai.com/v1/",
            OpenAiAuth::ApiKey("k".into()),
            Some("high".into()),
            true,
            true,
        )
    }

    fn tool() -> ToolSpec {
        one_core::prompt::bash_tool(120)
    }

    #[test]
    fn request_body() {
        let call = Call {
            id: "c1".into(),
            command: "ls".into(),
            timeout_s: Some(5),
            description: None,
        };
        let items = vec![
            Item::user("hi"),
            Item::Reasoning {
                id: Some(2),
                summary: "plan".into(),
                opaque: Some(Opaque {
                    provider: "openai".into(),
                    model: "gpt-test".into(),
                    data: json!("ENC"),
                }),
            },
            Item::Reasoning {
                id: Some(3),
                summary: "other".into(),
                opaque: Some(Opaque {
                    provider: "anthropic".into(),
                    model: "c".into(),
                    data: json!("SIG"),
                }),
            },
            Item::assistant("looking", vec![call]),
            Item::tool("c1", "a\n[exit 0, 0.1s]"),
            Item::note("[one] turn 1"),
        ];
        let t = tool();
        let req = ModelRequest {
            system: "SYS",
            items: &items,
            session_id: "sess",
            tool: &t,
        };
        let body = provider().build_body(&req);
        assert_eq!(body["model"], "gpt-test");
        assert!(body.get("instructions").is_none());
        assert_eq!(body["input"][0]["role"], "developer");
        assert_eq!(body["input"][0]["content"][0]["text"], "SYS");
        assert_eq!(body["prompt_cache_options"], json!({"mode": "implicit"}));
        assert_eq!(body["store"], false);
        assert_eq!(body["stream"], true);
        assert_eq!(body["prompt_cache_key"], "sess");
        assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
        assert_eq!(
            body["reasoning"],
            json!({"effort": "high", "summary": "auto"})
        );
        assert_eq!(body["tools"][0]["name"], "bash");
        assert_eq!(body["tools"][0]["type"], "function");
        let input = &body["input"].as_array().unwrap()[1..];
        assert_eq!(
            input,
            &[
                json!({"role":"user","content":"hi"}),
                json!({"type":"reasoning","summary":[{"type":"summary_text","text":"plan"}],"encrypted_content":"ENC"}),
                json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"looking"}]}),
                json!({"type":"function_call","call_id":"c1","name":"bash","arguments":"{\"command\":\"ls\",\"timeout_s\":5}"}),
                json!({"type":"function_call_output","call_id":"c1","output":"a\n[exit 0, 0.1s]"}),
                json!({"role":"developer","content":"[one] turn 1"}),
            ][..]
        );
    }

    #[test]
    fn image_input() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("x.png");
        std::fs::write(&p, b"\x89PNGdata").unwrap();
        let items = vec![Item::User {
            id: None,
            text: "see".into(),
            images: vec![ImageRef {
                path: p.display().to_string(),
            }],
        }];
        let input = build_input(&items);
        assert_eq!(input[0]["content"][1]["type"], "input_image");
        assert!(
            input[0]["content"][1]["image_url"]
                .as_str()
                .unwrap()
                .starts_with("data:image/png;base64,")
        );
    }

    #[test]
    fn no_reasoning_param_when_disabled() {
        let p = provider();
        p.reasoning_param.store(false, Ordering::Relaxed);
        let t = tool();
        let body = p.build_body(&ModelRequest {
            system: "",
            items: &[],
            session_id: "s",
            tool: &t,
        });
        assert!(body.get("reasoning").is_none());
        assert!(body.get("include").is_none());
    }

    fn run_fixture(text: &str) -> (Result<ModelResponse, ProviderError>, Vec<Delta>) {
        let mut parser = sse::SseParser::default();
        let mut evs = parser.push(text.as_bytes());
        evs.extend(parser.finish());
        let mut deltas = vec![];
        let mut state = StreamState::new("gpt-test");
        let mut sink = |d: Delta| deltas.push(d);
        for ev in evs {
            let v: Value = serde_json::from_str(&ev.data).unwrap();
            if let Err(e) = state.handle(&v, &mut sink) {
                return (Err(e), deltas);
            }
        }
        assert!(state.is_done());
        (Ok(state.finish()), deltas)
    }

    #[test]
    fn parses_stream_with_reasoning_text_and_call() {
        let (resp, deltas) = run_fixture(include_str!("../fixtures/openai_responses_call.sse"));
        let resp = resp.unwrap();
        assert_eq!(resp.items.len(), 2);
        match &resp.items[0] {
            Item::Reasoning {
                summary, opaque, ..
            } => {
                assert_eq!(
                    summary,
                    "**Inspecting files**\n\nI will list the directory."
                );
                let o = opaque.as_ref().unwrap();
                assert_eq!(o.provider, "openai");
                assert_eq!(o.data, json!("gAAAAB-encrypted"));
            }
            other => panic!("{other:?}"),
        }
        match &resp.items[1] {
            Item::Assistant { text, calls, .. } => {
                assert_eq!(text, "Let me look.");
                assert_eq!(calls[0].id, "call_abc");
                assert_eq!(calls[0].command, "ls -la");
                assert_eq!(calls[0].description.as_deref(), Some("List files"));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            resp.usage,
            Usage {
                input_tokens: 1200,
                cached_tokens: 1024,
                cache_write_tokens: 0,
                output_tokens: 80,
                reasoning_tokens: 40
            }
        );
        assert!(deltas.contains(&Delta::Text("Let me ".into())));
        assert!(deltas.contains(&Delta::Reasoning("\n\n".into())));
        assert!(
            deltas
                .iter()
                .any(|d| matches!(d, Delta::CallStarted { id } if id == "call_abc"))
        );
    }

    /// Recorded from the ChatGPT plan endpoint (sanitized: echoed instructions, tools and moderation metadata removed).
    #[test]
    fn live_plan_stream_with_call() {
        let (resp, deltas) = run_fixture(include_str!("../fixtures/live_chatgpt_call.sse"));
        let resp = resp.unwrap();
        let call = resp
            .items
            .iter()
            .find_map(|i| match i {
                Item::Assistant { calls, .. } => calls.first().cloned(),
                _ => None,
            })
            .unwrap();
        assert!(call.id.starts_with("call_"));
        assert!(call.command.starts_with("printf 'First 3 lines"));
        assert_eq!(
            call.description.as_deref(),
            Some("Show the first and last three lines")
        );
        assert_eq!(resp.usage.input_tokens, 542);
        assert_eq!(resp.usage.output_tokens, 60);
        assert!(deltas.iter().any(|d| matches!(d, Delta::CallArgs { .. })));
    }

    #[test]
    fn live_plan_stream_with_text() {
        let (resp, deltas) = run_fixture(include_str!("../fixtures/live_chatgpt_text.sse"));
        let resp = resp.unwrap();
        let text = resp
            .items
            .iter()
            .find_map(|i| match i {
                Item::Assistant { text, calls, .. } if calls.is_empty() => Some(text.clone()),
                _ => None,
            })
            .unwrap();
        assert!(text.contains("1,084 lines contain the digit"));
        let streamed: String = deltas
            .iter()
            .filter_map(|d| match d {
                Delta::Text(t) => Some(t.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(streamed, text);
        assert_eq!(resp.usage.input_tokens, 1211);
    }

    #[test]
    fn parses_failed_stream() {
        let (resp, _) = run_fixture(include_str!("../fixtures/openai_responses_failed.sse"));
        match resp {
            Err(ProviderError::RateLimited { message, .. }) => {
                assert!(message.contains("Rate limit"))
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn plan_model_list() {
        // Shape as returned by the plan endpoint (trimmed).
        let v = json!({"models":[
            {"slug":"gpt-a","display_name":"GPT A","visibility":"list","supported_in_api":true,"context_window":500000,"max_context_window":872000},
            {"slug":"gpt-b","display_name":"GPT B","visibility":"list","max_context_window":272000},
            {"slug":"gpt-hidden","display_name":"H","visibility":"hide","context_window":272000},
            {"slug":"gpt-noapi","display_name":"N","visibility":"list","supported_in_api":false}
        ]});
        assert_eq!(
            parse_plan_models(&v),
            vec![
                PlanModel {
                    slug: "gpt-a".into(),
                    display_name: "GPT A".into(),
                    context_window: Some(500_000),
                },
                PlanModel {
                    slug: "gpt-b".into(),
                    display_name: "GPT B".into(),
                    context_window: Some(272_000),
                },
            ]
        );
    }

    #[test]
    fn reasoning_param_errors() {
        assert!(is_reasoning_param_error(
            "Unsupported parameter: 'reasoning.effort' is not supported with this model."
        ));
        assert!(!is_reasoning_param_error(
            "Invalid encrypted content for reasoning item"
        ));
    }
}
