use super::gate::write_request_file;
use super::request::build_request;
use crate::app::{Core, Live, M, Observation};
use crate::config::{DaemonConfig, Inspector, Mode};
use crate::exec;
use crate::output::StreamKind;
use crate::platform::{self, ProcLookup};
use crate::protocol::script::{ActionResult, Liveness, ResponseData, ScriptAction, WireInstance};
use crate::store::model::*;
use crate::util::now_ms;
use std::collections::BTreeMap;

// Observation / inspect

#[derive(Debug, Clone)]
pub struct Inspected {
    pub live: Live,
    pub instance: Option<WireInstance>,
    pub reason: String,
    pub zombie_known: bool,
    /// The locator reported a live instance but dw could not confirm it (identity/uid/member
    /// mismatch, pid reuse). Such a target may be observed and reported, never signalled.
    pub conflict: bool,
}

/// Verify one reported process against the OS: birth identity, uid and zombie state.
/// Returns (liveness, explanation) where liveness is the fact for *that* process.
fn verify_one(pid: i32, uid: u32, ident: &crate::platform::OsIdentity, what: &str) -> (Live, String) {
    match platform::proc_lookup(pid) {
        ProcLookup::Found(p) => {
            if &p.identity != ident {
                (
                    Live::Unknown,
                    format!("{what} pid {pid} birth identity differs from the reported identity (pid reuse or a different process)"),
                )
            } else if p.uid != uid {
                (Live::Unknown, format!("{what} pid {pid} uid {} differs from reported uid {uid}", p.uid))
            } else if p.zombie {
                (Live::Zombie, format!("{what} pid {pid} is a zombie"))
            } else {
                (Live::Alive, format!("{what} pid {pid} verified"))
            }
        }
        ProcLookup::Absent => (Live::Unknown, format!("reported {what} pid {pid} does not exist")),
        ProcLookup::Unknown(e) => (Live::Unknown, format!("{what} pid {pid}: {e}")),
    }
}

/// Cross-check a script-reported instance, member by member (SCRIPT-PROTOCOL §5.1: dw must
/// independently verify the main process *and* every known member; a member that cannot be
/// verified makes the whole instance unknown, never silently dropped).
fn verify_instance(w: &WireInstance) -> (Live, String) {
    let (main_live, mut why) = verify_one(w.pid, w.uid, &w.os_identity, "main");
    let mut all_verified = main_live != Live::Unknown;
    let mut any_zombie = main_live == Live::Zombie;
    let mut member_facts: Vec<String> = vec![];
    for mb in &w.members {
        let (l, m) = verify_one(mb.pid, mb.uid, &mb.os_identity, "member");
        match l {
            Live::Alive => {}
            Live::Zombie => any_zombie = true,
            _ => all_verified = false,
        }
        member_facts.push(m);
    }
    if !member_facts.is_empty() {
        why.push_str(&format!("; members[{}]: {}", member_facts.len(), member_facts.join(", ")));
    }
    if !all_verified {
        // An unverifiable member cannot be hidden by a verified main process, zombie or not.
        (Live::Unknown, format!("{why} (management scope not confirmed)"))
    } else if any_zombie {
        (Live::Zombie, why)
    } else {
        (Live::Alive, why)
    }
}

/// Is this identity still present? Zombies count until they are reaped.
pub(super) fn identity_alive(pid: i32, ident: &crate::platform::OsIdentity) -> Option<bool> {
    match platform::verify(pid, ident) {
        ProcLookup::Found(_) => Some(true),
        ProcLookup::Absent => Some(false),
        ProcLookup::Unknown(_) => None,
    }
}

/// Known previous instance still running? (None = cannot tell)
fn known_instance_alive(c: &Core, sid: &str) -> Option<bool> {
    let rec = c.state.services.get(sid)?;
    let inst = rec.instance.as_ref()?;
    let mut any = Some(false);
    for (pid, id) in std::iter::once((inst.pid, &inst.os_identity)).chain(inst.members.iter().map(|m| (m.pid, &m.os_identity))) {
        match identity_alive(pid, id) {
            Some(true) => return Some(true),
            None => any = None,
            Some(false) => {}
        }
    }
    any
}

pub async fn inspect_daemon(m: &M, sid: &str, d: &DaemonConfig, op_id: Option<&str>) -> Inspected {
    let mut out = match &d.inspect {
        Inspector::Script { command } => {
            let timeout = command.timeout_or(5000).dur();
            let req = {
                let c = m.lock();
                let expected = c.state.services.get(sid).and_then(|r| r.instance.as_ref()).map(WireInstance::from_record);
                build_request(m, &c, sid, ScriptAction::Inspect, op_id, None, expected, timeout, command.response)
            };
            let p = match write_request_file(m, &req) {
                Ok(p) => p,
                Err(e) => {
                    return Inspected {
                        live: Live::Unknown,
                        instance: None,
                        reason: format!("request file: {e}"),
                        zombie_known: false,
                        conflict: false,
                    };
                }
            };
            let mut extra = BTreeMap::new();
            extra.insert("DW_PROTOCOL".to_string(), req.protocol.clone());
            extra.insert("DW_REQUEST_FILE".to_string(), p.display().to_string());
            // Declared instance checks get the same operation context as any declared action
            // (PRD F05): during an operation that is the operation's source and used count,
            // during a periodic watch it is the observation source.
            {
                // One rule for every declared command, including checks: an operation-driven
                // inspect reports that operation's source, a periodic watch reports "observe".
                let ctx = {
                    let c = m.lock();
                    match op_id.and_then(|id| c.state.op(id)) {
                        Some(op) => super::gate::operation_context_locked(&c, op, Some(sid)),
                        None => Some(super::gate::OperationContext {
                            source: "observe".into(),
                            used: c.state.services.get(sid).map(|r| r.budget.used).unwrap_or(0),
                            limit: c.state.services.get(sid).map(|r| r.budget.limit).unwrap_or(0),
                        }),
                    }
                };
                if let Some(ctx) = ctx {
                    extra.insert("DW_OPERATION_SOURCE".into(), ctx.source);
                    extra.insert("DW_ATTEMPT_USED".into(), ctx.used.to_string());
                    extra.insert("DW_ATTEMPT_LIMIT".into(), ctx.limit.to_string());
                }
            }
            let src = m.logs.source(&format!("svc:{sid}:actions"));
            let res = exec::run_readonly(
                command,
                &extra,
                timeout,
                Box::new(move |l, e| {
                    src.push(if e { StreamKind::Stderr } else { StreamKind::Stdout }, None, &format!("[inspect] {l}"), false);
                }),
            )
            .await;
            let _ = std::fs::remove_file(&p);
            if !res.success(&command.success_exit_codes) {
                Inspected {
                    live: Live::Unknown,
                    instance: None,
                    reason: format!("inspect failed: {}", res.describe()),
                    zombie_known: false,
                    conflict: false,
                }
            } else if res.stdout_overflow {
                Inspected {
                    live: Live::Unknown,
                    instance: None,
                    reason: "protocol_error: response too large".into(),
                    zombie_known: false,
                    conflict: false,
                }
            } else {
                match super::simple::parse_script_response(&res.stdout, &req, command.response) {
                    Ok(r) => match (r.action_result, r.data) {
                        (ActionResult::Success, ResponseData::Inspect(d)) => {
                            let live = match d.liveness {
                                Liveness::Alive => Live::Alive,
                                Liveness::Absent => Live::Absent,
                                Liveness::Zombie => Live::Zombie,
                                Liveness::Unknown => Live::Unknown,
                            };
                            Inspected {
                                live,
                                instance: d.instance,
                                reason: format!("{}: {}", d.reason_code, d.reason),
                                zombie_known: false,
                                conflict: false,
                            }
                        }
                        (ar, _) => Inspected {
                            live: Live::Unknown,
                            instance: None,
                            reason: format!("inspect {:?}: {}", ar, r.error.map(|e| format!("{} {}", e.code, e.message)).unwrap_or_default()),
                            zombie_known: false,
                            conflict: false,
                        },
                    },
                    Err(e) => Inspected {
                        live: Live::Unknown,
                        instance: None,
                        reason: format!("protocol_error: {e}"),
                        zombie_known: false,
                        conflict: false,
                    },
                }
            }
        }
        Inspector::PidFile {
            path,
            expect_exe,
            missing_means_absent,
        } => {
            // External evidence is only comparable within the boot that recorded it: after a
            // reboot or container recreation the same numbers mean a different process, so a
            // mismatch would be a false "confirmed absent" (TECHNICAL-DESIGN §7.3).
            let comparable = {
                let c = m.lock();
                match (c.state.boot_generation.as_deref(), platform::boot_generation()) {
                    (Some(recorded), Some(current)) => recorded == current,
                    _ => false,
                }
            };
            inspect_pidfile(path, expect_exe.as_deref(), *missing_means_absent, comparable)
        }
    };
    // dw cross-check
    if let Some(w) = out.instance.clone() {
        let (live, why) = verify_instance(&w);
        if out.live == Live::Alive || out.live == Live::Zombie {
            if live == Live::Zombie {
                out.zombie_known = true;
            }
            if live != Live::Alive || out.live != Live::Zombie {
                if live != out.live {
                    out.reason = format!("{}; dw verification: {why}", out.reason);
                }
                if live != Live::Alive {
                    out.conflict = true;
                }
                out.live = live;
            }
        }
    }
    let c = m.lock();
    let known = c.state.services.get(sid).and_then(|r| r.instance.clone());
    match (out.live, known) {
        (Live::Absent, Some(_)) => {
            if known_instance_alive(&c, sid) != Some(false) {
                out.live = Live::Unknown;
                out.reason = "locator reports absent but the previously known instance is still alive or unverifiable".into();
            }
        }
        (Live::Alive, Some(k)) => {
            if let Some(w) = &out.instance
                && w.instance_id != k.instance_id
                && known_instance_alive(&c, sid) != Some(false)
            {
                out.live = Live::Unknown;
                out.conflict = true;
                out.reason = format!(
                    "conflict: new instance {} reported while known instance {} still alive/unverified",
                    w.instance_id, k.instance_id
                );
            }
        }
        _ => {}
    }
    out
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

fn inspect_pidfile(path: &std::path::Path, expect_exe: Option<&str>, missing_absent: bool, evidence_comparable: bool) -> Inspected {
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

/// Record an inspection result: runtime observation and (if changed) the instance record.
pub async fn record_inspection(m: &M, sid: &str, ins: &Inspected, op: Option<&str>) {
    let change = {
        let mut c = m.lock();
        let rt = c.rt(sid);
        rt.obs = Observation {
            liveness: ins.live,
            at_ms: now_ms(),
            reason: ins.reason.clone(),
            instance_id: ins.instance.as_ref().map(|i| i.instance_id.clone()),
            pid: ins.instance.as_ref().map(|i| i.pid),
            source: "inspect".into(),
        };
        let has_rec = c.state.services.contains_key(sid);
        let cur = c.state.services.get(sid).and_then(|r| r.instance.as_ref()).map(|i| i.instance_id.clone());
        let change = match ins.live {
            Live::Alive | Live::Zombie => ins.instance.as_ref().map(|i| Some(i.instance_id.clone()) != cur).unwrap_or(false),
            Live::Absent => cur.is_some(),
            _ => false,
        };
        m.touch(&mut c);
        change && has_rec
    };
    if change {
        let run = m.ident.manager_run_id.clone();
        let _ = m
            .persist(|c| {
                let Some(r) = c.state.services.get_mut(sid) else { return };
                match (&ins.live, &ins.instance) {
                    (Live::Alive | Live::Zombie, Some(w)) => {
                        r.instance_generation += 1;
                        r.instance = Some(InstanceRecord {
                            instance_id: w.instance_id.clone(),
                            generation: r.instance_generation,
                            mode: Mode::Daemon,
                            pid: w.pid,
                            pgid: None,
                            uid: w.uid,
                            os_identity: w.os_identity.clone(),
                            members: w.members(),
                            started_ms: now_ms(),
                            origin_operation: op.map(String::from),
                            manager_run_id: run.clone(),
                            expected_end: None,
                        });
                        // a new legitimate instance supersedes planned tickets
                        if let Some(t) = r.planned.as_mut()
                            && t.state == TicketState::Available
                        {
                            t.state = TicketState::Superseded;
                        }
                        let g = r.instance_generation;
                        let rt = c.rt.entry(sid.to_string()).or_default();
                        if let Some(h) = rt.hang.as_mut() {
                            h.generation = g;
                            h.fail_streak = 0;
                            h.success_streak = 0;
                        }
                        rt.started_at_ms = now_ms();
                    }
                    (Live::Absent, _) => {
                        r.instance = None;
                    }
                    _ => {}
                }
            })
            .await;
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
