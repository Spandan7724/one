//! Usage accounting and the meter line the model sees after every turn.

use crate::provider::{ModelInfo, Usage};
use serde::{Deserialize, Serialize};
use std::time::Duration;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Meter {
    pub turns: u64,
    /// Input tokens of the most recent call (what the context currently costs).
    pub context_tokens: u64,
    /// True when `context_tokens` is an estimate (after an edit, before the next call).
    pub context_estimated: bool,
    pub input_tokens: u64,
    pub cached_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: f64,
    /// Time spent working (model calls + tools), in seconds.
    pub elapsed_s: f64,
}

/// A point-in-time view for the UI.
#[derive(Debug, Clone, PartialEq)]
pub struct MeterSnapshot {
    pub meter: Meter,
    pub context_window: Option<u64>,
    pub plan: bool,
    pub model: String,
    pub line: String,
}

impl Meter {
    pub fn record_call(&mut self, usage: &Usage, info: &ModelInfo) {
        self.turns += 1;
        self.context_tokens = usage.input_tokens + usage.output_tokens;
        self.context_estimated = false;
        self.input_tokens += usage.input_tokens;
        self.cached_tokens += usage.cached_tokens;
        self.output_tokens += usage.output_tokens;
        if let Some(p) = info.pricing {
            self.cost_usd += p.cost(usage);
        }
    }

    /// After the transcript was edited: scale the last known context size by the byte ratio.
    pub fn estimate_after_edit(&mut self, old_bytes: usize, new_bytes: usize) -> u64 {
        let est = if self.context_tokens > 0 && old_bytes > 0 {
            (self.context_tokens as f64 * new_bytes as f64 / old_bytes as f64).round() as u64
        } else {
            crate::transcript::estimate_tokens_from_bytes(new_bytes)
        };
        self.context_tokens = est;
        self.context_estimated = true;
        est
    }

    pub fn add_elapsed(&mut self, d: Duration) {
        self.elapsed_s += d.as_secs_f64();
    }

    /// `[one] turn 14 · context 48.2k / 200k · in 310k (92% cached) · out 12k · $0.84 · 6m12s`
    pub fn line(&self, info: &ModelInfo) -> String {
        let window = info
            .context_window
            .map(|w| format!(" / {}", fmt_tokens(w)))
            .unwrap_or_default();
        let approx = if self.context_estimated { "~" } else { "" };
        let cached = (self.cached_tokens * 100)
            .checked_div(self.input_tokens)
            .map(|pct| format!(" ({pct}% cached)"))
            .unwrap_or_default();
        let cost = if info.plan {
            "plan".to_string()
        } else if info.pricing.is_some() {
            format!("${:.2}", self.cost_usd)
        } else {
            "cost unknown".to_string()
        };
        format!(
            "[one] turn {} · context {approx}{}{window} · in {}{cached} · out {} · {cost} · {}",
            self.turns,
            fmt_tokens(self.context_tokens),
            fmt_tokens(self.input_tokens),
            fmt_tokens(self.output_tokens),
            fmt_duration(self.elapsed_s),
        )
    }
}

pub fn fmt_tokens(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..10_000 => format!("{:.1}k", n as f64 / 1e3),
        10_000..1_000_000 => format!("{}k", (n as f64 / 1e3).round() as u64),
        _ => {
            let m = n as f64 / 1e6;
            if m.fract().abs() < 0.05 {
                format!("{}M", m.round() as u64)
            } else {
                format!("{m:.1}M")
            }
        }
    }
}

pub fn fmt_duration(secs: f64) -> String {
    let s = secs.round() as u64;
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m{:02}s", s / 60, s % 60),
        _ => format!("{}h{:02}m", s / 3600, (s % 3600) / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::Pricing;

    fn info(plan: bool) -> ModelInfo {
        ModelInfo {
            provider: "x".into(),
            model: "m".into(),
            context_window: Some(200_000),
            pricing: Some(Pricing {
                input: 3.0,
                output: 15.0,
                cache_read: Some(0.3),
                cache_write: None,
            }),
            plan,
        }
    }

    #[test]
    fn formats_like_the_design() {
        let mut m = Meter::default();
        let u = Usage {
            input_tokens: 48_000,
            cached_tokens: 44_160,
            output_tokens: 200,
            ..Default::default()
        };
        m.record_call(&u, &info(false));
        m.add_elapsed(Duration::from_secs(372));
        assert_eq!(
            m.line(&info(false)),
            "[one] turn 1 · context 48k / 200k · in 48k (92% cached) · out 200 · $0.03 · 6m12s"
        );
        assert!(m.line(&info(true)).contains("· plan ·"));
    }

    #[test]
    fn estimate_scales_by_bytes() {
        let mut m = Meter {
            context_tokens: 40_000,
            ..Default::default()
        };
        assert_eq!(m.estimate_after_edit(1000, 250), 10_000);
        assert!(m.line(&info(false)).contains("context ~10k"));
    }

    #[test]
    fn token_formatting() {
        assert_eq!(fmt_tokens(999), "999");
        assert_eq!(fmt_tokens(3_140), "3.1k");
        assert_eq!(fmt_tokens(400_000), "400k");
        assert_eq!(fmt_tokens(1_000_000), "1M");
        assert_eq!(fmt_tokens(1_050_000), "1.1M");
    }
}
