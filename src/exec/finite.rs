use super::gate::Release;
use super::spawn::{AttemptResult, Prepared, StdioMode, prepare};
use crate::config::CommandSpec;
use crate::platform;
use std::collections::BTreeMap;
use std::time::Duration;
use tokio::io::AsyncReadExt;

/// Result of a finite command.
#[derive(Debug, Clone)]
pub struct FiniteResult {
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub timed_out: bool,
    pub cancelled: bool,
    pub stdout: Vec<u8>,
    pub stdout_overflow: bool,
    pub spawn_error: Option<String>,
    /// executor (process group) confirmed gone
    pub cleaned: bool,
    pub began: AttemptResult,
}

impl FiniteResult {
    pub fn success(&self, codes: &[i32]) -> bool {
        !self.timed_out && !self.cancelled && self.spawn_error.is_none() && self.exit_code.map(|c| codes.contains(&c)).unwrap_or(false)
    }
    pub fn describe(&self) -> String {
        if let Some(e) = &self.spawn_error {
            return format!("spawn_error: {e}");
        }
        if let AttemptResult::ExecFailed(e) = &self.began {
            return format!("exec_failed: {e}");
        }
        if self.timed_out {
            return "timed_out".into();
        }
        if self.cancelled {
            return "cancelled".into();
        }
        match (self.exit_code, self.signal) {
            (Some(c), _) => format!("exit {c}"),
            (None, Some(s)) => format!("signal {s}"),
            _ => "unknown".into(),
        }
    }
}

/// Sink for stderr / non-protocol stdout lines.
pub type LineSink = Box<dyn Fn(&str, bool) + Send + Sync>;

/// Terminate a process group: TERM, wait `grace`, KILL; returns whether the group is gone.
pub async fn kill_group(pgid: i32, grace: Duration) -> bool {
    if pgid <= 1 {
        return false;
    }
    let _ = platform::signal_group(pgid, libc::SIGTERM);
    let deadline = tokio::time::Instant::now() + grace;
    while tokio::time::Instant::now() < deadline {
        if !platform::group_alive(pgid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let _ = platform::signal_group(pgid, libc::SIGKILL);
    for _ in 0..40 {
        if !platform::group_alive(pgid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    !platform::group_alive(pgid)
}

/// Wait for a released finite executor to finish (bounded), draining stdout/stderr.
/// `capture_stdout`: collect stdout (bounded) for protocol parsing; otherwise lines go to sink.
/// `keep_leftovers`: after a *normal* exit, leave remaining members of the executor's process
/// group alone (a daemon `start` script may legitimately hand over a business process that it
/// did not move to its own session). Leftovers are still killed after timeout/cancel.
pub async fn finish_finite(
    mut p: Prepared,
    timeout: Duration,
    capture_stdout: bool,
    sink: LineSink,
    cancel: tokio_util::sync::CancellationToken,
    keep_leftovers: bool,
) -> FiniteResult {
    let began = p.attempt_result().await;
    let pgid = p.pid;
    let stdout = p.child.stdout.take();
    let stderr = p.child.stderr.take();
    let sink = std::sync::Arc::new(sink);
    let drain_cancel = tokio_util::sync::CancellationToken::new();
    let out_cancel = drain_cancel.clone();
    let err_cancel = drain_cancel.clone();
    let s2 = sink.clone();
    let mut out_task = tokio::spawn(async move { drain_stream(stdout, capture_stdout, false, s2, out_cancel).await });
    let mut err_task = tokio::spawn(async move { drain_stream(stderr, false, true, sink, err_cancel).await });
    let mut timed_out = false;
    let mut cancelled = false;
    let status = tokio::select! {
        s = p.child.wait() => s.ok(),
        _ = tokio::time::sleep(timeout) => { timed_out = true; None }
        _ = cancel.cancelled() => { cancelled = true; None }
    };
    let status = match status {
        Some(s) => Some(s),
        None => {
            kill_group(pgid, Duration::from_secs(2)).await;
            tokio::time::timeout(Duration::from_secs(5), p.child.wait()).await.ok().and_then(|r| r.ok())
        }
    };
    // Drain final output, then stop readers explicitly if descendants retain the pipes.
    // Dropping a JoinHandle would detach it, retaining its buffers and descriptors forever.
    let (stdout, stdout_overflow) = match tokio::time::timeout(Duration::from_secs(2), &mut out_task).await {
        Ok(Ok(v)) => v,
        Ok(Err(_)) => (vec![], false),
        Err(_) => {
            drain_cancel.cancel();
            out_task.await.unwrap_or_default()
        }
    };
    if tokio::time::timeout(Duration::from_secs(2), &mut err_task).await.is_err() {
        drain_cancel.cancel();
        let _ = err_task.await;
    }
    // leftover members of the executor's own process group are temporary descendants
    let normal_exit = !timed_out && !cancelled && status.is_some();
    let mut cleaned = !platform::group_alive(pgid);
    if !cleaned && keep_leftovers && normal_exit {
        // handed-over processes are verified by the caller through Inspect
        cleaned = true;
    } else if !cleaned {
        cleaned = kill_group(pgid, Duration::from_millis(500)).await;
    }
    use std::os::unix::process::ExitStatusExt;
    FiniteResult {
        exit_code: status.and_then(|s| s.code()),
        signal: status.and_then(|s| s.signal()),
        timed_out,
        cancelled,
        stdout,
        stdout_overflow,
        spawn_error: None,
        cleaned: cleaned && status.is_some(),
        began,
    }
}

/// Run a read-only finite command directly (inspect/check): no gate needed, bounded.
pub async fn run_readonly(spec: &CommandSpec, extra_env: &BTreeMap<String, String>, timeout: Duration, sink: LineSink) -> FiniteResult {
    run_readonly_cancellable(spec, extra_env, timeout, sink, tokio_util::sync::CancellationToken::new()).await
}

/// Cancellation is handled by the executor; callers must await this future through cleanup.
pub async fn run_readonly_cancellable(
    spec: &CommandSpec,
    extra_env: &BTreeMap<String, String>,
    timeout: Duration,
    sink: LineSink,
    cancel: tokio_util::sync::CancellationToken,
) -> FiniteResult {
    match prepare(spec, extra_env, StdioMode::Piped) {
        Ok(mut p) => {
            match p.gate.try_release() {
                Release::Released => {}
                other => {
                    let _ = p.child.start_kill();
                    return FiniteResult {
                        exit_code: None,
                        signal: None,
                        timed_out: false,
                        cancelled: false,
                        stdout: vec![],
                        stdout_overflow: false,
                        spawn_error: Some(format!("gate: {other:?}")),
                        cleaned: true,
                        began: AttemptResult::NotExecuted,
                    };
                }
            }
            finish_finite(p, timeout, true, sink, cancel, false).await
        }
        Err(e) => FiniteResult {
            exit_code: None,
            signal: None,
            timed_out: false,
            cancelled: false,
            stdout: vec![],
            stdout_overflow: false,
            spawn_error: Some(e.to_string()),
            cleaned: true,
            began: AttemptResult::NotExecuted,
        },
    }
}

/// Incremental decoding bounds unterminated lines and preserves split UTF-8 on both pipes.
async fn drain_stream<R: tokio::io::AsyncRead + Unpin>(
    reader: Option<R>,
    capture: bool,
    is_err: bool,
    sink: std::sync::Arc<LineSink>,
    cancel: tokio_util::sync::CancellationToken,
) -> (Vec<u8>, bool) {
    let Some(mut reader) = reader else { return (vec![], false) };
    let mut bytes = Vec::new();
    let mut overflow = false;
    let mut decoder = crate::output::LineDecoder::new(64 * 1024);
    let mut lines = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let read = tokio::select! {
            _ = cancel.cancelled() => break,
            r = reader.read(&mut chunk) => r,
        };
        match read {
            Ok(0) | Err(_) => break,
            Ok(n) if capture => {
                let available = crate::protocol::script::MAX_RESPONSE_BYTES.saturating_sub(bytes.len());
                bytes.extend_from_slice(&chunk[..n.min(available)]);
                overflow |= n > available;
            }
            Ok(n) => {
                decoder.feed(&chunk[..n], &mut lines);
                for line in lines.drain(..) {
                    if line.truncated {
                        sink("[dw] long output line split into bounded chunks", is_err);
                    }
                    sink(&line.text, is_err);
                }
            }
        }
    }
    if !capture {
        decoder.finish(&mut lines);
        for line in lines {
            sink(&line.text, is_err);
        }
    }
    (bytes, overflow)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::AsyncWriteExt;

    #[tokio::test]
    async fn unterminated_stderr_is_streamed_in_bounded_chunks() {
        let (mut writer, reader) = tokio::io::duplex(8192);
        let measured = Arc::new(Mutex::new((0usize, 0usize)));
        let measured2 = measured.clone();
        let sink: Arc<LineSink> = Arc::new(Box::new(move |line, is_err| {
            assert!(is_err);
            if !line.starts_with("[dw]") {
                let mut m = measured2.lock().unwrap();
                m.0 += line.len();
                m.1 = m.1.max(line.len());
            }
        }));
        let task = tokio::spawn(drain_stream(Some(reader), false, true, sink, tokio_util::sync::CancellationToken::new()));
        for _ in 0..256 {
            writer.write_all(&[b'x'; 8192]).await.unwrap();
        }
        drop(writer);
        task.await.unwrap();
        assert_eq!(*measured.lock().unwrap(), (2 * 1024 * 1024, 64 * 1024));
    }

    #[tokio::test]
    async fn cancelling_a_retained_pipe_flushes_partial_utf8_and_ends_reader() {
        let (mut writer, reader) = tokio::io::duplex(32);
        let lines = Arc::new(Mutex::new(vec![]));
        let lines2 = lines.clone();
        let sink: Arc<LineSink> = Arc::new(Box::new(move |line, _| lines2.lock().unwrap().push(line.to_string())));
        let cancel = tokio_util::sync::CancellationToken::new();
        let task = tokio::spawn(drain_stream(Some(reader), false, false, sink, cancel.clone()));
        writer.write_all("你好".as_bytes()).await.unwrap();
        tokio::task::yield_now().await;
        cancel.cancel();
        tokio::time::timeout(Duration::from_secs(1), task).await.unwrap().unwrap();
        assert_eq!(*lines.lock().unwrap(), vec!["你好"]);
        // writer is deliberately still alive: EOF was not needed to stop the reader.
        drop(writer);
    }
}
