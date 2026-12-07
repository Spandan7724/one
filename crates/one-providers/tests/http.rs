//! Each adapter against a local HTTP server: checks the request line, headers and body it sends,
//! and that it parses a streamed fixture end to end.

use one_core::{Delta, Item, ModelInfo, ModelRequest, Provider, ProviderError};
use one_providers::{anthropic, chat, gemini, openai};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Debug, Default, Clone)]
struct Captured {
    request_line: String,
    headers: Vec<(String, String)>,
    body: serde_json::Value,
}

impl Captured {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Serve one request with `status` and `body` (SSE when 200). Returns the base URL and the capture.
async fn serve(status: u16, body: &'static str) -> (String, Arc<Mutex<Captured>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let cap = Arc::new(Mutex::new(Captured::default()));
    let cap2 = cap.clone();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = Vec::new();
        let mut tmp = [0u8; 8192];
        let (head_end, content_len) = loop {
            let n = sock.read(&mut tmp).await.unwrap();
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buf[..pos]).to_string();
                let len = head
                    .lines()
                    .find_map(|l| {
                        l.to_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                break (pos + 4, len);
            }
        };
        while buf.len() < head_end + content_len {
            let n = sock.read(&mut tmp).await.unwrap();
            buf.extend_from_slice(&tmp[..n]);
        }
        let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
        let mut lines = head.lines();
        {
            let mut c = cap2.lock().unwrap();
            c.request_line = lines.next().unwrap_or("").to_string();
            for l in lines {
                if let Some((k, v)) = l.split_once(':') {
                    c.headers.push((k.trim().to_string(), v.trim().to_string()));
                }
            }
            c.body =
                serde_json::from_slice(&buf[head_end..head_end + content_len]).unwrap_or_default();
        }
        let ctype = if status == 200 {
            "text/event-stream"
        } else {
            "application/json"
        };
        let resp = format!(
            "HTTP/1.1 {status} X\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        sock.write_all(resp.as_bytes()).await.unwrap();
        let _ = sock.shutdown().await;
    });
    (format!("http://{addr}"), cap)
}

fn info(provider: &str, model: &str) -> ModelInfo {
    ModelInfo {
        provider: provider.into(),
        model: model.into(),
        context_window: None,
        pricing: None,
        plan: false,
    }
}

async fn run(p: &dyn Provider) -> Result<one_core::ModelResponse, ProviderError> {
    let tool = one_core::prompt::bash_tool(120);
    let items = vec![Item::user("list the files")];
    let req = ModelRequest {
        system: "SYS",
        items: &items,
        session_id: "sess-1",
        tool: &tool,
    };
    let mut deltas = Vec::new();
    let mut sink = |d: Delta| deltas.push(d);
    p.stream(&req, &mut sink).await
}

fn first_call(r: &one_core::ModelResponse) -> String {
    r.items
        .iter()
        .find_map(|i| match i {
            Item::Assistant { calls, .. } => calls.first().map(|c| c.command.clone()),
            _ => None,
        })
        .unwrap()
}

#[tokio::test]
async fn openai_responses_over_http() {
    let (base, cap) = serve(200, include_str!("../fixtures/openai_responses_call.sse")).await;
    let p = openai::OpenAiResponses::new(
        info("openai", "gpt-t"),
        &base,
        openai::OpenAiAuth::ApiKey("sk-1".into()),
        None,
        true,
        true,
    );
    let r = run(&p).await.unwrap();
    assert_eq!(first_call(&r), "ls -la");
    let c = cap.lock().unwrap();
    assert_eq!(c.request_line, "POST /responses HTTP/1.1");
    assert_eq!(c.header("authorization"), Some("Bearer sk-1"));
    assert_eq!(c.body["prompt_cache_key"], "sess-1");
    assert_eq!(c.body["input"][0]["role"], "developer");
    assert_eq!(c.body["input"][1]["content"], "list the files");
}

#[tokio::test]
async fn anthropic_over_http() {
    let (base, cap) = serve(200, include_str!("../fixtures/anthropic_call.sse")).await;
    let p = anthropic::AnthropicMessages::new(
        info("anthropic", "claude-t"),
        &format!("{base}/v1"),
        "ak".into(),
        None,
        true,
        32_000,
    );
    let r = run(&p).await.unwrap();
    assert_eq!(first_call(&r), "ls -la");
    let c = cap.lock().unwrap();
    assert_eq!(c.request_line, "POST /v1/messages HTTP/1.1");
    assert_eq!(c.header("x-api-key"), Some("ak"));
    assert_eq!(c.header("anthropic-version"), Some(anthropic::API_VERSION));
    assert_eq!(c.body["messages"][0]["role"], "user");
    assert_eq!(c.body["max_tokens"], 32_000);
}

#[tokio::test]
async fn gemini_over_http() {
    let (base, cap) = serve(200, include_str!("../fixtures/gemini_call.sse")).await;
    let p = gemini::Gemini::new(
        info("gemini", "gemini-t"),
        &format!("{base}/v1beta"),
        "gk".into(),
        None,
        true,
    );
    let r = run(&p).await.unwrap();
    assert_eq!(first_call(&r), "ls -la");
    let c = cap.lock().unwrap();
    assert_eq!(
        c.request_line,
        "POST /v1beta/models/gemini-t:streamGenerateContent?alt=sse HTTP/1.1"
    );
    assert_eq!(c.header("x-goog-api-key"), Some("gk"));
    assert_eq!(c.body["contents"][0]["parts"][0]["text"], "list the files");
}

#[tokio::test]
async fn chat_over_http() {
    let (base, cap) = serve(200, include_str!("../fixtures/chat_deepseek_call.sse")).await;
    let p = chat::ChatCompletions::new(
        info("deepseek", "deepseek-t"),
        &base,
        "dk".into(),
        chat::Quirks::DeepSeek,
        None,
        true,
    );
    let r = run(&p).await.unwrap();
    assert_eq!(first_call(&r), "ls -la");
    let c = cap.lock().unwrap();
    assert_eq!(c.request_line, "POST /chat/completions HTTP/1.1");
    assert_eq!(c.header("authorization"), Some("Bearer dk"));
    assert_eq!(c.body["messages"][1]["content"], "list the files");
}

#[tokio::test]
async fn http_errors_are_classified() {
    let (base, _) = serve(
        400,
        r#"{"error":{"message":"bad things","type":"invalid_request_error"}}"#,
    )
    .await;
    let p = chat::ChatCompletions::new(
        info("x", "m"),
        &base,
        "k".into(),
        chat::Quirks::Generic,
        None,
        false,
    );
    assert!(
        matches!(run(&p).await, Err(ProviderError::Rejected { message }) if message.contains("bad things"))
    );

    let (base, _) = serve(
        529,
        r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#,
    )
    .await;
    let p = anthropic::AnthropicMessages::new(
        info("anthropic", "m"),
        &base,
        "k".into(),
        None,
        false,
        4096,
    );
    assert!(matches!(run(&p).await, Err(ProviderError::Transient(_))));

    let (base, _) = serve(
        429,
        r#"{"error":{"code":429,"message":"slow down","status":"RESOURCE_EXHAUSTED"}}"#,
    )
    .await;
    let p = gemini::Gemini::new(info("gemini", "m"), &base, "k".into(), None, false);
    assert!(matches!(
        run(&p).await,
        Err(ProviderError::RateLimited { .. })
    ));
}

#[tokio::test]
async fn truncated_stream_is_transient() {
    let (base, _) = serve(
        200,
        "event: response.created\ndata: {\"type\":\"response.created\"}\n\n",
    )
    .await;
    let p = openai::OpenAiResponses::new(
        info("openai", "m"),
        &base,
        openai::OpenAiAuth::ApiKey("k".into()),
        None,
        false,
        false,
    );
    assert!(matches!(run(&p).await, Err(ProviderError::Transient(_))));
}
