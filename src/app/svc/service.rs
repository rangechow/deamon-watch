use super::daemon::{start_daemon, stop_daemon};
use super::foreground::{start_foreground, stop_foreground};
use super::gate::Fence;
use crate::app::{Core, M, Manager};
use crate::config::{CommandSpec, Mode};
use crate::store::model::*;

// Start

pub(super) fn item(sid: &str, uid: &str) -> TargetResult {
    TargetResult {
        service_id: sid.into(),
        uid: uid.into(),
        ..Default::default()
    }
}

pub fn uid_of(m: &Manager, sid: &str) -> String {
    m.lock().state.services.get(sid).map(|r| r.uid.clone()).unwrap_or_default()
}

pub(super) fn fail(mut it: TargetResult, msg: impl Into<String>) -> TargetResult {
    it.outcome = Some(Outcome::Failed);
    it.message = Some(msg.into());
    it
}

/// Pre-start safety: no unresolved blocks, no conflicting executor.
pub fn start_blockers(c: &Core, sid: &str) -> Vec<String> {
    let mut v = vec![];
    if let Some(r) = c.state.services.get(sid) {
        for b in c.state.safety_blocks.iter().filter(|b| b.service_uid == r.uid) {
            v.push(format!("safety block {} ({:?}): {}", b.id, b.kind, b.reason));
        }
    }
    v
}

/// Append only to a private clone of the launch command. Never modify the active
/// configuration or pass the tail to hooks, probes, cleanup or stop commands.
pub(super) fn launch_command(m: &M, op_id: &str, sid: &str, base: &CommandSpec) -> (CommandSpec, String) {
    let mut spec = base.clone();
    let c = m.lock();
    let args = c.state.op(op_id).map(|op| op.launch_args.for_service(sid)).unwrap_or_default();
    spec.argv.extend_from_slice(args);
    (spec, LaunchArgs::digest(args))
}

/// Check again after any before steps: an external daemon may have appeared since admission.
pub(super) fn accepts_existing(c: &Core, op_id: &str, sid: &str) -> bool {
    let Some(args) = c.state.op(op_id).and_then(|op| op.launch_args.requested.as_ref()) else {
        return true;
    };
    let known = c
        .state
        .services
        .get(sid)
        .and_then(|r| r.instance.as_ref())
        .and_then(|i| i.launch_args_digest.as_ref());
    known == Some(&LaunchArgs::digest(args))
}

pub async fn start_service(m: &M, op_id: &str, sid: &str, fence: Fence) -> TargetResult {
    let cfg = m.cfg();
    let Some(s) = cfg.services.get(sid).cloned() else {
        return fail(item(sid, ""), "unknown service");
    };
    let uid = uid_of(m, sid);
    let it = item(sid, &uid);
    {
        let c = m.lock();
        let b = start_blockers(&c, sid);
        if !b.is_empty() {
            return fail(it, b.join("; "));
        }
    }
    match s.mode {
        Mode::Foreground => start_foreground(m, op_id, &s, it, fence).await,
        Mode::Daemon => start_daemon(m, op_id, &s, it, fence).await,
    }
}

// Stop

pub async fn stop_service(m: &M, op_id: &str, sid: &str) -> TargetResult {
    let cfg = m.cfg();
    let uid = uid_of(m, sid);
    let it = item(sid, &uid);
    let Some(s) = cfg.services.get(sid).cloned() else {
        return fail(it, "unknown service");
    };
    match s.mode {
        Mode::Foreground => {
            let command = s.action_command(crate::config::ActionKind::Stop);
            let mut result = match command {
                Some(cmd) => match super::gate::run_steps(m, op_id, Some(sid), "before", &cmd.before, true).await {
                    Ok(()) => stop_foreground(m, op_id, &s, it).await,
                    Err(e) => fail(it, e),
                },
                None => stop_foreground(m, op_id, &s, it).await,
            };
            if let Some(cmd) = command {
                super::command::finish_command(m, op_id, sid, "stop", cmd, &mut result).await;
            }
            result
        }
        Mode::Daemon => stop_daemon(m, op_id, &s, it).await,
    }
}

pub(super) fn svc_uid(m: &Manager, sid: &str) -> String {
    m.lock().state.services.get(sid).map(|r| r.uid.clone()).unwrap_or_default()
}
