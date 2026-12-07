//! OpenAI-compatible Chat Completions (`POST /chat/completions`, SSE): DeepSeek, GLM, Kimi, OpenRouter,
//! OpenCode Zen/Go and any compatible endpoint.

use crate::common::{self, call_arguments, call_from_arguments};
use crate::sse;
use async_trait::async_trait;
use futures::StreamExt;
use one_core::{
    Delta, Item, ModelInfo, ModelRequest, ModelResponse, Opaque, Provider, ProviderError, Usage,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Provider-specific behaviour on top of the common wire format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quirks {
    Generic,
    /// `thinking` toggle, `reasoning_effort`; `reasoning_content` must be sent back during tool use.
    DeepSeek,
    /// `thinking: {type: enabled}`; `reasoning_content` sent back to preserve thinking.
    Zai,
    /// Kimi: `reasoning_content` sent back with the assistant message.
    Moonshot,
    /// `reasoning: {effort}`; `reasoning_details` sent back unmodified.
    OpenRouter,
    /// OpenCode Go: `x-opencode-session` per conversation.
    OpenCodeGo,
}

impl Quirks {
    /// Does this provider expect `reasoning_content` on assistant messages we send back?
    fn sends_reasoning_content(self) -> bool {
        matches!(
            self,
            Quirks::DeepSeek
                | Quirks::Zai
                | Quirks::Moonshot
                | Quirks::Generic
                | Quirks::OpenCodeGo
        )
    }
}

pub struct ChatCompletions {
    pub info: ModelInfo,
    pub base_url: String,
    pub key: String,
    pub quirks: Quirks,
    pub effort: Option<String>,
    pub reasoning: bool,
    /// Extra headers (e.g. both bearer and x-api-key styles for gateways).
    pub headers: Vec<(String, String)>,
    client: reqwest::Client,
}

impl ChatCompletions {
    pub fn new(
        info: ModelInfo,
        base_url: &str,
        key: String,
        quirks: Quirks,
        effort: Option<String>,
        reasoning: bool,
    ) -> Self {
        Self {
            info,
            base_url: base_url.trim_end_matches('/').to_string(),
            key,
            quirks,
            effort,
            reasoning,
            headers: vec![],
            client: common::http_client(),
        }
    }

    /// The marker stored on reasoning lines this provider can take back.
    fn opaque_provider(&self) -> String {
        format!("chat:{}", self.info.provider)
    }

    pub fn build_body(&self, req: &ModelRequest<'_>) -> Value {
        let mut body = json!({
            "model": self.info.model,
            "messages": self.build_messages(req),
            "tools": [{
                "type": "function",
                "function": {
                    "name": req.tool.name,
                    "description": req.tool.description,
                    "parameters": req.tool.parameters,
                }
            }],
            "stream": true,
            "stream_options": {"include_usage": true},
        });
        match self.quirks {
            Quirks::DeepSeek => {
                if let Some(e) = &self.effort {
                    body["reasoning_effort"] = json!(e);
                }
            }
            Quirks::Zai => {
                if self.reasoning {
                    body["thinking"] = json!({"type": "enabled"});
                }
                if let Some(e) = &self.effort {
                    body["reasoning_effort"] = json!(e);
                }
            }
            Quirks::OpenRouter => {
                if let Some(e) = &self.effort {
                    body["reasoning"] = json!({"effort": e});
                } else if self.reasoning {
                    body["reasoning"] = json!({});
                }
            }
            Quirks::Moonshot | Quirks::Generic | Quirks::OpenCodeGo => {
                if let Some(e) = &self.effort {
                    body["reasoning_effort"] = json!(e);
                }
            }
        }
        body
    }

    pub fn build_messages(&self, req: &ModelRequest<'_>) -> Vec<Value> {
        let mine = self.opaque_provider();
        let mut out = vec![json!({"role": "system", "content": req.system})];
        let mut pending_reasoning: Option<(String, Option<Value>)> = None;
        for item in req.items {
            match item {
                Item::User { text, images, .. } => {
                    pending_reasoning = None;
                    if images.is_empty() {
                        out.push(json!({"role": "user", "content": text}));
                    } else {
                        let mut parts = vec![];
                        if !text.is_empty() {
                            parts.push(json!({"type": "text", "text": text}));
                        }
                        for img in images {
                            match common::load_image(&img.path) {
                                Ok((mime, data)) => parts.push(json!({
                                    "type": "image_url",
                                    "image_url": {"url": format!("data:{mime};base64,{data}")},
                                })),
                                Err(e) => parts.push(json!({"type": "text", "text": format!("[image not loaded: {e}]")})),
                            }
                        }
                        out.push(json!({"role": "user", "content": parts}));
                    }
                }
                Item::Note { text, .. } => out.push(json!({"role": "user", "content": text})),
                Item::Reasoning {
                    summary, opaque, ..
                } => {
                    if let Some(o) = opaque.as_ref().filter(|o| o.provider == mine) {
                        let details = o.data.get("reasoning_details").cloned();
                        let (text, d) =
                            pending_reasoning.get_or_insert_with(|| (String::new(), None));
                        if !text.is_empty() {
                            text.push_str("\n\n");
                        }
                        text.push_str(summary);
                        if details.is_some() {
                            *d = details;
                        }
                    }
                }
                Item::Assistant { text, calls, .. } => {
                    let mut m = json!({"role": "assistant", "content": if text.is_empty() { Value::Null } else { json!(text) }});
                    if !calls.is_empty() {
                        m["tool_calls"] = Value::Array(
                            calls
                                .iter()
                                .map(|c| {
                                    json!({
                                        "id": c.id,
                                        "type": "function",
                                        "function": {"name": "bash", "arguments": call_arguments(c).to_string()},
                                    })
                                })
                                .collect(),
                        );
                    }
                    if let Some((r, details)) = pending_reasoning.take() {
                        if self.quirks == Quirks::OpenRouter {
                            if let Some(d) = details {
                                m["reasoning_details"] = d;
                            } else if !r.is_empty() {
                                m["reasoning"] = json!(r);
                            }
                        } else if self.quirks.sends_reasoning_content() && !r.is_empty() {
                            m["reasoning_content"] = json!(r);
                        }
                    }
                    if m["content"].is_null() && m.get("tool_calls").is_none() {
                        m["content"] = json!("");
                    }
                    out.push(m);
                }
                Item::Tool { call_id, text, .. } => {
                    out.push(json!({"role": "tool", "tool_call_id": call_id, "content": text}));
                }
            }
        }
        out
    }
}

/// Accumulates a streamed chat completion.
#[derive(Default)]
pub struct ChatStream {
    text: String,
    reasoning: String,
    reasoning_details: Vec<Value>,
    calls: BTreeMap<u64, (String, String, String)>,
    usage: Usage,
    pub finished: bool,
    provider: String,
    model: String,
}

impl ChatStream {
    pub fn new(provider: &str, model: &str) -> Self {
        Self {
            provider: provider.into(),
            model: model.into(),
            ..Default::default()
        }
    }

    pub fn handle(
        &mut self,
        v: &Value,
        on_delta: &mut (dyn FnMut(Delta) + Send),
    ) -> Result<(), ProviderError> {
        if let Some(err) = v.get("error") {
            let msg = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("stream error")
                .to_string();
            return Err(ProviderError::Other(msg));
        }
        if let Some(u) = v.get("usage").filter(|u| !u.is_null()) {
            self.usage = parse_usage(u);
        }
        for choice in v
            .get("choices")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let d = &choice["delta"];
            if let Some(r) = d
                .get("reasoning_content")
                .or_else(|| d.get("reasoning"))
                .and_then(Value::as_str)
                && !r.is_empty()
            {
                self.reasoning.push_str(r);
                on_delta(Delta::Reasoning(r.to_string()));
            }
            if let Some(details) = d.get("reasoning_details").and_then(Value::as_array) {
                self.reasoning_details.extend(details.iter().cloned());
            }
            if let Some(t) = d.get("content").and_then(Value::as_str)
                && !t.is_empty()
            {
                self.text.push_str(t);
                on_delta(Delta::Text(t.to_string()));
            }
            for tc in d
                .get("tool_calls")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let idx = tc
                    .get("index")
                    .and_then(Value::as_u64)
                    .unwrap_or(self.calls.len() as u64);
                let entry = self.calls.entry(idx).or_default();
                if let Some(id) = tc
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    if entry.0.is_empty() {
                        on_delta(Delta::CallStarted { id: id.to_string() });
                    }
                    entry.0 = id.to_string();
                }
                if let Some(name) = tc["function"].get("name").and_then(Value::as_str) {
                    entry.1.push_str(name);
                }
                match tc["function"].get("arguments") {
                    Some(Value::String(a)) => {
                        entry.2.push_str(a);
                        on_delta(Delta::CallArgs {
                            id: entry.0.clone(),
                            fragment: a.clone(),
                        });
                    }
                    // Some providers send the arguments as an object.
                    Some(obj @ Value::Object(_)) => entry.2 = obj.to_string(),
                    _ => {}
                }
            }
            if choice
                .get("finish_reason")
                .and_then(Value::as_str)
                .is_some()
            {
                self.finished = true;
            }
        }
        Ok(())
    }

    pub fn finish(self) -> ModelResponse {
        let mut items = Vec::new();
        if !self.reasoning.is_empty() || !self.reasoning_details.is_empty() {
            let mut data = json!({});
            if !self.reasoning_details.is_empty() {
                data["reasoning_details"] = Value::Array(self.reasoning_details);
            }
            items.push(Item::Reasoning {
                id: None,
                summary: self.reasoning,
                opaque: Some(Opaque {
                    provider: format!("chat:{}", self.provider),
                    model: self.model,
                    data,
                }),
            });
        }
        let calls: Vec<_> = self
            .calls
            .into_iter()
            .map(|(i, (id, _name, args))| {
                let id = if id.is_empty() {
                    format!("call_{i}")
                } else {
                    id
                };
                call_from_arguments(&id, if args.is_empty() { "{}" } else { &args })
            })
            .collect();
        if !self.text.is_empty() || !calls.is_empty() {
            items.push(Item::assistant(self.text, calls));
        }
        ModelResponse {
            items,
            usage: self.usage,
        }
    }
}

pub fn parse_usage(u: &Value) -> Usage {
    let n = |v: &Value| v.as_u64().unwrap_or(0);
    let cached = u["prompt_tokens_details"]["cached_tokens"]
        .as_u64()
        .unwrap_or_else(|| n(&u["prompt_cache_hit_tokens"]));
    Usage {
        input_tokens: n(&u["prompt_tokens"]),
        cached_tokens: cached,
        cache_write_tokens: n(&u["prompt_tokens_details"]["cache_write_tokens"]),
        output_tokens: n(&u["completion_tokens"]),
        reasoning_tokens: n(&u["completion_tokens_details"]["reasoning_tokens"]),
    }
}

#[async_trait]
impl Provider for ChatCompletions {
    fn info(&self) -> ModelInfo {
        self.info.clone()
    }

    async fn stream(
        &self,
        req: &ModelRequest<'_>,
        on_delta: &mut (dyn FnMut(Delta) + Send),
    ) -> Result<ModelResponse, ProviderError> {
        let body = self.build_body(req);
        let mut rb = self
            .client
            .post(format!("{}/chat/completions", self.base_url))
            .bearer_auth(&self.key)
            .header("Accept", "text/event-stream")
            .json(&body);
        if self.quirks == Quirks::OpenRouter {
            rb = rb.header("X-Title", "one");
        }
        if self.quirks == Quirks::OpenCodeGo {
            rb = rb.header("x-opencode-session", req.session_id);
        }
        for (k, v) in &self.headers {
            rb = rb.header(k, v);
        }
        let resp = rb.send().await.map_err(common::network_error)?;
        if !resp.status().is_success() {
            let status = resp.status().as_u16();
            let ra = common::retry_after(resp.headers());
            let text = resp.text().await.unwrap_or_default();
            return Err(common::classify_http(status, &text, ra));
        }
        let mut state = ChatStream::new(&self.info.provider, &self.info.model);
        let mut events = std::pin::pin!(sse::events(resp.bytes_stream()));
        let mut done = false;
        while let Some(ev) = events.next().await {
            let ev = ev.map_err(common::network_error)?;
            if ev.data.trim() == "[DONE]" {
                done = true;
                break;
            }
            let Ok(v) = serde_json::from_str::<Value>(&ev.data) else {
                continue;
            };
            state.handle(&v, on_delta)?;
        }
        if !done && !state.finished {
            return Err(ProviderError::Transient(
                "the stream ended before the response completed".into(),
            ));
        }
        Ok(state.finish())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use one_core::Call;

    fn provider(quirks: Quirks) -> ChatCompletions {
        let info = ModelInfo {
            provider: "deepseek".into(),
            model: "deepseek-flash".into(),
            context_window: None,
            pricing: None,
            plan: false,
        };
        ChatCompletions::new(
            info,
            "https://api.deepseek.com/",
            "k".into(),
            quirks,
            Some("high".into()),
            true,
        )
    }

    #[test]
    fn messages_carry_reasoning_content_back() {
        let call = Call {
            id: "c1".into(),
            command: "ls".into(),
            timeout_s: None,
            description: None,
        };
        let items = vec![
            Item::user("hi"),
            Item::Reasoning {
                id: None,
                summary: "think".into(),
                opaque: Some(Opaque {
                    provider: "chat:deepseek".into(),
                    model: "m".into(),
                    data: json!({}),
                }),
            },
            Item::Reasoning {
                id: None,
                summary: "foreign".into(),
                opaque: Some(Opaque {
                    provider: "openai".into(),
                    model: "m".into(),
                    data: json!("x"),
                }),
            },
            Item::assistant("", vec![call]),
            Item::tool("c1", "out"),
            Item::note("[one] turn 1"),
        ];
        let t = one_core::prompt::bash_tool(120);
        let p = provider(Quirks::DeepSeek);
        let body = p.build_body(&ModelRequest {
            system: "SYS",
            items: &items,
            session_id: "s",
            tool: &t,
        });
        let m = body["messages"].as_array().unwrap();
        assert_eq!(m[0], json!({"role":"system","content":"SYS"}));
        assert_eq!(m[2]["role"], "assistant");
        assert_eq!(m[2]["reasoning_content"], "think");
        assert_eq!(m[2]["content"], Value::Null);
        assert_eq!(
            m[2]["tool_calls"][0]["function"]["arguments"],
            "{\"command\":\"ls\"}"
        );
        assert_eq!(
            m[3],
            json!({"role":"tool","tool_call_id":"c1","content":"out"})
        );
        assert_eq!(m[4]["role"], "user");
        assert_eq!(body["reasoning_effort"], "high");
        assert_eq!(body["tools"][0]["function"]["name"], "bash");
        assert_eq!(body["stream_options"]["include_usage"], true);
    }

    #[test]
    fn openrouter_sends_reasoning_details() {
        let mut p = provider(Quirks::OpenRouter);
        p.info.provider = "openrouter".into();
        let items = vec![
            Item::user("hi"),
            Item::Reasoning {
                id: None,
                summary: "r".into(),
                opaque: Some(Opaque {
                    provider: "chat:openrouter".into(),
                    model: "m".into(),
                    data: json!({"reasoning_details": [{"type": "reasoning.encrypted", "data": "E"}]}),
                }),
            },
            Item::assistant("ok", vec![]),
        ];
        let t = one_core::prompt::bash_tool(120);
        let body = p.build_body(&ModelRequest {
            system: "",
            items: &items,
            session_id: "s",
            tool: &t,
        });
        assert_eq!(body["messages"][2]["reasoning_details"][0]["data"], "E");
        assert_eq!(body["reasoning"], json!({"effort": "high"}));
    }

    #[test]
    fn parses_stream_fixture() {
        let mut parser = sse::SseParser::default();
        let mut evs = parser.push(include_bytes!("../fixtures/chat_deepseek_call.sse"));
        evs.extend(parser.finish());
        let mut state = ChatStream::new("deepseek", "deepseek-flash");
        let mut deltas = vec![];
        let mut sink = |d: Delta| deltas.push(d);
        for ev in evs {
            if ev.data == "[DONE]" {
                break;
            }
            state
                .handle(&serde_json::from_str(&ev.data).unwrap(), &mut sink)
                .unwrap();
        }
        assert!(state.finished);
        let resp = state.finish();
        match &resp.items[0] {
            Item::Reasoning {
                summary, opaque, ..
            } => {
                assert_eq!(summary, "Need to list files.");
                assert_eq!(opaque.as_ref().unwrap().provider, "chat:deepseek");
            }
            other => panic!("{other:?}"),
        }
        match &resp.items[1] {
            Item::Assistant { text, calls, .. } => {
                assert_eq!(text, "Listing.");
                assert_eq!(calls.len(), 2);
                assert_eq!(calls[0].id, "call_0_a");
                assert_eq!(calls[0].command, "ls -la");
                assert_eq!(calls[1].command, "pwd");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            resp.usage,
            Usage {
                input_tokens: 900,
                cached_tokens: 640,
                cache_write_tokens: 0,
                output_tokens: 45,
                reasoning_tokens: 12
            }
        );
        assert!(deltas.contains(&Delta::Reasoning("Need to ".into())));
    }

    #[test]
    fn usage_variants() {
        let u = parse_usage(
            &json!({"prompt_tokens": 10, "completion_tokens": 2, "prompt_cache_hit_tokens": 4}),
        );
        assert_eq!(u.cached_tokens, 4);
    }
}
