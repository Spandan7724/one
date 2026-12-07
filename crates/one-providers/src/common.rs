//! Helpers shared by the adapters.

use base64::Engine;
use one_core::{Call, ProviderError};
use serde_json::Value;

pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(concat!("one/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(20))
        .build()
        .expect("http client")
}

/// Build a [`Call`] from the model's raw JSON arguments.
pub fn call_from_arguments(id: &str, arguments: &str) -> Call {
    let v: Value = serde_json::from_str(arguments).unwrap_or(Value::Null);
    call_from_value(id, &v)
}

pub fn call_from_value(id: &str, v: &Value) -> Call {
    Call {
        id: id.to_string(),
        command: v
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        timeout_s: v
            .get("timeout_s")
            .and_then(|t| t.as_u64().or_else(|| t.as_f64().map(|f| f as u64))),
        description: v
            .get("description")
            .and_then(Value::as_str)
            .map(String::from),
    }
}

/// The arguments object to send back for a call.
pub fn call_arguments(call: &Call) -> Value {
    let mut m = serde_json::Map::new();
    m.insert("command".into(), Value::String(call.command.clone()));
    if let Some(t) = call.timeout_s {
        m.insert("timeout_s".into(), t.into());
    }
    if let Some(d) = &call.description {
        m.insert("description".into(), Value::String(d.clone()));
    }
    Value::Object(m)
}

/// Load an image referenced by path as (mime type, base64 data).
pub fn load_image(path: &str) -> Result<(String, String), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let mime = match std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_lowercase)
        .as_deref()
    {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        _ => sniff_mime(&bytes).ok_or_else(|| format!("{path}: unsupported image type"))?,
    };
    Ok((
        mime.to_string(),
        base64::engine::general_purpose::STANDARD.encode(bytes),
    ))
}

fn sniff_mime(b: &[u8]) -> Option<&'static str> {
    if b.starts_with(b"\x89PNG") {
        Some("image/png")
    } else if b.starts_with(&[0xFF, 0xD8]) {
        Some("image/jpeg")
    } else if b.starts_with(b"GIF8") {
        Some("image/gif")
    } else if b.len() > 12 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// Pull a human-readable message out of an error body (OpenAI, Anthropic, Gemini and generic shapes).
pub fn error_message(body: &str) -> String {
    let v: Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(_) => return body.chars().take(500).collect(),
    };
    let v = if let Value::Array(a) = &v {
        a.first().cloned().unwrap_or(Value::Null)
    } else {
        v
    };
    let err = v.get("error").unwrap_or(&v);
    let msg = err
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| v.get("detail").and_then(Value::as_str))
        .or_else(|| err.as_str())
        .map(String::from)
        .unwrap_or_else(|| body.chars().take(500).collect());
    let code = err
        .get("code")
        .and_then(|c| {
            c.as_str()
                .map(String::from)
                .or_else(|| c.as_i64().map(|n| n.to_string()))
        })
        .or_else(|| err.get("type").and_then(Value::as_str).map(String::from));
    match code {
        Some(c) if !msg.contains(&c) => format!("{msg} ({c})"),
        _ => msg,
    }
}

/// Map an HTTP error status + body to a [`ProviderError`].
pub fn classify_http(status: u16, body: &str, retry_after: Option<u64>) -> ProviderError {
    let message = error_message(body);
    match status {
        400 | 404 | 413 | 422 => ProviderError::Rejected { message },
        401 | 403 => ProviderError::Auth(message),
        408 | 409 | 425 => ProviderError::Transient(format!("HTTP {status}: {message}")),
        429 => {
            // Quota exhaustion is not worth retrying.
            let m = message.to_lowercase();
            if m.contains("quota")
                || m.contains("usage_limit")
                || m.contains("usage limit")
                || m.contains("billing")
            {
                ProviderError::Other(format!("usage limit reached: {message}"))
            } else {
                ProviderError::RateLimited {
                    message,
                    retry_after_s: retry_after,
                }
            }
        }
        500..=599 => ProviderError::Transient(format!("HTTP {status}: {message}")),
        _ => ProviderError::Other(format!("HTTP {status}: {message}")),
    }
}

pub fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    headers
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<f64>().ok())
        .map(|f| f.ceil() as u64)
}

pub fn network_error(e: reqwest::Error) -> ProviderError {
    ProviderError::Transient(format!("network error: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_roundtrip() {
        let c = call_from_arguments(
            "c1",
            r#"{"command":"ls -la","timeout_s":30,"description":"List"}"#,
        );
        assert_eq!(c.command, "ls -la");
        assert_eq!(c.timeout_s, Some(30));
        assert_eq!(
            call_arguments(&c),
            serde_json::json!({"command":"ls -la","timeout_s":30,"description":"List"})
        );
        assert_eq!(call_from_arguments("c2", "{bad").command, "");
    }

    #[test]
    fn error_messages() {
        assert_eq!(
            error_message(r#"{"error":{"message":"bad input","code":"invalid_value"}}"#),
            "bad input (invalid_value)"
        );
        assert_eq!(error_message(r#"{"detail":"nope"}"#), "nope");
        assert_eq!(error_message("plain"), "plain");
        assert!(matches!(
            classify_http(400, "{}", None),
            ProviderError::Rejected { .. }
        ));
        assert!(matches!(
            classify_http(503, "x", None),
            ProviderError::Transient(_)
        ));
        assert!(matches!(
            classify_http(
                429,
                r#"{"error":{"code":"subscription_sharing_usage_limit_exceeded","message":"limit"}}"#,
                None
            ),
            ProviderError::Other(_)
        ));
        assert!(matches!(
            classify_http(429, "slow down", Some(3)),
            ProviderError::RateLimited {
                retry_after_s: Some(3),
                ..
            }
        ));
    }
}
