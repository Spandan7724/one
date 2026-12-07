//! Google Gemini `streamGenerateContent` (SSE), API key from Google AI Studio.

use crate::common::{self, call_arguments, call_from_value};
use crate::sse;
use async_trait::async_trait;
use futures::StreamExt;
use one_core::{
    Call, Delta, Item, ModelInfo, ModelRequest, ModelResponse, Opaque, Provider, ProviderError,
    Usage,
};
use serde_json::{Value, json};

pub const OPAQUE_PROVIDER: &str = "gemini";

pub struct Gemini {
    pub info: ModelInfo,
    /// e.g. `https://generativelanguage.googleapis.com/v1beta`
    pub base_url: String,
    pub key: String,
    pub effort: Option<String>,
    pub reasoning: bool,
    pub bearer: bool,
    client: reqwest::Client,
}

impl Gemini {
    pub fn new(
        info: ModelInfo,
        base_url: &str,
        key: String,
        effort: Option<String>,
        reasoning: bool,
    ) -> Self {
        Self {
            info,
            base_url: base_url.trim_end_matches('/').to_string(),
            key,
            effort,
            reasoning,
            bearer: false,
            client: common::http_client(),
        }
    }

    pub fn build_body(&self, req: &ModelRequest<'_>) -> Value {
        let mut body = json!({
            "systemInstruction": {"parts": [{"text": req.system}]},
            "contents": build_contents(req.items),
            "tools": [{"functionDeclarations": [{
                "name": req.tool.name,
                "description": req.tool.description,
                "parametersJsonSchema": req.tool.parameters,
            }]}],
            "toolConfig": {"functionCallingConfig": {"mode": "AUTO"}},
        });
        if self.reasoning {
            let mut tc = json!({"includeThoughts": true});
            if let Some(e) = &self.effort {
                tc["thinkingLevel"] = json!(e.to_uppercase());
            }
            body["generationConfig"] = json!({"thinkingConfig": tc});
        }
        body
    }
}

/// Map the transcript to `contents` (roles `user` / `model`, consecutive roles merged).
pub fn build_contents(items: &[Item]) -> Vec<Value> {
    let mut contents: Vec<(String, Vec<Value>)> = Vec::new();
    let mut push = |role: &str, part: Value| match contents.last_mut() {
        Some((r, parts)) if r == role => parts.push(part),
        _ => contents.push((role.to_string(), vec![part])),
    };
    // Call names by id, for functionResponse.
    let mut signature: Option<String> = None;
    for item in items {
        match item {
            Item::User { text, images, .. } => {
                signature = None;
                if !text.is_empty() {
                    push("user", json!({"text": text}));
                }
                for img in images {
                    match common::load_image(&img.path) {
                        Ok((mime, data)) => push(
                            "user",
                            json!({"inlineData": {"mimeType": mime, "data": data}}),
                        ),
                        Err(e) => push("user", json!({"text": format!("[image not loaded: {e}]")})),
                    }
                }
            }
            Item::Note { text, .. } => push("user", json!({"text": text})),
            Item::Reasoning { opaque, .. } => {
                if let Some(s) = opaque
                    .as_ref()
                    .filter(|o| o.provider == OPAQUE_PROVIDER)
                    .and_then(|o| o.data.get("thoughtSignature"))
                    .and_then(Value::as_str)
                {
                    signature = Some(s.to_string());
                }
            }
            Item::Assistant { text, calls, .. } => {
                let sig = signature.take();
                let mut parts: Vec<Value> = Vec::new();
                if !text.is_empty() {
                    parts.push(json!({"text": text}));
                }
                for c in calls {
                    parts.push(json!({"functionCall": {"name": "bash", "args": call_arguments(c), "id": c.id}}));
                }
                // The signature goes back on the part it came on: the first function call, else the last part.
                if let Some(s) = sig {
                    let target = parts
                        .iter()
                        .position(|p| p.get("functionCall").is_some())
                        .or(parts.len().checked_sub(1));
                    if let Some(i) = target {
                        parts[i]["thoughtSignature"] = json!(s);
                    }
                }
                for p in parts {
                    push("model", p);
                }
            }
            Item::Tool { call_id, text, .. } => {
                push(
                    "user",
                    json!({"functionResponse": {"name": "bash", "id": call_id, "response": {"output": text}}}),
                );
            }
        }
    }
    contents
        .into_iter()
        .map(|(role, parts)| json!({"role": role, "parts": parts}))
        .collect()
}

/// Accumulates streamed chunks.
#[derive(Default)]
pub struct GeminiStream {
    thoughts: String,
    text: String,
    calls: Vec<Call>,
    signature: Option<String>,
    usage: Usage,
    pub finished: bool,
    model: String,
}

impl GeminiStream {
    pub fn new(model: &str) -> Self {
        Self {
            model: model.into(),
            ..Default::default()
        }
    }

    pub fn handle(
        &mut self,
        v: &Value,
        on_delta: &mut (dyn FnMut(Delta) + Send),
    ) -> Result<(), ProviderError> {
        if let Some(e) = v.get("error") {
            let msg = e["message"].as_str().unwrap_or("stream error").to_string();
            return Err(ProviderError::Other(msg));
        }
        if let Some(u) = v.get("usageMetadata") {
            let n = |k: &str| u[k].as_u64().unwrap_or(0);
            self.usage = Usage {
                input_tokens: n("promptTokenCount"),
                cached_tokens: n("cachedContentTokenCount"),
                cache_write_tokens: 0,
                output_tokens: n("candidatesTokenCount") + n("thoughtsTokenCount"),
                reasoning_tokens: n("thoughtsTokenCount"),
            };
        }
        if let Some(reason) = v["promptFeedback"]["blockReason"].as_str() {
            return Err(ProviderError::Rejected {
                message: format!("prompt blocked: {reason}"),
            });
        }
        let Some(cand) = v["candidates"].get(0) else {
            return Ok(());
        };
        for part in cand["content"]["parts"].as_array().into_iter().flatten() {
            if let Some(s) = part.get("thoughtSignature").and_then(Value::as_str)
                && self.signature.is_none()
            {
                self.signature = Some(s.to_string());
            }
            if let Some(fc) = part.get("functionCall") {
                let id = fc["id"]
                    .as_str()
                    .map(String::from)
                    .unwrap_or_else(|| format!("call_{}", self.calls.len()));
                on_delta(Delta::CallStarted { id: id.clone() });
                self.calls.push(call_from_value(&id, &fc["args"]));
            } else if let Some(t) = part.get("text").and_then(Value::as_str) {
                if part.get("thought").and_then(Value::as_bool) == Some(true) {
                    self.thoughts.push_str(t);
                    on_delta(Delta::Reasoning(t.to_string()));
                } else {
                    self.text.push_str(t);
                    on_delta(Delta::Text(t.to_string()));
                }
            }
        }
        if let Some(reason) = cand["finishReason"].as_str() {
            self.finished = true;
            match reason {
                "STOP" | "MAX_TOKENS" | "FINISH_REASON_UNSPECIFIED" => {}
                "MISSING_THOUGHT_SIGNATURE" => {
                    return Err(ProviderError::Rejected {
                        message: "missing thought signature (MISSING_THOUGHT_SIGNATURE)".into(),
                    });
                }
                "MALFORMED_FUNCTION_CALL" if self.calls.is_empty() && self.text.is_empty() => {
                    return Err(ProviderError::Transient(
                        "the model produced a malformed function call".into(),
                    ));
                }
                other if self.text.is_empty() && self.calls.is_empty() => {
                    self.text = format!("[response stopped: {other}]");
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub fn finish(self) -> ModelResponse {
        let mut items = Vec::new();
        if !self.thoughts.is_empty() || self.signature.is_some() {
            items.push(Item::Reasoning {
                id: None,
                summary: self.thoughts,
                opaque: self.signature.map(|s| Opaque {
                    provider: OPAQUE_PROVIDER.into(),
                    model: self.model.clone(),
                    data: json!({"thoughtSignature": s}),
                }),
            });
        }
        if !self.text.is_empty() || !self.calls.is_empty() {
            items.push(Item::assistant(self.text, self.calls));
        }
        ModelResponse {
            items,
            usage: self.usage,
        }
    }
}

#[async_trait]
impl Provider for Gemini {
    fn info(&self) -> ModelInfo {
        self.info.clone()
    }

    async fn stream(
        &self,
        req: &ModelRequest<'_>,
        on_delta: &mut (dyn FnMut(Delta) + Send),
    ) -> Result<ModelResponse, ProviderError> {
        let body = self.build_body(req);
        let url = format!(
            "{}/models/{}:streamGenerateContent?alt=sse",
            self.base_url, self.info.model
        );
        let mut rb = self
            .client
            .post(url)
            .header("x-goog-api-key", &self.key)
            .json(&body);
        if self.bearer {
            rb = rb.bearer_auth(&self.key);
        }
        let resp = rb.send().await.map_err(common::network_error)?;
        if !resp.status().is_success() {
            let status = resp.status().as_u16();
            let ra = common::retry_after(resp.headers());
            let text = resp.text().await.unwrap_or_default();
            // 402 RESOURCE_EXHAUSTED (prepay credit depleted) must not be retried.
            if status == 402 {
                return Err(ProviderError::Other(format!(
                    "billing: {}",
                    common::error_message(&text)
                )));
            }
            return Err(common::classify_http(status, &text, ra));
        }
        let mut state = GeminiStream::new(&self.info.model);
        let mut events = std::pin::pin!(sse::events(resp.bytes_stream()));
        let mut any = false;
        while let Some(ev) = events.next().await {
            let ev = ev.map_err(common::network_error)?;
            let Ok(v) = serde_json::from_str::<Value>(&ev.data) else {
                continue;
            };
            any = true;
            state.handle(&v, on_delta)?;
        }
        if !any || !state.finished {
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

    fn sig(s: &str) -> Option<Opaque> {
        Some(Opaque {
            provider: "gemini".into(),
            model: "m".into(),
            data: json!({"thoughtSignature": s}),
        })
    }

    #[test]
    fn contents_put_signature_on_first_call_and_group_results() {
        let c1 = Call {
            id: "a".into(),
            command: "ls".into(),
            timeout_s: None,
            description: None,
        };
        let c2 = Call {
            id: "b".into(),
            command: "pwd".into(),
            timeout_s: None,
            description: None,
        };
        let items = vec![
            Item::user("hi"),
            Item::Reasoning {
                id: None,
                summary: "t".into(),
                opaque: sig("SIG"),
            },
            Item::assistant("ok", vec![c1, c2]),
            Item::tool("a", "1"),
            Item::tool("b", "2"),
            Item::note("[one] turn 1"),
        ];
        let c = build_contents(&items);
        assert_eq!(c.len(), 3);
        assert_eq!(c[1]["role"], "model");
        assert!(c[1]["parts"][0].get("thoughtSignature").is_none());
        assert_eq!(c[1]["parts"][1]["thoughtSignature"], "SIG");
        assert!(c[1]["parts"][2].get("thoughtSignature").is_none());
        assert_eq!(c[2]["parts"][0]["functionResponse"]["id"], "a");
        assert_eq!(
            c[2]["parts"][1]["functionResponse"]["response"]["output"],
            "2"
        );
        assert_eq!(c[2]["parts"][2]["text"], "[one] turn 1");
    }

    #[test]
    fn signature_on_text_only_reply() {
        let items = vec![
            Item::user("hi"),
            Item::Reasoning {
                id: None,
                summary: String::new(),
                opaque: sig("S2"),
            },
            Item::assistant("answer", vec![]),
        ];
        assert_eq!(
            build_contents(&items)[1]["parts"][0]["thoughtSignature"],
            "S2"
        );
    }

    #[test]
    fn body_shape() {
        let info = ModelInfo {
            provider: "gemini".into(),
            model: "gemini-x".into(),
            context_window: None,
            pricing: None,
            plan: false,
        };
        let g = Gemini::new(
            info,
            "https://generativelanguage.googleapis.com/v1beta/",
            "k".into(),
            Some("high".into()),
            true,
        );
        let t = one_core::prompt::bash_tool(120);
        let b = g.build_body(&ModelRequest {
            system: "S",
            items: &[Item::user("x")],
            session_id: "s",
            tool: &t,
        });
        assert_eq!(b["systemInstruction"]["parts"][0]["text"], "S");
        assert_eq!(b["tools"][0]["functionDeclarations"][0]["name"], "bash");
        assert_eq!(
            b["generationConfig"]["thinkingConfig"],
            json!({"includeThoughts": true, "thinkingLevel": "HIGH"})
        );
        assert_eq!(
            g.base_url,
            "https://generativelanguage.googleapis.com/v1beta"
        );
    }

    #[test]
    fn parses_stream_fixture() {
        let mut parser = sse::SseParser::default();
        let mut evs = parser.push(include_bytes!("../fixtures/gemini_call.sse"));
        evs.extend(parser.finish());
        let mut s = GeminiStream::new("gemini-x");
        let mut sink = |_d: Delta| {};
        for ev in evs {
            s.handle(&serde_json::from_str(&ev.data).unwrap(), &mut sink)
                .unwrap();
        }
        assert!(s.finished);
        let r = s.finish();
        match &r.items[0] {
            Item::Reasoning {
                summary, opaque, ..
            } => {
                assert_eq!(summary, "Plan: list files.");
                assert_eq!(opaque.as_ref().unwrap().data["thoughtSignature"], "CsQBsig");
            }
            o => panic!("{o:?}"),
        }
        match &r.items[1] {
            Item::Assistant { text, calls, .. } => {
                assert_eq!(text, "Listing.");
                assert_eq!(calls[0].command, "ls -la");
                assert_eq!(calls[0].id, "fc_1");
            }
            o => panic!("{o:?}"),
        }
        assert_eq!(r.usage.input_tokens, 1500);
        assert_eq!(r.usage.cached_tokens, 1024);
        assert_eq!(r.usage.output_tokens, 70);
    }
}
