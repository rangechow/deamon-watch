use std::io::{self, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::output::{DecodedLine, LineDecoder, LogSource, StreamKind, fd_budget};

const READS_PER_TURN: usize = 16;
const PREFIX_BYTES: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Identity {
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
    #[cfg(not(unix))]
    path: PathBuf,
}

impl Identity {
    pub(super) fn of(path: &Path, md: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let _ = path;
            Self {
                device: md.dev(),
                inode: md.ino(),
            }
        }
        #[cfg(not(unix))]
        {
            let _ = md;
            Self { path: path.to_path_buf() }
        }
    }
}

pub(super) struct Candidate {
    pub(super) identity: Identity,
    pub(super) path: PathBuf,
    pub(super) metadata: std::fs::Metadata,
}

/// Metadata is enough to remember where an untouched historical file ended.
/// No decoder, pathname, prefix read, or open handle is needed for these files.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Cursor {
    offset: u64,
    created: Option<SystemTime>,
    modified: Option<SystemTime>,
}

impl Cursor {
    pub(super) fn at_end(candidate: &Candidate) -> Self {
        Self {
            offset: candidate.metadata.len(),
            created: candidate.metadata.created().ok(),
            modified: candidate.metadata.modified().ok(),
        }
    }
}

/// Historical entries have no allocation. Only a formerly active reader needs
/// a generation and the fingerprint that lets it detect rewrites on reopen.
pub(super) struct Checkpoint {
    pub(super) cursor: Cursor,
    resume: Option<Box<Resume>>,
}

struct Resume {
    generation: u64,
    prefix: Vec<u8>,
}

impl Checkpoint {
    pub(super) fn initial(cursor: Cursor) -> Self {
        Self { cursor, resume: None }
    }
}

struct OpenFile {
    // Drop the file before returning its permit, including on abort.
    file: tokio::fs::File,
    _permit: fd_budget::Permit,
}

pub(super) struct Reader {
    pub(super) identity: Identity,
    pub(super) path: PathBuf,
    file: Option<OpenFile>,
    pub(super) matched: bool,
    pub(super) last_activity: Instant,
    pub(super) missing_since: Option<Instant>,
    cursor: Cursor,
    pub(super) generation: u64,
    pub(super) pending: bool,
    pub(super) eof: bool,
    decoder: LineDecoder,
    prefix: Vec<u8>,
}

impl Reader {
    pub(super) fn new(candidate: Candidate, start: Option<Checkpoint>, next_generation: &mut u64, max_line_bytes: usize) -> Self {
        let Checkpoint { cursor, resume } = start.unwrap_or_else(|| {
            Checkpoint::initial(Cursor {
                offset: 0,
                ..Cursor::at_end(&candidate)
            })
        });
        let (generation, prefix) = match resume {
            Some(saved) => (saved.generation, saved.prefix),
            None => {
                *next_generation += 1;
                (*next_generation, Vec::new())
            }
        };
        Self {
            identity: candidate.identity,
            path: candidate.path,
            file: None,
            matched: true,
            last_activity: Instant::now(),
            missing_since: None,
            cursor,
            generation,
            pending: true,
            eof: false,
            decoder: LineDecoder::new(max_line_bytes),
            prefix,
        }
    }

    pub(super) fn suspend(&mut self) -> Option<Checkpoint> {
        if self.is_open() || !self.eof || self.pending || !self.decoder.is_empty() {
            return None;
        }
        Some(Checkpoint {
            cursor: self.cursor,
            resume: Some(Box::new(Resume {
                generation: self.generation,
                prefix: std::mem::take(&mut self.prefix),
            })),
        })
    }

    pub(super) fn observe(&mut self, candidate: Candidate) {
        // Keep a still-valid pathname when several globs or hardlinks name the
        // same inode. None of those aliases starts a second reader.
        if Cursor::at_end(&candidate) != self.cursor {
            self.pending = true;
        }
        self.path = candidate.path;
        self.matched = true;
        self.missing_since = None;
    }

    pub(super) fn is_open(&self) -> bool {
        self.file.is_some()
    }

    pub(super) fn close(&mut self) {
        self.file = None;
        // A reader may yield before reaching EOF when another file needs a turn.
        self.pending = !self.eof;
    }

    pub(super) async fn open(&mut self, src: &LogSource, next_generation: &mut u64, permit: fd_budget::Permit) -> io::Result<bool> {
        let mut options = tokio::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        options.custom_flags(libc::O_NONBLOCK);
        let mut file = options.open(&self.path).await?;
        fd_budget::check_headroom(&file)?;
        let md = file.metadata().await?;
        if !md.is_file() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
        }
        if Identity::of(&self.path, &md) != self.identity {
            return Ok(false); // raced a rename; the next scan discovers its identity
        }
        let mut prefix = vec![0; PREFIX_BYTES];
        let mut n = 0;
        while n < prefix.len() {
            match file.read(&mut prefix[n..]).await? {
                0 => break,
                got => n += got,
            }
        }
        prefix.truncate(n);
        let reused =
            (self.cursor.created.is_some() && md.created().ok() != self.cursor.created) || (!self.prefix.is_empty() && !prefix.starts_with(&self.prefix));
        if reused || md.len() < self.cursor.offset {
            self.decoder.reset();
            self.cursor.offset = 0;
            *next_generation += 1;
            self.generation = *next_generation;
            src.push(StreamKind::Event, Some(&self.generation.to_string()), "[dw] file truncated", false);
        }
        self.prefix = prefix;
        self.cursor.created = md.created().ok();
        self.cursor.modified = md.modified().ok();
        file.seek(SeekFrom::Start(self.cursor.offset)).await?;
        self.file = Some(OpenFile { file, _permit: permit });
        self.pending = false;
        self.eof = false;
        self.last_activity = Instant::now();
        Ok(true)
    }

    /// Each file gets a bounded read quantum, so one busy writer cannot keep
    /// discovery, other files, cancellation or config reload from progressing.
    pub(super) async fn read(&mut self, src: &LogSource, buf: &mut [u8], cancel: &CancellationToken) -> io::Result<()> {
        let Some(OpenFile { file, .. }) = self.file.as_mut() else { return Ok(()) };
        let md = file.metadata().await?;
        self.cursor.modified = md.modified().ok();
        if md.len() < self.cursor.offset {
            self.decoder.reset();
            self.prefix.clear();
            self.cursor.offset = 0;
            file.seek(SeekFrom::Start(0)).await?;
            src.push(StreamKind::Event, Some(&self.generation.to_string()), "[dw] file truncated", false);
        }
        let mut lines = Vec::new();
        self.eof = false;
        for _ in 0..READS_PER_TURN {
            if cancel.is_cancelled() {
                break;
            }
            match file.read(buf).await {
                Ok(0) => {
                    self.eof = true;
                    break;
                }
                Ok(n) => {
                    // Extend a short fingerprint as an initially empty file grows.
                    if self.cursor.offset == self.prefix.len() as u64 && self.prefix.len() < PREFIX_BYTES {
                        let take = n.min(PREFIX_BYTES - self.prefix.len());
                        self.prefix.extend_from_slice(&buf[..take]);
                    }
                    self.cursor.offset += n as u64;
                    self.last_activity = Instant::now();
                    self.decoder.feed(&buf[..n], &mut lines);
                    push(src, self.generation, &mut lines);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        self.pending = false;
        Ok(())
    }

    pub(super) fn idle(&self, grace: Duration) -> bool {
        let since = self.missing_since.map_or(self.last_activity, |missing| missing.max(self.last_activity));
        self.eof && since.elapsed() >= grace
    }

    pub(super) fn finish(&mut self, src: &LogSource) {
        let mut lines = Vec::new();
        self.decoder.finish(&mut lines);
        push(src, self.generation, &mut lines);
    }
}

fn push(src: &LogSource, generation: u64, lines: &mut Vec<DecodedLine>) {
    let generation = generation.to_string();
    for line in lines.drain(..) {
        src.push(StreamKind::File, Some(&generation), &line.text, line.truncated);
    }
}
