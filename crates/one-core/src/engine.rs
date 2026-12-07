//! The agent loop.
//!
//! ```text
//! user message
//!   └─► loop:
//!         1. adopt transcript.jsonl if it changed on disk (validate, repair, note)
//!         2. call the model (streaming) with system prompt + transcript + bash tool
//!         3. if no tool calls → turn ends
//!         4. run each bash call, append results
//!         5. adopt edits made during the calls (in-flight items are re-appended)
//!         6. append the meter line, write transcript.jsonl (+ snapshot)
//! ```

use crate::bash::{self, BashRequest, Outcome};
use crate::events::{Command, ContextEdit, Event, UserInput};
use crate::meter::MeterSnapshot;
use crate::prompt;
use crate::provider::{Delta, ModelRequest, ModelResponse, Provider, ProviderError, ToolSpec};
use crate::session::Session;
use crate::store::{DiskState, TranscriptFile};
use crate::transcript::{self, Item};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub cwd: PathBuf,
    pub bash_timeout_s: u64,
    pub output_limit: usize,
    pub max_turns: Option<u64>,
    /// User override of the system prompt template.
    pub prompt_override: Option<String>,
    /// Adopt the model's edits to its transcript (off only for the benchmark baseline).
    pub context_edits: bool,
    /// Retries for transient errors before giving up.
    pub max_retries: u32,
    /// Base delay for exponential backoff.
    pub retry_base: Duration,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            bash_timeout_s: 120,
            output_limit: 40_000,
            max_turns: None,
            prompt_override: None,
            context_edits: true,
            max_retries: 4,
            retry_base: Duration::from_secs(2),
        }
    }
}

/// Handle to a running engine.
pub struct EngineHandle {
    pub commands: mpsc::UnboundedSender<Command>,
    pub events: mpsc::UnboundedReceiver<Event>,
    pub task: tokio::task::JoinHandle<()>,
}

pub struct Engine {
    cfg: EngineConfig,
    provider: Arc<dyn Provider>,
    session: Session,
    file: TranscriptFile,
    items: Vec<Item>,
    /// Number of leading items that are on disk (the rest are in flight).
    saved_len: usize,
    /// Last version the API accepted, kept while an adopted edit is unconfirmed.
    shadow: Option<Vec<Item>>,
    /// History versions to return to on undo (one per user message).
    undo_stack: Vec<u64>,
    system: String,
    tool: ToolSpec,
    events: mpsc::UnboundedSender<Event>,
    queue: Arc<Mutex<VecDeque<UserInput>>>,
}

enum CallFailure {
    Interrupted,
    Fatal,
}

/// An error message with a hint the user can act on.
pub fn explain(e: &ProviderError, provider: &str) -> String {
    let hint = match e {
        ProviderError::Auth(_) if provider == "chatgpt" => {
            " — run `one login chatgpt` (or /login chatgpt) to sign in again".to_string()
        }
        ProviderError::Auth(_) => format!(
            " — check the API key for {provider} (`one login {provider}` or its environment variable)"
        ),
        ProviderError::RateLimited { .. } => {
            " — still rate limited after retries; wait a moment and send again".to_string()
        }
        ProviderError::Transient(m) if m.starts_with("network error") => {
            " — check your network connection, then send again".to_string()
        }
        ProviderError::Transient(_) => {
            " — the provider is having trouble; send again in a moment".to_string()
        }
        ProviderError::Rejected { message }
            if message.contains("context")
                && (message.contains("length")
                    || message.contains("too long")
                    || message.contains("exceed")) =>
        {
            " — the context is too large; ask the model to shorten its transcript, or /undo"
                .to_string()
        }
        ProviderError::Rejected { message }
            if message.to_lowercase().contains("model")
                && (message.contains("not found") || message.contains("does not exist")) =>
        {
            " — the model id may be wrong; pick one with /model".to_string()
        }
        _ => String::new(),
    };
    format!("{e}{hint}")
}

impl Engine {
    /// Start an engine on a new or resumed session.
    pub fn spawn(
        cfg: EngineConfig,
        provider: Arc<dyn Provider>,
        session: Session,
    ) -> anyhow::Result<EngineHandle> {
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let engine = Engine::new(cfg, provider, session, ev_tx)?;
        let task = tokio::spawn(engine.run(cmd_rx));
        Ok(EngineHandle {
            commands: cmd_tx,
            events: ev_rx,
            task,
        })
    }

    fn new(
        cfg: EngineConfig,
        provider: Arc<dyn Provider>,
        session: Session,
        events: mpsc::UnboundedSender<Event>,
    ) -> anyhow::Result<Self> {
        let mut file = TranscriptFile::new(session.transcript_path(), session.history_dir());
        let mut items = Vec::new();
        let mut resume_note = None;
        if session.transcript_path().exists() {
            match file.check() {
                DiskState::Edited { items: loaded, .. } => {
                    let (fixed, report) = transcript::repair(loaded);
                    items = fixed;
                    if let Some(d) = report.describe() {
                        resume_note = Some(format!(
                            "[one] session resumed; repaired the transcript: {d}"
                        ));
                    }
                }
                DiskState::Invalid { errors } => {
                    // Fall back to the last good snapshot.
                    let last_good = session.history_dir().join("last_good.jsonl");
                    let text = std::fs::read_to_string(&last_good).unwrap_or_default();
                    items = transcript::parse(&text).unwrap_or_default();
                    resume_note = Some(format!(
                        "[one] session resumed; transcript.jsonl did not parse ({}), the last good version was restored",
                        errors.first().map(|e| e.to_string()).unwrap_or_default()
                    ));
                }
                _ => {}
            }
            let versions = std::fs::read_dir(session.history_dir())
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|e| {
                    e.file_name()
                        .to_str()?
                        .strip_suffix(".jsonl")?
                        .parse::<u64>()
                        .ok()
                })
                .max()
                .unwrap_or(0);
            file.set_version(versions);
        }
        let template = if cfg.context_edits {
            cfg.prompt_override.as_deref()
        } else {
            Some(prompt::BASELINE_PROMPT)
        };
        let system = prompt::system_prompt(
            template,
            &prompt::Facts {
                transcript: &session.transcript_path(),
                outputs: &session.outputs_dir(),
                cwd: &cfg.cwd,
                date: chrono::Local::now().format("%Y-%m-%d").to_string(),
            },
        );
        let tool = prompt::bash_tool(cfg.bash_timeout_s);
        let mut engine = Self {
            cfg,
            provider,
            session,
            file,
            items,
            saved_len: 0,
            shadow: None,
            undo_stack: Vec::new(),
            system,
            tool,
            events,
            queue: Default::default(),
        };
        if let Some(n) = resume_note {
            engine.push_note(n);
        }
        engine.write()?;
        Ok(engine)
    }

    pub fn system_prompt(&self) -> &str {
        &self.system
    }

    fn emit(&self, e: Event) {
        let _ = self.events.send(e);
    }

    fn emit_ready(&self) {
        self.emit(Event::Ready {
            session_dir: self.session.dir.clone(),
            transcript_path: self.session.transcript_path(),
            info: self.provider.info(),
            items: self.items.clone(),
        });
        self.emit(Event::Meter(self.snapshot()));
    }

    async fn run(mut self, mut cmds: mpsc::UnboundedReceiver<Command>) {
        self.emit_ready();
        while let Some(cmd) = cmds.recv().await {
            match cmd {
                Command::Send(input) => {
                    self.queue.lock().unwrap().push_back(input);
                    if self.drive(&mut cmds).await {
                        break;
                    }
                }
                Command::Interrupt => {}
                Command::SetProvider(p) => self.set_provider(p),
                Command::Undo => self.undo(),
                Command::Shutdown => break,
            }
        }
        let _ = self.session.save_meta();
    }

    /// Run a turn while still listening for commands. Returns true on shutdown.
    async fn drive(&mut self, cmds: &mut mpsc::UnboundedReceiver<Command>) -> bool {
        let cancel = CancellationToken::new();
        let queue = self.queue.clone();
        let events = self.events.clone();
        let mut shutdown = false;
        let mut pending_provider = None;
        let mut pending_undo = false;
        {
            let turn = self.turn(cancel.clone());
            tokio::pin!(turn);
            loop {
                tokio::select! {
                    _ = &mut turn => break,
                    c = cmds.recv(), if !shutdown => match c {
                        Some(Command::Send(input)) => {
                            let _ = events.send(Event::Queued { text: input.text.clone() });
                            queue.lock().unwrap().push_back(input);
                        }
                        Some(Command::Interrupt) => cancel.cancel(),
                        Some(Command::SetProvider(p)) => pending_provider = Some(p),
                        Some(Command::Undo) => pending_undo = true,
                        Some(Command::Shutdown) | None => {
                            cancel.cancel();
                            shutdown = true;
                        }
                    },
                }
            }
        }
        if let Some(p) = pending_provider {
            self.set_provider(p);
        }
        if pending_undo {
            self.undo();
        }
        shutdown
    }

    fn set_provider(&mut self, p: Arc<dyn Provider>) {
        let old = self.provider.info();
        let new = p.info();
        self.provider = p;
        self.session.meta.provider = new.provider.clone();
        self.session.meta.model = new.model.clone();
        let _ = self.session.save_meta();
        if old.provider != new.provider || old.model != new.model {
            self.push_note(format!(
                "[one] model switched from {}/{} to {}/{}",
                old.provider, old.model, new.provider, new.model
            ));
            let _ = self.sync();
        }
        self.emit(Event::ModelChanged(new));
        self.emit(Event::Meter(self.snapshot()));
    }

    fn undo(&mut self) {
        let Some(v) = self.undo_stack.pop() else {
            self.emit(Event::Error("nothing to undo".into()));
            return;
        };
        let path = self.file.history_dir().join(format!("{v:05}.jsonl"));
        let loaded = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| transcript::parse(&t).ok());
        match loaded {
            Some(items) => {
                self.items = items;
                self.shadow = None;
                self.saved_len = 0;
                if let Err(e) = self.write() {
                    self.emit(Event::Error(format!("undo: {e}")));
                }
                self.session
                    .journal("undo", serde_json::json!({"to_version": v}));
                self.emit_ready();
            }
            None => self.emit(Event::Error(format!(
                "undo: cannot read {}",
                path.display()
            ))),
        }
    }

    // ---- transcript bookkeeping -------------------------------------------------------------

    fn next_id(&mut self) -> u64 {
        let id = self.session.meta.next_item_id.max(1);
        self.session.meta.next_item_id = id + 1;
        id
    }

    /// Append to the transcript (and to the shadow copy, if an edit is unconfirmed).
    fn push(&mut self, mut item: Item) {
        if item.id().is_none() {
            let id = self.next_id();
            item.set_id(id);
        }
        if let Some(s) = self.shadow.as_mut() {
            s.push(item.clone());
        }
        self.items.push(item);
    }

    fn push_note(&mut self, text: String) {
        self.push(Item::note(text.clone()));
        self.session
            .journal("note", serde_json::json!({"text": text}));
        self.emit(Event::Note(text));
    }

    fn write(&mut self) -> std::io::Result<()> {
        self.file.write(&self.items)?;
        self.saved_len = self.items.len();
        Ok(())
    }

    /// Adopt any edit made on disk since our last write, then write the current state.
    fn sync(&mut self) -> std::io::Result<()> {
        self.adopt_disk_edits();
        let r = self.write();
        if let Err(e) = &r {
            self.emit(Event::Error(format!("cannot write transcript: {e}")));
        }
        r
    }

    fn adopt_disk_edits(&mut self) {
        if !self.cfg.context_edits {
            // Baseline mode: the file is ours alone; whatever is on disk gets overwritten.
            return;
        }
        let state = self.file.check();
        let in_flight: Vec<Item> = self.items[self.saved_len.min(self.items.len())..].to_vec();
        let lines_before = self.saved_len;
        let bytes_before = self.file.last_bytes();
        let before_path = self.snapshot_path(self.file.version());
        match state {
            DiskState::Unchanged => {}
            DiskState::Missing => {
                self.push_note(format!(
                    "[one] {} was missing; the previous version was restored",
                    self.file.path().display()
                ));
            }
            DiskState::Invalid { errors } => {
                let rejected = self.session.dir.join("transcript.rejected.jsonl");
                let _ = std::fs::copy(self.file.path(), &rejected);
                let detail: Vec<String> = errors.iter().take(5).map(|e| e.to_string()).collect();
                let more = if errors.len() > 5 {
                    format!(" (+{} more)", errors.len() - 5)
                } else {
                    String::new()
                };
                let msg = format!(
                    "[one] your edit to transcript.jsonl was rejected: {}{more}. The previous version was \
                     restored; your edited version is saved at {}.",
                    detail.join("; "),
                    rejected.display()
                );
                self.session
                    .journal("edit_rejected", serde_json::json!({"errors": detail}));
                self.push_note(msg.clone());
                self.emit(Event::ContextEdited(ContextEdit {
                    accepted: false,
                    lines_before,
                    lines_after: lines_before,
                    tokens_before: self.session.meta.meter.context_tokens,
                    tokens_after: self.session.meta.meter.context_tokens,
                    before_path: before_path.clone(),
                    after_path: Some(rejected),
                    message: msg,
                }));
            }
            DiskState::Edited {
                items: edited,
                bytes,
            } => {
                let lines_after = edited.len();
                let (mut merged, report) =
                    transcript::repair(edited.into_iter().chain(in_flight).collect());
                for item in merged.iter_mut() {
                    if item.id().is_none() {
                        let id = self.next_id();
                        item.set_id(id);
                    }
                }
                if self.shadow.is_none() {
                    // Keep the version the API last accepted, in case it rejects the edit.
                    self.shadow = Some(self.items.clone());
                }
                let tokens_before = self.session.meta.meter.context_tokens;
                let tokens_after = self
                    .session
                    .meta
                    .meter
                    .estimate_after_edit(bytes_before, bytes);
                let mut msg = format!(
                    "[one] loaded your edited transcript ({lines_before} → {lines_after} lines, ~{} → ~{} tokens)",
                    crate::meter::fmt_tokens(tokens_before),
                    crate::meter::fmt_tokens(tokens_after)
                );
                if let Some(d) = report.describe() {
                    msg.push_str(&format!("; repaired: {d}"));
                }
                self.items = merged;
                // The note goes to the current version only, not to the shadow.
                let mut note = Item::note(msg.clone());
                let id = self.next_id();
                note.set_id(id);
                self.items.push(note);
                self.session.journal(
                    "edit_adopted",
                    serde_json::json!({"lines_before": lines_before, "lines_after": lines_after, "bytes": bytes}),
                );
                self.emit(Event::Note(msg.clone()));
                // Write now so the snapshot exists for the diff.
                let _ = self.write();
                self.emit(Event::ContextEdited(ContextEdit {
                    accepted: true,
                    lines_before,
                    lines_after,
                    tokens_before,
                    tokens_after,
                    before_path,
                    after_path: self.snapshot_path(self.file.version()),
                    message: msg,
                }));
                self.emit(Event::Meter(self.snapshot()));
            }
        }
    }

    fn snapshot_path(&self, version: u64) -> Option<PathBuf> {
        (version > 0).then(|| self.file.history_dir().join(format!("{version:05}.jsonl")))
    }

    fn snapshot(&self) -> MeterSnapshot {
        let info = self.provider.info();
        MeterSnapshot {
            meter: self.session.meta.meter.clone(),
            context_window: info.context_window,
            plan: info.plan,
            model: info.model.clone(),
            line: self.session.meta.meter.line(&info),
        }
    }

    // ---- the turn --------------------------------------------------------------------------

    fn drain_queue(&mut self) -> bool {
        let pending: Vec<UserInput> = self.queue.lock().unwrap().drain(..).collect();
        let any = !pending.is_empty();
        for input in pending {
            // Remember where to return on undo: the version before this message.
            let _ = self.sync();
            self.undo_stack.push(self.file.version());
            if self.session.meta.title.is_empty() {
                self.session.meta.title = input.text.chars().take(80).collect();
            }
            self.emit(Event::UserMessage {
                text: input.text.clone(),
                images: input.images.clone(),
            });
            self.session
                .journal("user", serde_json::json!({"text": input.text}));
            self.push(Item::User {
                id: None,
                text: input.text,
                images: input.images,
            });
        }
        any
    }

    async fn turn(&mut self, cancel: CancellationToken) {
        let mut calls_this_turn = 0u64;
        let mut interrupted = false;
        loop {
            let step_start = Instant::now();
            self.drain_queue();
            let _ = self.sync();
            if cancel.is_cancelled() {
                interrupted = true;
                break;
            }
            if let Some(max) = self.cfg.max_turns
                && calls_this_turn >= max
            {
                self.push_note(format!("[one] stopped after {max} turns (max_turns)"));
                break;
            }
            calls_this_turn += 1;
            self.emit(Event::CallStarted {
                turn: self.session.meta.meter.turns + 1,
            });

            let resp = match self.call_model(&cancel).await {
                Ok(r) => r,
                Err(CallFailure::Interrupted) => {
                    interrupted = true;
                    self.session.meta.meter.add_elapsed(step_start.elapsed());
                    break;
                }
                Err(CallFailure::Fatal) => break,
            };

            let info = self.provider.info();
            self.session.meta.meter.record_call(&resp.usage, &info);
            self.session.journal(
                "usage",
                serde_json::json!({
                    "input": resp.usage.input_tokens, "cached": resp.usage.cached_tokens,
                    "output": resp.usage.output_tokens, "reasoning": resp.usage.reasoning_tokens,
                }),
            );
            let mut calls = Vec::new();
            for item in resp.items {
                match &item {
                    Item::Reasoning { summary, .. } => self.emit(Event::Reasoning {
                        summary: summary.clone(),
                    }),
                    Item::Assistant { text, calls: c, .. } => {
                        calls.extend(c.iter().cloned());
                        self.emit(Event::Assistant {
                            text: text.clone(),
                            calls: c.clone(),
                        });
                    }
                    _ => {}
                }
                self.push(item);
            }

            for call in &calls {
                if cancel.is_cancelled() {
                    self.push(Item::tool(&call.id, "[not run: interrupted by user]"));
                    continue;
                }
                let text = self.run_call(call, &cancel).await;
                self.push(Item::tool(&call.id, text));
            }
            if cancel.is_cancelled() {
                interrupted = true;
            }

            // Edits the model made with its own commands are picked up here, before the meter.
            self.adopt_disk_edits();
            self.session.meta.meter.add_elapsed(step_start.elapsed());
            let line = self.session.meta.meter.line(&self.provider.info());
            self.push(Item::note(line));
            let _ = self.write();
            let _ = self.session.save_meta();
            self.emit(Event::Meter(self.snapshot()));

            if interrupted {
                break;
            }
            if calls.is_empty() && self.queue.lock().unwrap().is_empty() {
                break;
            }
        }
        if interrupted {
            self.push_note("[one] interrupted by the user".into());
        }
        let _ = self.sync();
        let _ = self.session.save_meta();
        self.emit(Event::Idle { interrupted });
    }

    async fn call_model(
        &mut self,
        cancel: &CancellationToken,
    ) -> Result<ModelResponse, CallFailure> {
        let mut stripped = false;
        let mut reverted = false;
        let mut attempt = 0u32;
        loop {
            let mut partial = String::new();
            let result = {
                let events = self.events.clone();
                let partial = &mut partial;
                let mut on_delta = move |d: Delta| match d {
                    Delta::Text(t) => {
                        partial.push_str(&t);
                        let _ = events.send(Event::TextDelta(t));
                    }
                    Delta::Reasoning(t) => {
                        let _ = events.send(Event::ReasoningDelta(t));
                    }
                    Delta::CallStarted { .. } => {
                        let _ = events.send(Event::ToolCallPending);
                    }
                    Delta::CallArgs { .. } => {}
                };
                let req = ModelRequest {
                    system: &self.system,
                    items: &self.items,
                    session_id: &self.session.meta.id,
                    tool: &self.tool,
                };
                let provider = self.provider.clone();
                tokio::select! {
                    r = provider.stream(&req, &mut on_delta) => Some(r),
                    _ = cancel.cancelled() => None,
                }
            };
            let Some(result) = result else {
                if !partial.trim().is_empty() {
                    self.push(Item::assistant(partial, vec![]));
                }
                return Err(CallFailure::Interrupted);
            };
            match result {
                Ok(resp) => {
                    self.shadow = None;
                    return Ok(resp);
                }
                Err(e @ ProviderError::Rejected { .. }) => {
                    let has_reasoning = self.items.iter().any(Item::is_reasoning);
                    self.session
                        .journal("rejected", serde_json::json!({"error": e.to_string()}));
                    if has_reasoning
                        && !stripped
                        && (e.mentions_reasoning() || self.shadow.is_none())
                    {
                        stripped = true;
                        let n = transcript::strip_reasoning(&mut self.items);
                        if let Some(s) = self.shadow.as_mut() {
                            transcript::strip_reasoning(s);
                        }
                        self.push_note(format!(
                            "[one] the API rejected the request ({e}); removed {n} reasoning line(s) and retried"
                        ));
                        let _ = self.write();
                        continue;
                    }
                    if !reverted && let Some(shadow) = self.shadow.take() {
                        reverted = true;
                        self.items = shadow;
                        self.push_note(format!(
                            "[one] the API rejected your edited transcript ({e}); reverted to the last version \
                             it accepted and retried"
                        ));
                        let _ = self.write();
                        self.emit(Event::Meter(self.snapshot()));
                        continue;
                    }
                    self.emit(Event::Error(explain(&e, &self.provider.info().provider)));
                    return Err(CallFailure::Fatal);
                }
                Err(e) if e.is_retryable() && attempt < self.cfg.max_retries => {
                    attempt += 1;
                    let mut wait = self.cfg.retry_base * 2u32.pow(attempt - 1);
                    if let ProviderError::RateLimited {
                        retry_after_s: Some(s),
                        ..
                    } = &e
                    {
                        wait = wait.max(Duration::from_secs(*s));
                    }
                    self.emit(Event::Retrying {
                        attempt,
                        wait,
                        error: e.to_string(),
                    });
                    self.session.journal(
                        "retry",
                        serde_json::json!({"attempt": attempt, "error": e.to_string()}),
                    );
                    tokio::select! {
                        _ = tokio::time::sleep(wait) => {}
                        _ = cancel.cancelled() => return Err(CallFailure::Interrupted),
                    }
                }
                Err(e) => {
                    self.session
                        .journal("error", serde_json::json!({"error": e.to_string()}));
                    self.emit(Event::Error(explain(&e, &self.provider.info().provider)));
                    return Err(CallFailure::Fatal);
                }
            }
        }
    }

    async fn run_call(
        &mut self,
        call: &crate::transcript::Call,
        cancel: &CancellationToken,
    ) -> String {
        if call.command.trim().is_empty() {
            return "[error: the bash call had no \"command\" argument]".into();
        }
        self.session.meta.tool_calls += 1;
        let n = self.session.meta.tool_calls;
        let output_path = self.session.outputs_dir().join(format!("{n}.txt"));
        let timeout_s = call
            .timeout_s
            .unwrap_or(self.cfg.bash_timeout_s)
            .clamp(1, bash::MAX_TIMEOUT_S);
        let req = BashRequest {
            command: call.command.clone(),
            timeout: Duration::from_secs(timeout_s),
            cwd: self.cfg.cwd.clone(),
            env: vec![
                ("ONE_SESSION".into(), self.session.dir.display().to_string()),
                (
                    "ONE_TRANSCRIPT".into(),
                    self.session.transcript_path().display().to_string(),
                ),
            ],
            output_path: output_path.clone(),
            output_limit: self.cfg.output_limit,
        };
        self.emit(Event::ToolStarted {
            call: call.clone(),
            output_path,
        });
        let events = self.events.clone();
        let call_id = call.id.clone();
        let result = bash::run(&req, cancel, |chunk| {
            let _ = events.send(Event::ToolOutput {
                call_id: call_id.clone(),
                chunk: chunk.to_string(),
            });
        })
        .await;
        let (exit_code, status) = match &result.outcome {
            Outcome::Exited(c) => (Some(*c), format!("exit {c}")),
            Outcome::Signaled(s) => (None, format!("signal {s}")),
            Outcome::TimedOut => (None, "timeout".into()),
            Outcome::Interrupted => (None, "interrupted".into()),
            Outcome::SpawnFailed(m) => (None, format!("failed: {m}")),
        };
        self.session.journal(
            "tool",
            serde_json::json!({
                "n": n, "command": call.command, "status": status,
                "ms": result.duration.as_millis() as u64, "bytes": result.total_bytes,
            }),
        );
        self.emit(Event::ToolFinished {
            call_id: call.id.clone(),
            exit_code,
            status,
            duration: result.duration,
            truncated: result.truncated,
        });
        result.text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_get_hints() {
        assert!(
            explain(&ProviderError::Auth("401".into()), "chatgpt").contains("one login chatgpt")
        );
        assert!(
            explain(&ProviderError::Auth("401".into()), "anthropic")
                .contains("one login anthropic")
        );
        assert!(
            explain(&ProviderError::Transient("network error: dns".into()), "x")
                .contains("network connection")
        );
        let e = ProviderError::Rejected {
            message: "maximum context length exceeded".into(),
        };
        assert!(explain(&e, "x").contains("shorten its transcript"));
    }
}
