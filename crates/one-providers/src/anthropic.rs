//! Anthropic Messages API (`POST /v1/messages`, SSE). API key only.

use crate::common::{self, call_arguments, call_from_value};
use crate::sse;
use async_trait::async_trait;
use futures::StreamExt;
use one_core::{
    Delta, Item, ModelInfo, ModelRequest, ModelResponse, Opaque, Provider, ProviderError, Usage,
};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU8, Ordering};

pub const OPAQUE_PROVIDER: &str = "anthropic";
/// The API version used throughout the current Messages API docs.
pub const API_VERSION: &str = "2026-10-21";

const THINKING_ADAPTIVE: u8 = 0;
const THINKING_BUDGET: u8 = 1;
const THINKING_OFF: u8 = 2;

pub struct AnthropicMessages {
    pub info: ModelInfo,
    pub base_url: String,
    pub key: String,
    pub effort: Option<String>,
    pub max_tokens: u64,
    /// Also send the key as a bearer token (gateways such as OpenCode Zen).
    pub bearer: bool,
    thinking: AtomicU8,
    client: reqwest::Client,
}

impl AnthropicMessages {
    pub fn new(
        info: ModelInfo,
        base_url: &str,
        key: String,
        effort: Option<String>,
        reasoning: bool,
        max_tokens: u64,
    ) -> Self {
        Self {
            info,
            base_url: base_url.trim_end_matches('/').to_string(),
            key,
            effort,
            max_tokens: max_tokens.clamp(1024, 128_000),
            bearer: false,
            thinking: AtomicU8::new(if reasoning {
                THINKING_ADAPTIVE
            } else {
                THINKING_OFF
            }),
            client: common::http_client(),
        }
    }

    pub fn build_body(&self, req: &ModelRequest<'_>) -> Value {
        let mut body = json!({
            "model": self.info.model,
            "max_tokens": self.max_tokens,
            "system": [{"type": "text", "text": req.system, "cache_control": {"type": "ephemeral"}}],
            "messages": build_messages(req.items),
            "tools": [{
                "name": req.tool.name,
                "description": req.tool.description,
                "input_schema": req.tool.parameters,
            }],
            "stream": true,
        });
        match self.thinking.load(Ordering::Relaxed) {
            THINKING_ADAPTIVE => {
                body["thinking"] = json!({"type": "adaptive"});
                if let Some(e) = &self.effort {
                    body["output_config"] = json!({"effort": e});
                }
            }
            THINKING_BUDGET => {
                let budget = (self.max_tokens / 2).clamp(1024, 32_000);
                body["thinking"] = json!({"type": "enabled", "budget_tokens": budget});
            }
            _ => {}
        }
        body
    }

    async fn send(&self, body: &Value) -> Result<reqwest::Response, ProviderError> {
        let mut rb = self
            .client
            .post(format!("{}/messages", self.base_url))
            .header("x-api-key", &self.key)
            .header("anthropic-version", API_VERSION)
            .header("Accept", "text/event-stream")
            .json(body);
        if self.bearer {
            rb = rb.bearer_auth(&self.key);
        }
        let resp = rb.send().await.map_err(common::network_error)?;
        if resp.status().is_success() {
            return Ok(resp);
        }
        let status = resp.status().as_u16();
        let ra = common::retry_after(resp.headers());
        let text = resp.text().await.unwrap_or_default();
        Err(common::classify_http(status, &text, ra))
    }
}

/// Is this a complaint about the `thinking` *parameter* (not about thinking blocks in the history)?
fn is_thinking_param_error(m: &str) -> bool {
    let m = m.to_lowercase();
    m.contains("thinking.type")
        || m.contains("budget_tokens")
        || m.contains("adaptive")
        || m.contains("does not support thinking")
        || m.contains("output_config")
}

/// Map the transcript to alternating user/assistant messages.
pub fn build_messages(items: &[Item]) -> Vec<Value> {
    let mut msgs: Vec<(String, Vec<Value>)> = Vec::new();
    let mut push = |role: &str, block: Value| {
        match msgs.last_mut() {
            Some((r, blocks)) if r == role => {
                // tool_result blocks must come before other content in a user message.
                if block["type"] == "tool_result" {
                    let pos = blocks
                        .iter()
                        .position(|b| b["type"] != "tool_result")
                        .unwrap_or(blocks.len());
                    blocks.insert(pos, block);
                } else {
                    blocks.push(block);
                }
            }
            _ => msgs.push((role.to_string(), vec![block])),
        }
    };
    for item in items {
        match item {
            Item::User { text, images, .. } => {
                for img in images {
                    match common::load_image(&img.path) {
                        Ok((mime, data)) => push(
                            "user",
                            json!({"type": "image", "source": {"type": "base64", "media_type": mime, "data": data}}),
                        ),
                        Err(e) => push(
                            "user",
                            json!({"type": "text", "text": format!("[image not loaded: {e}]")}),
                        ),
                    }
                }
                if !text.is_empty() {
                    push("user", json!({"type": "text", "text": text}));
                }
            }
            Item::Note { text, .. } => {
                if !text.is_empty() {
                    push("user", json!({"type": "text", "text": text}));
                }
            }
            Item::Reasoning {
                summary, opaque, ..
            } => {
                let Some(o) = opaque.as_ref().filter(|o| o.provider == OPAQUE_PROVIDER) else {
                    continue;
                };
                if let Some(data) = o.data.get("redacted").and_then(Value::as_str) {
                    push(
                        "assistant",
                        json!({"type": "redacted_thinking", "data": data}),
                    );
                } else if let Some(sig) = o.data.get("signature").and_then(Value::as_str) {
                    push(
                        "assistant",
                        json!({"type": "thinking", "thinking": summary, "signature": sig}),
                    );
                }
            }
            Item::Assistant { text, calls, .. } => {
                if !text.is_empty() {
                    push("assistant", json!({"type": "text", "text": text}));
                }
                for c in calls {
                    push(
                        "assistant",
                        json!({"type": "tool_use", "id": c.id, "name": "bash", "input": call_arguments(c)}),
                    );
                }
            }
            Item::Tool { call_id, text, .. } => {
                let content = if text.is_empty() {
                    "(no output)"
                } else {
                    text.as_str()
                };
                push(
                    "user",
                    json!({"type": "tool_result", "tool_use_id": call_id, "content": content}),
                );
            }
        }
    }
    // A message made only of thinking blocks is not useful (and is rejected); drop such messages.
    msgs.retain(|(role, blocks)| {
        role != "assistant"
            || blocks
                .iter()
                .any(|b| b["type"] != "thinking" && b["type"] != "redacted_thinking")
    });
    // Merge again in case dropping created neighbours with the same role.
    let mut merged: Vec<(String, Vec<Value>)> = Vec::new();
    for (role, blocks) in msgs {
        match merged.last_mut() {
            Some((r, b)) if *r == role => b.extend(blocks),
            _ => merged.push((role, blocks)),
        }
    }
    // Cache breakpoint on the newest block (thinking blocks cannot carry one).
    if let Some((_, blocks)) = merged.last_mut()
        && let Some(b) = blocks
            .iter_mut()
            .rev()
            .find(|b| b["type"] != "thinking" && b["type"] != "redacted_thinking")
    {
        b["cache_control"] = json!({"type": "ephemeral"});
    }
    merged
        .into_iter()
        .map(|(role, content)| json!({"role": role, "content": content}))
        .collect()
}

#[derive(Default)]
struct BlockAcc {
    kind: String,
    text: String,
    signature: String,
    redacted: Option<String>,
    id: String,
    json: String,
}

/// Accumulates a streamed message.
#[derive(Default)]
pub struct MessageStream {
    blocks: Vec<BlockAcc>,
    usage: Usage,
    pub done: bool,
    model: String,
}

impl MessageStream {
    pub fn new(model: &str) -> Self {
        Self {
            model: model.into(),
            ..Default::default()
        }
    }

    fn apply_usage(&mut self, u: &Value) {
        let n = |k: &str| u.get(k).and_then(Value::as_u64);
        let input = n("input_tokens");
        let read = n("cache_read_input_tokens");
        let write = n("cache_creation_input_tokens");
        if input.is_some() || read.is_some() || write.is_some() {
            let (i, r, w) = (input.unwrap_or(0), read.unwrap_or(0), write.unwrap_or(0));
            // `input_tokens` excludes cache reads/writes; our Usage counts the total.
            self.usage.input_tokens = i + r + w;
            self.usage.cached_tokens = r;
            self.usage.cache_write_tokens = w;
        }
        if let Some(o) = n("output_tokens") {
            self.usage.output_tokens = o;
        }
        if let Some(t) = u["output_tokens_details"]["thinking_tokens"].as_u64() {
            self.usage.reasoning_tokens = t;
        }
    }

    pub fn handle(
        &mut self,
        v: &Value,
        on_delta: &mut (dyn FnMut(Delta) + Send),
    ) -> Result<(), ProviderError> {
        match v.get("type").and_then(Value::as_str).unwrap_or("") {
            "message_start" => self.apply_usage(&v["message"]["usage"]),
            "content_block_start" => {
                let cb = &v["content_block"];
                let kind = cb["type"].as_str().unwrap_or("").to_string();
                let mut acc = BlockAcc {
                    kind: kind.clone(),
                    ..Default::default()
                };
                match kind.as_str() {
                    "tool_use" => {
                        acc.id = cb["id"].as_str().unwrap_or_default().to_string();
                        on_delta(Delta::CallStarted { id: acc.id.clone() });
                    }
                    "redacted_thinking" => acc.redacted = cb["data"].as_str().map(String::from),
                    "text" => acc.text = cb["text"].as_str().unwrap_or("").to_string(),
                    _ => {}
                }
                let idx = v["index"].as_u64().unwrap_or(self.blocks.len() as u64) as usize;
                if idx >= self.blocks.len() {
                    self.blocks.resize_with(idx + 1, BlockAcc::default);
                }
                self.blocks[idx] = acc;
            }
            "content_block_delta" => {
                let idx = v["index"].as_u64().unwrap_or(0) as usize;
                let Some(acc) = self.blocks.get_mut(idx) else {
                    return Ok(());
                };
                let d = &v["delta"];
                match d["type"].as_str().unwrap_or("") {
                    "text_delta" => {
                        let t = d["text"].as_str().unwrap_or("");
                        acc.text.push_str(t);
                        on_delta(Delta::Text(t.to_string()));
                    }
                    "thinking_delta" => {
                        let t = d["thinking"].as_str().unwrap_or("");
                        acc.text.push_str(t);
                        if !t.is_empty() {
                            on_delta(Delta::Reasoning(t.to_string()));
                        }
                    }
                    "signature_delta" => acc
                        .signature
                        .push_str(d["signature"].as_str().unwrap_or("")),
                    "input_json_delta" => {
                        let f = d["partial_json"].as_str().unwrap_or("");
                        acc.json.push_str(f);
                        on_delta(Delta::CallArgs {
                            id: acc.id.clone(),
                            fragment: f.to_string(),
                        });
                    }
                    _ => {}
                }
            }
            "message_delta" => self.apply_usage(&v["usage"]),
            "message_stop" => self.done = true,
            "error" => {
                let e = &v["error"];
                let ty = e["type"].as_str().unwrap_or("");
                let msg = format!("{} ({ty})", e["message"].as_str().unwrap_or("stream error"));
                return Err(match ty {
                    "overloaded_error" | "api_error" | "timeout_error" => {
                        ProviderError::Transient(msg)
                    }
                    "rate_limit_error" => ProviderError::RateLimited {
                        message: msg,
                        retry_after_s: None,
                    },
                    "invalid_request_error" => ProviderError::Rejected { message: msg },
                    _ => ProviderError::Other(msg),
                });
            }
            _ => {}
        }
        Ok(())
    }

    pub fn finish(self) -> ModelResponse {
        let mut items = Vec::new();
        let mut text = String::new();
        let mut calls = Vec::new();
        for b in self.blocks {
            match b.kind.as_str() {
                "thinking" => items.push(Item::Reasoning {
                    id: None,
                    summary: b.text,
                    opaque: Some(Opaque {
                        provider: OPAQUE_PROVIDER.into(),
                        model: self.model.clone(),
                        data: json!({"signature": b.signature}),
                    }),
                }),
                "redacted_thinking" => items.push(Item::Reasoning {
                    id: None,
                    summary: String::new(),
                    opaque: Some(Opaque {
                        provider: OPAQUE_PROVIDER.into(),
                        model: self.model.clone(),
                        data: json!({"redacted": b.redacted.unwrap_or_default()}),
                    }),
                }),
                "text" => text.push_str(&b.text),
                "tool_use" => {
                    let input: Value =
                        serde_json::from_str(if b.json.is_empty() { "{}" } else { &b.json })
                            .unwrap_or(json!({}));
                    calls.push(call_from_value(&b.id, &input));
                }
                _ => {}
            }
        }
        if !text.is_empty() || !calls.is_empty() {
            items.push(Item::assistant(text, calls));
        }
        ModelResponse {
            items,
            usage: self.usage,
        }
    }
}

#[async_trait]
impl Provider for AnthropicMessages {
    fn info(&self) -> ModelInfo {
        self.info.clone()
    }

    async fn stream(
        &self,
        req: &ModelRequest<'_>,
        on_delta: &mut (dyn FnMut(Delta) + Send),
    ) -> Result<ModelResponse, ProviderError> {
        let resp = loop {
            let body = self.build_body(req);
            match self.send(&body).await {
                Err(ProviderError::Rejected { message })
                    if self.thinking.load(Ordering::Relaxed) != THINKING_OFF
                        && is_thinking_param_error(&message) =>
                {
                    // Step down: adaptive → budget → off.
                    self.thinking.fetch_add(1, Ordering::Relaxed);
                }
                other => break other?,
            }
        };
        let mut state = MessageStream::new(&self.info.model);
        let mut events = std::pin::pin!(sse::events(resp.bytes_stream()));
        while let Some(ev) = events.next().await {
            let ev = ev.map_err(common::network_error)?;
            let Ok(v) = serde_json::from_str::<Value>(&ev.data) else {
                continue;
            };
            state.handle(&v, on_delta)?;
            if state.done {
                break;
            }
        }
        if !state.done {
            return Err(ProviderError::Transient(
                "the stream ended before the message completed".into(),
            ));
        }
        Ok(state.finish())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use one_core::Call;

    fn sig(s: &str) -> Option<Opaque> {
        Some(Opaque {
            provider: "anthropic".into(),
            model: "m".into(),
            data: json!({"signature": s}),
        })
    }

    #[test]
    fn messages_alternate_with_thinking_and_results_first() {
        let call = Call {
            id: "toolu_1".into(),
            command: "ls".into(),
            timeout_s: None,
            description: None,
        };
        let items = vec![
            Item::user("hi"),
            Item::Reasoning {
                id: None,
                summary: "plan".into(),
                opaque: sig("SIG"),
            },
            Item::Reasoning {
                id: None,
                summary: "x".into(),
                opaque: Some(Opaque {
                    provider: "openai".into(),
                    model: "m".into(),
                    data: json!("E"),
                }),
            },
            Item::assistant("looking", vec![call]),
            Item::tool("toolu_1", "out"),
            Item::note("[one] turn 1"),
        ];
        let m = build_messages(&items);
        assert_eq!(m.len(), 3);
        assert_eq!(m[1]["role"], "assistant");
        assert_eq!(
            m[1]["content"][0],
            json!({"type":"thinking","thinking":"plan","signature":"SIG"})
        );
        assert_eq!(m[1]["content"][1]["type"], "text");
        assert_eq!(
            m[1]["content"][2],
            json!({"type":"tool_use","id":"toolu_1","name":"bash","input":{"command":"ls"}})
        );
        assert_eq!(m[2]["role"], "user");
        assert_eq!(m[2]["content"][0]["type"], "tool_result");
        assert_eq!(m[2]["content"][1]["text"], "[one] turn 1");
        assert_eq!(
            m[2]["content"][1]["cache_control"],
            json!({"type":"ephemeral"})
        );
    }

    #[test]
    fn notes_before_results_still_put_results_first() {
        let call = Call {
            id: "t".into(),
            command: "ls".into(),
            timeout_s: None,
            description: None,
        };
        let items = vec![
            Item::user("q"),
            Item::assistant("", vec![call]),
            Item::note("n"),
            Item::tool("t", "o"),
        ];
        let m = build_messages(&items);
        assert_eq!(m[2]["content"][0]["type"], "tool_result");
    }

    #[test]
    fn body_has_thinking_and_cache() {
        let info = ModelInfo {
            provider: "anthropic".into(),
            model: "claude-x".into(),
            context_window: None,
            pricing: None,
            plan: false,
        };
        let p = AnthropicMessages::new(
            info,
            "https://api.anthropic.com/v1",
            "k".into(),
            Some("high".into()),
            true,
            64_000,
        );
        let t = one_core::prompt::bash_tool(120);
        let b = p.build_body(&ModelRequest {
            system: "S",
            items: &[Item::user("x")],
            session_id: "s",
            tool: &t,
        });
        assert_eq!(b["thinking"], json!({"type":"adaptive"}));
        assert_eq!(b["output_config"], json!({"effort":"high"}));
        assert_eq!(b["system"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(
            b["tools"][0]["input_schema"]["required"],
            json!(["command"])
        );
        p.thinking.store(THINKING_BUDGET, Ordering::Relaxed);
        let b = p.build_body(&ModelRequest {
            system: "S",
            items: &[],
            session_id: "s",
            tool: &t,
        });
        assert_eq!(b["thinking"]["type"], "enabled");
        assert!(is_thinking_param_error(
            "thinking.type: adaptive is not supported for this model"
        ));
        assert!(!is_thinking_param_error(
            "messages.1.content.0: Invalid `signature` in `thinking` block"
        ));
    }

    #[test]
    fn parses_stream_fixture() {
        let mut parser = sse::SseParser::default();
        let mut evs = parser.push(include_bytes!("../fixtures/anthropic_call.sse"));
        evs.extend(parser.finish());
        let mut s = MessageStream::new("claude-x");
        let mut deltas = vec![];
        let mut sink = |d: Delta| deltas.push(d);
        for ev in evs {
            s.handle(&serde_json::from_str(&ev.data).unwrap(), &mut sink)
                .unwrap();
        }
        assert!(s.done);
        let r = s.finish();
        assert_eq!(r.items.len(), 2);
        match &r.items[0] {
            Item::Reasoning {
                summary, opaque, ..
            } => {
                assert_eq!(summary, "I should list files.");
                assert_eq!(opaque.as_ref().unwrap().data["signature"], "EqQBsig");
            }
            o => panic!("{o:?}"),
        }
        match &r.items[1] {
            Item::Assistant { text, calls, .. } => {
                assert_eq!(text, "Looking.");
                assert_eq!(calls[0].id, "toolu_01");
                assert_eq!(calls[0].command, "ls -la");
            }
            o => panic!("{o:?}"),
        }
        assert_eq!(
            r.usage,
            Usage {
                input_tokens: 2700,
                cached_tokens: 2000,
                cache_write_tokens: 600,
                output_tokens: 89,
                reasoning_tokens: 0
            }
        );
    }

    #[test]
    fn stream_error_event() {
        let mut s = MessageStream::new("m");
        let mut sink = |_d: Delta| {};
        let e = s.handle(
            &json!({"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}),
            &mut sink,
        );
        assert!(matches!(e, Err(ProviderError::Transient(_))));
    }
}
