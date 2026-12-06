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
    let mut all_alive = main_live == Live::Alive;
    let mut any_zombie = main_live == Live::Zombie;
    let mut member_facts: Vec<String> = vec![];
    for mb in &w.members {
        let (l, m) = verify_one(mb.pid, mb.uid, &mb.os_identity, "member");
        match l {
            Live::Alive => {}
            Live::Zombie => any_zombie = true,
            _ => all_alive = false,
        }
        member_facts.push(m);
    }
    if !member_facts.is_empty() {
        why.push_str(&format!("; members[{}]: {}", member_facts.len(), member_facts.join(", ")));
    }
    match (main_live, all_alive, any_zombie) {
        (Live::Unknown, _, _) => (Live::Unknown, why),
        // the main process is fine but a known member is not verifiable: the management scope
        // is not confirmed, so the instance as a whole is unknown
        (_, false, _) => (Live::Unknown, format!("{why} (management scope not confirmed)")),
        (Live::Alive, true, true) => (Live::Zombie, why),
        (Live::Zombie, _, _) => (Live::Zombie, why),
        _ => (Live::Alive, why),
    }
}

pub(super) fn identity_alive(pid: i32, ident: &crate::platform::OsIdentity) -> Option<bool> {
    match platform::verify(pid, ident) {
        ProcLookup::Found(p) => Some(!p.zombie || true),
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
        } => inspect_pidfile(path, expect_exe.as_deref(), *missing_means_absent),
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

fn inspect_pidfile(path: &std::path::Path, expect_exe: Option<&str>, missing_absent: bool) -> Inspected {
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
    let Ok(pid) = s.trim().parse::<i32>() else {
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
            if let Some(exe) = expect_exe
                && !p.comm.starts_with(&exe[..exe.len().min(15)])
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
