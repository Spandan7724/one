//! Line diff of two transcript versions.

use crate::theme::theme;
use ratatui::text::{Line, Span};
use similar::{ChangeTag, TextDiff};

/// Unchanged lines kept around each change.
const CONTEXT: usize = 2;
/// Long JSONL lines are cut for display.
const MAX_LINE: usize = 400;

pub fn render(before: &str, after: &str) -> Vec<Line<'static>> {
    let th = theme();
    let diff = TextDiff::from_lines(before, after);
    let mut out = Vec::new();
    for (i, group) in diff.grouped_ops(CONTEXT).iter().enumerate() {
        if i > 0 {
            out.push(Line::styled("  ⋯", th.faint()));
        }
        for op in group {
            for change in diff.iter_changes(op) {
                let (sign, style) = match change.tag() {
                    ChangeTag::Delete => ("- ", th.diff_del()),
                    ChangeTag::Insert => ("+ ", th.diff_add()),
                    ChangeTag::Equal => ("  ", th.faint()),
                };
                let line_no = change
                    .old_index()
                    .or(change.new_index())
                    .map(|n| n + 1)
                    .unwrap_or(0);
                let mut text: String = change
                    .value()
                    .trim_end_matches('\n')
                    .chars()
                    .take(MAX_LINE)
                    .collect();
                if change.value().chars().count() > MAX_LINE {
                    text.push('…');
                }
                out.push(Line::from(vec![
                    Span::styled(format!("{line_no:>4} "), th.faint()),
                    Span::styled(sign, style),
                    Span::styled(text, style),
                ]));
            }
        }
    }
    if out.is_empty() {
        out.push(Line::styled("(no differences)", th.dim()));
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn shows_removed_and_added() {
        let lines = super::render("a\nb\nc\n", "a\nc\nd\n");
        let text: Vec<String> = lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        assert!(text.iter().any(|t| t.contains("- b")));
        assert!(text.iter().any(|t| t.contains("+ d")));
    }
}
