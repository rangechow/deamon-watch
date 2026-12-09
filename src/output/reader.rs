//! Pipe readers and file tailers feeding a [`LogSource`].

use std::io::SeekFrom;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::decode::{DecodedLine, LineDecoder};
use super::{LogSource, StreamKind};

/// Outcome of a pipe reader.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PipeReadResult {
    /// Raw bytes read.
    pub bytes: u64,
    /// Records pushed (lines / chunks).
    pub lines: u64,
    /// Read error that ended the reader early (data read before it is kept).
    pub error: Option<String>,
}

fn push_lines(src: &LogSource, stream: StreamKind, generation: Option<&str>, lines: &mut Vec<DecodedLine>) -> u64 {
    let n = lines.len() as u64;
    for l in lines.drain(..) {
        src.push(stream, generation, &l.text, l.truncated);
    }
    n
}

/// Drain `reader` into `src` until EOF or error. Runs regardless of
/// subscribers; the final partial line is flushed at EOF.
pub fn spawn_pipe_reader<R: AsyncRead + Unpin + Send + 'static>(
    src: Arc<LogSource>,
    mut reader: R,
    stream: StreamKind,
    generation: Option<String>,
    max_line_bytes: usize,
) -> JoinHandle<PipeReadResult> {
    tokio::spawn(async move {
        let mut dec = LineDecoder::new(max_line_bytes);
        let mut res = PipeReadResult::default();
        let mut buf = vec![0u8; 16 * 1024];
        let mut lines = Vec::new();
        let gen_ref = generation.as_deref();
        loop {
            match reader.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => {
                    res.bytes += n as u64;
                    dec.feed(&buf[..n], &mut lines);
                    res.lines += push_lines(&src, stream, gen_ref, &mut lines);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    res.error = Some(e.to_string());
                    break;
                }
            }
        }
        dec.finish(&mut lines);
        res.lines += push_lines(&src, stream, gen_ref, &mut lines);
        res
    })
}

/// File identity (dev, inode); `None` on platforms without it.
type Ident = Option<(u64, u64)>;

fn ident(md: &std::fs::Metadata) -> Ident {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((md.dev(), md.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = md;
        None
    }
}

struct Open {
    file: tokio::fs::File,
    ident: Ident,
    offset: u64,
}

/// Follow `path` by identity, pushing lines as [`StreamKind::File`].
///
/// * Starts at the end of a file that exists at startup; a file that
///   appears later (or after rotation) is read from the beginning.
/// * Rename rotation: the old handle is drained to EOF, its partial line
///   flushed, then the new file is followed from offset 0 (an event record
///   `"[dw] file rotated"` is pushed).
/// * Truncation (size < offset): event record `"[dw] file truncated"`, then
///   reading restarts at 0.
/// * Missing file → status `waiting_for_file`; permission error →
///   `permission_denied`; other open errors → `read_failed`; while reading
///   → `open`. Retries at the `poll` rate.
///
/// On cancel, the partial line is flushed and the task ends; the source is
/// not closed (callers own the source lifecycle).
pub fn spawn_file_tailer(src: Arc<LogSource>, path: PathBuf, max_line_bytes: usize, poll: Duration, cancel: CancellationToken) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut dec = LineDecoder::new(max_line_bytes);
        let mut lines = Vec::new();
        let mut cur: Option<Open> = None;
        let mut first_attempt = true;
        let mut buf = vec![0u8; 64 * 1024];
        let mut generation: u64 = 0;
        loop {
            if cancel.is_cancelled() {
                break;
            }
            if cur.is_none() {
                match open_file(&path, first_attempt).await {
                    Ok(o) => {
                        generation += 1;
                        src.set_status("open");
                        cur = Some(o);
                    }
                    Err(e) => {
                        let st = match e.kind() {
                            std::io::ErrorKind::NotFound => "waiting_for_file",
                            std::io::ErrorKind::PermissionDenied => "permission_denied",
                            _ => "read_failed",
                        };
                        src.set_status(st);
                    }
                }
                first_attempt = false;
            }
            if let Some(o) = cur.as_mut() {
                let gen_s = generation.to_string();
                // Drain to EOF, but let reload stop a tailer even when a busy writer
                // continuously appends faster than this reader can reach the end.
                let mut read_err = false;
                loop {
                    if cancel.is_cancelled() {
                        break;
                    }
                    match o.file.read(&mut buf).await {
                        Ok(0) => break,
                        Ok(n) => {
                            o.offset += n as u64;
                            dec.feed(&buf[..n], &mut lines);
                            push_lines(&src, StreamKind::File, Some(&gen_s), &mut lines);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(_) => {
                            read_err = true;
                            break;
                        }
                    }
                }
                if read_err {
                    src.set_status("read_failed");
                    dec.finish(&mut lines);
                    push_lines(&src, StreamKind::File, Some(&gen_s), &mut lines);
                    cur = None;
                } else {
                    // Check path identity and truncation.
                    let path_md = tokio::fs::metadata(&path).await;
                    match path_md {
                        Ok(md) if ident(&md) != o.ident && o.ident.is_some() => {
                            // The writer may have appended its last bytes after our EOF read
                            // but before renaming the path. Drain again after observing the
                            // replacement so that these bytes precede the new generation.
                            loop {
                                match o.file.read(&mut buf).await {
                                    Ok(0) => break,
                                    Ok(n) => {
                                        o.offset += n as u64;
                                        dec.feed(&buf[..n], &mut lines);
                                        push_lines(&src, StreamKind::File, Some(&gen_s), &mut lines);
                                    }
                                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                                    Err(e) => {
                                        src.push(
                                            StreamKind::Event,
                                            Some(&gen_s),
                                            &format!("[dw] old rotated file could not be fully drained: {e}"),
                                            false,
                                        );
                                        break;
                                    }
                                }
                                if cancel.is_cancelled() {
                                    break;
                                }
                            }
                            dec.finish(&mut lines);
                            push_lines(&src, StreamKind::File, Some(&gen_s), &mut lines);
                            src.push(StreamKind::Event, Some(&gen_s), "[dw] file rotated", false);
                            cur = None;
                            continue; // open the new file immediately
                        }
                        _ => {
                            // Same file (or path temporarily missing): check
                            // the open handle's size for truncation.
                            if let Ok(md) = o.file.metadata().await
                                && md.len() < o.offset
                            {
                                dec.reset();
                                src.push(StreamKind::Event, Some(&gen_s), "[dw] file truncated", false);
                                if o.file.seek(SeekFrom::Start(0)).await.is_ok() {
                                    o.offset = 0;
                                    continue;
                                } else {
                                    cur = None;
                                }
                            }
                        }
                    }
                }
            }
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(poll) => {}
            }
        }
        dec.finish(&mut lines);
        let gen_s = generation.to_string();
        push_lines(&src, StreamKind::File, Some(&gen_s), &mut lines);
    })
}

async fn open_file(path: &PathBuf, at_end: bool) -> std::io::Result<Open> {
    let mut file = tokio::fs::File::open(path).await?;
    let md = file.metadata().await?;
    let offset = if at_end { file.seek(SeekFrom::End(0)).await? } else { 0 };
    Ok(Open {
        file,
        ident: ident(&md),
        offset,
    })
}
