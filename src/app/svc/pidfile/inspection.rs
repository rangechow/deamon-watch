//! PID text parsing and OS identity validation, shared by literal and glob locators.

use super::super::inspection::Inspected;
use crate::app::Live;
use crate::platform::{self, ProcLookup};
use crate::protocol::script::WireInstance;

const MAX_PID_BYTES: u64 = 4096;

pub(super) fn unknown(reason: impl Into<String>) -> Inspected {
    Inspected {
        live: Live::Unknown,
        instance: None,
        reason: reason.into(),
        zombie_known: false,
        // Discovery/read failures cannot prove that the selected scope is unique.
        // Mutating commands must not fall back to a previously known instance.
        conflict: true,
    }
}

/// A glob has already selected this path. Its disappearance is an observation race,
/// not a complete zero-match scan, and cannot establish reliable absence.
pub(super) fn inspect_selected_pidfile(path: &std::path::Path, expect_exe: Option<&str>, missing_absent: bool, comparable: bool) -> Inspected {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)
    {
        Ok(file) => file,
        Err(error) => return unknown(format!("selected pid file {}: {error}", path.display())),
    };
    match file.metadata() {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return unknown(format!("selected pid file {} is not a regular file", path.display())),
        Err(error) => return unknown(format!("selected pid file {} metadata: {error}", path.display())),
    }
    let mut bytes = Vec::new();
    if let Err(error) = file.take(MAX_PID_BYTES + 1).read_to_end(&mut bytes) {
        return unknown(format!("selected pid file {} read: {error}", path.display()));
    }
    if bytes.len() as u64 > MAX_PID_BYTES {
        return unknown(format!("selected pid file {} exceeds {MAX_PID_BYTES} bytes", path.display()));
    }
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => return unknown(format!("selected pid file {} is not UTF-8: {error}", path.display())),
    };
    inspect_contents(&text, expect_exe, missing_absent, comparable)
}

fn process_name_prefix(name: &str) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(&name.as_bytes()[..name.len().min(15)])
}

#[cfg(test)]
#[test]
fn process_name_prefix_handles_partial_utf8() {
    assert_eq!(process_name_prefix("hello"), "hello");
    assert_eq!(process_name_prefix("12345678901234世界"), "12345678901234�");
}

enum EvidenceVerdict {
    Match,
    Mismatch,
    Unverifiable(String),
}

/// Compare a declared birth-evidence token against the process the OS actually reports.
///
/// The token is deliberately the same source dw itself uses, so no second time base is
/// introduced (TECHNICAL-DESIGN §7.3): on Linux `/proc/<pid>/stat` field 22 (`starttime`,
/// in clock ticks since boot), on macOS the process start second. A token that cannot be
/// interpreted, or an identity that lacks the comparable field, is `Unverifiable` -- never
/// a mismatch, because "I cannot check this" must not authorise a new start.
fn evidence_matches(token: &str, identity: &crate::platform::OsIdentity) -> EvidenceVerdict {
    let token = token.trim();
    if token.is_empty() {
        return EvidenceVerdict::Unverifiable("empty evidence".into());
    }
    match identity {
        crate::platform::OsIdentity::Linux { start_ticks, .. } => match token.parse::<u64>() {
            Ok(declared) => match start_ticks.parse::<u64>() {
                Ok(actual) if declared == actual => EvidenceVerdict::Match,
                Ok(_) => EvidenceVerdict::Mismatch,
                Err(_) => EvidenceVerdict::Unverifiable("process start time is not numeric".into()),
            },
            Err(_) => EvidenceVerdict::Unverifiable(format!("'{token}' is not a starttime tick count")),
        },
        crate::platform::OsIdentity::Macos { start_sec, .. } => match token.parse::<u64>() {
            Ok(declared) => match start_sec.parse::<u64>() {
                Ok(actual) if declared == actual => EvidenceVerdict::Match,
                Ok(_) => EvidenceVerdict::Mismatch,
                Err(_) => EvidenceVerdict::Unverifiable("process start second is not numeric".into()),
            },
            Err(_) => EvidenceVerdict::Unverifiable(format!("'{token}' is not a process start second")),
        },
    }
}

pub(in crate::app::svc) fn inspect_pidfile(path: &std::path::Path, expect_exe: Option<&str>, missing_absent: bool, evidence_comparable: bool) -> Inspected {
    let s = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return if missing_absent {
                Inspected {
                    live: Live::Absent,
                    instance: None,
                    reason: "pid file missing (declared reliable)".into(),
                    zombie_known: false,
                    conflict: false,
                }
            } else {
                Inspected {
                    live: Live::Unknown,
                    instance: None,
                    reason: "pid file missing".into(),
                    zombie_known: false,
                    conflict: false,
                }
            };
        }
        Err(e) => {
            return Inspected {
                live: Live::Unknown,
                instance: None,
                reason: format!("pid file: {e}"),
                zombie_known: false,
                conflict: false,
            };
        }
    };
    inspect_contents(&s, expect_exe, missing_absent, evidence_comparable)
}

fn inspect_contents(s: &str, expect_exe: Option<&str>, missing_absent: bool, evidence_comparable: bool) -> Inspected {
    // Two accepted shapes (SCRIPT-PROTOCOL §5.1): `<pid>` or `<pid> <starttime>`. The second
    // field is *optional* additional identity evidence; when present it must match the OS
    // birth identity or the locator points at a reused PID.
    let mut fields = s.split_whitespace();
    let pid_field = fields.next();
    let evidence = fields.next();
    if fields.next().is_some() {
        return Inspected {
            live: Live::Unknown,
            instance: None,
            reason: "invalid pid file content: expected '<pid>' or '<pid> <starttime>'".into(),
            zombie_known: false,
            conflict: false,
        };
    }
    let Ok(pid) = pid_field.unwrap_or_default().parse::<i32>() else {
        return Inspected {
            live: Live::Unknown,
            instance: None,
            reason: "invalid pid file content".into(),
            zombie_known: false,
            conflict: false,
        };
    };
    if pid <= 0 {
        return Inspected {
            live: Live::Unknown,
            instance: None,
            reason: "invalid pid".into(),
            zombie_known: false,
            conflict: false,
        };
    }
    match platform::proc_lookup(pid) {
        ProcLookup::Found(p) => {
            // Linux `comm` is limited to 15 bytes and can end in a truncated UTF-8
            // sequence. Use the same lossy conversion as the OS process reader.
            if let Some(exe) = expect_exe
                && !p.comm.starts_with(process_name_prefix(exe).as_ref())
            {
                return if missing_absent {
                    Inspected {
                        live: Live::Absent,
                        instance: None,
                        reason: format!("stale pid file: pid {pid} is '{}'", p.comm),
                        zombie_known: false,
                        conflict: false,
                    }
                } else {
                    Inspected {
                        live: Live::Unknown,
                        instance: None,
                        reason: format!("pid {pid} runs '{}', expected '{exe}'", p.comm),
                        zombie_known: false,
                        conflict: false,
                    }
                };
            }
            // Optional additional identity evidence: only a *mismatch* proves the locator
            // now points at an unrelated process, i.e. the original instance has ended.
            // Unreadable or unparsable evidence stays `unknown` and never authorises a start.
            match evidence {
                None => {}
                Some(_) if !evidence_comparable => {
                    return Inspected {
                        live: Live::Unknown,
                        instance: None,
                        reason: format!(
                            "locator evidence for pid {pid} was recorded in a different OS boot; it is not comparable, so absence cannot be confirmed"
                        ),
                        zombie_known: false,
                        conflict: false,
                    };
                }
                Some(ev) => match evidence_matches(ev, &p.identity) {
                    EvidenceVerdict::Match => {}
                    EvidenceVerdict::Mismatch => {
                        return Inspected {
                            live: Live::Absent,
                            instance: None,
                            reason: format!("confirmed absent: pid {pid} was reused (locator evidence '{ev}' differs from the running process)"),
                            zombie_known: false,
                            conflict: false,
                        };
                    }
                    EvidenceVerdict::Unverifiable(why) => {
                        return Inspected {
                            live: Live::Unknown,
                            instance: None,
                            reason: format!("locator evidence for pid {pid} cannot be checked: {why}"),
                            zombie_known: false,
                            conflict: false,
                        };
                    }
                },
            }
            let id_str = serde_json::to_string(&p.identity).unwrap_or_default();
            let w = WireInstance {
                instance_id: format!("pid-{pid}-{}", &crate::util::sha256_hex(id_str.as_bytes())[..12]),
                pid,
                uid: p.uid,
                os_identity: p.identity,
                members: vec![],
            };
            Inspected {
                live: if p.zombie { Live::Zombie } else { Live::Alive },
                instance: Some(w),
                reason: format!("pid file -> {pid}"),
                zombie_known: p.zombie,
                conflict: false,
            }
        }
        ProcLookup::Absent if missing_absent => Inspected {
            live: Live::Absent,
            instance: None,
            reason: format!("pid {pid} not running"),
            zombie_known: false,
            conflict: false,
        },
        ProcLookup::Absent => Inspected {
            live: Live::Unknown,
            instance: None,
            reason: format!("stale pid file (pid {pid} not running)"),
            zombie_known: false,
            conflict: false,
        },
        ProcLookup::Unknown(e) => Inspected {
            live: Live::Unknown,
            instance: None,
            reason: e,
            zombie_known: false,
            conflict: false,
        },
    }
}

#[cfg(test)]
mod evidence_tests {
    use super::*;
    use crate::platform::OsIdentity;

    fn linux(start: &str) -> OsIdentity {
        OsIdentity::Linux {
            boot_id: "boot-a".into(),
            start_ticks: start.into(),
        }
    }

    fn write_pid(dir: &std::path::Path, body: &str) -> std::path::PathBuf {
        let p = dir.join("db.pid");
        std::fs::write(&p, body).unwrap();
        p
    }

    #[test]
    fn evidence_matching_rules() {
        assert!(matches!(evidence_matches("1234", &linux("1234")), EvidenceVerdict::Match));
        assert!(matches!(evidence_matches("9999", &linux("1234")), EvidenceVerdict::Mismatch));
        // Unparsable tokens are never a mismatch: "cannot check" must not authorise a start.
        assert!(matches!(evidence_matches("abc", &linux("1234")), EvidenceVerdict::Unverifiable(_)));
        assert!(matches!(evidence_matches("", &linux("1234")), EvidenceVerdict::Unverifiable(_)));
        let mac = OsIdentity::Macos {
            boot_sec: "1".into(),
            boot_usec: "0".into(),
            start_sec: "77".into(),
            start_usec: "5".into(),
        };
        assert!(matches!(evidence_matches("77", &mac), EvidenceVerdict::Match));
        assert!(matches!(evidence_matches("78", &mac), EvidenceVerdict::Mismatch));
    }

    #[test]
    fn pid_file_shapes_and_basic_locator() {
        let dir = tempfile::tempdir().unwrap();
        let pid = std::process::id();
        // Plain `<pid>`: no evidence, normal locator behaviour.
        let p = write_pid(dir.path(), &format!("{pid}\n"));
        let out = inspect_pidfile(&p, None, false, true);
        assert_eq!(out.live, Live::Alive);
        assert_eq!(out.instance.as_ref().map(|i| i.pid), Some(pid as i32));

        // Too many fields is an access error, never absent.
        let p = write_pid(dir.path(), &format!("{pid} 1 2"));
        let out = inspect_pidfile(&p, None, true, true);
        assert_eq!(out.live, Live::Unknown);
        assert!(out.reason.contains("expected"), "{}", out.reason);

        // A non-numeric pid is an error, not absence.
        let p = write_pid(dir.path(), "notapid");
        assert_eq!(inspect_pidfile(&p, None, true, true).live, Live::Unknown);
    }

    #[test]
    fn conflicting_evidence_proves_absence_but_unreadable_evidence_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let pid = std::process::id();
        // Real identity for the current process, taken from the OS.
        let ident = crate::platform::self_identity().unwrap();
        let own = match &ident {
            OsIdentity::Linux { start_ticks, .. } => start_ticks.clone(),
            OsIdentity::Macos { start_sec, .. } => start_sec.clone(),
        };
        // Matching evidence: still alive.
        let p = write_pid(dir.path(), &format!("{pid} {own}"));
        assert_eq!(inspect_pidfile(&p, None, false, true).live, Live::Alive);
        // Conflicting evidence: the pid was reused, so the original instance has ended.
        let p = write_pid(dir.path(), &format!("{pid} 999999999"));
        let out = inspect_pidfile(&p, None, false, true);
        assert_eq!(out.live, Live::Absent, "{}", out.reason);
        assert!(out.reason.contains("reused"), "{}", out.reason);
        // Unreadable evidence stays unknown even though the process is clearly alive.
        let p = write_pid(dir.path(), &format!("{pid} garbage"));
        assert_eq!(inspect_pidfile(&p, None, false, true).live, Live::Unknown);
        // Evidence from a different boot is not comparable, so absence is not confirmed.
        let p = write_pid(dir.path(), &format!("{pid} 999999999"));
        let out = inspect_pidfile(&p, None, false, false);
        assert_eq!(out.live, Live::Unknown, "{}", out.reason);
        assert!(out.reason.contains("different OS boot"), "{}", out.reason);
    }
}
