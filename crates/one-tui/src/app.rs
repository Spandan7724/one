//! TUI state and event handling. Styling lives in `theme.rs`, drawing in `ui.rs`.

use crate::blocks::{Block, Kind, NoteLevel, RenderCtx, ToolStatus};
use crate::input::Input;
use crate::theme::theme;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent, MouseEventKind};
use one_core::meter::MeterSnapshot;
use one_core::{Command, ContextEdit, Event, Item, ModelInfo, UserInput};
use ratatui::text::Line;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;

/// Something the run loop must do on the app's behalf (it owns the host and the engine).
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    None,
    Quit,
    NewSession,
    PickSession,
    Resume(String),
    PickModel,
    SwitchModel { provider: String, model: String },
    Login(String),
    Export { html: bool },
}

pub struct Picker {
    pub title: String,
    pub items: Vec<PickerItem>,
    pub selected: usize,
    pub filter: String,
    pub kind: PickerKind,
}

#[derive(Debug, Clone)]
pub struct PickerItem {
    pub label: String,
    pub detail: String,
    pub value: String,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PickerKind {
    Model,
    Session,
}

impl Picker {
    pub fn visible(&self) -> Vec<&PickerItem> {
        let f = self.filter.to_lowercase();
        self.items
            .iter()
            .filter(|i| {
                f.is_empty()
                    || i.label.to_lowercase().contains(&f)
                    || i.detail.to_lowercase().contains(&f)
            })
            .collect()
    }
}

pub enum Overlay {
    Pager {
        title: String,
        lines: Vec<Line<'static>>,
        scroll: usize,
    },
    Picker(Picker),
}

pub const SLASH_COMMANDS: &[(&str, &str)] = &[
    ("/help", "keys and commands"),
    ("/new", "start a new session"),
    ("/model", "switch provider/model"),
    ("/resume", "open a previous session"),
    (
        "/undo",
        "restore the transcript to before your last message",
    ),
    (
        "/export",
        "write the session as markdown (/export html for a web page)",
    ),
    (
        "/login",
        "sign in: /login chatgpt, or /login <provider> <api key>",
    ),
    ("/cost", "usage and cost so far"),
    ("/diff", "show the last context edit"),
    ("/quit", "exit"),
];

pub struct App {
    pub blocks: Vec<Block>,
    pub input: Input,
    pub queued: Vec<String>,
    pub running: bool,
    pub turn_started: Option<Instant>,
    /// Transient status shown above the input (retrying, preparing a command…).
    pub status: Option<String>,
    pub meter: Option<MeterSnapshot>,
    pub info: Option<ModelInfo>,
    pub session_dir: Option<PathBuf>,
    pub transcript_path: Option<PathBuf>,
    /// Lines scrolled up from the bottom (0 = following).
    pub scroll: usize,
    pub overlay: Option<Overlay>,
    pub show_reasoning: bool,
    pub expand_tools: bool,
    pub tick: u64,
    pub commands: UnboundedSender<Command>,
    /// Index of the first block produced by the current model call.
    call_start: usize,
    /// Completed reasoning items received in the current call.
    reasoning_done: usize,
    pub last_edit: Option<ContextEdit>,
    /// Rows of the conversation: (first row of each block, block index), filled by the last draw.
    pub row_map: Vec<(usize, usize)>,
    pub conv_top: u16,
    pub conv_height: u16,
    pub first_visible_row: usize,
    pub total_rows: usize,
    ctrl_c_at: Option<Instant>,
}

impl App {
    pub fn new(commands: UnboundedSender<Command>) -> Self {
        Self {
            blocks: vec![],
            input: Input::new(),
            queued: vec![],
            running: false,
            turn_started: None,
            status: None,
            meter: None,
            info: None,
            session_dir: None,
            transcript_path: None,
            scroll: 0,
            overlay: None,
            show_reasoning: false,
            expand_tools: false,
            tick: 0,
            commands,
            call_start: 0,
            reasoning_done: 0,
            last_edit: None,
            row_map: vec![],
            conv_top: 0,
            conv_height: 0,
            first_visible_row: 0,
            total_rows: 0,
            ctrl_c_at: None,
        }
    }

    pub fn render_ctx(&self) -> RenderCtx {
        RenderCtx {
            tick: self.tick,
            show_reasoning: self.show_reasoning,
            expand_tools: self.expand_tools,
        }
    }

    pub fn note(&mut self, text: impl Into<String>, level: NoteLevel) {
        self.finish_streaming();
        self.blocks.push(Block::new(Kind::Note {
            text: text.into(),
            level,
        }));
    }

    /// Replace the engine (new session / resume).
    pub fn attach(&mut self, commands: UnboundedSender<Command>) {
        let _ = self.commands.send(Command::Shutdown);
        self.commands = commands;
        self.blocks.clear();
        self.queued.clear();
        self.running = false;
        self.status = None;
        self.scroll = 0;
        self.last_edit = None;
    }

    fn finish_streaming(&mut self) {
        for b in self.blocks.iter_mut().filter(|b| b.streaming) {
            b.streaming = false;
            b.touch();
        }
    }

    fn streaming_block(&mut self, reasoning: bool) -> &mut Block {
        let wanted = |b: &Block| {
            b.streaming
                && matches!(
                    (&b.kind, reasoning),
                    (Kind::Reasoning { .. }, true) | (Kind::Assistant { .. }, false)
                )
        };
        if !self.blocks.last().is_some_and(wanted) {
            self.finish_streaming();
            let kind = if reasoning {
                Kind::Reasoning {
                    text: String::new(),
                }
            } else {
                Kind::Assistant {
                    text: String::new(),
                }
            };
            self.blocks.push(Block::streaming(kind));
        }
        self.blocks.last_mut().unwrap()
    }

    fn tool_block(&mut self, call_id: &str) -> Option<&mut Block> {
        self.blocks
            .iter_mut()
            .rev()
            .find(|b| matches!(&b.kind, Kind::Tool { call, .. } if call.id == call_id))
    }

    /// Rebuild the view from a transcript (start, resume, undo).
    pub fn load_items(&mut self, items: &[Item]) {
        self.blocks.clear();
        for item in items {
            match item {
                Item::User { text, images, .. } => self.blocks.push(Block::new(Kind::User {
                    text: text.clone(),
                    images: images.len(),
                })),
                Item::Assistant { text, calls, .. } => {
                    if !text.trim().is_empty() {
                        self.blocks
                            .push(Block::new(Kind::Assistant { text: text.clone() }));
                    }
                    for c in calls {
                        self.blocks.push(Block::new(Kind::Tool {
                            call: c.clone(),
                            output: String::new(),
                            status: ToolStatus::Pending,
                            started: None,
                            duration: None,
                            truncated: false,
                            output_path: None,
                        }));
                    }
                }
                Item::Reasoning { summary, .. } => {
                    if !summary.trim().is_empty() {
                        self.blocks.push(Block::new(Kind::Reasoning {
                            text: summary.clone(),
                        }));
                    }
                }
                Item::Tool { call_id, text, .. } => {
                    // Split the footer (`[exit N, 1.2s]`) from the output.
                    let (body, footer) = match text.rfind("\n[") {
                        Some(i) if text.ends_with(']') => {
                            (&text[..i], &text[i + 2..text.len() - 1])
                        }
                        _ if text.starts_with('[') && text.ends_with(']') => {
                            ("", &text[1..text.len() - 1])
                        }
                        _ => (text.as_str(), ""),
                    };
                    let exit_code = footer
                        .strip_prefix("exit ")
                        .and_then(|r| r.split(',').next())
                        .and_then(|n| n.trim().parse().ok());
                    let status = footer.split(',').next().unwrap_or("").to_string();
                    if let Some(b) = self.tool_block(call_id) {
                        b.kind = match std::mem::replace(
                            &mut b.kind,
                            Kind::Note {
                                text: String::new(),
                                level: NoteLevel::Info,
                            },
                        ) {
                            Kind::Tool { call, .. } => Kind::Tool {
                                call,
                                output: body.to_string(),
                                status: ToolStatus::Done { exit_code, status },
                                started: None,
                                duration: None,
                                truncated: body.contains("bytes omitted; full output"),
                                output_path: None,
                            },
                            k => k,
                        };
                        b.touch();
                    }
                }
                Item::Note { text, .. } => {
                    if !is_meter(text) {
                        self.blocks.push(Block::new(Kind::Note {
                            text: text.clone(),
                            level: NoteLevel::Info,
                        }));
                    }
                }
            }
        }
    }

    pub fn on_engine(&mut self, ev: Event) {
        match ev {
            Event::Ready {
                session_dir,
                transcript_path,
                info,
                items,
            } => {
                self.session_dir = Some(session_dir);
                self.transcript_path = Some(transcript_path);
                self.info = Some(info);
                self.load_items(&items);
            }
            Event::UserMessage { text, images } => {
                self.finish_streaming();
                if let Some(pos) = self.queued.iter().position(|q| *q == text) {
                    self.queued.remove(pos);
                }
                self.blocks.push(Block::new(Kind::User {
                    text,
                    images: images.len(),
                }));
                self.scroll = 0;
            }
            Event::Queued { text } => self.queued.push(text),
            Event::CallStarted { .. } => {
                self.running = true;
                self.status = None;
                self.call_start = self.blocks.len();
                self.reasoning_done = 0;
                self.turn_started.get_or_insert_with(Instant::now);
            }
            Event::TextDelta(t) => {
                self.status = None;
                self.streaming_block(false).append_text(&t);
            }
            Event::ReasoningDelta(t) => {
                self.streaming_block(true).append_text(&t);
            }
            Event::ToolCallPending => self.status = Some("writing a command…".into()),
            Event::Reasoning { summary } => {
                // Match completed reasoning items to the blocks streamed in this call, in order.
                let n = self.reasoning_done;
                self.reasoning_done += 1;
                let start = self.call_start.min(self.blocks.len());
                let existing = self.blocks[start..]
                    .iter_mut()
                    .filter(|b| matches!(b.kind, Kind::Reasoning { .. }))
                    .nth(n);
                if let Some(b) = existing {
                    if !summary.trim().is_empty() {
                        b.kind = Kind::Reasoning { text: summary };
                    }
                    b.streaming = false;
                    b.touch();
                } else if !summary.trim().is_empty() {
                    self.finish_streaming();
                    self.blocks
                        .push(Block::new(Kind::Reasoning { text: summary }));
                }
            }
            Event::Assistant { text, calls } => {
                let start = self.call_start.min(self.blocks.len());
                if let Some(b) = self.blocks[start..]
                    .iter_mut()
                    .rev()
                    .find(|b| matches!(b.kind, Kind::Assistant { .. }))
                {
                    b.kind = Kind::Assistant { text: text.clone() };
                    b.touch();
                } else if !text.trim().is_empty() {
                    self.blocks.push(Block::new(Kind::Assistant { text }));
                }
                self.finish_streaming();
                self.status = None;
                for c in calls {
                    self.blocks.push(Block::new(Kind::Tool {
                        call: c,
                        output: String::new(),
                        status: ToolStatus::Pending,
                        started: None,
                        duration: None,
                        truncated: false,
                        output_path: None,
                    }));
                }
            }
            Event::ToolStarted { call, output_path } => {
                let id = call.id.clone();
                if self.tool_block(&id).is_none() {
                    self.blocks.push(Block::new(Kind::Tool {
                        call: call.clone(),
                        output: String::new(),
                        status: ToolStatus::Pending,
                        started: None,
                        duration: None,
                        truncated: false,
                        output_path: None,
                    }));
                }
                if let Some(b) = self.tool_block(&id)
                    && let Kind::Tool {
                        status,
                        started,
                        output_path: p,
                        ..
                    } = &mut b.kind
                {
                    *status = ToolStatus::Running;
                    *started = Some(Instant::now());
                    *p = Some(output_path);
                    b.touch();
                }
            }
            Event::ToolOutput { call_id, chunk } => {
                if let Some(b) = self.tool_block(&call_id) {
                    b.append_output(&chunk);
                }
            }
            Event::ToolFinished {
                call_id,
                exit_code,
                status,
                duration,
                truncated,
            } => {
                if let Some(b) = self.tool_block(&call_id)
                    && let Kind::Tool {
                        status: s,
                        duration: d,
                        truncated: t,
                        ..
                    } = &mut b.kind
                {
                    *s = ToolStatus::Done { exit_code, status };
                    *d = Some(duration);
                    *t = truncated;
                    b.touch();
                }
            }
            Event::ContextEdited(e) => {
                self.finish_streaming();
                self.last_edit = Some(e.clone());
                self.blocks.push(Block::new(Kind::Edit(e)));
            }
            Event::Note(text) => {
                let dup = self.last_edit.as_ref().is_some_and(|e| e.message == text);
                if !dup
                    && !text.starts_with("[one] loaded your edited transcript")
                    && !is_meter(&text)
                {
                    let level = if text.contains("rejected") || text.contains("interrupted") {
                        NoteLevel::Warn
                    } else {
                        NoteLevel::Info
                    };
                    self.note(text.trim_start_matches("[one] ").to_string(), level);
                }
            }
            Event::Meter(m) => self.meter = Some(m),
            Event::Retrying {
                attempt,
                wait,
                error,
            } => {
                // The stream restarts: drop what it had produced so far.
                self.blocks.retain(|b| !b.streaming);
                self.status = Some(format!("retry {attempt} in {}s · {error}", wait.as_secs()));
            }
            Event::Error(e) => {
                self.status = None;
                self.note(e, NoteLevel::Error);
            }
            Event::ModelChanged(info) => {
                self.note(
                    format!("model: {}/{}", info.provider, info.model),
                    NoteLevel::Info,
                );
                self.info = Some(info);
            }
            Event::Idle { .. } => {
                self.finish_streaming();
                self.running = false;
                self.status = None;
                self.turn_started = None;
                for b in self.blocks.iter_mut() {
                    if let Kind::Tool {
                        status: s @ ToolStatus::Running,
                        ..
                    } = &mut b.kind
                    {
                        *s = ToolStatus::Done {
                            exit_code: None,
                            status: "interrupted".into(),
                        };
                        b.touch();
                    }
                }
            }
        }
    }

    // ---- input -----------------------------------------------------------------------------

    pub fn on_paste(&mut self, s: &str) {
        if let Some(Overlay::Picker(p)) = &mut self.overlay {
            p.filter.push_str(s.trim());
            p.selected = 0;
            return;
        }
        self.input.insert_str(s);
    }

    pub fn on_mouse(&mut self, m: MouseEvent) {
        let step = theme().scroll_step;
        match m.kind {
            MouseEventKind::ScrollUp => match &mut self.overlay {
                Some(Overlay::Pager { scroll, .. }) => *scroll = scroll.saturating_sub(step),
                _ => self.scroll_up(step),
            },
            MouseEventKind::ScrollDown => match &mut self.overlay {
                Some(Overlay::Pager { scroll, .. }) => *scroll += step,
                _ => self.scroll_down(step),
            },
            MouseEventKind::Down(_)
                if self.overlay.is_none()
                    && m.row >= self.conv_top
                    && m.row < self.conv_top + self.conv_height =>
            {
                let row = self.first_visible_row + (m.row - self.conv_top) as usize;
                if let Some(idx) = self.block_at_row(row) {
                    if let Kind::Edit(e) = &self.blocks[idx].kind {
                        let e = e.clone();
                        self.open_diff(&e);
                    } else if self.blocks[idx].is_expandable() {
                        let b = &mut self.blocks[idx];
                        b.expanded = !b.expanded;
                    }
                }
            }
            _ => {}
        }
    }

    fn block_at_row(&self, row: usize) -> Option<usize> {
        self.row_map
            .iter()
            .rev()
            .find(|(start, _)| *start <= row)
            .map(|(_, i)| *i)
    }

    pub fn scroll_up(&mut self, n: usize) {
        let max = self.total_rows.saturating_sub(self.conv_height as usize);
        self.scroll = (self.scroll + n).min(max);
    }

    pub fn scroll_down(&mut self, n: usize) {
        self.scroll = self.scroll.saturating_sub(n);
    }

    pub fn on_key(&mut self, k: KeyEvent) -> Action {
        if k.kind == KeyEventKind::Release {
            return Action::None;
        }
        if self.overlay.is_some() {
            return self.on_overlay_key(k);
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        let page = (self.conv_height as usize).saturating_sub(2).max(1);
        match k.code {
            KeyCode::Char('c') if ctrl => {
                if !self.input.is_empty() {
                    self.input.clear();
                } else if self.running {
                    let _ = self.commands.send(Command::Interrupt);
                } else if self
                    .ctrl_c_at
                    .is_some_and(|t| t.elapsed() < Duration::from_secs(2))
                {
                    return Action::Quit;
                } else {
                    self.ctrl_c_at = Some(Instant::now());
                    self.status = Some("press ctrl+c again to quit".into());
                }
            }
            KeyCode::Char('d') if ctrl && self.input.is_empty() => return Action::Quit,
            KeyCode::Esc => {
                if self.running {
                    let _ = self.commands.send(Command::Interrupt);
                    self.status = Some("interrupting…".into());
                } else if self.scroll > 0 {
                    self.scroll = 0;
                }
            }
            KeyCode::Enter if shift || alt => self.input.newline(),
            KeyCode::Char('j') if ctrl => self.input.newline(),
            KeyCode::Enter => return self.submit(),
            KeyCode::Char('o') if ctrl => self.expand_tools = !self.expand_tools,
            KeyCode::Char('t') if ctrl => self.show_reasoning = !self.show_reasoning,
            KeyCode::Char('e') if ctrl => {
                if let Some(e) = self.last_edit.clone() {
                    self.open_diff(&e);
                }
            }
            KeyCode::Char('l') if ctrl => self.scroll = 0,
            KeyCode::Char('u') if ctrl => self.input.kill_to_start(),
            KeyCode::Char('k') if ctrl => self.input.kill_to_end(),
            KeyCode::Char('w') if ctrl => self.input.delete_word_back(),
            KeyCode::Char('a') if ctrl => self.input.home(),
            KeyCode::Char('e') if alt => self.input.end(),
            KeyCode::Backspace if ctrl || alt => self.input.delete_word_back(),
            KeyCode::Backspace => self.input.backspace(),
            KeyCode::Delete => self.input.delete(),
            KeyCode::Left if ctrl || alt => self.input.word_left(),
            KeyCode::Right if ctrl || alt => self.input.word_right(),
            KeyCode::Left => self.input.left(),
            KeyCode::Right => self.input.right(),
            KeyCode::Home if ctrl => self.scroll = self.total_rows,
            KeyCode::End if ctrl => self.scroll = 0,
            KeyCode::Home => self.input.home(),
            KeyCode::End => self.input.end(),
            KeyCode::Up => {
                if !self.input.up() {
                    self.scroll_up(1);
                }
            }
            KeyCode::Down => {
                if !self.input.down() {
                    self.scroll_down(1);
                }
            }
            KeyCode::PageUp => self.scroll_up(page),
            KeyCode::PageDown => self.scroll_down(page),
            KeyCode::Tab => self.complete_slash(),
            KeyCode::Char(c) if !ctrl => self.input.insert_char(c),
            _ => {}
        }
        Action::None
    }

    /// Slash commands matching what is typed.
    pub fn slash_matches(&self) -> Vec<(&'static str, &'static str)> {
        let t = self.input.text();
        if !t.starts_with('/') || t.contains(' ') || t.contains('\n') {
            return vec![];
        }
        SLASH_COMMANDS
            .iter()
            .copied()
            .filter(|(c, _)| c.starts_with(t.as_str()))
            .collect()
    }

    fn complete_slash(&mut self) {
        if let [(c, _)] = self.slash_matches().as_slice() {
            self.input.set_text(&format!("{c} "));
        } else if let Some((c, _)) = self.slash_matches().first() {
            self.input.set_text(c);
        }
    }

    fn submit(&mut self) -> Action {
        let text = self.input.text();
        if text.trim().is_empty() {
            return Action::None;
        }
        if text.starts_with('/') && !text.starts_with("//") {
            // Don't keep API keys in history.
            let remember = !text.starts_with("/login");
            let text = self.input.take(remember);
            return self.slash(text.trim());
        }
        let text = self.input.take(true);
        let text = text
            .strip_prefix('/')
            .filter(|_| text.starts_with("//"))
            .map(String::from)
            .unwrap_or(text);
        self.scroll = 0;
        let _ = self.commands.send(Command::Send(UserInput {
            text,
            images: vec![],
        }));
        Action::None
    }

    fn slash(&mut self, line: &str) -> Action {
        let mut parts = line.split_whitespace();
        let cmd = parts.next().unwrap_or("");
        let args: Vec<&str> = parts.collect();
        match cmd {
            "/help" | "/?" => self.open_help(),
            "/new" | "/clear" => return Action::NewSession,
            "/model" | "/models" => {
                if let [spec] = args.as_slice() {
                    if let Some((p, m)) = spec.split_once('/') {
                        return Action::SwitchModel {
                            provider: p.into(),
                            model: m.into(),
                        };
                    }
                    let provider = self
                        .info
                        .as_ref()
                        .map(|i| i.provider.clone())
                        .unwrap_or_default();
                    return Action::SwitchModel {
                        provider,
                        model: spec.to_string(),
                    };
                }
                return Action::PickModel;
            }
            "/resume" | "/sessions" => {
                if let [id] = args.as_slice() {
                    return Action::Resume(id.to_string());
                }
                return Action::PickSession;
            }
            "/undo" => {
                if self.running {
                    self.note(
                        "wait for the turn to finish (or press esc) before /undo",
                        NoteLevel::Warn,
                    );
                } else {
                    let _ = self.commands.send(Command::Undo);
                }
            }
            "/export" => {
                return Action::Export {
                    html: args.first() == Some(&"html"),
                };
            }
            "/login" => match args.as_slice() {
                [] => self.note(
                    "usage: /login chatgpt  ·  /login <provider> <api key>",
                    NoteLevel::Info,
                ),
                [p] => return Action::Login(p.to_string()),
                [p, key, ..] => {
                    return Action::Login(format!("{p} {key}"));
                }
            },
            "/cost" => self.show_cost(),
            "/diff" => match self.last_edit.clone() {
                Some(e) => self.open_diff(&e),
                None => self.note("no context edits in this session yet", NoteLevel::Info),
            },
            "/quit" | "/exit" => return Action::Quit,
            other => self.note(
                format!("unknown command {other} (try /help)"),
                NoteLevel::Warn,
            ),
        }
        Action::None
    }

    fn show_cost(&mut self) {
        let Some(m) = &self.meter else {
            self.note("no usage yet", NoteLevel::Info);
            return;
        };
        let mm = &m.meter;
        let cost = if m.plan {
            "billed to your plan".to_string()
        } else {
            format!("${:.4}", mm.cost_usd)
        };
        let pct = (mm.cached_tokens * 100)
            .checked_div(mm.input_tokens)
            .unwrap_or(0);
        let text = format!(
            "{} model calls · input {} tokens ({}% cached) · output {} tokens · {} · {} working",
            mm.turns,
            mm.input_tokens,
            pct,
            mm.output_tokens,
            cost,
            one_core::meter::fmt_duration(mm.elapsed_s)
        );
        self.note(text, NoteLevel::Info);
    }

    pub fn open_help(&mut self) {
        let th = theme();
        let mut lines: Vec<Line<'static>> = vec![];
        let keys = [
            ("enter", "send (queued if the model is working)"),
            ("shift+enter · alt+enter · ctrl+j", "new line"),
            ("esc", "interrupt the turn"),
            ("ctrl+c", "clear input · interrupt · twice to quit"),
            ("↑ ↓", "history (or scroll)"),
            ("pgup pgdn · wheel", "scroll · ctrl+end: bottom"),
            ("ctrl+o", "expand/collapse all tool output"),
            ("ctrl+t", "show/hide full reasoning"),
            ("ctrl+e", "diff of the last context edit"),
            ("click", "expand a tool call or reasoning block"),
            ("tab", "complete a slash command"),
        ];
        lines.push(Line::styled("Keys", th.heading()));
        for (k, d) in keys {
            lines.push(Line::from(vec![
                ratatui::text::Span::styled(format!("  {k:<34}"), th.accent()),
                ratatui::text::Span::styled(d, th.text()),
            ]));
        }
        lines.push(Line::from(""));
        lines.push(Line::styled("Commands", th.heading()));
        for (c, d) in SLASH_COMMANDS {
            lines.push(Line::from(vec![
                ratatui::text::Span::styled(format!("  {c:<34}"), th.accent()),
                ratatui::text::Span::styled(*d, th.text()),
            ]));
        }
        if let Some(p) = &self.transcript_path {
            lines.push(Line::from(""));
            lines.push(Line::styled("Transcript", th.heading()));
            lines.push(Line::styled(format!("  {}", p.display()), th.dim()));
        }
        self.overlay = Some(Overlay::Pager {
            title: "Help".into(),
            lines,
            scroll: 0,
        });
    }

    pub fn open_diff(&mut self, e: &ContextEdit) {
        let before = e
            .before_path
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .unwrap_or_default();
        let after = e
            .after_path
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .unwrap_or_default();
        let mut lines = vec![
            Line::styled(
                e.message.trim_start_matches("[one] ").to_string(),
                theme().dim(),
            ),
            Line::from(""),
        ];
        lines.extend(crate::diff::render(&before, &after));
        self.overlay = Some(Overlay::Pager {
            title: "Context edit".into(),
            lines,
            scroll: 0,
        });
    }

    pub fn open_picker(&mut self, picker: Picker) {
        self.overlay = Some(Overlay::Picker(picker));
    }

    fn on_overlay_key(&mut self, k: KeyEvent) -> Action {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match self.overlay.as_mut() {
            Some(Overlay::Pager { scroll, .. }) => match k.code {
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter => self.overlay = None,
                KeyCode::Char('c') if ctrl => self.overlay = None,
                KeyCode::Up | KeyCode::Char('k') => *scroll = scroll.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => *scroll += 1,
                KeyCode::PageUp => *scroll = scroll.saturating_sub(self.conv_height as usize),
                KeyCode::PageDown | KeyCode::Char(' ') => *scroll += self.conv_height as usize,
                KeyCode::Home | KeyCode::Char('g') => *scroll = 0,
                _ => {}
            },
            Some(Overlay::Picker(p)) => {
                let n = p.visible().len();
                match k.code {
                    KeyCode::Esc => self.overlay = None,
                    KeyCode::Char('c') if ctrl => self.overlay = None,
                    KeyCode::Up => p.selected = p.selected.saturating_sub(1),
                    KeyCode::Down => p.selected = (p.selected + 1).min(n.saturating_sub(1)),
                    KeyCode::PageUp => p.selected = p.selected.saturating_sub(10),
                    KeyCode::PageDown => p.selected = (p.selected + 10).min(n.saturating_sub(1)),
                    KeyCode::Backspace => {
                        p.filter.pop();
                        p.selected = 0;
                    }
                    KeyCode::Char(c) if !ctrl => {
                        p.filter.push(c);
                        p.selected = 0;
                    }
                    KeyCode::Enter => {
                        let choice = p.visible().get(p.selected).map(|i| i.value.clone());
                        let kind = p.kind;
                        self.overlay = None;
                        if let Some(v) = choice {
                            return match kind {
                                PickerKind::Model => match v.split_once('/') {
                                    Some((provider, model)) => Action::SwitchModel {
                                        provider: provider.into(),
                                        model: model.into(),
                                    },
                                    None => Action::None,
                                },
                                PickerKind::Session => Action::Resume(v),
                            };
                        }
                    }
                    _ => {}
                }
            }
            None => {}
        }
        Action::None
    }
}

pub fn is_meter(text: &str) -> bool {
    text.starts_with("[one] turn ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEvent;
    use one_core::Call;

    fn app() -> (App, tokio::sync::mpsc::UnboundedReceiver<Command>) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        (App::new(tx), rx)
    }

    fn key(c: KeyCode) -> KeyEvent {
        KeyEvent::new(c, KeyModifiers::NONE)
    }

    #[test]
    fn streaming_flow_builds_blocks() {
        let (mut a, _rx) = app();
        a.on_engine(Event::UserMessage {
            text: "hi".into(),
            images: vec![],
        });
        a.on_engine(Event::CallStarted { turn: 1 });
        a.on_engine(Event::ReasoningDelta("plan".into()));
        a.on_engine(Event::TextDelta("Hel".into()));
        a.on_engine(Event::TextDelta("lo".into()));
        a.on_engine(Event::Reasoning {
            summary: "plan".into(),
        });
        let call = Call {
            id: "c1".into(),
            command: "ls".into(),
            timeout_s: None,
            description: None,
        };
        a.on_engine(Event::Assistant {
            text: "Hello".into(),
            calls: vec![call.clone()],
        });
        a.on_engine(Event::ToolStarted {
            call,
            output_path: "/tmp/x".into(),
        });
        a.on_engine(Event::ToolOutput {
            call_id: "c1".into(),
            chunk: "file\n".into(),
        });
        a.on_engine(Event::ToolFinished {
            call_id: "c1".into(),
            exit_code: Some(0),
            status: "exit 0".into(),
            duration: Duration::from_millis(10),
            truncated: false,
        });
        a.on_engine(Event::Idle { interrupted: false });
        let kinds: Vec<&str> = a
            .blocks
            .iter()
            .map(|b| match b.kind {
                Kind::User { .. } => "user",
                Kind::Reasoning { .. } => "reasoning",
                Kind::Assistant { .. } => "assistant",
                Kind::Tool { .. } => "tool",
                _ => "other",
            })
            .collect();
        assert_eq!(kinds, vec!["user", "reasoning", "assistant", "tool"]);
        assert!(a.blocks.iter().all(|b| !b.streaming));
        assert!(!a.running);
    }

    #[test]
    fn enter_sends_and_slash_commands_dont() {
        let (mut a, mut rx) = app();
        for c in "hello".chars() {
            a.on_key(key(KeyCode::Char(c)));
        }
        a.on_key(key(KeyCode::Enter));
        assert!(
            matches!(rx.try_recv(), Ok(Command::Send(UserInput { text, .. })) if text == "hello")
        );
        a.input.set_text("/new");
        assert_eq!(a.on_key(key(KeyCode::Enter)), Action::NewSession);
        a.input.set_text("/model openai/gpt-x");
        assert_eq!(
            a.on_key(key(KeyCode::Enter)),
            Action::SwitchModel {
                provider: "openai".into(),
                model: "gpt-x".into()
            }
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn esc_interrupts_while_running() {
        let (mut a, mut rx) = app();
        a.running = true;
        a.on_key(key(KeyCode::Esc));
        assert!(matches!(rx.try_recv(), Ok(Command::Interrupt)));
    }

    #[test]
    fn load_items_pairs_results_with_calls() {
        let (mut a, _rx) = app();
        let call = Call {
            id: "c1".into(),
            command: "false".into(),
            timeout_s: None,
            description: None,
        };
        a.load_items(&[
            Item::user("q"),
            Item::assistant("", vec![call]),
            Item::tool("c1", "oops\n[exit 1, 0.1s]"),
            Item::note("[one] turn 1 · context 1k"),
        ]);
        assert_eq!(a.blocks.len(), 2);
        match &a.blocks[1].kind {
            Kind::Tool { output, status, .. } => {
                assert_eq!(output, "oops");
                assert_eq!(
                    *status,
                    ToolStatus::Done {
                        exit_code: Some(1),
                        status: "exit 1".into()
                    }
                );
            }
            k => panic!("{k:?}"),
        }
    }
}
