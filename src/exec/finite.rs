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
    let s2 = sink.clone();
    let out_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        let mut overflow = false;
        if let Some(mut so) = stdout {
            let mut chunk = [0u8; 8192];
            loop {
                match so.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if capture_stdout {
                            if buf.len() + n > crate::protocol::script::MAX_RESPONSE_BYTES {
                                overflow = true;
                            } else {
                                buf.extend_from_slice(&chunk[..n]);
                            }
                        } else {
                            for l in String::from_utf8_lossy(&chunk[..n]).lines() {
                                s2(l, false);
                            }
                        }
                    }
                }
            }
        }
        (buf, overflow)
    });
    let err_task = tokio::spawn(async move {
        if let Some(se) = stderr {
            let mut r = tokio::io::BufReader::new(se);
            let mut line = Vec::new();
            loop {
                line.clear();
                match tokio::io::AsyncBufReadExt::read_until(&mut r, b'\n', &mut line).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let s = String::from_utf8_lossy(&line);
                        sink(s.trim_end_matches(['\n', '\r']), true);
                    }
                }
            }
        }
    });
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
    // bounded drain of pipes (descendants may hold them open)
    let (stdout, stdout_overflow) = match tokio::time::timeout(Duration::from_secs(2), out_task).await {
        Ok(Ok(v)) => v,
        _ => (Vec::new(), false),
    };
    let _ = tokio::time::timeout(Duration::from_secs(2), err_task).await;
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
            finish_finite(p, timeout, true, sink, tokio_util::sync::CancellationToken::new(), false).await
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
