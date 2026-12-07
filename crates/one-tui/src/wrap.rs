//! Word wrapping for styled lines, so the view knows exactly how many rows each block takes.

use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Wrap a styled line to `width` columns. `indent` (styled) is prepended to continuation rows.
pub fn wrap(line: &Line<'static>, width: usize, indent: &[Span<'static>]) -> Vec<Line<'static>> {
    let width = width.max(8);
    let indent_w: usize = indent.iter().map(|s| s.content.width()).sum();
    // Split into (text, style) words keeping whitespace attached to the word before it.
    let mut tokens: Vec<(String, Style)> = Vec::new();
    for span in &line.spans {
        let mut cur = String::new();
        let mut in_space = false;
        for ch in span.content.chars() {
            let is_space = ch == ' ';
            if !is_space && in_space && !cur.is_empty() {
                tokens.push((std::mem::take(&mut cur), span.style));
            }
            in_space = is_space;
            cur.push(ch);
        }
        if !cur.is_empty() {
            tokens.push((cur, span.style));
        }
    }

    let mut rows: Vec<Line<'static>> = Vec::new();
    let mut row: Vec<Span<'static>> = Vec::new();
    let mut row_w = 0usize;
    let mut first = true;
    let limit = |first: bool| {
        if first {
            width
        } else {
            width.saturating_sub(indent_w).max(4)
        }
    };

    let push_row =
        |rows: &mut Vec<Line<'static>>, row: &mut Vec<Span<'static>>, first: &mut bool| {
            let mut spans = if *first { vec![] } else { indent.to_vec() };
            // Trim trailing spaces of the row.
            if let Some(last) = row.last_mut() {
                let t = last.content.trim_end().to_string();
                last.content = t.into();
            }
            spans.append(row);
            rows.push(Line::from(spans).style(line.style));
            *first = false;
        };

    for (tok, style) in tokens {
        // Leading spaces never start a continuation row.
        let tok = if row.is_empty() && !rows.is_empty() {
            tok.trim_start().to_string()
        } else {
            tok
        };
        if tok.is_empty() {
            continue;
        }
        let w = tok.width();
        if row_w + tok.trim_end().width() <= limit(first) {
            row.push(Span::styled(tok, style));
            row_w += w;
            continue;
        }
        if row_w > 0 {
            push_row(&mut rows, &mut row, &mut first);
            row_w = 0;
        }
        let tok = if row_w == 0 && !rows.is_empty() {
            tok.trim_start().to_string()
        } else {
            tok
        };
        // A single token wider than the row: hard-break by characters.
        let mut piece = String::new();
        let mut piece_w = 0;
        for ch in tok.chars() {
            let cw = ch.width().unwrap_or(0);
            if piece_w + cw > limit(first) && !piece.is_empty() {
                row.push(Span::styled(std::mem::take(&mut piece), style));
                push_row(&mut rows, &mut row, &mut first);
                piece_w = 0;
            }
            piece.push(ch);
            piece_w += cw;
        }
        if !piece.trim().is_empty() {
            row.push(Span::styled(piece, style));
            row_w = piece_w;
        }
    }
    if !row.is_empty() || rows.is_empty() {
        push_row(&mut rows, &mut row, &mut first);
    }
    rows
}

/// Prefix every row with `first` (first row) / `rest` (other rows), wrapping to `width`.
pub fn wrap_prefixed(
    line: Line<'static>,
    width: usize,
    first: Vec<Span<'static>>,
    rest: Vec<Span<'static>>,
) -> Vec<Line<'static>> {
    let first_w: usize = first.iter().map(|s| s.content.width()).sum();
    let mut out = Vec::new();
    for (i, mut row) in wrap(&line, width.saturating_sub(first_w), &[])
        .into_iter()
        .enumerate()
    {
        let mut spans = if i == 0 { first.clone() } else { rest.clone() };
        spans.append(&mut row.spans);
        row.spans = spans;
        out.push(row);
    }
    out
}

/// Truncate a string to `width` columns, adding `…` if cut.
pub fn truncate(s: &str, width: usize) -> String {
    if s.width() <= width {
        return s.to_string();
    }
    let mut out = String::new();
    let mut w = 0;
    for ch in s.chars() {
        let cw = ch.width().unwrap_or(0);
        if w + cw + 1 > width {
            break;
        }
        out.push(ch);
        w += cw;
    }
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(lines: &[Line]) -> Vec<String> {
        lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    }

    #[test]
    fn wraps_words() {
        let l = Line::from("the quick brown fox jumps over the lazy dog");
        assert_eq!(
            text(&wrap(&l, 15, &[])),
            vec!["the quick brown", "fox jumps over", "the lazy dog"]
        );
    }

    #[test]
    fn hard_breaks_long_words_and_indents() {
        let l = Line::from("aaaaaaaaaaaaaaaaaaaa b");
        let rows = wrap(&l, 8, &[Span::raw("  ")]);
        assert_eq!(text(&rows), vec!["aaaaaaaa", "  aaaaaa", "  aaaaaa", "  b"]);
    }

    #[test]
    fn keeps_styles_and_empty_lines() {
        let l = Line::from(vec![
            Span::styled("red ", Style::default().fg(ratatui::style::Color::Red)),
            Span::raw("plain"),
        ]);
        let rows = wrap(&l, 40, &[]);
        assert_eq!(rows[0].spans.len(), 2);
        assert_eq!(wrap(&Line::from(""), 10, &[]).len(), 1);
    }

    #[test]
    fn truncates() {
        assert_eq!(truncate("hello world", 6), "hello…");
        assert_eq!(truncate("hi", 6), "hi");
    }
}
