//! The engine's interface: commands in, events out.

use crate::meter::MeterSnapshot;
use crate::provider::{ModelInfo, Provider};
use crate::transcript::{Call, ImageRef, Item};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct UserInput {
    pub text: String,
    pub images: Vec<ImageRef>,
}

impl From<&str> for UserInput {
    fn from(s: &str) -> Self {
        Self {
            text: s.into(),
            images: vec![],
        }
    }
}

impl From<String> for UserInput {
    fn from(text: String) -> Self {
        Self {
            text,
            images: vec![],
        }
    }
}

pub enum Command {
    /// A user message. If a turn is running it is queued and delivered before the next model call.
    Send(UserInput),
    /// Stop the current turn: cancel the stream, kill the running command.
    Interrupt,
    /// Switch provider/model.
    SetProvider(Arc<dyn Provider>),
    /// Roll the transcript back to the state before the last user message.
    Undo,
    Shutdown,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// Sent once at start (and after undo): the full transcript and session facts.
    Ready {
        session_dir: PathBuf,
        transcript_path: PathBuf,
        info: ModelInfo,
        items: Vec<Item>,
    },
    /// A user message entered the transcript.
    UserMessage {
        text: String,
        images: Vec<ImageRef>,
    },
    /// A message was queued while the model works.
    Queued {
        text: String,
    },
    /// A model call started.
    CallStarted {
        turn: u64,
    },
    TextDelta(String),
    ReasoningDelta(String),
    /// The model began writing a tool call.
    ToolCallPending,
    /// A completed reasoning item.
    Reasoning {
        summary: String,
    },
    /// A completed assistant message.
    Assistant {
        text: String,
        calls: Vec<Call>,
    },
    ToolStarted {
        call: Call,
        output_path: PathBuf,
    },
    ToolOutput {
        call_id: String,
        chunk: String,
    },
    ToolFinished {
        call_id: String,
        exit_code: Option<i32>,
        status: String,
        duration: Duration,
        truncated: bool,
    },
    /// The transcript file was edited (by the model or anyone else).
    ContextEdited(ContextEdit),
    /// A harness note was added to the transcript.
    Note(String),
    Meter(MeterSnapshot),
    Retrying {
        attempt: u32,
        wait: Duration,
        error: String,
    },
    Error(String),
    ModelChanged(ModelInfo),
    /// The turn is over; the engine waits for the user.
    Idle {
        interrupted: bool,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct ContextEdit {
    pub accepted: bool,
    pub lines_before: usize,
    pub lines_after: usize,
    pub tokens_before: u64,
    pub tokens_after: u64,
    /// History snapshot before and after (for diffs).
    pub before_path: Option<PathBuf>,
    pub after_path: Option<PathBuf>,
    /// The note shown to the model.
    pub message: String,
}
