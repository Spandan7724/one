//! Drawing. Layout: conversation · status/queue · input · footer.

use crate::app::{App, Overlay};
use crate::blocks::blank;
use crate::theme::theme;
use crate::wrap::truncate;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block as Border, Borders, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

pub fn draw(f: &mut Frame, app: &mut App) {
    let th = theme();
    let area = f.area();
    let margin = th.margin;
    let inner_w = area.width.saturating_sub(margin * 2).max(10);

    // Input height grows with its content.
    let (input_rows, _) = app
        .input
        .layout((inner_w as usize).saturating_sub(th.prompt.width()));
    let input_h = (input_rows.len() as u16).clamp(1, th.input_max_lines);
    let slash = app.slash_matches();
    let extra_h =
        app.queued.len().min(3) as u16 + app.status.is_some() as u16 + slash.len().min(6) as u16;

    let [conv, extra, input, footer] = Layout::vertical([
        Constraint::Min(3),
        Constraint::Length(extra_h),
        Constraint::Length(input_h + 2),
        Constraint::Length(1),
    ])
    .areas(area);

    draw_conversation(
        f,
        app,
        Rect {
            x: conv.x + margin,
            width: inner_w,
            ..conv
        },
    );
    draw_extra(
        f,
        app,
        Rect {
            x: extra.x + margin,
            width: inner_w,
            ..extra
        },
        &slash,
    );
    draw_input(f, app, input);
    draw_footer(
        f,
        app,
        Rect {
            x: footer.x + margin,
            width: inner_w,
            ..footer
        },
    );

    if let Some(ov) = &app.overlay {
        draw_overlay(f, ov, area);
    }
}

fn draw_conversation(f: &mut Frame, app: &mut App, area: Rect) {
    let th = theme();
    let width = area.width as usize;
    let ctx = app.render_ctx();
    let mut rows: Vec<Line<'static>> = Vec::new();
    let mut map = Vec::with_capacity(app.blocks.len());
    if app.blocks.is_empty() {
        rows.extend(welcome(app));
    }
    for (i, b) in app.blocks.iter().enumerate() {
        if i > 0 {
            for _ in 0..th.block_gap {
                rows.push(blank());
            }
        }
        map.push((rows.len(), i));
        rows.extend(b.lines(width, &ctx));
    }
    let height = area.height as usize;
    let total = rows.len();
    let max_scroll = total.saturating_sub(height);
    app.scroll = app.scroll.min(max_scroll);
    let start = total.saturating_sub(height + app.scroll);
    let visible: Vec<Line<'static>> = rows.into_iter().skip(start).take(height).collect();
    app.row_map = map;
    app.conv_top = area.y;
    app.conv_height = area.height;
    app.first_visible_row = start;
    app.total_rows = total;
    f.render_widget(Paragraph::new(visible), area);
    if app.scroll > 0 {
        let label = format!(" ↓ {} more · ctrl+end ", app.scroll);
        let w = label.width() as u16;
        let r = Rect {
            x: area.x + area.width.saturating_sub(w),
            y: area.y + area.height.saturating_sub(1),
            width: w.min(area.width),
            height: 1,
        };
        f.render_widget(Paragraph::new(Span::styled(label, th.selected())), r);
    }
}

fn welcome(app: &App) -> Vec<Line<'static>> {
    let th = theme();
    let mut out = vec![
        Line::from(vec![
            Span::styled("one", th.heading()),
            Span::styled("  one tool · your context", th.dim()),
        ]),
        blank(),
    ];
    if let Some(i) = &app.info {
        out.push(Line::styled(
            format!("{}/{}", i.provider, i.model),
            th.dim(),
        ));
    }
    if let Some(p) = &app.transcript_path {
        out.push(Line::styled(
            format!("transcript {}", p.display()),
            th.faint(),
        ));
    }
    out.push(Line::styled("/help for keys and commands", th.faint()));
    out
}

fn draw_extra(f: &mut Frame, app: &App, area: Rect, slash: &[(&str, &str)]) {
    let th = theme();
    let mut lines = Vec::new();
    for (c, d) in slash.iter().take(6) {
        lines.push(Line::from(vec![
            Span::styled(format!("{c:<10}"), th.accent()),
            Span::styled(*d, th.dim()),
        ]));
    }
    for q in app.queued.iter().take(3) {
        let first = q.lines().next().unwrap_or("");
        lines.push(Line::from(vec![
            Span::styled(th.queued_icon, th.faint()),
            Span::styled(
                truncate(first, (area.width as usize).saturating_sub(12)),
                th.dim(),
            ),
            Span::styled("  queued", th.faint()),
        ]));
    }
    if let Some(s) = &app.status {
        lines.push(Line::styled(truncate(s, area.width as usize), th.warn()));
    }
    f.render_widget(Paragraph::new(lines), area);
}

fn draw_input(f: &mut Frame, app: &App, area: Rect) {
    let th = theme();
    let border_style = if app.running {
        th.border()
    } else {
        th.accent()
    };
    let block = Border::default()
        .borders(Borders::TOP | Borders::BOTTOM)
        .border_style(border_style);
    let inner = block.inner(area);
    f.render_widget(block, area);
    let x0 = inner.x + th.margin;
    let w = inner.width.saturating_sub(th.margin * 2) as usize;
    let prompt_w = th.prompt.width();
    let (rows, (crow, ccol)) = app.input.layout(w.saturating_sub(prompt_w));
    let h = inner.height as usize;
    let skip = (crow + 1).saturating_sub(h);
    let mut lines = Vec::new();
    for (i, r) in rows.iter().enumerate().skip(skip).take(h) {
        let p = if i == 0 {
            Span::styled(th.prompt, th.accent())
        } else {
            Span::raw(" ".repeat(prompt_w))
        };
        lines.push(Line::from(vec![p, Span::styled(r.clone(), th.text())]));
    }
    if app.input.is_empty() {
        let hint = if app.running {
            "message the model (sent before its next step) · esc to interrupt"
        } else {
            "ask anything · /help"
        };
        lines = vec![Line::from(vec![
            Span::styled(th.prompt, th.accent()),
            Span::styled(hint, th.faint()),
        ])];
    }
    let r = Rect {
        x: x0,
        width: w as u16,
        ..inner
    };
    f.render_widget(Paragraph::new(lines), r);
    let cursor_x = x0 + (prompt_w + ccol) as u16;
    if app.overlay.is_none() && h > 0 && cursor_x < inner.x + inner.width {
        f.set_cursor_position((cursor_x, inner.y + crow.saturating_sub(skip) as u16));
    }
}

fn draw_footer(f: &mut Frame, app: &App, area: Rect) {
    let th = theme();
    let sep = Span::styled(th.separator, th.faint());
    let mut left: Vec<Span<'static>> = Vec::new();
    if app.running {
        let frames = th.tool_running;
        left.push(Span::styled(
            format!("{} ", frames[(app.tick as usize) % frames.len()]),
            th.accent(),
        ));
        if let Some(t) = app.turn_started {
            left.push(Span::styled(
                one_core::meter::fmt_duration(t.elapsed().as_secs_f64()),
                th.footer(),
            ));
            left.push(sep.clone());
        }
    }
    if let Some(i) = &app.info {
        left.push(Span::styled(i.model.clone(), th.footer()));
    }
    if let Some(m) = &app.meter {
        left.push(sep.clone());
        let used = m.meter.context_tokens;
        if let Some(win) = m.context_window.filter(|w| *w > 0) {
            let ratio = (used as f64 / win as f64).min(1.0);
            let full =
                ((ratio * th.context_bar_width as f64).round() as usize).min(th.context_bar_width);
            left.push(Span::styled(
                th.bar_full.repeat(full),
                th.context_bar(ratio),
            ));
            left.push(Span::styled(
                th.bar_empty.repeat(th.context_bar_width - full),
                th.faint(),
            ));
            let approx = if m.meter.context_estimated { "~" } else { "" };
            left.push(Span::styled(
                format!(
                    " {approx}{} / {}",
                    one_core::meter::fmt_tokens(used),
                    one_core::meter::fmt_tokens(win)
                ),
                th.footer(),
            ));
        } else {
            left.push(Span::styled(
                format!("context {}", one_core::meter::fmt_tokens(used)),
                th.footer(),
            ));
        }
        left.push(sep.clone());
        let cost = if m.plan {
            "plan".to_string()
        } else {
            format!("${:.2}", m.meter.cost_usd)
        };
        left.push(Span::styled(cost, th.footer()));
        if m.meter.turns > 0 {
            left.push(sep.clone());
            left.push(Span::styled(format!("turn {}", m.meter.turns), th.footer()));
        }
    }
    let hints = if app.running {
        "esc interrupt · ctrl+o output"
    } else {
        "/help · ctrl+o output · ctrl+t thinking"
    };
    let left_w: usize = left.iter().map(|s| s.content.width()).sum();
    let pad = (area.width as usize).saturating_sub(left_w + hints.width());
    if pad > 1 {
        left.push(Span::raw(" ".repeat(pad)));
        left.push(Span::styled(hints, th.faint()));
    }
    f.render_widget(Paragraph::new(Line::from(left)), area);
}

fn draw_overlay(f: &mut Frame, ov: &Overlay, area: Rect) {
    let th = theme();
    let w = area.width.saturating_sub(8).min(110);
    let h = area.height.saturating_sub(4);
    let r = Rect {
        x: area.x + (area.width - w) / 2,
        y: area.y + 2,
        width: w,
        height: h,
    };
    f.render_widget(Clear, r);
    match ov {
        Overlay::Pager {
            title,
            lines,
            scroll,
        } => {
            let block = Border::bordered()
                .border_style(th.border())
                .title(Span::styled(format!(" {title} "), th.heading()))
                .title_bottom(Span::styled(" esc close · ↑↓ pgup pgdn ", th.faint()));
            let inner = block.inner(r);
            f.render_widget(block, r);
            let inner = Rect {
                x: inner.x + 1,
                width: inner.width.saturating_sub(2),
                ..inner
            };
            let mut rows = Vec::new();
            for l in lines {
                rows.extend(crate::wrap::wrap(
                    l,
                    inner.width as usize,
                    &[Span::raw("       ")],
                ));
            }
            let max = rows.len().saturating_sub(inner.height as usize);
            let s = (*scroll).min(max);
            let visible: Vec<_> = rows
                .into_iter()
                .skip(s)
                .take(inner.height as usize)
                .collect();
            f.render_widget(Paragraph::new(visible), inner);
        }
        Overlay::Picker(p) => {
            let block = Border::bordered()
                .border_style(th.border())
                .title(Span::styled(format!(" {} ", p.title), th.heading()))
                .title_bottom(Span::styled(
                    " type to filter · enter select · esc close ",
                    th.faint(),
                ));
            let inner = block.inner(r);
            f.render_widget(block, r);
            let inner = Rect {
                x: inner.x + 1,
                width: inner.width.saturating_sub(2),
                ..inner
            };
            let mut lines = vec![
                Line::from(vec![
                    Span::styled(th.prompt, th.accent()),
                    Span::styled(p.filter.clone(), th.text()),
                ]),
                blank(),
            ];
            let items = p.visible();
            let h = (inner.height as usize).saturating_sub(2);
            let start = p.selected.saturating_sub(h.saturating_sub(1));
            let lw = items
                .iter()
                .map(|i| i.label.width())
                .max()
                .unwrap_or(0)
                .min(inner.width as usize / 2);
            for (i, item) in items.iter().enumerate().skip(start).take(h) {
                let style = if i == p.selected {
                    th.selected()
                } else {
                    th.text()
                };
                let label = format!("{:<lw$}", truncate(&item.label, lw));
                let detail = truncate(&item.detail, (inner.width as usize).saturating_sub(lw + 3));
                let mut l = Line::from(vec![
                    Span::styled(format!(" {label} "), style),
                    Span::styled(format!(" {detail}"), th.dim()),
                ]);
                if i == p.selected {
                    l = l.style(th.selected());
                }
                lines.push(l);
            }
            if items.is_empty() {
                lines.push(Line::styled("  nothing matches", th.dim()));
            }
            f.render_widget(Paragraph::new(lines), inner);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{App, Picker, PickerItem, PickerKind};
    use crate::blocks::{Block, Kind, NoteLevel, ToolStatus};
    use one_core::{Call, ContextEdit};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn sample_app() -> App {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(tx);
        app.blocks.push(Block::new(Kind::User {
            text: "fix the parser please, it is broken in many ways".into(),
            images: 1,
        }));
        app.blocks.push(Block::new(Kind::Reasoning {
            text: "**Plan**\n\nlook at tests\nthen fix".into(),
        }));
        app.blocks.push(Block::new(Kind::Assistant {
            text: "# Heading\n\nSome `code` and a list:\n\n- a\n- b\n\n```rust\nfn x() {}\n```"
                .into(),
        }));
        let call = Call {
            id: "c".into(),
            command: "cargo test -- --nocapture\nsecond line".into(),
            timeout_s: None,
            description: Some("Run the tests".into()),
        };
        app.blocks.push(Block::new(Kind::Tool {
            call,
            output: "line\n".repeat(50) + "\x1b[31mred\x1b[0m\ttab",
            status: ToolStatus::Running,
            started: Some(std::time::Instant::now()),
            duration: None,
            truncated: true,
            output_path: None,
        }));
        app.blocks.push(Block::new(Kind::Edit(ContextEdit {
            accepted: true,
            lines_before: 84,
            lines_after: 31,
            tokens_before: 48_000,
            tokens_after: 19_600,
            before_path: None,
            after_path: None,
            message: "[one] loaded your edited transcript".into(),
        })));
        app.blocks.push(Block::new(Kind::Note {
            text: "boom".into(),
            level: NoteLevel::Error,
        }));
        app.queued.push("also do this".into());
        app.status = Some("retry 1 in 2s · overloaded".into());
        app.running = true;
        app.input.set_text("/");
        app
    }

    #[test]
    fn draws_at_any_size_without_panicking() {
        for (w, h) in [(1, 1), (5, 3), (12, 6), (40, 12), (80, 24), (200, 60)] {
            for overlay in 0..3 {
                let mut app = sample_app();
                match overlay {
                    1 => app.open_help(),
                    2 => app.open_picker(Picker {
                        title: "Model".into(),
                        items: vec![PickerItem {
                            label: "openai/gpt-x".into(),
                            detail: "400k".into(),
                            value: "openai/gpt-x".into(),
                        }],
                        selected: 0,
                        filter: String::new(),
                        kind: PickerKind::Model,
                    }),
                    _ => {}
                }
                let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
                term.draw(|f| draw(f, &mut app)).unwrap();
            }
        }
    }

    #[test]
    fn scrolled_view_shows_indicator() {
        let mut app = sample_app();
        app.input.clear();
        let mut term = Terminal::new(TestBackend::new(80, 20)).unwrap();
        term.draw(|f| draw(f, &mut app)).unwrap();
        app.scroll_up(5);
        term.draw(|f| draw(f, &mut app)).unwrap();
        let text: String = term
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(text.contains("more · ctrl+end"));
    }
}
