//! End-to-end loop tests with the scripted mock provider (no network).

use one_core::mock::{self, MockProvider, Step};
use one_core::session::Session;
use one_core::{Command, Engine, EngineConfig, EngineHandle, Event, Item, ProviderError};
use std::sync::Arc;
use std::time::Duration;

struct Harness {
    _dir: tempfile::TempDir,
    handle: EngineHandle,
    provider: Arc<MockProvider>,
    transcript: std::path::PathBuf,
}

fn start_with(provider: MockProvider, setup: impl FnOnce(&Session)) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let session = Session::create(&dir.path().join("sessions"), &work, "mock", "mock-1").unwrap();
    setup(&session);
    let transcript = session.transcript_path();
    let provider = Arc::new(provider);
    let cfg = EngineConfig {
        cwd: work,
        retry_base: Duration::from_millis(1),
        ..Default::default()
    };
    let handle = Engine::spawn(cfg, provider.clone(), session).unwrap();
    Harness {
        _dir: dir,
        handle,
        provider,
        transcript,
    }
}

fn start(steps: Vec<Step>) -> Harness {
    start_with(MockProvider::new(steps), |_| {})
}

impl Harness {
    fn send(&self, text: &str) {
        self.handle
            .commands
            .send(Command::Send(text.into()))
            .unwrap();
    }

    /// Collect events until the turn goes idle.
    async fn until_idle(&mut self) -> Vec<Event> {
        let mut out = vec![];
        loop {
            let e = tokio::time::timeout(Duration::from_secs(20), self.handle.events.recv())
                .await
                .expect("timed out waiting for events")
                .expect("engine stopped");
            let idle = matches!(e, Event::Idle { .. });
            out.push(e);
            if idle {
                return out;
            }
        }
    }

    fn file_items(&self) -> Vec<Item> {
        one_core::transcript::parse(&std::fs::read_to_string(&self.transcript).unwrap()).unwrap()
    }

    fn request(&self, n: usize) -> Vec<Item> {
        self.provider.requests.lock().unwrap()[n].clone()
    }
}

fn texts(items: &[Item]) -> Vec<String> {
    items
        .iter()
        .map(|i| match i {
            Item::User { text, .. } => format!("user:{text}"),
            Item::Assistant { text, calls, .. } => {
                format!(
                    "assistant:{text}{}",
                    if calls.is_empty() { "" } else { "+call" }
                )
            }
            Item::Reasoning { summary, .. } => format!("reasoning:{summary}"),
            Item::Tool { text, .. } => format!("tool:{}", text.lines().next().unwrap_or("")),
            Item::Note { text, .. } => {
                if text.starts_with("[one] turn") {
                    "meter".into()
                } else {
                    format!("note:{text}")
                }
            }
        })
        .collect()
}

#[tokio::test]
async fn basic_turn_runs_bash_and_writes_transcript() {
    let mut h = start(vec![mock::bash("c1", "echo hello"), mock::reply("done")]);
    h.send("say hello");
    let events = h.until_idle().await;
    assert!(events.iter().any(|e| matches!(
        e,
        Event::ToolFinished {
            exit_code: Some(0),
            ..
        }
    )));
    assert_eq!(
        texts(&h.file_items()),
        vec![
            "user:say hello",
            "assistant:+call",
            "tool:hello",
            "meter",
            "assistant:done",
            "meter"
        ]
    );
    // Second call sees the tool result.
    assert!(texts(&h.request(1)).contains(&"tool:hello".to_string()));
    // Ids are assigned.
    assert!(h.file_items().iter().all(|i| i.id().is_some()));
}

#[tokio::test]
async fn mid_turn_edit_is_adopted_and_in_flight_items_reappended() {
    let mut h = start(vec![
        mock::reply("first answer"),
        // The model deletes the first exchange from its own transcript, then looks again.
        mock::bash(
            "c1",
            r#"sed -i '/first/d' "$ONE_TRANSCRIPT" && wc -l < "$ONE_TRANSCRIPT""#,
        ),
        mock::reply("done"),
    ]);
    h.send("first question");
    h.until_idle().await;
    h.send("second question");
    let events = h.until_idle().await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::ContextEdited(c) if c.accepted))
    );

    let seen = texts(&h.request(2));
    assert!(!seen.iter().any(|t| t.contains("first")), "{seen:?}");
    assert!(seen.contains(&"user:second question".to_string()));
    // The in-flight call and its result survived the edit, in order, followed by the note.
    let call_pos = seen.iter().position(|t| t == "assistant:+call").unwrap();
    assert!(seen[call_pos + 1].starts_with("tool:"));
    assert!(
        seen[call_pos + 2].starts_with("note:[one] loaded your edited transcript"),
        "{seen:?}"
    );
}

#[tokio::test]
async fn invalid_edit_is_rejected_with_a_note() {
    let mut h = start(vec![
        mock::bash("c1", r#"echo 'not json' >> "$ONE_TRANSCRIPT""#),
        mock::reply("ok"),
    ]);
    h.send("break it");
    let events = h.until_idle().await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::ContextEdited(c) if !c.accepted))
    );
    let seen = texts(&h.request(1));
    let note = seen
        .iter()
        .find(|t| t.contains("rejected"))
        .expect("rejection note");
    assert!(note.contains("line 2"), "{note}");
    assert!(
        h.file_items()
            .iter()
            .all(|i| !matches!(i, Item::User { text, .. } if text == "not json"))
    );
}

#[tokio::test]
async fn api_rejection_of_edit_reverts_to_last_good() {
    let reject: Step = Box::new(|_| {
        Err(ProviderError::Rejected {
            message: "invalid input[0]".into(),
        })
    });
    let mut h = start(vec![
        mock::reply("a1"),
        mock::bash("c1", r#"sed -i '/a1/d' "$ONE_TRANSCRIPT""#),
        reject,
        mock::reply("after revert"),
    ]);
    h.send("q1");
    h.until_idle().await;
    h.send("q2");
    h.until_idle().await;
    let retried = texts(&h.request(3));
    assert!(
        retried.contains(&"assistant:a1".to_string()),
        "revert restores the deleted line: {retried:?}"
    );
    assert!(
        retried
            .iter()
            .any(|t| t.contains("rejected your edited transcript"))
    );
    assert!(
        !retried.iter().any(|t| t.contains("loaded your edited")),
        "{retried:?}"
    );
    assert!(
        retried.contains(&"assistant:+call".to_string()),
        "in-flight items kept: {retried:?}"
    );
}

#[tokio::test]
async fn reasoning_rejection_strips_reasoning_and_retries() {
    let with_reasoning: Step = Box::new(|_| {
        Ok(mock::response(vec![
            Item::Reasoning {
                id: None,
                summary: "hmm".into(),
                opaque: None,
            },
            Item::assistant("a1", vec![]),
        ]))
    });
    let reject: Step = Box::new(|_| {
        Err(ProviderError::Rejected {
            message: "encrypted content could not be verified".into(),
        })
    });
    let mut h = start(vec![with_reasoning, reject, mock::reply("ok")]);
    h.send("q1");
    h.until_idle().await;
    h.send("q2");
    h.until_idle().await;
    assert!(texts(&h.request(1)).contains(&"reasoning:hmm".to_string()));
    let retried = texts(&h.request(2));
    assert!(!retried.iter().any(|t| t.starts_with("reasoning:")));
    assert!(
        retried
            .iter()
            .any(|t| t.contains("removed 1 reasoning line"))
    );
}

#[tokio::test]
async fn transient_errors_are_retried() {
    let fail: Step = Box::new(|_| Err(ProviderError::Transient("502".into())));
    let mut h = start(vec![fail, mock::reply("ok")]);
    h.send("q");
    let events = h.until_idle().await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::Retrying { attempt: 1, .. }))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::Assistant { text, .. } if text == "ok"))
    );
}

#[tokio::test]
async fn interrupt_stops_a_running_command() {
    let mut h = start(vec![mock::bash("c1", "sleep 30"), mock::reply("never")]);
    h.send("go");
    loop {
        if let Some(Event::ToolStarted { .. }) = h.handle.events.recv().await {
            break;
        }
    }
    h.handle.commands.send(Command::Interrupt).unwrap();
    let events = h.until_idle().await;
    assert!(matches!(
        events.last(),
        Some(Event::Idle { interrupted: true })
    ));
    let items = texts(&h.file_items());
    assert!(items.iter().any(|t| t.starts_with("tool:")));
    assert_eq!(items.last().unwrap(), "note:[one] interrupted by the user");
    assert_eq!(h.provider.remaining(), 1);
}

#[tokio::test]
async fn interrupt_during_stream_keeps_partial_text() {
    let mut p = MockProvider::new(vec![mock::reply("never")]);
    p.delay = Duration::from_secs(30);
    let mut h = start_with(p, |_| {});
    h.send("go");
    loop {
        if let Some(Event::TextDelta(_)) = h.handle.events.recv().await {
            break;
        }
    }
    h.handle.commands.send(Command::Interrupt).unwrap();
    h.until_idle().await;
    let items = texts(&h.file_items());
    assert_eq!(
        items,
        vec![
            "user:go",
            "assistant:thinking…",
            "note:[one] interrupted by the user"
        ]
    );
}

#[tokio::test]
async fn queued_message_is_delivered_at_next_call() {
    let mut h = start(vec![mock::bash("c1", "sleep 0.5"), mock::reply("done")]);
    h.send("first");
    loop {
        if let Some(Event::ToolStarted { .. }) = h.handle.events.recv().await {
            break;
        }
    }
    h.send("also this");
    h.until_idle().await;
    let seen = texts(&h.request(1));
    assert_eq!(seen.last().unwrap(), "user:also this");
}

#[tokio::test]
async fn undo_restores_previous_version() {
    let mut h = start(vec![mock::reply("a1"), mock::reply("a2")]);
    h.send("q1");
    h.until_idle().await;
    h.send("q2");
    h.until_idle().await;
    h.handle.commands.send(Command::Undo).unwrap();
    loop {
        if let Some(Event::Ready { items, .. }) = h.handle.events.recv().await {
            assert_eq!(texts(&items), vec!["user:q1", "assistant:a1", "meter"]);
            break;
        }
    }
}

#[tokio::test]
async fn resume_repairs_crashed_turn() {
    let h = start_with(MockProvider::new(vec![]), |s| {
        std::fs::write(
            s.transcript_path(),
            "{\"role\":\"user\",\"text\":\"q\"}\n{\"role\":\"assistant\",\"calls\":[{\"id\":\"c1\",\"command\":\"ls\"}]}\n",
        )
        .unwrap();
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let items = texts(&h.file_items());
    assert_eq!(items[2], "tool:[no result: removed from context]");
    assert!(items[3].contains("session resumed"));
}

#[tokio::test]
async fn max_turns_stops_the_loop() {
    let dir = tempfile::tempdir().unwrap();
    let session = Session::create(dir.path(), dir.path(), "mock", "mock-1").unwrap();
    let provider = Arc::new(MockProvider::new(vec![
        mock::bash("c1", "true"),
        mock::bash("c2", "true"),
    ]));
    let cfg = EngineConfig {
        cwd: dir.path().into(),
        max_turns: Some(1),
        ..Default::default()
    };
    let mut handle = Engine::spawn(cfg, provider.clone(), session).unwrap();
    handle.commands.send(Command::Send("go".into())).unwrap();
    loop {
        match handle.events.recv().await.unwrap() {
            Event::Note(n) if n.contains("max_turns") => break,
            Event::Idle { .. } => panic!("no max_turns note"),
            _ => {}
        }
    }
    assert_eq!(provider.remaining(), 1);
}

#[tokio::test]
async fn baseline_mode_ignores_edits() {
    let dir = tempfile::tempdir().unwrap();
    let session = Session::create(dir.path(), dir.path(), "mock", "mock-1").unwrap();
    let transcript = session.transcript_path();
    let provider = Arc::new(MockProvider::new(vec![
        mock::bash("c1", r#"sed -i '/hello/d' "$ONE_TRANSCRIPT""#),
        mock::reply("ok"),
    ]));
    let cfg = EngineConfig {
        cwd: dir.path().into(),
        context_edits: false,
        ..Default::default()
    };
    let mut handle = Engine::spawn(cfg, provider.clone(), session).unwrap();
    handle.commands.send(Command::Send("hello".into())).unwrap();
    while !matches!(handle.events.recv().await.unwrap(), Event::Idle { .. }) {}
    let seen = texts(&provider.requests.lock().unwrap()[1]);
    assert_eq!(seen[0], "user:hello");
    assert!(!seen.iter().any(|t| t.contains("edited")));
    let on_disk = std::fs::read_to_string(transcript).unwrap();
    assert!(on_disk.contains("hello"));
}
