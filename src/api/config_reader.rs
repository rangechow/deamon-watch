//! Bounded, on-demand browsing of a declared service configuration source.

use rustix::fs::{AtFlags, CWD, Dir, FileType, Mode, OFlags, openat, statat};
use serde_json::{Value, json};
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};

const MAX_ENTRIES: usize = 1024;
const MAX_BYTES: usize = 256 * 1024;
const MAX_DEPTH: usize = 128;

pub(super) fn read(root: &Path, relative: &str) -> Result<Value, String> {
    read_source(root, relative).map_err(|error| format!("cannot read config: {error}"))
}

fn read_source(root: &Path, relative: &str) -> io::Result<Value> {
    if !root.is_absolute() {
        return Err(io::Error::other("expected an absolute config source"));
    }
    let mut parts = relative.split('/').peekable();
    if !relative.is_empty() && (parts.clone().count() > MAX_DEPTH || parts.clone().any(|s| matches!(s, "" | "." | "..") || s.contains('\0'))) {
        return Err(io::Error::other("invalid relative config path or too many levels"));
    }

    // Strip trailing slashes and "/." so O_NOFOLLOW also protects a directory root.
    // Only the configured path can have a trusted prefix (e.g. /var on macOS).
    let root: PathBuf = root.components().collect();
    let mut file = open_entry(CWD, &root, !relative.is_empty())?;
    if !relative.is_empty() {
        // Pin each directory before opening its child. Never re-resolve a client
        // component by name from the root, even when enumerating a directory.
        while let Some(name) = parts.next() {
            file = open_entry(&file, Path::new(name), parts.peek().is_some())?;
        }
    }
    let metadata = file.metadata()?;
    if metadata.is_dir() {
        list(&file)
    } else if metadata.is_file() {
        preview(file)
    } else {
        Err(io::Error::other("expected a regular file or directory"))
    }
}

fn open_entry(parent: impl AsFd, path: &Path, directory: bool) -> io::Result<File> {
    let mut flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY;
    if directory {
        flags |= OFlags::DIRECTORY;
    } else {
        // Avoid opening devices and FIFOs. Recheck the actual descriptor above
        // since the entry may be replaced between statat and openat.
        let kind = FileType::from_raw_mode(statat(&parent, path, AtFlags::SYMLINK_NOFOLLOW)?.st_mode);
        if !matches!(kind, FileType::RegularFile | FileType::Directory) {
            return Err(io::Error::other("symlinks and special files are not supported"));
        }
    }
    Ok(openat(parent, path, flags, Mode::empty())?.into())
}

fn list(dir: &File) -> io::Result<Value> {
    let mut entries = Vec::new();
    let mut scanned = 0;
    let mut truncated = false;
    for entry in Dir::read_from(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        if scanned == MAX_ENTRIES {
            truncated = true;
            break;
        }
        scanned += 1;
        let Ok(name) = name.to_str() else { continue };
        let kind = match entry.file_type() {
            FileType::Unknown => match statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(stat) => FileType::from_raw_mode(stat.st_mode),
                Err(rustix::io::Errno::NOENT) => continue,
                Err(error) => return Err(error.into()),
            },
            kind => kind,
        };
        if matches!(kind, FileType::Directory | FileType::RegularFile) {
            entries.push((kind == FileType::Directory, name.to_owned()));
        }
    }
    entries.sort_unstable_by(|(da, a), (db, b)| db.cmp(da).then_with(|| a.cmp(b)));
    let entries: Vec<_> = entries
        .into_iter()
        .map(|(directory, name)| json!({"name":name, "directory":directory}))
        .collect();
    Ok(json!({"kind":"directory", "entries":entries, "truncated":truncated}))
}

fn preview(file: File) -> io::Result<Value> {
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    let truncated = bytes.len() > MAX_BYTES;
    bytes.truncate(MAX_BYTES);
    let binary = || io::Error::other("binary or non-UTF-8 config file");
    if bytes.contains(&0) {
        return Err(binary());
    }
    let text = match std::str::from_utf8(&bytes) {
        Ok(text) => text,
        // The size cap can split a valid UTF-8 character.
        Err(e) if truncated && e.error_len().is_none() => std::str::from_utf8(&bytes[..e.valid_up_to()]).unwrap(),
        Err(_) => return Err(binary()),
    };
    Ok(json!({"kind":"file", "text":text, "truncated":truncated}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn directory_and_single_file_are_read_on_demand() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join("子目录")).unwrap();
        fs::write(root.join("z.ini"), "").unwrap();
        fs::write(root.join(".env"), "PROD=1").unwrap();
        let path = "子目录/应用 & database.ini";
        fs::write(root.join(path), "端口 = 8080\n").unwrap();
        assert_eq!(
            read(root, "").unwrap(),
            json!({"kind":"directory", "truncated":false, "entries":[
                {"name":"子目录", "directory":true},
                {"name":".env", "directory":false},
                {"name":"z.ini", "directory":false}
            ]})
        );
        assert_eq!(read(root, path).unwrap(), json!({"kind":"file", "text":"端口 = 8080\n", "truncated":false}));
        assert_eq!(read(root, "z.ini").unwrap()["text"], "");
        fs::write(root.join(path), "updated").unwrap();
        assert_eq!(read(&root.join(path), "").unwrap()["text"], "updated");
        assert!(read(&root.join(path), "child").is_err());
        fs::remove_file(root.join(path)).unwrap();
        assert!(read(root, path).is_err());
        assert_eq!(read(root, "子目录").unwrap()["entries"], json!([]));
    }

    #[test]
    fn traversal_symlinks_and_special_files_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("conf");
        fs::create_dir(&root).unwrap();
        fs::write(dir.path().join("private"), "secret").unwrap();
        symlink("../private", root.join("link")).unwrap();
        symlink("..", root.join("up")).unwrap();
        assert_eq!(read(&root, "").unwrap()["entries"], json!([]));
        for path in [
            "../private",
            "/private",
            ".",
            "up/private",
            "link",
            "link\0",
            "./link",
            "up//private",
            "up/../private",
        ] {
            assert!(read(&root, path).is_err(), "{path}");
        }
        assert!(read(&root.join("up/."), "").is_err());
        assert!(read(&root.join("up/"), "private").is_err());
        assert!(read(&root.join("link"), "").is_err());
        assert!(read(Path::new("/dev/null"), "").is_err());
    }

    #[test]
    fn preview_distinguishes_binary_data_from_truncated_utf8() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config");
        for bytes in [b"x\0x", b"x\xffx", b"x\xe4\xb8"] {
            fs::write(&path, bytes).unwrap();
            assert!(read(&path, "").unwrap_err().contains("binary"));
        }
        let prefix = "a".repeat(MAX_BYTES - 1);
        fs::write(&path, format!("{prefix}b")).unwrap();
        assert_eq!(read(&path, "").unwrap()["truncated"], false);
        fs::write(&path, format!("{prefix}中")).unwrap();
        assert_eq!(read(&path, "").unwrap(), json!({"kind":"file", "text":prefix, "truncated":true}));
    }

    #[test]
    fn listing_reports_a_bounded_scan() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..=MAX_ENTRIES {
            fs::write(dir.path().join(i.to_string()), "").unwrap();
        }
        let listing = read(dir.path(), "").unwrap();
        assert_eq!(listing["truncated"], true);
        assert_eq!(listing["entries"].as_array().unwrap().len(), MAX_ENTRIES);
    }
}
