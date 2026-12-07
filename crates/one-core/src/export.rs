//! Export a transcript as Markdown.

use crate::transcript::Item;

/// Render the transcript for people to read (meter lines omitted).
pub fn markdown(title: &str, items: &[Item]) -> String {
    let mut out = format!("# {title}\n\n");
    for item in items {
        match item {
            Item::User { text, images, .. } => {
                out.push_str("## User\n\n");
                out.push_str(text.trim());
                out.push_str("\n\n");
                for i in images {
                    out.push_str(&format!("![image]({})\n\n", i.path));
                }
            }
            Item::Assistant { text, calls, .. } => {
                if !text.trim().is_empty() {
                    out.push_str("## Assistant\n\n");
                    out.push_str(text.trim());
                    out.push_str("\n\n");
                }
                for c in calls {
                    if let Some(d) = &c.description {
                        out.push_str(&format!("**{d}**\n\n"));
                    }
                    out.push_str(&format!("```bash\n{}\n```\n\n", c.command.trim_end()));
                }
            }
            Item::Reasoning { summary, .. } => {
                if !summary.trim().is_empty() {
                    let quoted: Vec<String> =
                        summary.trim().lines().map(|l| format!("> {l}")).collect();
                    out.push_str(&format!(
                        "<details><summary>Reasoning</summary>\n\n{}\n\n</details>\n\n",
                        quoted.join("\n")
                    ));
                }
            }
            Item::Tool { text, .. } => {
                let fence = if text.contains("```") { "~~~~" } else { "```" };
                out.push_str(&format!("{fence}text\n{}\n{fence}\n\n", text.trim_end()));
            }
            Item::Note { text, .. } => {
                if !text.starts_with("[one] turn ") {
                    out.push_str(&format!("*{}*\n\n", text.trim()));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::Call;

    #[test]
    fn renders_conversation() {
        let call = Call {
            id: "c".into(),
            command: "ls".into(),
            timeout_s: None,
            description: Some("List".into()),
        };
        let md = markdown(
            "t",
            &[
                Item::user("hi"),
                Item::assistant("ok", vec![call]),
                Item::tool("c", "a\n[exit 0, 0.1s]"),
                Item::note("[one] turn 1 · x"),
                Item::note("[one] loaded your edited transcript"),
            ],
        );
        assert!(md.contains("## User\n\nhi"));
        assert!(md.contains("**List**\n\n```bash\nls\n```"));
        assert!(md.contains("```text\na\n[exit 0, 0.1s]\n```"));
        assert!(!md.contains("turn 1"));
        assert!(md.contains("*[one] loaded your edited transcript*"));
    }
}
