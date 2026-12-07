//! Every visual decision in one place: colours, symbols, spacing, layout constants.
//! Redesigning the TUI should only require editing this file.

use ratatui::style::{Color, Modifier, Style};

pub struct Theme {
    // ---- palette ---------------------------------------------------------------------------
    pub fg: Color,
    pub dim: Color,
    pub faint: Color,
    pub accent: Color,
    pub accent2: Color,
    pub ok: Color,
    pub err: Color,
    pub warn: Color,
    pub edit: Color,
    pub user_bg: Color,
    pub code_bg: Option<Color>,
    pub selection_bg: Color,

    // ---- symbols ---------------------------------------------------------------------------
    pub user_bar: &'static str,
    pub reasoning_icon: &'static str,
    pub tool_running: &'static [&'static str],
    pub tool_ok: &'static str,
    pub tool_err: &'static str,
    pub tool_pending: &'static str,
    pub tool_gutter: &'static str,
    pub edit_icon: &'static str,
    pub edit_rejected_icon: &'static str,
    pub note_icon: &'static str,
    pub error_icon: &'static str,
    pub bullet: &'static str,
    pub quote_bar: &'static str,
    pub prompt: &'static str,
    pub queued_icon: &'static str,
    pub bar_full: &'static str,
    pub bar_empty: &'static str,
    pub separator: &'static str,
    pub folded: &'static str,

    // ---- spacing & layout ------------------------------------------------------------------
    /// Left margin of the conversation.
    pub margin: u16,
    /// Blank lines between blocks.
    pub block_gap: usize,
    /// Output lines shown for a collapsed tool block.
    pub tool_preview_lines: usize,
    /// Output lines shown for an expanded tool block.
    pub tool_expanded_lines: usize,
    /// Reasoning lines shown when folded.
    pub reasoning_preview_lines: usize,
    /// Max height of the input box (lines of text).
    pub input_max_lines: u16,
    /// Width of the context bar in the footer.
    pub context_bar_width: usize,
    /// Lines scrolled per mouse wheel step.
    pub scroll_step: usize,
    /// Syntax highlighting theme name (syntect default themes).
    pub code_theme: &'static str,
}

pub const THEME: Theme = Theme {
    fg: Color::Reset,
    dim: Color::Rgb(0x8a, 0x8f, 0x98),
    faint: Color::Rgb(0x5c, 0x61, 0x6b),
    accent: Color::Rgb(0x7a, 0xa2, 0xf7),
    accent2: Color::Rgb(0xbb, 0x9a, 0xf7),
    ok: Color::Rgb(0x9e, 0xce, 0x6a),
    err: Color::Rgb(0xf7, 0x76, 0x8e),
    warn: Color::Rgb(0xe0, 0xaf, 0x68),
    edit: Color::Rgb(0xbb, 0x9a, 0xf7),
    user_bg: Color::Rgb(0x24, 0x28, 0x3b),
    code_bg: None,
    selection_bg: Color::Rgb(0x2f, 0x35, 0x4f),

    user_bar: "▌ ",
    reasoning_icon: "✻ ",
    tool_running: &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"],
    tool_ok: "✓",
    tool_err: "✗",
    tool_pending: "·",
    tool_gutter: "  │ ",
    edit_icon: "◆ ",
    edit_rejected_icon: "◇ ",
    note_icon: "› ",
    error_icon: "✗ ",
    bullet: "•",
    quote_bar: "│ ",
    prompt: "› ",
    queued_icon: "↳ ",
    bar_full: "━",
    bar_empty: "─",
    separator: " · ",
    folded: "…",

    margin: 2,
    block_gap: 1,
    tool_preview_lines: 4,
    tool_expanded_lines: 400,
    reasoning_preview_lines: 2,
    input_max_lines: 10,
    context_bar_width: 12,
    scroll_step: 3,
    code_theme: "base16-ocean.dark",
};

impl Theme {
    pub fn text(&self) -> Style {
        Style::default().fg(self.fg)
    }
    pub fn dim(&self) -> Style {
        Style::default().fg(self.dim)
    }
    pub fn faint(&self) -> Style {
        Style::default().fg(self.faint)
    }
    pub fn accent(&self) -> Style {
        Style::default().fg(self.accent)
    }
    pub fn bold(&self) -> Style {
        Style::default().add_modifier(Modifier::BOLD)
    }
    pub fn user(&self) -> Style {
        Style::default().bg(self.user_bg)
    }
    pub fn user_bar(&self) -> Style {
        Style::default().fg(self.accent).bg(self.user_bg)
    }
    pub fn reasoning(&self) -> Style {
        Style::default().fg(self.dim).add_modifier(Modifier::ITALIC)
    }
    pub fn tool_title(&self) -> Style {
        Style::default().add_modifier(Modifier::BOLD)
    }
    pub fn tool_command(&self) -> Style {
        Style::default().fg(self.accent)
    }
    pub fn tool_output(&self) -> Style {
        Style::default().fg(self.dim)
    }
    pub fn ok(&self) -> Style {
        Style::default().fg(self.ok)
    }
    pub fn err(&self) -> Style {
        Style::default().fg(self.err)
    }
    pub fn warn(&self) -> Style {
        Style::default().fg(self.warn)
    }
    pub fn edit(&self) -> Style {
        Style::default().fg(self.edit)
    }
    pub fn heading(&self) -> Style {
        Style::default()
            .fg(self.accent)
            .add_modifier(Modifier::BOLD)
    }
    pub fn inline_code(&self) -> Style {
        Style::default().fg(self.accent2)
    }
    pub fn link(&self) -> Style {
        Style::default()
            .fg(self.accent)
            .add_modifier(Modifier::UNDERLINED)
    }
    pub fn border(&self) -> Style {
        Style::default().fg(self.faint)
    }
    pub fn footer(&self) -> Style {
        Style::default().fg(self.dim)
    }
    pub fn selected(&self) -> Style {
        Style::default()
            .bg(self.selection_bg)
            .add_modifier(Modifier::BOLD)
    }
    pub fn diff_add(&self) -> Style {
        Style::default().fg(self.ok)
    }
    pub fn diff_del(&self) -> Style {
        Style::default().fg(self.err)
    }
    /// Context bar colour by fill ratio.
    pub fn context_bar(&self, ratio: f64) -> Style {
        let c = if ratio < 0.5 {
            self.ok
        } else if ratio < 0.8 {
            self.warn
        } else {
            self.err
        };
        Style::default().fg(c)
    }
}

pub fn theme() -> &'static Theme {
    &THEME
}
