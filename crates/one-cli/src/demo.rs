//! `--demo`: a scripted model that streams realistic output, for trying the UI without a provider.

use async_trait::async_trait;
use one_core::{
    Call, Delta, Item, ModelInfo, ModelRequest, ModelResponse, Opaque, Provider, ProviderError,
    Usage,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

pub struct DemoProvider {
    step: AtomicUsize,
}

impl DemoProvider {
    pub fn new() -> Self {
        Self {
            step: AtomicUsize::new(0),
        }
    }
}

async fn stream_text(text: &str, reasoning: bool, on_delta: &mut (dyn FnMut(Delta) + Send)) {
    for chunk in text.split_inclusive(' ') {
        on_delta(if reasoning {
            Delta::Reasoning(chunk.into())
        } else {
            Delta::Text(chunk.into())
        });
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn call(id: &str, command: &str, description: &str) -> Call {
    Call {
        id: id.into(),
        command: command.into(),
        timeout_s: None,
        description: Some(description.into()),
    }
}

#[async_trait]
impl Provider for DemoProvider {
    fn info(&self) -> ModelInfo {
        ModelInfo {
            provider: "demo".into(),
            model: "scripted".into(),
            context_window: Some(400_000),
            pricing: None,
            plan: true,
        }
    }

    async fn stream(
        &self,
        req: &ModelRequest<'_>,
        on_delta: &mut (dyn FnMut(Delta) + Send),
    ) -> Result<ModelResponse, ProviderError> {
        let n = self.step.fetch_add(1, Ordering::SeqCst);
        let bytes: usize = one_core::transcript::serialize(req.items).len();
        let usage = Usage {
            input_tokens: 3_000 + bytes as u64 / 4,
            cached_tokens: 2_400,
            output_tokens: 120,
            ..Default::default()
        };
        tokio::time::sleep(Duration::from_millis(400)).await;
        let reasoning = |s: &str| Item::Reasoning {
            id: None,
            summary: s.into(),
            opaque: Some(Opaque {
                provider: "demo".into(),
                model: "scripted".into(),
                data: serde_json::json!("…"),
            }),
        };
        let items = match n {
            0 => {
                let r = "**Surveying the project**\n\nI'll list the files and check the size of the manifest before changing anything.";
                stream_text(r, true, on_delta).await;
                let t = "Let me look around first.";
                stream_text(t, false, on_delta).await;
                on_delta(Delta::CallStarted { id: "demo1".into() });
                vec![
                    reasoning(r),
                    Item::assistant(
                        t,
                        vec![call(
                            "demo1",
                            "ls -la | head -20 && wc -l Cargo.toml 2>/dev/null; sleep 1",
                            "List the project",
                        )],
                    ),
                ]
            }
            1 => {
                let r = "The meter lines are not useful to keep; I'll drop them from my context.";
                stream_text(r, true, on_delta).await;
                on_delta(Delta::CallStarted { id: "demo2".into() });
                vec![
                    reasoning(r),
                    Item::assistant(
                        "",
                        vec![call(
                            "demo2",
                            "sed -i '/\"role\":\"note\"/d' \"$ONE_TRANSCRIPT\" && wc -l < \"$ONE_TRANSCRIPT\"",
                            "Drop meter lines from my context",
                        )],
                    ),
                ]
            }
            2 => {
                let t = "Done. Here is what I found:\n\n- The directory listing ran **without errors**.\n- I removed the meter lines from my transcript, so the next call is smaller.\n\n```rust\nfn main() {\n    println!(\"one tool, one file\");\n}\n```\n\nAsk me anything else — this is a scripted demo, so the next answers are canned.";
                stream_text(t, false, on_delta).await;
                vec![Item::assistant(t, vec![])]
            }
            _ => {
                let t = "*(demo)* I'm a scripted model. Start `one` without `--demo` to talk to a real one.";
                stream_text(t, false, on_delta).await;
                vec![Item::assistant(t, vec![])]
            }
        };
        Ok(ModelResponse { items, usage })
    }
}
