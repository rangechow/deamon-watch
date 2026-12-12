//! Keep a bounded set of append handles shared across sources in a disk sink.

use crate::output::fd_budget;
use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::path::Path;
use std::time::Instant;

pub(super) struct Writer {
    pub file: File,
    pub len: u64,
    pub used: Instant,
    _permit: fd_budget::Permit,
}

fn evict(files: &mut HashMap<String, Writer>) -> Option<fd_budget::Permit> {
    let oldest = files.iter().min_by_key(|(_, w)| w.used)?.0.clone();
    files.remove(&oldest).map(|w| w._permit)
}

pub(super) fn open(path: &Path, files: &mut HashMap<String, Writer>) -> io::Result<Writer> {
    let permit = fd_budget::try_writer()
        .or_else(|| evict(files))
        .ok_or_else(|| io::Error::new(io::ErrorKind::WouldBlock, "no log writer descriptors available"))?;
    // If other manager work filled the table, release cached handles and retry
    // the open once. No bytes have been written, so this cannot duplicate records.
    let open_file = || {
        let file = File::options().create(true).append(true).open(path)?;
        fd_budget::check_headroom(&file)?;
        Ok(file)
    };
    let file = match open_file() {
        Err(e) if fd_budget::exhausted(&e) && !files.is_empty() => {
            files.clear();
            open_file()?
        }
        result => result?,
    };
    Ok(Writer {
        len: file.metadata()?.len(),
        file,
        used: Instant::now(),
        _permit: permit,
    })
}
