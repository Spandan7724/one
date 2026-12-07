//! The conversation as a list of blocks, each rendered (and cached) to wrapped lines.

use crate::markdown;
use crate::theme::theme;
use crate::wrap::{truncate, wrap, wrap_prefixed};
use one_core::{Call, ContextEdit};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use std::cell::RefCell;
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthStr;

/// Keep at most this much tool output in memory per block (the full output is on disk).
const MAX_OUTPUT_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub enum ToolStatus {
    Pending,
    Running,
    Done {
        exit_code: Option<i32>,
        status: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NoteLevel {
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone)]
pub enum Kind {
    User {
        text: String,
        images: usize,
    },
    Assistant {
        text: String,
    },
    Reasoning {
        text: String,
    },
    Tool {
        call: Call,
        output: String,
        status: ToolStatus,
        started: Option<Instant>,
        duration: Option<Duration>,
        truncated: bool,
        output_path: Option<std::path::PathBuf>,
    },
    Edit(ContextEdit),
    Note {
        text: String,
        level: NoteLevel,
    },
}

/// (width, version, expanded, lines)
type CachedRender = (usize, u64, bool, Vec<Line<'static>>);

pub struct Block {
    pub kind: Kind,
    /// Still receiving deltas.
    pub streaming: bool,
    pub expanded: bool,
    version: u64,
    cache: RefCell<Option<CachedRender>>,
}

pub struct RenderCtx {
    pub tick: u64,
    pub show_reasoning: bool,
    pub expand_tools: bool,
}

impl Block {
    pub fn new(kind: Kind) -> Self {
        Self {
            kind,
            streaming: false,
            expanded: false,
            version: 0,
            cache: RefCell::new(None),
        }
    }

    pub fn streaming(kind: Kind) -> Self {
        Self {
            streaming: true,
            ..Self::new(kind)
        }
    }

    /// Mark changed (invalidates the render cache).
    pub fn touch(&mut self) {
        self.version += 1;
    }

    pub fn append_output(&mut self, chunk: &str) {
        if let Kind::Tool { output, .. } = &mut self.kind {
            output.push_str(chunk);
            if output.len() > MAX_OUTPUT_BYTES {
                let mut cut = output.len() - MAX_OUTPUT_BYTES;
                while !output.is_char_boundary(cut) {
                    cut += 1;
                }
                output.replace_range(..cut, "");
            }
            self.touch();
        }
    }

    pub fn append_text(&mut self, delta: &str) {
        match &mut self.kind {
            Kind::Assistant { text } | Kind::Reasoning { text } => text.push_str(delta),
            _ => return,
        }
        self.touch();
    }

    pub fn is_running_tool(&self) -> bool {
        matches!(
            &self.kind,
            Kind::Tool {
                status: ToolStatus::Running,
                ..
            }
        )
    }

    /// Can a click toggle this block?
    pub fn is_expandable(&self) -> bool {
        matches!(
            self.kind,
            Kind::Tool { .. } | Kind::Reasoning { .. } | Kind::Edit(_)
        )
    }

    pub fn lines(&self, width: usize, ctx: &RenderCtx) -> Vec<Line<'static>> {
        let animated = self.is_running_tool();
        let expanded = self.expanded
            || match self.kind {
                Kind::Tool { .. } => ctx.expand_tools,
                Kind::Reasoning { .. } => ctx.show_reasoning,
                _ => false,
            };
        if !animated
            && let Some((w, v, e, lines)) = self.cache.borrow().as_ref()
            && *w == width
            && *v == self.version
            && *e == expanded
        {
            return lines.clone();
        }
        let lines = self.render(width, ctx, expanded);
        if !animated {
            *self.cache.borrow_mut() = Some((width, self.version, expanded, lines.clone()));
        }
        lines
    }

    fn render(&self, width: usize, ctx: &RenderCtx, expanded: bool) -> Vec<Line<'static>> {
        let th = theme();
        match &self.kind {
            Kind::User { text, images } => {
                let mut out = Vec::new();
                let bar = Span::styled(th.user_bar, th.user_bar());
                let mut body: Vec<Line<'static>> = Vec::new();
                for l in text.lines() {
                    body.extend(wrap(
                        &Line::from(Span::styled(l.to_string(), th.user())),
                        width.saturating_sub(3),
                        &[],
                    ));
                }
                if *images > 0 {
                    body.push(Line::from(Span::styled(
                        format!("[{images} image(s)]"),
                        th.dim().bg(th.user_bg),
                    )));
                }
                if body.is_empty() {
                    body.push(Line::from(""));
                }
                for mut row in body {
                    let w: usize = row.spans.iter().map(|s| s.content.width()).sum();
                    let mut spans = vec![bar.clone()];
                    spans.append(&mut row.spans);
                    let pad = width.saturating_sub(w + th.user_bar.width());
                    spans.push(Span::styled(" ".repeat(pad), th.user()));
                    out.push(Line::from(spans));
                }
                out
            }
            Kind::Assistant { text } => {
                let mut lines = markdown::render(text, width);
                while lines
                    .last()
                    .is_some_and(|l| l.spans.iter().all(|s| s.content.trim().is_empty()))
                {
                    lines.pop();
                }
                if self.streaming && lines.is_empty() {
                    lines.push(Line::from(Span::styled(th.folded, th.dim())));
                }
                lines
            }
            Kind::Reasoning { text } => {
                let mut out = vec![Line::from(vec![
                    Span::styled(th.reasoning_icon, th.dim()),
                    Span::styled(
                        if self.streaming {
                            "Thinking"
                        } else {
                            "Thought"
                        },
                        th.reasoning(),
                    ),
                ])];
                let indent = vec![Span::raw("  ")];
                let mut body = Vec::new();
                for l in text
                    .trim()
                    .lines()
                    .filter(|l| expanded || !l.trim().is_empty())
                {
                    body.extend(wrap_prefixed(
                        Line::from(Span::styled(
                            l.trim_start_matches("**")
                                .trim_end_matches("**")
                                .to_string(),
                            th.reasoning(),
                        )),
                        width,
                        indent.clone(),
                        indent.clone(),
                    ));
                }
                if !expanded && body.len() > th.reasoning_preview_lines {
                    // While streaming show the newest lines; afterwards the first ones.
                    let n = th.reasoning_preview_lines;
                    body = if self.streaming {
                        body.split_off(body.len() - n)
                    } else {
                        body.into_iter().take(n).collect()
                    };
                    if let Some(last) = body.last_mut() {
                        last.spans
                            .push(Span::styled(format!(" {}", th.folded), th.dim()));
                    }
                }
                out.extend(body);
                out
            }
            Kind::Tool {
                call,
                output,
                status,
                started,
                duration,
                truncated,
                ..
            } => {
                let (icon, icon_style) = match status {
                    ToolStatus::Pending => (th.tool_pending.to_string(), th.dim()),
                    ToolStatus::Running => {
                        let frames = th.tool_running;
                        (
                            frames[(ctx.tick as usize) % frames.len()].to_string(),
                            th.accent(),
                        )
                    }
                    ToolStatus::Done {
                        exit_code: Some(0), ..
                    } => (th.tool_ok.to_string(), th.ok()),
                    ToolStatus::Done { .. } => (th.tool_err.to_string(), th.err()),
                };
                let elapsed = match (duration, started) {
                    (Some(d), _) => Some(*d),
                    (None, Some(s)) => Some(s.elapsed()),
                    _ => None,
                };
                let mut right = String::new();
                if let ToolStatus::Done { exit_code, status } = status
                    && *exit_code != Some(0)
                {
                    right.push_str(status);
                    right.push_str(th.separator);
                }
                if let Some(d) = elapsed {
                    right.push_str(&one_core::bash::fmt_secs(d));
                }
                if *truncated {
                    right.push_str(th.separator);
                    right.push_str("truncated");
                }
                let first_cmd_line = call.command.lines().next().unwrap_or("").to_string();
                let title = call.description.clone().filter(|d| !d.trim().is_empty());
                let head_text = title
                    .clone()
                    .unwrap_or_else(|| format!("$ {first_cmd_line}"));
                let avail = width.saturating_sub(icon.width() + 1 + right.width() + 2);
                let head = truncate(&head_text, avail);
                let pad = width.saturating_sub(icon.width() + 1 + head.width() + right.width());
                let head_style = if title.is_some() {
                    th.tool_title()
                } else {
                    th.tool_command()
                };
                let mut out = vec![Line::from(vec![
                    Span::styled(icon, icon_style),
                    Span::raw(" "),
                    Span::styled(head, head_style),
                    Span::raw(" ".repeat(pad)),
                    Span::styled(right, th.dim()),
                ])];
                let gutter = Span::styled(th.tool_gutter, th.faint());
                if title.is_some() || expanded {
                    let cmd_lines: Vec<&str> = call.command.lines().collect();
                    let shown = if expanded { cmd_lines.len() } else { 1 };
                    for (i, l) in cmd_lines.iter().take(shown).enumerate() {
                        let prefix = if i == 0 { "$ " } else { "  " };
                        let mut text = format!("{prefix}{l}");
                        if !expanded && cmd_lines.len() > 1 {
                            text.push_str(&format!(" {}", th.folded));
                        }
                        out.push(Line::from(vec![
                            Span::raw("  "),
                            Span::styled(
                                truncate(&text, width.saturating_sub(2)),
                                th.tool_command(),
                            ),
                        ]));
                    }
                }
                let lines: Vec<&str> = output.lines().collect();
                let keep = if expanded {
                    th.tool_expanded_lines
                } else {
                    th.tool_preview_lines
                };
                let skip = lines.len().saturating_sub(keep);
                if skip > 0 {
                    out.push(Line::from(vec![
                        gutter.clone(),
                        Span::styled(format!("{} {skip} more line(s)", th.folded), th.faint()),
                    ]));
                }
                for l in &lines[skip..] {
                    let clean = strip_ansi(l);
                    if expanded {
                        out.extend(wrap_prefixed(
                            Line::from(Span::styled(clean, th.tool_output())),
                            width,
                            vec![gutter.clone()],
                            vec![gutter.clone()],
                        ));
                    } else {
                        out.push(Line::from(vec![
                            gutter.clone(),
                            Span::styled(
                                truncate(&clean, width.saturating_sub(th.tool_gutter.width())),
                                th.tool_output(),
                            ),
                        ]));
                    }
                }
                out
            }
            Kind::Edit(e) => {
                let (icon, style) = if e.accepted {
                    (th.edit_icon, th.edit())
                } else {
                    (th.edit_rejected_icon, th.warn())
                };
                let summary = if e.accepted {
                    format!(
                        "Context edited{}{} → {} lines{}~{} → ~{} tokens",
                        th.separator,
                        e.lines_before,
                        e.lines_after,
                        th.separator,
                        one_core::meter::fmt_tokens(e.tokens_before),
                        one_core::meter::fmt_tokens(e.tokens_after)
                    )
                } else {
                    "Context edit rejected".to_string()
                };
                let hint = "ctrl+e diff";
                let pad = width.saturating_sub(icon.width() + summary.width() + hint.width());
                let mut out = vec![Line::from(vec![
                    Span::styled(icon, style),
                    Span::styled(summary, style.patch(th.bold())),
                    Span::raw(" ".repeat(pad)),
                    Span::styled(hint, th.faint()),
                ])];
                if !e.accepted || expanded {
                    let msg = e.message.trim_start_matches("[one] ").to_string();
                    out.extend(wrap_prefixed(
                        Line::from(Span::styled(msg, th.dim())),
                        width,
                        vec![Span::raw("  ")],
                        vec![Span::raw("  ")],
                    ));
                }
                out
            }
            Kind::Note { text, level } => {
                let (icon, style) = match level {
                    NoteLevel::Info => (th.note_icon, th.dim()),
                    NoteLevel::Warn => (th.note_icon, th.warn()),
                    NoteLevel::Error => (th.error_icon, th.err()),
                };
                let mut out = Vec::new();
                for (i, l) in text.lines().enumerate() {
                    let first = if i == 0 {
                        vec![Span::styled(icon, style)]
                    } else {
                        vec![Span::raw("  ")]
                    };
                    out.extend(wrap_prefixed(
                        Line::from(Span::styled(l.to_string(), style)),
                        width,
                        first,
                        vec![Span::raw("  ")],
                    ));
                }
                out
            }
        }
    }
}

/// Remove ANSI escape sequences and control characters (tool output is shown as plain text).
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => {
                if chars.peek() == Some(&'[') {
                    chars.next();
                    while let Some(&n) = chars.peek() {
                        chars.next();
                        if ('@'..='~').contains(&n) {
                            break;
                        }
                    }
                } else if chars.peek() == Some(&']') {
                    // OSC: until BEL or ST.
                    while let Some(n) = chars.next() {
                        if n == '\x07' || (n == '\x1b' && chars.peek() == Some(&'\\')) {
                            chars.next();
                            break;
                        }
                    }
                } else {
                    chars.next();
                }
            }
            '\t' => out.push_str("    "),
            '\r' => {}
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Style helper so callers don't need ratatui imports for the common blank line.
pub fn blank() -> Line<'static> {
    Line::from(Span::styled("", Style::default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(lines: &[Line]) -> Vec<String> {
        lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect()
    }

    fn ctx() -> RenderCtx {
        RenderCtx {
            tick: 0,
            show_reasoning: false,
            expand_tools: false,
        }
    }

    #[test]
    fn tool_block_preview_and_expand() {
        let call = Call {
            id: "c".into(),
            command: "seq 10".into(),
            timeout_s: None,
            description: Some("Count".into()),
        };
        let mut b = Block::new(Kind::Tool {
            call,
            output: (1..=10).map(|i| format!("{i}\n")).collect(),
            status: ToolStatus::Done {
                exit_code: Some(0),
                status: "exit 0".into(),
            },
            started: None,
            duration: Some(Duration::from_millis(1200)),
            truncated: false,
            output_path: None,
        });
        let p = plain(&b.lines(40, &ctx()));
        assert!(p[0].starts_with("✓ Count"));
        assert!(p[0].ends_with("1.2s"));
        assert_eq!(p[0].width(), 40);
        assert_eq!(p[1], "  $ seq 10");
        assert!(p[2].contains("6 more line"));
        assert!(p[3].starts_with("  │ 7"));
        assert_eq!(p.len(), 2 + 1 + 4);
        b.expanded = true;
        assert_eq!(b.lines(40, &ctx()).len(), 2 + 10);
    }

    #[test]
    fn user_block_is_padded() {
        let b = Block::new(Kind::User {
            text: "hi".into(),
            images: 0,
        });
        let p = plain(&b.lines(20, &ctx()));
        assert_eq!(p[0].width(), 20);
    }

    #[test]
    fn strips_ansi() {
        assert_eq!(strip_ansi("\x1b[31mred\x1b[0m\tx\r"), "red    x");
    }
}
