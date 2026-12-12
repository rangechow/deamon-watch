use super::gate::write_request_file;
use super::pidfile::{inspect_pid_glob, inspect_pidfile};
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
        Inspector::PidGlob {
            path,
            expect_exe,
            missing_means_absent,
        } => {
            // Blocking filesystem enumeration has a separate finite concurrency bound;
            // it must not occupy Tokio's cooperative executor threads.
            static SCANS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(8);
            let permit = tokio::select! {
                _ = m.shutdown.cancelled() => return pid_scan_error("scan cancelled"),
                permit = SCANS.acquire() => permit.expect("PID scan semaphore is never closed"),
            };
            let comparable = {
                let c = m.lock();
                matches!((c.state.boot_generation.as_deref(), platform::boot_generation()), (Some(recorded), Some(current)) if recorded == current)
            };
            let (path, expect_exe, missing_absent, cancel) = (path.clone(), expect_exe.clone(), *missing_means_absent, m.shutdown.clone());
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                inspect_pid_glob(&path, expect_exe.as_deref(), missing_absent, comparable, &cancel)
            })
            .await
            .unwrap_or_else(|e| pid_scan_error(&format!("scan worker: {e}")))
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

fn pid_scan_error(reason: &str) -> Inspected {
    Inspected {
        live: Live::Unknown,
        instance: None,
        reason: format!("pid file glob: {reason}"),
        zombie_known: false,
        conflict: true,
    }
}

/// Record an inspection result: runtime observation and (if changed) the instance record.
pub async fn record_inspection(m: &M, sid: &str, ins: &Inspected, op: Option<&str>) {
    record_with_launch(m, sid, ins, op, None).await;
}

pub(super) async fn record_with_launch(m: &M, sid: &str, ins: &Inspected, op: Option<&str>, digest: Option<&str>) {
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
            Live::Alive | Live::Zombie => ins
                .instance
                .as_ref()
                .map(|i| {
                    Some(i.instance_id.clone()) != cur
                        || c.state
                            .services
                            .get(sid)
                            .and_then(|r| r.instance.as_ref())
                            .is_some_and(|known| known.pid != i.pid || known.os_identity != i.os_identity)
                })
                .unwrap_or(false),
            Live::Absent => cur.is_some(),
            _ => false,
        };
        m.touch(&mut c);
        (change || digest.is_some()) && has_rec
    };
    if change {
        let run = m.ident.manager_run_id.clone();
        let _ = m
            .persist(|c| {
                let Some(r) = c.state.services.get_mut(sid) else { return };
                match (&ins.live, &ins.instance) {
                    (Live::Alive | Live::Zombie, Some(w)) => {
                        if let Some(current) = &mut r.instance
                            && current.instance_id == w.instance_id
                            && current.pid == w.pid
                            && current.os_identity == w.os_identity
                        {
                            if let Some(digest) = digest {
                                current.launch_args_digest = Some(digest.into());
                            }
                            return;
                        }
                        r.instance_generation += 1;
                        r.resume = None;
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
                            launch_args_digest: digest.map(String::from),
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
