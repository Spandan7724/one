//! A scripted provider for offline tests of the loop.

use crate::provider::{
    Delta, ModelInfo, ModelRequest, ModelResponse, Provider, ProviderError, Usage,
};
use crate::transcript::{Call, Item};
use async_trait::async_trait;
use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

/// One scripted model step. It sees the request transcript and returns a response.
pub type Step = Box<dyn FnOnce(&[Item]) -> Result<ModelResponse, ProviderError> + Send>;

pub struct MockProvider {
    pub info: ModelInfo,
    steps: Mutex<VecDeque<Step>>,
    /// Every transcript the mock was called with.
    pub requests: Mutex<Vec<Vec<Item>>>,
    /// Delay before answering (to test interrupts).
    pub delay: Duration,
}

impl MockProvider {
    pub fn new(steps: Vec<Step>) -> Self {
        Self {
            info: ModelInfo {
                provider: "mock".into(),
                model: "mock-1".into(),
                context_window: Some(100_000),
                pricing: None,
                plan: false,
            },
            steps: Mutex::new(steps.into()),
            requests: Mutex::new(vec![]),
            delay: Duration::ZERO,
        }
    }

    pub fn remaining(&self) -> usize {
        self.steps.lock().unwrap().len()
    }
}

/// A step that replies with text only (ends the turn).
pub fn reply(text: &str) -> Step {
    let text = text.to_string();
    Box::new(move |_| Ok(response(vec![Item::assistant(text, vec![])])))
}

/// A step that makes one bash call.
pub fn bash(call_id: &str, command: &str) -> Step {
    let call = Call {
        id: call_id.into(),
        command: command.into(),
        timeout_s: None,
        description: None,
    };
    Box::new(move |_| Ok(response(vec![Item::assistant("", vec![call])])))
}

pub fn response(items: Vec<Item>) -> ModelResponse {
    ModelResponse {
        items,
        usage: Usage {
            input_tokens: 1000,
            cached_tokens: 500,
            output_tokens: 50,
            ..Default::default()
        },
    }
}

#[async_trait]
impl Provider for MockProvider {
    fn info(&self) -> ModelInfo {
        self.info.clone()
    }

    async fn stream(
        &self,
        req: &ModelRequest<'_>,
        on_delta: &mut (dyn FnMut(Delta) + Send),
    ) -> Result<ModelResponse, ProviderError> {
        self.requests.lock().unwrap().push(req.items.to_vec());
        if !self.delay.is_zero() {
            on_delta(Delta::Text("thinking…".into()));
            tokio::time::sleep(self.delay).await;
        }
        let step = self.steps.lock().unwrap().pop_front();
        let Some(step) = step else {
            return Err(ProviderError::Other("mock: no more scripted steps".into()));
        };
        let resp = step(req.items)?;
        for item in &resp.items {
            if let Item::Assistant { text, .. } = item
                && !text.is_empty()
            {
                on_delta(Delta::Text(text.clone()));
            }
        }
        Ok(resp)
    }
}
