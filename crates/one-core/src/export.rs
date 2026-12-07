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

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

const CSS: &str = "body{font:15px/1.55 system-ui,sans-serif;max-width:52rem;margin:2rem auto;padding:0 1rem;color:#1f2330;background:#fbfbfd}\
h1{font-size:1.4rem}.user{background:#eef1fb;border-left:3px solid #7aa2f7;padding:.6rem .9rem;border-radius:4px;white-space:pre-wrap}\
.assistant{white-space:pre-wrap;margin:1rem 0}.reasoning{color:#6b7080;font-style:italic;white-space:pre-wrap}\
.cmd{font:13px ui-monospace,monospace;background:#1f2330;color:#c0caf5;padding:.5rem .8rem;border-radius:4px;white-space:pre-wrap}\
.out{font:12px ui-monospace,monospace;background:#f0f1f5;color:#444;padding:.5rem .8rem;border-radius:4px;white-space:pre-wrap;max-height:24rem;overflow:auto}\
.note{color:#8a6d1f;font-size:13px}.desc{font-weight:600;margin-top:1rem}";

/// A standalone HTML page (no external assets).
pub fn html(title: &str, items: &[Item]) -> String {
    let mut out = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{}</title><style>{CSS}</style></head><body><h1>{}</h1>\n",
        esc(title),
        esc(title)
    );
    for item in items {
        match item {
            Item::User { text, .. } => {
                out.push_str(&format!("<div class=\"user\">{}</div>\n", esc(text.trim())))
            }
            Item::Assistant { text, calls, .. } => {
                if !text.trim().is_empty() {
                    out.push_str(&format!(
                        "<div class=\"assistant\">{}</div>\n",
                        esc(text.trim())
                    ));
                }
                for c in calls {
                    if let Some(d) = &c.description {
                        out.push_str(&format!("<div class=\"desc\">{}</div>\n", esc(d)));
                    }
                    out.push_str(&format!(
                        "<div class=\"cmd\">$ {}</div>\n",
                        esc(c.command.trim_end())
                    ));
                }
            }
            Item::Reasoning { summary, .. } => {
                if !summary.trim().is_empty() {
                    out.push_str(&format!(
                        "<details><summary>Reasoning</summary><div class=\"reasoning\">{}</div></details>\n",
                        esc(summary.trim())
                    ));
                }
            }
            Item::Tool { text, .. } => out.push_str(&format!(
                "<div class=\"out\">{}</div>\n",
                esc(text.trim_end())
            )),
            Item::Note { text, .. } => {
                if !text.starts_with("[one] turn ") {
                    out.push_str(&format!("<p class=\"note\">{}</p>\n", esc(text.trim())));
                }
            }
        }
    }
    out.push_str("</body></html>\n");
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

    #[test]
    fn html_escapes() {
        let h = html("<t>", &[Item::user("a < b & \"c\"")]);
        assert!(h.contains("<title>&lt;t&gt;</title>"));
        assert!(h.contains("a &lt; b &amp; &quot;c&quot;"));
    }
}
