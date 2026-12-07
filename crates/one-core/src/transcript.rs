//! The transcript: our provider-neutral message schema, JSONL parsing, and repair.
//!
//! One message per line. The model may edit the file freely; [`parse`] reports line-level errors and
//! [`repair`] fixes the structural problems that can be fixed without guessing.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// Text used for a tool result the model removed while keeping the call.
pub const STUB_RESULT: &str = "[no result: removed from context]";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "lowercase")]
pub enum Item {
    User {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<u64>,
        #[serde(default)]
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageRef>,
    },
    Assistant {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<u64>,
        #[serde(default)]
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        calls: Vec<Call>,
    },
    Reasoning {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<u64>,
        #[serde(default)]
        summary: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        opaque: Option<Opaque>,
    },
    Tool {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<u64>,
        call_id: String,
        #[serde(default)]
        text: String,
    },
    Note {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<u64>,
        text: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImageRef {
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Call {
    pub id: String,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_s: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Provider-specific reasoning state, sent back unchanged to the provider that produced it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Opaque {
    pub provider: String,
    #[serde(default)]
    pub model: String,
    pub data: serde_json::Value,
}

impl Item {
    pub fn user(text: impl Into<String>) -> Self {
        Item::User {
            id: None,
            text: text.into(),
            images: vec![],
        }
    }
    pub fn note(text: impl Into<String>) -> Self {
        Item::Note {
            id: None,
            text: text.into(),
        }
    }
    pub fn assistant(text: impl Into<String>, calls: Vec<Call>) -> Self {
        Item::Assistant {
            id: None,
            text: text.into(),
            calls,
        }
    }
    pub fn tool(call_id: impl Into<String>, text: impl Into<String>) -> Self {
        Item::Tool {
            id: None,
            call_id: call_id.into(),
            text: text.into(),
        }
    }

    pub fn role(&self) -> &'static str {
        match self {
            Item::User { .. } => "user",
            Item::Assistant { .. } => "assistant",
            Item::Reasoning { .. } => "reasoning",
            Item::Tool { .. } => "tool",
            Item::Note { .. } => "note",
        }
    }

    pub fn id(&self) -> Option<u64> {
        match self {
            Item::User { id, .. }
            | Item::Assistant { id, .. }
            | Item::Reasoning { id, .. }
            | Item::Tool { id, .. }
            | Item::Note { id, .. } => *id,
        }
    }

    pub fn set_id(&mut self, new: u64) {
        match self {
            Item::User { id, .. }
            | Item::Assistant { id, .. }
            | Item::Reasoning { id, .. }
            | Item::Tool { id, .. }
            | Item::Note { id, .. } => *id = Some(new),
        }
    }

    pub fn is_reasoning(&self) -> bool {
        matches!(self, Item::Reasoning { .. })
    }
}

/// A line the parser could not accept.
#[derive(Debug, Clone, PartialEq)]
pub struct LineError {
    /// 1-based line number in the file.
    pub line: usize,
    pub message: String,
}

impl std::fmt::Display for LineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

/// Parse a JSONL transcript. Blank lines are ignored. Any bad line fails the whole parse,
/// returning every error found (so the model can fix them all at once).
pub fn parse(text: &str) -> Result<Vec<Item>, Vec<LineError>> {
    let mut items = Vec::new();
    let mut errors = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match serde_json::from_str::<Item>(trimmed) {
            Ok(item) => items.push(item),
            Err(e) => errors.push(LineError {
                line: i + 1,
                message: e.to_string(),
            }),
        }
    }
    if errors.is_empty() {
        Ok(items)
    } else {
        Err(errors)
    }
}

/// Serialize to JSONL (one item per line, trailing newline).
pub fn serialize(items: &[Item]) -> String {
    let mut out = String::new();
    for item in items {
        // Serializing our own types cannot fail.
        out.push_str(&serde_json::to_string(item).expect("serialize item"));
        out.push('\n');
    }
    out
}

/// What [`repair`] changed.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct RepairReport {
    /// Calls that had no result and received a stub.
    pub stubbed_calls: usize,
    /// Tool results dropped because no earlier call matched (or a duplicate result).
    pub dropped_results: usize,
}

impl RepairReport {
    pub fn is_empty(&self) -> bool {
        self.stubbed_calls == 0 && self.dropped_results == 0
    }

    pub fn describe(&self) -> Option<String> {
        let mut parts = Vec::new();
        if self.stubbed_calls > 0 {
            parts.push(format!(
                "{} call(s) without a result got the stub \"{}\"",
                self.stubbed_calls, STUB_RESULT
            ));
        }
        if self.dropped_results > 0 {
            parts.push(format!(
                "{} tool result(s) without a matching earlier call were dropped",
                self.dropped_results
            ));
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join("; "))
        }
    }
}

/// Make the transcript structurally valid:
/// - every call gets exactly one result, placed before the next non-tool message;
/// - results that answer no earlier call (or answer one twice) are dropped.
pub fn repair(items: Vec<Item>) -> (Vec<Item>, RepairReport) {
    let mut out = Vec::with_capacity(items.len());
    let mut report = RepairReport::default();
    let mut seen_calls: HashSet<String> = HashSet::new();
    let mut answered: HashSet<String> = HashSet::new();
    let mut outstanding: Vec<String> = Vec::new();

    fn flush(
        out: &mut Vec<Item>,
        outstanding: &mut Vec<String>,
        answered: &mut HashSet<String>,
        report: &mut RepairReport,
    ) {
        for call_id in outstanding.drain(..) {
            if answered.insert(call_id.clone()) {
                out.push(Item::tool(call_id, STUB_RESULT));
                report.stubbed_calls += 1;
            }
        }
    }

    for item in items {
        match item {
            Item::Tool { ref call_id, .. } => {
                if seen_calls.contains(call_id) && !answered.contains(call_id) {
                    answered.insert(call_id.clone());
                    outstanding.retain(|c| c != call_id);
                    out.push(item);
                } else {
                    report.dropped_results += 1;
                }
            }
            Item::Assistant { ref calls, .. } => {
                flush(&mut out, &mut outstanding, &mut answered, &mut report);
                for c in calls {
                    seen_calls.insert(c.id.clone());
                    if !answered.contains(&c.id) {
                        outstanding.push(c.id.clone());
                    }
                }
                out.push(item);
            }
            other => {
                flush(&mut out, &mut outstanding, &mut answered, &mut report);
                out.push(other);
            }
        }
    }
    flush(&mut out, &mut outstanding, &mut answered, &mut report);
    (out, report)
}

/// Rough token estimate for text with no provider count available (~4 bytes per token).
pub fn estimate_tokens_from_bytes(bytes: usize) -> u64 {
    (bytes as u64).div_ceil(4)
}

/// Remove every reasoning line. Returns how many were removed.
pub fn strip_reasoning(items: &mut Vec<Item>) -> usize {
    let before = items.len();
    items.retain(|i| !i.is_reasoning());
    before - items.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(id: &str) -> Call {
        Call {
            id: id.into(),
            command: "ls".into(),
            timeout_s: None,
            description: None,
        }
    }

    #[test]
    fn roundtrip_schema() {
        let text = r#"{"role":"user","id":1,"text":"fix the flaky test"}
{"role":"reasoning","id":2,"summary":"Looking…","opaque":{"provider":"openai","model":"m","data":"enc"}}
{"role":"assistant","id":3,"text":"Let me look.","calls":[{"id":"c1","command":"cargo test","timeout_s":300,"description":"Run tests"}]}
{"role":"tool","id":4,"call_id":"c1","text":"ok\n[exit 0, 1.0s]"}
{"role":"note","id":5,"text":"[one] turn 1"}
{"role":"user","text":"look","images":[{"path":"/tmp/x.png"}]}
"#;
        let items = parse(text).unwrap();
        assert_eq!(items.len(), 6);
        assert_eq!(items[5].id(), None);
        assert_eq!(serialize(&items), text);
    }

    #[test]
    fn parse_reports_all_bad_lines() {
        let text = "{\"role\":\"user\",\"text\":\"a\"}\nnot json\n\n{\"role\":\"wizard\"}\n";
        let errs = parse(text).unwrap_err();
        assert_eq!(errs.len(), 2);
        assert_eq!(errs[0].line, 2);
        assert_eq!(errs[1].line, 4);
    }

    #[test]
    fn tolerates_unknown_fields_and_missing_text() {
        let items = parse("{\"role\":\"assistant\",\"extra\":1}\n").unwrap();
        assert_eq!(items[0], Item::assistant("", vec![]));
    }

    #[test]
    fn repair_stubs_missing_results_before_next_message() {
        let items = vec![
            Item::user("go"),
            Item::assistant("", vec![call("a"), call("b")]),
            Item::tool("a", "out"),
            Item::note("meter"),
            Item::user("next"),
        ];
        let (fixed, report) = repair(items);
        assert_eq!(report.stubbed_calls, 1);
        assert_eq!(fixed[3], Item::tool("b", STUB_RESULT));
        assert_eq!(fixed[4], Item::note("meter"));
    }

    #[test]
    fn repair_drops_orphans_and_duplicates() {
        let items = vec![
            Item::tool("zzz", "orphan"),
            Item::assistant("", vec![call("a")]),
            Item::tool("a", "1"),
            Item::tool("a", "dup"),
        ];
        let (fixed, report) = repair(items);
        assert_eq!(report.dropped_results, 2);
        assert_eq!(fixed.len(), 2);
    }

    #[test]
    fn repair_stubs_at_end() {
        let (fixed, report) = repair(vec![Item::assistant("", vec![call("a")])]);
        assert_eq!(report.stubbed_calls, 1);
        assert_eq!(fixed.len(), 2);
    }

    #[test]
    fn repair_valid_is_noop() {
        let items = vec![
            Item::user("x"),
            Item::assistant("", vec![call("a")]),
            Item::tool("a", "1"),
            Item::assistant("done", vec![]),
        ];
        let (fixed, report) = repair(items.clone());
        assert!(report.is_empty());
        assert_eq!(fixed, items);
    }

    #[test]
    fn strip_reasoning_removes_only_reasoning() {
        let mut items = vec![
            Item::user("x"),
            Item::Reasoning {
                id: None,
                summary: "s".into(),
                opaque: None,
            },
            Item::assistant("y", vec![]),
        ];
        assert_eq!(strip_reasoning(&mut items), 1);
        assert_eq!(items.len(), 2);
    }
}
