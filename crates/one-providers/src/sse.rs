//! A small Server-Sent Events parser (https://html.spec.whatwg.org/multipage/server-sent-events.html).

use futures::{Stream, StreamExt};

#[derive(Debug, Clone, PartialEq, Default)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
}

/// Incremental parser: feed bytes, get complete events.
#[derive(Default)]
pub struct SseParser {
    buf: Vec<u8>,
    event: Option<String>,
    data: Vec<String>,
}

impl SseParser {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<SseEvent> {
        self.buf.extend_from_slice(bytes);
        let mut out = Vec::new();
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
            let mut line: Vec<u8> = self.buf.drain(..=pos).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            let line = String::from_utf8_lossy(&line).into_owned();
            if let Some(ev) = self.line(&line) {
                out.push(ev);
            }
        }
        out
    }

    /// Flush a final event not followed by a blank line.
    pub fn finish(&mut self) -> Option<SseEvent> {
        if !self.buf.is_empty() {
            let line = String::from_utf8_lossy(&std::mem::take(&mut self.buf)).into_owned();
            if let Some(ev) = self.line(line.trim_end_matches('\r')) {
                return Some(ev);
            }
        }
        self.dispatch()
    }

    fn line(&mut self, line: &str) -> Option<SseEvent> {
        if line.is_empty() {
            return self.dispatch();
        }
        if line.starts_with(':') {
            return None;
        }
        let (field, value) = match line.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (line, ""),
        };
        match field {
            "event" => self.event = Some(value.to_string()),
            "data" => self.data.push(value.to_string()),
            _ => {}
        }
        None
    }

    fn dispatch(&mut self) -> Option<SseEvent> {
        if self.data.is_empty() {
            self.event = None;
            return None;
        }
        let ev = SseEvent {
            event: self.event.take(),
            data: self.data.join("\n"),
        };
        self.data.clear();
        Some(ev)
    }
}

/// Debugging aid: with `ONE_SSE_DUMP=<dir>` set, every raw stream body is also written to a file there.
/// Bodies hold model output only (no auth headers).
fn dump_file() -> Option<std::fs::File> {
    let dir = std::env::var_os("ONE_SSE_DUMP")?;
    std::fs::create_dir_all(&dir).ok()?;
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let name = format!(
        "{}-{}-{n}.sse",
        chrono::Local::now().format("%Y%m%d-%H%M%S"),
        std::process::id()
    );
    std::fs::File::create(std::path::Path::new(&dir).join(name)).ok()
}

/// Turn a byte stream into a stream of SSE events.
pub fn events<S, B, E>(bytes: S) -> impl Stream<Item = Result<SseEvent, E>>
where
    S: Stream<Item = Result<B, E>> + Unpin,
    B: AsRef<[u8]>,
{
    let dump = dump_file();
    futures::stream::unfold(
        (
            bytes,
            SseParser::default(),
            std::collections::VecDeque::new(),
            false,
            dump,
        ),
        |(mut bytes, mut parser, mut pending, mut done, mut dump)| async move {
            loop {
                if let Some(ev) = pending.pop_front() {
                    return Some((Ok(ev), (bytes, parser, pending, done, dump)));
                }
                if done {
                    return None;
                }
                match bytes.next().await {
                    Some(Ok(chunk)) => {
                        if let Some(f) = dump.as_mut() {
                            use std::io::Write;
                            let _ = f.write_all(chunk.as_ref());
                        }
                        pending.extend(parser.push(chunk.as_ref()))
                    }
                    Some(Err(e)) => return Some((Err(e), (bytes, parser, pending, true, dump))),
                    None => {
                        done = true;
                        pending.extend(parser.finish());
                    }
                }
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_split_chunks_and_multiline_data() {
        let mut p = SseParser::default();
        let mut evs = p.push(b"event: a\ndata: {\"x\"");
        assert!(evs.is_empty());
        evs.extend(p.push(b":1}\n\n: comment\ndata: one\r\ndata: two\r\n\r\n"));
        assert_eq!(
            evs[0],
            SseEvent {
                event: Some("a".into()),
                data: "{\"x\":1}".into()
            }
        );
        assert_eq!(
            evs[1],
            SseEvent {
                event: None,
                data: "one\ntwo".into()
            }
        );
    }

    #[test]
    fn finish_flushes_unterminated_event() {
        let mut p = SseParser::default();
        assert!(p.push(b"data: [DONE]").is_empty());
        assert_eq!(p.finish().unwrap().data, "[DONE]");
    }

    #[tokio::test]
    async fn stream_adapter() {
        let chunks: Vec<Result<&[u8], ()>> = vec![Ok(b"data: 1\n\nda"), Ok(b"ta: 2\n\n")];
        let evs: Vec<_> = events(futures::stream::iter(chunks)).collect().await;
        assert_eq!(evs.len(), 2);
    }
}
