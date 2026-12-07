//! Markdown → wrapped ratatui lines, with syntax-highlighted code blocks.

use crate::theme::theme;
use crate::wrap::wrap;
use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use std::sync::OnceLock;
use syntect::easy::HighlightLines;
use syntect::highlighting::ThemeSet;
use syntect::parsing::SyntaxSet;

fn syntaxes() -> &'static (SyntaxSet, ThemeSet) {
    static S: OnceLock<(SyntaxSet, ThemeSet)> = OnceLock::new();
    S.get_or_init(|| {
        (
            SyntaxSet::load_defaults_newlines(),
            ThemeSet::load_defaults(),
        )
    })
}

/// Highlight code; falls back to plain text for unknown languages.
pub fn highlight(code: &str, lang: &str) -> Vec<Line<'static>> {
    let (ss, ts) = syntaxes();
    let syntax = ss
        .find_syntax_by_token(lang)
        .or_else(|| ss.find_syntax_by_extension(lang));
    let Some(syntax) = syntax else {
        return code
            .lines()
            .map(|l| Line::from(Span::styled(l.to_string(), theme().text())))
            .collect();
    };
    let Some(th) = ts
        .themes
        .get(theme().code_theme)
        .or_else(|| ts.themes.values().next())
    else {
        return code.lines().map(|l| Line::from(l.to_string())).collect();
    };
    let mut h = HighlightLines::new(syntax, th);
    let mut out = Vec::new();
    for line in syntect::util::LinesWithEndings::from(code) {
        let spans = match h.highlight_line(line, ss) {
            Ok(regions) => regions
                .into_iter()
                .map(|(st, text)| {
                    let c = st.foreground;
                    let mut style = Style::default().fg(Color::Rgb(c.r, c.g, c.b));
                    if let Some(bg) = theme().code_bg {
                        style = style.bg(bg);
                    }
                    Span::styled(text.trim_end_matches('\n').to_string(), style)
                })
                .collect::<Vec<_>>(),
            Err(_) => vec![Span::raw(line.trim_end_matches('\n').to_string())],
        };
        out.push(Line::from(spans));
    }
    out
}

struct Ctx {
    width: usize,
    out: Vec<Line<'static>>,
    cur: Vec<Span<'static>>,
    /// Prefix for every row of the current block (quotes, list indentation).
    prefix: Vec<Span<'static>>,
    first_prefix: Option<Vec<Span<'static>>>,
    styles: Vec<Style>,
    lists: Vec<Option<u64>>,
    quote_depth: usize,
    code: Option<(String, String)>,
    link: Option<String>,
    pending_gap: bool,
    table_row: Vec<String>,
    table_cell: String,
    in_table: bool,
}

impl Ctx {
    fn style(&self) -> Style {
        self.styles
            .iter()
            .fold(Style::default(), |a, b| a.patch(*b))
    }

    fn gap(&mut self) {
        if !self.out.is_empty() {
            self.pending_gap = true;
        }
    }

    fn base_prefix(&self) -> Vec<Span<'static>> {
        let mut p = Vec::new();
        for _ in 0..self.quote_depth {
            p.push(Span::styled(theme().quote_bar, theme().faint()));
        }
        p
    }

    fn flush(&mut self) {
        if self.cur.is_empty() && self.first_prefix.is_none() {
            return;
        }
        if self.pending_gap {
            let p = self.base_prefix();
            self.out.push(Line::from(p));
            self.pending_gap = false;
        }
        let first = self
            .first_prefix
            .take()
            .unwrap_or_else(|| self.prefix.clone());
        let rest = self.prefix.clone();
        let line = Line::from(std::mem::take(&mut self.cur));
        let first_w: usize = first
            .iter()
            .map(|s| unicode_width::UnicodeWidthStr::width(s.content.as_ref()))
            .sum();
        for (i, mut row) in wrap(&line, self.width.saturating_sub(first_w), &[])
            .into_iter()
            .enumerate()
        {
            let mut spans = if i == 0 { first.clone() } else { rest.clone() };
            spans.append(&mut row.spans);
            self.out.push(Line::from(spans));
        }
    }

    fn push_text(&mut self, text: &str) {
        let style = self.style();
        let mut parts = text.split('\n').peekable();
        while let Some(part) = parts.next() {
            if !part.is_empty() {
                self.cur.push(Span::styled(part.to_string(), style));
            }
            if parts.peek().is_some() {
                self.flush();
            }
        }
    }

    fn update_list_prefix(&mut self) {
        let mut p = self.base_prefix();
        for _ in 0..self.lists.len() {
            p.push(Span::raw("  "));
        }
        self.prefix = p;
    }
}

/// Render markdown to lines that fit in `width` columns.
pub fn render(text: &str, width: usize) -> Vec<Line<'static>> {
    let th = theme();
    let mut c = Ctx {
        width: width.max(10),
        out: vec![],
        cur: vec![],
        prefix: vec![],
        first_prefix: None,
        styles: vec![],
        lists: vec![],
        quote_depth: 0,
        code: None,
        link: None,
        pending_gap: false,
        table_row: vec![],
        table_cell: String::new(),
        in_table: false,
    };
    let opts = Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS;
    for ev in Parser::new_ext(text, opts) {
        if let Some((lang, buf)) = c.code.as_mut() {
            match ev {
                Event::Text(t) => {
                    buf.push_str(&t);
                    continue;
                }
                Event::End(TagEnd::CodeBlock) => {
                    let (lang, buf) = (lang.clone(), std::mem::take(buf));
                    c.code = None;
                    if c.pending_gap {
                        c.out.push(Line::from(c.base_prefix()));
                        c.pending_gap = false;
                    }
                    let gutter = Span::styled("  ", Style::default());
                    for mut l in highlight(&buf, &lang) {
                        let mut spans = c.prefix.clone();
                        spans.push(gutter.clone());
                        spans.append(&mut l.spans);
                        for row in wrap(
                            &Line::from(spans),
                            c.width,
                            &[gutter.clone(), gutter.clone()],
                        ) {
                            c.out.push(row);
                        }
                    }
                    c.gap();
                    continue;
                }
                _ => continue,
            }
        }
        if c.in_table {
            match ev {
                Event::Text(t) | Event::Code(t) => {
                    c.table_cell.push_str(&t);
                    continue;
                }
                Event::End(TagEnd::TableCell) => {
                    let cell = std::mem::take(&mut c.table_cell);
                    c.table_row.push(cell);
                    continue;
                }
                Event::End(TagEnd::TableHead) | Event::End(TagEnd::TableRow) => {
                    let head = matches!(ev, Event::End(TagEnd::TableHead));
                    let row = std::mem::take(&mut c.table_row);
                    let style = if head { th.bold() } else { th.text() };
                    let mut spans = c.prefix.clone();
                    for (i, cell) in row.into_iter().enumerate() {
                        if i > 0 {
                            spans.push(Span::styled(" │ ", th.faint()));
                        }
                        spans.push(Span::styled(cell, style));
                    }
                    c.out.extend(wrap(&Line::from(spans), c.width, &[]));
                    continue;
                }
                Event::End(TagEnd::Table) => {
                    c.in_table = false;
                    c.gap();
                    continue;
                }
                _ => continue,
            }
        }
        match ev {
            Event::Start(tag) => match tag {
                Tag::Paragraph => {}
                Tag::Heading { level, .. } => {
                    c.flush();
                    c.gap();
                    let mark = match level {
                        HeadingLevel::H1 => "# ",
                        HeadingLevel::H2 => "## ",
                        _ => "### ",
                    };
                    c.styles.push(th.heading());
                    c.cur.push(Span::styled(mark, th.faint()));
                }
                Tag::BlockQuote(_) => {
                    c.flush();
                    c.gap();
                    c.quote_depth += 1;
                    c.styles.push(th.dim());
                    c.update_list_prefix();
                }
                Tag::CodeBlock(kind) => {
                    c.flush();
                    c.gap();
                    let lang = match kind {
                        CodeBlockKind::Fenced(l) => {
                            l.split_whitespace().next().unwrap_or("").to_string()
                        }
                        CodeBlockKind::Indented => String::new(),
                    };
                    c.code = Some((lang, String::new()));
                }
                Tag::List(start) => {
                    c.flush();
                    if c.lists.is_empty() {
                        c.gap();
                    }
                    c.lists.push(start);
                }
                Tag::Item => {
                    c.flush();
                    let depth = c.lists.len().saturating_sub(1);
                    let marker = match c.lists.last_mut() {
                        Some(Some(n)) => {
                            let m = format!("{n}. ");
                            *n += 1;
                            m
                        }
                        _ => format!("{} ", th.bullet),
                    };
                    let mut first = c.base_prefix();
                    first.push(Span::raw("  ".repeat(depth)));
                    let marker_w = marker.chars().count();
                    first.push(Span::styled(marker, th.accent()));
                    let mut rest = c.base_prefix();
                    rest.push(Span::raw("  ".repeat(depth)));
                    rest.push(Span::raw(" ".repeat(marker_w)));
                    c.prefix = rest;
                    c.first_prefix = Some(first);
                }
                Tag::Emphasis => c
                    .styles
                    .push(Style::default().add_modifier(Modifier::ITALIC)),
                Tag::Strong => c.styles.push(Style::default().add_modifier(Modifier::BOLD)),
                Tag::Strikethrough => c
                    .styles
                    .push(Style::default().add_modifier(Modifier::CROSSED_OUT)),
                Tag::Link { dest_url, .. } => {
                    c.link = Some(dest_url.to_string());
                    c.styles.push(th.link());
                }
                Tag::Table(_) => {
                    c.flush();
                    c.gap();
                    if c.pending_gap {
                        c.out.push(Line::from(""));
                        c.pending_gap = false;
                    }
                    c.in_table = true;
                }
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Paragraph => {
                    c.flush();
                    if c.lists.is_empty() {
                        c.gap();
                    }
                }
                TagEnd::Heading(_) => {
                    c.styles.pop();
                    c.flush();
                    c.gap();
                }
                TagEnd::BlockQuote(_) => {
                    c.flush();
                    c.styles.pop();
                    c.quote_depth = c.quote_depth.saturating_sub(1);
                    c.update_list_prefix();
                    c.gap();
                }
                TagEnd::List(_) => {
                    c.flush();
                    c.lists.pop();
                    c.update_list_prefix();
                    if c.lists.is_empty() {
                        c.gap();
                    }
                }
                TagEnd::Item => {
                    c.flush();
                    c.first_prefix = None;
                }
                TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                    c.styles.pop();
                }
                TagEnd::Link => {
                    c.styles.pop();
                    if let Some(url) = c.link.take() {
                        let shown: String = c.cur.iter().map(|s| s.content.as_ref()).collect();
                        if !shown.ends_with(&url) {
                            c.cur.push(Span::styled(format!(" ({url})"), th.faint()));
                        }
                    }
                }
                _ => {}
            },
            Event::Text(t) => c.push_text(&t),
            Event::Code(t) => {
                let s = c.style().patch(th.inline_code());
                c.cur.push(Span::styled(t.to_string(), s));
            }
            Event::SoftBreak => c.cur.push(Span::styled(" ", c.style())),
            Event::HardBreak => c.flush(),
            Event::Rule => {
                c.flush();
                c.gap();
                c.cur
                    .push(Span::styled("─".repeat(c.width.min(40)), th.faint()));
                c.flush();
                c.gap();
            }
            Event::TaskListMarker(done) => {
                c.cur.push(Span::styled(
                    if done { "[x] " } else { "[ ] " },
                    th.accent(),
                ));
            }
            Event::Html(t) | Event::InlineHtml(t) => c.push_text(&t),
            _ => {}
        }
    }
    // Unterminated code block while streaming.
    if let Some((lang, buf)) = c.code.take() {
        for mut l in highlight(&buf, &lang) {
            let mut spans = vec![Span::raw("  ")];
            spans.append(&mut l.spans);
            c.out
                .extend(wrap(&Line::from(spans), c.width, &[Span::raw("  ")]));
        }
    }
    c.flush();
    c.out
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
                    .trim_end()
                    .to_string()
            })
            .collect()
    }

    #[test]
    fn paragraphs_lists_and_code() {
        let md = "Hello **world**.\n\n- one\n- two\n\n1. a\n2. b\n\n```rust\nfn main() {}\n```\n";
        let p = plain(&render(md, 40));
        assert_eq!(p[0], "Hello world.");
        assert_eq!(p[1], "");
        assert_eq!(p[2], "• one");
        assert_eq!(p[3], "• two");
        assert_eq!(p[5], "1. a");
        assert_eq!(p[6], "2. b");
        assert_eq!(p[8], "  fn main() {}");
    }

    #[test]
    fn wraps_list_items_with_hanging_indent() {
        let p = plain(&render("- alpha beta gamma delta", 14));
        assert_eq!(p, vec!["• alpha beta", "  gamma delta"]);
    }

    #[test]
    fn streaming_unclosed_code_block() {
        let p = plain(&render("text\n\n```py\nprint(1)", 40));
        assert!(p.iter().any(|l| l.contains("print(1)")));
    }

    #[test]
    fn tables() {
        let p = plain(&render("| a | b |\n|---|---|\n| 1 | 2 |\n", 40));
        assert!(p.contains(&"a │ b".to_string()), "{p:?}");
        assert!(p.contains(&"1 │ 2".to_string()));
    }
}
