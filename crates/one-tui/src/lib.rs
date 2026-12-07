//! `one-tui`: the full-screen terminal UI. It drives the same engine as headless mode.
//!
//! The TUI does not know about providers or auth; the binary supplies a [`Host`] for anything that
//! needs them (new sessions, model switching, login).

pub mod app;
pub mod blocks;
pub mod diff;
pub mod input;
pub mod markdown;
pub mod theme;
pub mod ui;
pub mod wrap;

use app::{Action, App, Picker, PickerItem, PickerKind};
use blocks::NoteLevel;
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event as TermEvent, EventStream, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use futures::StreamExt;
use futures::future::BoxFuture;
use one_core::{Command, EngineHandle, Event, Provider};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

#[derive(Debug, Clone)]
pub struct ModelChoice {
    pub provider: String,
    pub model: String,
    pub detail: String,
}

#[derive(Debug, Clone)]
pub struct SessionChoice {
    pub id: String,
    pub title: String,
    pub detail: String,
}

/// What the TUI needs from the outside world. Futures are `'static` so they can run in the background.
pub trait Host: Send + Sync + 'static {
    /// Start a new session with the given provider (or the current default).
    fn new_session(
        &self,
        provider: Option<Arc<dyn Provider>>,
    ) -> BoxFuture<'static, anyhow::Result<EngineHandle>>;
    fn resume(&self, id: String) -> BoxFuture<'static, anyhow::Result<EngineHandle>>;
    fn sessions(&self) -> Vec<SessionChoice>;
    fn models(&self) -> BoxFuture<'static, anyhow::Result<Vec<ModelChoice>>>;
    fn provider(
        &self,
        provider: String,
        model: String,
    ) -> BoxFuture<'static, anyhow::Result<Arc<dyn Provider>>>;
    /// `args` is "chatgpt" or "<provider> <key>". Progress messages go to `progress`.
    fn login(
        &self,
        args: String,
        progress: mpsc::UnboundedSender<String>,
    ) -> BoxFuture<'static, anyhow::Result<String>>;
    /// Write a markdown export of a session directory; returns the path.
    fn export(
        &self,
        session_dir: std::path::PathBuf,
        html: bool,
    ) -> anyhow::Result<std::path::PathBuf>;
}

/// Results of background host work.
enum Bg {
    Engine(anyhow::Result<EngineHandle>),
    Models(anyhow::Result<Vec<ModelChoice>>),
    Provider(anyhow::Result<Arc<dyn Provider>>),
    Info(String),
    Error(String),
}

pub async fn run(handle: EngineHandle, host: Arc<dyn Host>) -> anyhow::Result<()> {
    let mut terminal = ratatui::init();
    let mut out = std::io::stdout();
    let _ = execute!(out, EnableMouseCapture, EnableBracketedPaste);
    // Pushed unconditionally: querying support blocks for a timeout on terminals that never answer
    // (e.g. tmux), and terminals without the protocol ignore the sequence. It makes shift+enter work.
    let _ = execute!(
        out,
        PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
    );
    let result = event_loop(&mut terminal, handle, host).await;
    let _ = execute!(out, PopKeyboardEnhancementFlags);
    let _ = execute!(out, DisableMouseCapture, DisableBracketedPaste);
    ratatui::restore();
    result
}

async fn event_loop(
    terminal: &mut ratatui::DefaultTerminal,
    handle: EngineHandle,
    host: Arc<dyn Host>,
) -> anyhow::Result<()> {
    let EngineHandle {
        commands,
        events,
        task,
    } = handle;
    let mut engine_events = events;
    let mut engine_task = task;
    let mut app = App::new(commands);
    let mut term = EventStream::new();
    let (bg_tx, mut bg_rx) = mpsc::unbounded_channel::<Bg>();
    let mut tick = tokio::time::interval(Duration::from_millis(80));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut dirty = true;

    loop {
        if dirty {
            terminal.draw(|f| ui::draw(f, &mut app))?;
            dirty = false;
        }
        enum Msg {
            Term(Option<std::io::Result<TermEvent>>),
            Engine(Option<Event>),
            Bg(Bg),
            Tick,
        }
        let msg = tokio::select! {
            t = term.next() => Msg::Term(t),
            e = engine_events.recv() => Msg::Engine(e),
            Some(b) = bg_rx.recv() => Msg::Bg(b),
            _ = tick.tick() => Msg::Tick,
        };
        let mut action = Action::None;
        match msg {
            Msg::Term(None) => break,
            Msg::Term(Some(Err(e))) => return Err(e.into()),
            Msg::Term(Some(Ok(ev))) => {
                dirty = true;
                match ev {
                    TermEvent::Key(k) => action = app.on_key(k),
                    TermEvent::Paste(s) => app.on_paste(&s),
                    TermEvent::Mouse(m) => app.on_mouse(m),
                    _ => {}
                }
            }
            Msg::Engine(Some(ev)) => {
                dirty = true;
                app.on_engine(ev);
                // Drain whatever else is ready so a fast stream doesn't redraw per token.
                while let Ok(ev) = engine_events.try_recv() {
                    app.on_engine(ev);
                }
            }
            Msg::Engine(None) => {
                // The engine stopped (e.g. after shutdown). Wait for a replacement or quit.
                engine_events = mpsc::unbounded_channel().1;
                dirty = true;
            }
            Msg::Bg(b) => {
                dirty = true;
                match b {
                    Bg::Engine(Ok(h)) => {
                        let old = std::mem::replace(&mut engine_task, h.task);
                        app.attach(h.commands);
                        engine_events = h.events;
                        tokio::spawn(async move {
                            let _ = tokio::time::timeout(Duration::from_secs(5), old).await;
                        });
                    }
                    Bg::Models(Ok(list)) => {
                        app.status = None;
                        let current = app
                            .info
                            .as_ref()
                            .map(|i| format!("{}/{}", i.provider, i.model));
                        let items: Vec<PickerItem> = list
                            .into_iter()
                            .map(|m| {
                                let value = format!("{}/{}", m.provider, m.model);
                                let mark = if Some(&value) == current.as_ref() {
                                    " (current)"
                                } else {
                                    ""
                                };
                                PickerItem {
                                    label: value.clone(),
                                    detail: format!("{}{mark}", m.detail),
                                    value,
                                }
                            })
                            .collect();
                        let selected = items
                            .iter()
                            .position(|i| Some(&i.value) == current.as_ref())
                            .unwrap_or(0);
                        app.open_picker(Picker {
                            title: "Model".into(),
                            items,
                            selected,
                            filter: String::new(),
                            kind: PickerKind::Model,
                        });
                    }
                    Bg::Provider(Ok(p)) => {
                        let _ = app.commands.send(Command::SetProvider(p));
                    }
                    Bg::Info(s) => app.note(s, NoteLevel::Info),
                    Bg::Engine(Err(e)) | Bg::Models(Err(e)) | Bg::Provider(Err(e)) => {
                        app.status = None;
                        app.note(format!("{e:#}"), NoteLevel::Error)
                    }
                    Bg::Error(e) => app.note(e, NoteLevel::Error),
                }
            }
            Msg::Tick => {
                app.tick += 1;
                if app.running || app.blocks.iter().any(|b| b.is_running_tool()) {
                    dirty = true;
                }
            }
        }

        match action {
            Action::None => {}
            Action::Quit => break,
            Action::NewSession => {
                let (h, tx) = (host.clone(), bg_tx.clone());
                tokio::spawn(async move {
                    let _ = tx.send(Bg::Engine(h.new_session(None).await));
                });
            }
            Action::Resume(id) => {
                let (h, tx) = (host.clone(), bg_tx.clone());
                tokio::spawn(async move {
                    let _ = tx.send(Bg::Engine(h.resume(id).await));
                });
            }
            Action::PickSession => {
                let items: Vec<PickerItem> = host
                    .sessions()
                    .into_iter()
                    .map(|s| PickerItem {
                        label: s.title,
                        detail: s.detail,
                        value: s.id,
                    })
                    .collect();
                app.open_picker(Picker {
                    title: "Resume".into(),
                    items,
                    selected: 0,
                    filter: String::new(),
                    kind: PickerKind::Session,
                });
            }
            Action::PickModel => {
                app.status = Some("loading models…".into());
                let (h, tx) = (host.clone(), bg_tx.clone());
                tokio::spawn(async move {
                    let _ = tx.send(Bg::Models(h.models().await));
                });
            }
            Action::SwitchModel { provider, model } => {
                let (h, tx) = (host.clone(), bg_tx.clone());
                tokio::spawn(async move {
                    let _ = tx.send(Bg::Provider(h.provider(provider, model).await));
                });
            }
            Action::Login(args) => {
                let (h, tx) = (host.clone(), bg_tx.clone());
                let (ptx, mut prx) = mpsc::unbounded_channel::<String>();
                let tx2 = tx.clone();
                tokio::spawn(async move {
                    while let Some(m) = prx.recv().await {
                        let _ = tx2.send(Bg::Info(m));
                    }
                });
                tokio::spawn(async move {
                    let r = h.login(args, ptx).await;
                    let _ = tx.send(match r {
                        Ok(m) => Bg::Info(m),
                        Err(e) => Bg::Error(format!("{e:#}")),
                    });
                });
            }
            Action::Export { html } => match app.session_dir.clone() {
                Some(dir) => match host.export(dir, html) {
                    Ok(p) => app.note(format!("exported to {}", p.display()), NoteLevel::Info),
                    Err(e) => app.note(format!("export failed: {e:#}"), NoteLevel::Error),
                },
                None => app.note("no session to export", NoteLevel::Warn),
            },
        }
    }
    let _ = app.commands.send(Command::Shutdown);
    let _ = tokio::time::timeout(Duration::from_secs(3), engine_task).await;
    Ok(())
}
