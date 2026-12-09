//! Pipe readers feeding a [`LogSource`].

use std::sync::Arc;

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::task::JoinHandle;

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
