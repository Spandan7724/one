//! The one tool: run `bash -lc <command>` in its own process group.
//!
//! stdout and stderr share one pipe, so output keeps its real interleaving. Output is streamed to a
//! file (and to the caller) as it arrives; the result for the model is truncated in the middle.

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

/// Hard upper bound on a command's timeout.
pub const MAX_TIMEOUT_S: u64 = 86_400;

#[derive(Debug, Clone)]
pub struct BashRequest {
    pub command: String,
    pub timeout: Duration,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
    /// Where the full output is written.
    pub output_path: PathBuf,
    /// Character budget for the model-facing result.
    pub output_limit: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Exited(i32),
    Signaled(i32),
    TimedOut,
    Interrupted,
    SpawnFailed(String),
}

#[derive(Debug, Clone)]
pub struct BashResult {
    pub outcome: Outcome,
    pub duration: Duration,
    pub total_bytes: usize,
    /// Text handed to the model: (possibly truncated) output + footer.
    pub text: String,
    pub truncated: bool,
}

/// Run a command. `on_output` receives output chunks as they arrive (lossy UTF-8).
pub async fn run(
    req: &BashRequest,
    cancel: &CancellationToken,
    mut on_output: impl FnMut(&str),
) -> BashResult {
    let start = Instant::now();
    let fail = |msg: String, start: Instant| BashResult {
        text: format!("[failed to start bash: {msg}]"),
        outcome: Outcome::SpawnFailed(msg),
        duration: start.elapsed(),
        total_bytes: 0,
        truncated: false,
    };

    let (reader, writer) = match std::io::pipe() {
        Ok(p) => p,
        Err(e) => return fail(e.to_string(), start),
    };
    let writer2 = match writer.try_clone() {
        Ok(w) => w,
        Err(e) => return fail(e.to_string(), start),
    };

    let mut cmd = std::process::Command::new("bash");
    cmd.arg("-lc")
        .arg(&req.command)
        .current_dir(&req.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::from(writer))
        .stderr(Stdio::from(writer2))
        .process_group(0);
    for (k, v) in &req.env {
        cmd.env(k, v);
    }
    let mut tcmd = tokio::process::Command::from(cmd);
    let spawned = tcmd.spawn();
    // `tcmd` holds our copies of the pipe's write end; drop them so EOF arrives once the
    // child (and anything it left holding the pipe) closes it.
    drop(tcmd);
    let mut child = match spawned {
        Ok(c) => c,
        Err(e) => return fail(e.to_string(), start),
    };
    let pgid = child.id().map(|p| p as i32);

    let mut pipe = match tokio::net::unix::pipe::Receiver::from_owned_fd(reader.into()) {
        Ok(p) => p,
        Err(e) => {
            kill_group(pgid);
            return fail(e.to_string(), start);
        }
    };

    if let Some(dir) = req.output_path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut file = tokio::fs::File::create(&req.output_path).await.ok();
    let mut capture = Capture::new(req.output_limit);
    let mut buf = vec![0u8; 16 * 1024];
    let mut decoder = Utf8Chunker::default();

    let deadline = tokio::time::sleep(req.timeout);
    tokio::pin!(deadline);

    let mut exit_status = None;
    let mut eof = false;
    let outcome = loop {
        if eof && let Some(status) = exit_status {
            break status_outcome(status);
        }
        tokio::select! {
            n = pipe.read(&mut buf), if !eof => {
                match n {
                    Ok(0) | Err(_) => eof = true,
                    Ok(n) => {
                        let chunk = &buf[..n];
                        if let Some(f) = file.as_mut() { let _ = f.write_all(chunk).await; }
                        capture.push(chunk);
                        let s = decoder.push(chunk);
                        if !s.is_empty() { on_output(&s); }
                    }
                }
            }
            status = child.wait(), if exit_status.is_none() => {
                match status {
                    Ok(s) => exit_status = Some(s),
                    Err(_) => break Outcome::Exited(-1),
                }
                if !eof {
                    // The command exited but something (a background job) may still hold the
                    // pipe open. Drain briefly, then stop waiting for it.
                    drain_briefly(&mut pipe, &mut buf, &mut file, &mut capture, &mut decoder, &mut on_output).await;
                    eof = true;
                }
            }
            _ = &mut deadline => {
                kill_group(pgid);
                let _ = child.wait().await;
                break Outcome::TimedOut;
            }
            _ = cancel.cancelled() => {
                kill_group(pgid);
                let _ = child.wait().await;
                break Outcome::Interrupted;
            }
        }
    };
    let tail = decoder.finish();
    if !tail.is_empty() {
        on_output(&tail);
    }
    if let Some(f) = file.as_mut() {
        let _ = f.flush().await;
    }

    let duration = start.elapsed();
    let (body, truncated) = capture.render(&req.output_path);
    let footer = match &outcome {
        Outcome::Exited(code) => format!("[exit {code}, {}]", fmt_secs(duration)),
        Outcome::Signaled(sig) => format!("[killed by signal {sig}, {}]", fmt_secs(duration)),
        Outcome::TimedOut => format!("[killed after {}s timeout]", req.timeout.as_secs()),
        Outcome::Interrupted => format!("[interrupted by user after {}]", fmt_secs(duration)),
        Outcome::SpawnFailed(m) => format!("[failed to start: {m}]"),
    };
    let mut text = body;
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&footer);
    BashResult {
        outcome,
        duration,
        total_bytes: capture.total,
        text,
        truncated,
    }
}

async fn drain_briefly(
    pipe: &mut tokio::net::unix::pipe::Receiver,
    buf: &mut [u8],
    file: &mut Option<tokio::fs::File>,
    capture: &mut Capture,
    decoder: &mut Utf8Chunker,
    on_output: &mut impl FnMut(&str),
) {
    let until = tokio::time::Instant::now() + Duration::from_millis(250);
    while let Ok(Ok(n)) = tokio::time::timeout_at(until, pipe.read(buf)).await {
        if n == 0 {
            break;
        }
        let chunk = &buf[..n];
        if let Some(f) = file.as_mut() {
            let _ = f.write_all(chunk).await;
        }
        capture.push(chunk);
        let s = decoder.push(chunk);
        if !s.is_empty() {
            on_output(&s);
        }
    }
}

fn status_outcome(status: std::process::ExitStatus) -> Outcome {
    use std::os::unix::process::ExitStatusExt;
    match (status.code(), status.signal()) {
        (Some(c), _) => Outcome::Exited(c),
        (None, Some(s)) => Outcome::Signaled(s),
        _ => Outcome::Exited(-1),
    }
}

fn kill_group(pgid: Option<i32>) {
    if let Some(pgid) = pgid {
        // SAFETY: killpg only sends a signal; the group id came from our own child.
        unsafe {
            libc::killpg(pgid, libc::SIGKILL);
        }
    }
}

pub fn fmt_secs(d: Duration) -> String {
    let s = d.as_secs_f64();
    if s < 60.0 {
        format!("{s:.1}s")
    } else {
        format!("{}m{:02}s", (s / 60.0) as u64, (s as u64) % 60)
    }
}

/// Keeps the head and tail of the output within a character budget.
struct Capture {
    limit: usize,
    head: Vec<u8>,
    tail: std::collections::VecDeque<u8>,
    total: usize,
}

impl Capture {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            head: Vec::new(),
            tail: Default::default(),
            total: 0,
        }
    }

    fn push(&mut self, mut chunk: &[u8]) {
        self.total += chunk.len();
        let half = self.limit / 2;
        if self.head.len() < half {
            let take = (half - self.head.len()).min(chunk.len());
            self.head.extend_from_slice(&chunk[..take]);
            chunk = &chunk[take..];
        }
        let tail_cap = self.limit - half;
        self.tail.extend(chunk);
        while self.tail.len() > tail_cap {
            self.tail.pop_front();
        }
    }

    fn render(&self, full_path: &Path) -> (String, bool) {
        let tail: Vec<u8> = self.tail.iter().copied().collect();
        let kept = self.head.len() + tail.len();
        if kept >= self.total {
            let mut all = self.head.clone();
            all.extend_from_slice(&tail);
            return (String::from_utf8_lossy(&all).into_owned(), false);
        }
        let omitted = self.total - kept;
        let head = String::from_utf8_lossy(trim_utf8_end(&self.head));
        let tail = String::from_utf8_lossy(trim_utf8_start(&tail));
        (
            format!(
                "{head}\n… [{omitted} bytes omitted; full output ({} bytes) in {}] …\n{tail}",
                self.total,
                full_path.display()
            ),
            true,
        )
    }
}

/// Drop a partial UTF-8 sequence at the end.
fn trim_utf8_end(b: &[u8]) -> &[u8] {
    match std::str::from_utf8(b) {
        Ok(_) => b,
        Err(e) if e.error_len().is_none() => &b[..e.valid_up_to()],
        Err(_) => b,
    }
}

/// Drop continuation bytes at the start.
fn trim_utf8_start(b: &[u8]) -> &[u8] {
    let skip = b
        .iter()
        .take(3)
        .take_while(|&&c| (c & 0xC0) == 0x80)
        .count();
    &b[skip..]
}

/// Splits a byte stream into valid UTF-8 strings, carrying partial sequences across chunks.
#[derive(Default)]
struct Utf8Chunker {
    pending: Vec<u8>,
}

impl Utf8Chunker {
    fn push(&mut self, chunk: &[u8]) -> String {
        self.pending.extend_from_slice(chunk);
        let valid = match std::str::from_utf8(&self.pending) {
            Ok(_) => self.pending.len(),
            Err(e) if e.error_len().is_none() => e.valid_up_to(),
            Err(_) => self.pending.len(),
        };
        let out: Vec<u8> = self.pending.drain(..valid).collect();
        String::from_utf8_lossy(&out).into_owned()
    }

    fn finish(&mut self) -> String {
        let out = String::from_utf8_lossy(&self.pending).into_owned();
        self.pending.clear();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(dir: &Path, command: &str, timeout_s: u64, limit: usize) -> BashRequest {
        BashRequest {
            command: command.into(),
            timeout: Duration::from_secs(timeout_s),
            cwd: dir.to_path_buf(),
            env: vec![("ONE_TEST".into(), "yes".into())],
            output_path: dir.join("outputs/1.txt"),
            output_limit: limit,
        }
    }

    #[tokio::test]
    async fn runs_and_combines_streams() {
        let dir = tempfile::tempdir().unwrap();
        let mut seen = String::new();
        let r = run(
            &req(
                dir.path(),
                "echo out; echo err >&2; echo $ONE_TEST; exit 3",
                10,
                1000,
            ),
            &CancellationToken::new(),
            |s| seen.push_str(s),
        )
        .await;
        assert_eq!(r.outcome, Outcome::Exited(3));
        assert!(r.text.starts_with("out\nerr\nyes\n[exit 3, "), "{}", r.text);
        assert_eq!(seen, "out\nerr\nyes\n");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("outputs/1.txt")).unwrap(),
            seen
        );
    }

    #[tokio::test]
    async fn truncates_in_the_middle() {
        let dir = tempfile::tempdir().unwrap();
        let r = run(
            &req(dir.path(), "seq 1 10000", 10, 100),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
        assert!(r.truncated);
        assert!(r.text.starts_with("1\n2\n3\n"));
        assert!(r.text.contains("bytes omitted"));
        assert!(r.text.contains("9999\n10000\n[exit 0"));
    }

    #[tokio::test]
    async fn timeout_kills_the_whole_group() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("survived");
        let cmd = format!("(sleep 2; touch {}) & sleep 30", marker.display());
        let r = run(
            &req(dir.path(), &cmd, 1, 1000),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
        assert_eq!(r.outcome, Outcome::TimedOut);
        assert!(r.text.ends_with("[killed after 1s timeout]"));
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert!(
            !marker.exists(),
            "child of the command outlived the timeout"
        );
    }

    #[tokio::test]
    async fn interrupt_kills() {
        let dir = tempfile::tempdir().unwrap();
        let cancel = CancellationToken::new();
        let c2 = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            c2.cancel();
        });
        let r = run(&req(dir.path(), "sleep 30", 60, 1000), &cancel, |_| {}).await;
        assert_eq!(r.outcome, Outcome::Interrupted);
        assert!(r.duration < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn detached_background_job_does_not_block() {
        let dir = tempfile::tempdir().unwrap();
        let start = Instant::now();
        let r = run(
            &req(dir.path(), "sleep 5 & echo started", 30, 1000),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
        assert_eq!(r.outcome, Outcome::Exited(0));
        assert!(start.elapsed() < Duration::from_secs(3));
        assert!(r.text.starts_with("started"));
    }

    #[test]
    fn utf8_chunker_carries_partial_chars() {
        let mut c = Utf8Chunker::default();
        let bytes = "é".as_bytes();
        assert_eq!(c.push(&bytes[..1]), "");
        assert_eq!(c.push(&bytes[1..]), "é");
    }
}
