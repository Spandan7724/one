//! The system prompt and the bash tool description. Both describe; neither prescribes.

use crate::provider::ToolSpec;
use std::path::Path;

pub const BUILTIN_PROMPT: &str = "\
You are running inside `one`, a minimal agent loop. The loop sends you this conversation, runs the \
tool calls you make, and appends their results. How you approach the task and how you use your \
context is up to you.

You have one tool, `bash`. It runs commands as the user, in the working directory, with no \
sandbox.

Your context is the file {transcript} (JSONL, one message per line, roles: user, assistant, \
reasoning, tool, note). The loop rewrites it after every turn. You may edit it in any way: delete \
lines, shorten tool output, summarise, reorder. If it changed, your version is what gets sent \
next, together with whatever the current turn produced. Lines with an unparseable edit are \
rejected and the previous version is kept; a note tells you why. Full output of every command \
is in {outputs}/.

To look at an image, append a user line with \"images\": [{\"path\": \"…\"}].

After each turn a meter line shows the turn number, context size / window, tokens in (cached \
share) and out, cost and elapsed time.

Replying without a tool call ends your turn and hands control back to the user.";

/// Baseline for benchmarks: same environment, but the transcript is not offered for editing.
pub const BASELINE_PROMPT: &str = "\
You are running inside `one`, a minimal agent loop. The loop sends you this conversation, runs the \
tool calls you make, and appends their results. How you approach the task is up to you.

You have one tool, `bash`. It runs commands as the user, in the working directory, with no \
sandbox. Full output of every command is in {outputs}/.

After each turn a meter line shows the turn number, context size / window, tokens in (cached \
share) and out, cost and elapsed time.

Replying without a tool call ends your turn and hands control back to the user.";

pub const TOOL_DESCRIPTION: &str = "\
Run a command with `bash -lc` in the working directory. stdin is /dev/null; stdout and stderr \
are combined. Long output is truncated in the middle; the full output is saved to a file named \
in the result. The process group is killed when the timeout expires. To run something longer, \
detach it (`nohup CMD > log 2>&1 &`) and check on it later.";

/// Facts appended to the prompt.
pub struct Facts<'a> {
    pub transcript: &'a Path,
    pub outputs: &'a Path,
    pub cwd: &'a Path,
    pub date: String,
}

/// Build the system prompt. `template` is the user's override (`~/.config/one/prompt.md`) if any.
pub fn system_prompt(template: Option<&str>, facts: &Facts) -> String {
    let template = template.unwrap_or(BUILTIN_PROMPT);
    let body = template
        .replace("{transcript}", &facts.transcript.display().to_string())
        .replace("{outputs}", &facts.outputs.display().to_string());
    format!(
        "{body}\n\nWorking directory: {}\nOS: {} ({})\nDate: {}",
        facts.cwd.display(),
        std::env::consts::OS,
        std::env::consts::ARCH,
        facts.date
    )
}

pub fn bash_tool(default_timeout_s: u64) -> ToolSpec {
    ToolSpec {
        name: "bash".into(),
        description: TOOL_DESCRIPTION.into(),
        parameters: serde_json::json!({
            "type": "object",
            "properties": {
                "command": {"type": "string", "description": "The command to run."},
                "timeout_s": {
                    "type": "integer",
                    "description": format!("Timeout in seconds (default {default_timeout_s}, max {}).", crate::bash::MAX_TIMEOUT_S)
                },
                "description": {"type": "string", "description": "A few words for the person watching."}
            },
            "required": ["command"]
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_is_short_and_filled_in() {
        let p = system_prompt(
            None,
            &Facts {
                transcript: Path::new("/s/transcript.jsonl"),
                outputs: Path::new("/s/outputs"),
                cwd: Path::new("/w"),
                date: "2026-12-07".into(),
            },
        );
        assert!(p.contains("/s/transcript.jsonl"));
        assert!(p.contains("Working directory: /w"));
        let words = BUILTIN_PROMPT.split_whitespace().count();
        assert!(words < 260, "prompt has {words} words");
    }
}
