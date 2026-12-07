//! Headless mode: progress to stderr, the final reply to stdout.

use one_core::{Command, EngineHandle, Event};
use std::io::{IsTerminal, Write};

struct Style {
    on: bool,
}

impl Style {
    fn dim(&self, s: &str) -> String {
        if self.on {
            format!("\x1b[2m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    }
    fn bold(&self, s: &str) -> String {
        if self.on {
            format!("\x1b[1m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    }
    fn color(&self, code: u8, s: &str) -> String {
        if self.on {
            format!("\x1b[{code}m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    }
}

/// Run one task to completion. Returns false if the turn ended in an error.
pub async fn run(mut handle: EngineHandle, task: String) -> bool {
    let st = Style {
        on: std::io::stderr().is_terminal(),
    };
    let mut err = std::io::stderr();
    let _ = handle.commands.send(Command::Send(task.into()));

    // Ctrl-C interrupts the turn (the engine keeps the transcript valid).
    let interrupt = handle.commands.clone();
    tokio::spawn(async move {
        while tokio::signal::ctrl_c().await.is_ok() {
            let _ = interrupt.send(Command::Interrupt);
        }
    });

    let mut final_text = String::new();
    let mut failed = false;
    let mut streaming_reasoning = false;
    let mut streaming_text = false;
    let mut printed_turn = 0;
    while let Some(ev) = handle.events.recv().await {
        match ev {
            Event::Ready {
                session_dir, info, ..
            } => {
                let _ = writeln!(
                    err,
                    "{}",
                    st.dim(&format!(
                        "one · {}/{} · session {}",
                        info.provider,
                        info.model,
                        session_dir.display()
                    ))
                );
            }
            Event::ReasoningDelta(t) => {
                if !streaming_reasoning {
                    streaming_reasoning = true;
                    let _ = write!(err, "{}", st.dim("· "));
                }
                let _ = write!(err, "{}", st.dim(&t));
            }
            Event::TextDelta(t) => {
                if streaming_reasoning {
                    streaming_reasoning = false;
                    let _ = writeln!(err);
                }
                streaming_text = true;
                let _ = write!(err, "{t}");
            }
            Event::Reasoning { .. } => {
                if streaming_reasoning {
                    streaming_reasoning = false;
                    let _ = writeln!(err);
                }
            }
            Event::Assistant { text, calls } => {
                if streaming_text {
                    let _ = writeln!(err);
                    streaming_text = false;
                }
                if calls.is_empty() {
                    final_text = text;
                }
            }
            Event::ToolStarted { call, .. } => {
                let title = call.description.clone().unwrap_or_default();
                let _ = writeln!(
                    err,
                    "{} {}",
                    st.color(36, "$"),
                    st.bold(&first_line(&call.command, 200))
                );
                if !title.is_empty() {
                    let _ = writeln!(err, "  {}", st.dim(&title));
                }
            }
            Event::ToolFinished {
                status,
                duration,
                truncated,
                ..
            } => {
                let mark = if status == "exit 0" {
                    st.color(32, "✓")
                } else {
                    st.color(31, "✗")
                };
                let t = if truncated { " · truncated" } else { "" };
                let _ = writeln!(
                    err,
                    "  {mark} {}",
                    st.dim(&format!(
                        "{status} · {}{t}",
                        one_core::bash::fmt_secs(duration)
                    ))
                );
            }
            Event::ContextEdited(e) => {
                let _ = writeln!(
                    err,
                    "{}",
                    st.color(
                        if e.accepted { 35 } else { 33 },
                        &format!("◆ {}", e.message)
                    )
                );
            }
            Event::Note(n) => {
                if !n.starts_with("[one] loaded your edited") {
                    let _ = writeln!(err, "{}", st.color(33, &n));
                }
            }
            Event::Meter(m) => {
                // One line per turn; mid-turn updates (e.g. after an adopted edit) are for the TUI.
                if m.meter.turns > 0 && m.meter.turns != printed_turn {
                    printed_turn = m.meter.turns;
                    let _ = writeln!(err, "{}", st.dim(&m.line));
                }
            }
            Event::Retrying {
                attempt,
                wait,
                error,
            } => {
                let _ = writeln!(
                    err,
                    "{}",
                    st.color(
                        33,
                        &format!("retry {attempt} in {}s: {error}", wait.as_secs())
                    )
                );
            }
            Event::Error(e) => {
                failed = true;
                let _ = writeln!(err, "{}", st.color(31, &format!("error: {e}")));
            }
            Event::Idle { .. } => break,
            _ => {}
        }
    }
    let _ = handle.commands.send(Command::Shutdown);
    let _ = handle.task.await;
    if !final_text.is_empty() {
        println!("{final_text}");
    }
    !failed
}

fn first_line(s: &str, max: usize) -> String {
    let line = s.lines().next().unwrap_or("");
    let mut out: String = line.chars().take(max).collect();
    if s.lines().count() > 1 || line.chars().count() > max {
        out.push_str(" …");
    }
    out
}
