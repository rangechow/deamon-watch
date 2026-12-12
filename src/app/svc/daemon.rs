use super::foreground::mark_expected_end;
use super::gate::{Fence, GateAction, GatedResult, run_gated, run_gated_action};
use super::inspection::{Inspected, inspect_daemon, record_inspection};
use super::request::build_request;
use super::service::{fail, item, uid_of};
use crate::app::{Live, M};
use crate::config::{CommandSpec, DaemonConfig, ResponseKind, ServiceConfig};
use crate::protocol::script as sp;
use crate::protocol::script::{ActionResult, ScriptAction, WireInstance};
use crate::store::model::*;
use crate::util::now_ms;

async fn confirm_daemon(
    m: &M,
    sid: &str,
    d: &DaemonConfig,
    op_id: &str,
    want_alive: bool,
    not_instance: Option<&str>,
    launched_args: Option<&str>,
) -> Inspected {
    let deadline = tokio::time::Instant::now() + d.confirm_timeout.dur();
    loop {
        let ins = inspect_daemon(m, sid, d, Some(op_id)).await;
        let done = if want_alive {
            ins.live == Live::Alive && ins.instance.as_ref().map(|i| Some(i.instance_id.as_str()) != not_instance).unwrap_or(false)
        } else {
            ins.live == Live::Absent
        };
        if done || tokio::time::Instant::now() >= deadline {
            let digest = launched_args.filter(|_| done && want_alive);
            super::inspection::record_with_launch(m, sid, &ins, Some(op_id), digest).await;
            return ins;
        }
        tokio::time::sleep(d.confirm_interval.dur()).await;
    }
}

fn script_outcome(res: &GatedResult, spec: &CommandSpec, req: Option<&sp::Request>) -> (bool, String) {
    let Some(r) = &res.res else { return (false, res.describe()) };
    if !r.success(&spec.success_exit_codes) {
        return (false, r.describe());
    }
    if spec.response == ResponseKind::ExitCode {
        return (true, "success".into());
    }
    let Some(req) = req else { return (false, "missing request".into()) };
    if r.stdout_overflow {
        return (false, "protocol_error: response too large".into());
    }
    match super::simple::parse_script_response(&r.stdout, req, spec.response) {
        Ok(resp) if resp.action_result == ActionResult::Success => (true, "success".into()),
        Ok(resp) => (
            false,
            format!(
                "{:?}: {}",
                resp.action_result,
                resp.error.map(|e| format!("{} {}", e.code, e.message)).unwrap_or_default()
            ),
        ),
        Err(e) => (false, format!("protocol_error: {e}")),
    }
}

pub(super) async fn start_daemon(m: &M, op_id: &str, s: &ServiceConfig, mut it: TargetResult, fence: Fence) -> TargetResult {
    let sid = &s.id;
    let d = s.daemon.as_ref().expect("validated");
    let Some(command) = d.start.as_ref() else {
        it.action_result = Some("unsupported".into());
        return fail(it, "start is not configured for this daemon service");
    };
    let ins = inspect_daemon(m, sid, d, Some(op_id)).await;
    record_inspection(m, sid, &ins, Some(op_id)).await;
    match ins.live {
        Live::Alive => {
            if !super::service::accepts_existing(&m.lock(), op_id, sid) {
                return fail(it, "existing daemon has different or unverified runtime arguments; use service restart");
            }
            it.outcome = Some(Outcome::Success);
            it.action_result = Some("noop".into());
            it.observed = Some("alive".into());
            it.message = Some("existing instance adopted".into());
            return it;
        }
        Live::Absent => {}
        Live::Zombie => return fail(it, "instance is a zombie; it must be reaped before starting"),
        _ => return fail(it, format!("cannot start: instance state unknown ({})", ins.reason)),
    }
    let timeout = command.timeout_or(30_000).dur();
    let req = {
        let c = m.lock();
        build_request(m, &c, sid, ScriptAction::Start, Some(op_id), None, None, timeout, command.response)
    };
    let req_opt = command.response.is_structured().then_some(&req);
    let (launch, digest) = super::service::launch_command(m, op_id, sid, command);
    let g = run_gated(m, op_id, Some(sid), "start", &launch, req_opt, Some(fence), timeout, false).await;
    if !g.released {
        it.outcome = Some(Outcome::Cancelled);
        it.action_result = Some("not_executed".into());
        it.message = g.not_released_reason;
        return it;
    }
    let (ok, desc) = script_outcome(&g, command, req_opt);
    it.action_result = Some(if ok { "success".into() } else { desc.clone() });
    it.cleanup = Some(if g.res.as_ref().map(|r| r.cleaned).unwrap_or(false) {
        "confirmed".into()
    } else {
        "incomplete".into()
    });
    let after = confirm_daemon(m, sid, d, op_id, true, None, ok.then_some(digest.as_str())).await;
    it.observed = Some(after.live.as_str().into());
    match (ok, after.live) {
        (true, Live::Alive) => {
            it.outcome = Some(Outcome::Success);
            let mut c = m.lock();
            c.rt(sid).started_at_ms = now_ms();
        }
        // A71: the command failed but the instance is verified alive and not a zombie.
        // What that means is a per-service decision; the raw outcome is kept either way.
        (false, Live::Alive) => match d.alive_overrides_command {
            crate::config::AliveOverride::Strict => {
                it.outcome = Some(Outcome::Failed);
                it.message = Some(format!("start action failed ({desc}) but an instance is alive; not starting another"));
            }
            crate::config::AliveOverride::Lax => {
                it.outcome = Some(Outcome::Success);
                it.action_result = Some(format!("command failed ({desc}); instance alive"));
                it.message = Some(format!(
                    "start action failed ({desc}) but an instance is alive; accepted as success (alive_overrides_command: lax)"
                ));
                let mut c = m.lock();
                c.rt(sid).started_at_ms = now_ms();
            }
            crate::config::AliveOverride::Error => {
                it.outcome = Some(Outcome::Failed);
                it.message = Some(format!(
                    "start action failed ({desc}) but an instance is alive; not blocking downstream (alive_overrides_command: error)"
                ));
            }
        },
        (_, l) => {
            it.outcome = Some(if g.res.as_ref().map(|r| r.timed_out).unwrap_or(false) {
                Outcome::TimedOut
            } else {
                Outcome::Failed
            });
            it.message = Some(format!("start: {desc}; instance {} after confirmation ({})", l.as_str(), after.reason));
        }
    }
    it
}

pub(super) async fn stop_daemon(m: &M, op_id: &str, s: &ServiceConfig, mut it: TargetResult) -> TargetResult {
    let sid = &s.id;
    let d = s.daemon.as_ref().expect("validated");
    let Some(command) = d.stop.as_ref() else {
        it.action_result = Some("unsupported".into());
        return fail(it, "stop is not configured for this daemon service");
    };
    if let Err(e) = super::gate::run_steps(m, op_id, Some(sid), "before", &command.before, true).await {
        it = fail(it, e);
        super::command::finish_command(m, op_id, sid, "stop", command, &mut it).await;
        return it;
    }
    let ins = inspect_daemon(m, sid, d, Some(op_id)).await;
    record_inspection(m, sid, &ins, Some(op_id)).await;
    let expected = match ins.live {
        Live::Absent => {
            it.outcome = Some(Outcome::Success);
            it.action_result = Some("noop".into());
            it.observed = Some("absent".into());
            it.cleanup = Some("not_needed".into());
            super::command::finish_command(m, op_id, sid, "stop", command, &mut it).await;
            return it;
        }
        Live::Alive | Live::Zombie => ins.instance.clone(),
        _ => {
            // A script-reported instance whose identity/members could not be verified (conflict,
            // pid reuse, permission) must never be signalled: only the "main process gone, old
            // members may remain" case may fall back to the last known boundary
            // (SCRIPT-PROTOCOL §5.1).
            if ins.instance.is_some() || ins.conflict {
                it = fail(it, format!("cannot stop: the reported instance could not be verified ({})", ins.reason));
                super::command::finish_command(m, op_id, sid, "stop", command, &mut it).await;
                return it;
            }
            // fall back to the known instance boundary (e.g. members remaining)
            let known = {
                m.lock()
                    .state
                    .services
                    .get(sid)
                    .and_then(|r| r.instance.as_ref())
                    .map(WireInstance::from_record)
            };
            if known.is_none() {
                it = fail(it, format!("cannot stop: instance state unknown ({})", ins.reason));
                super::command::finish_command(m, op_id, sid, "stop", command, &mut it).await;
                return it;
            }
            known
        }
    };
    mark_expected_end(m, sid, op_id).await;
    let timeout = command.timeout_or(30_000).dur();
    let req = {
        let c = m.lock();
        build_request(m, &c, sid, ScriptAction::Stop, Some(op_id), None, expected.clone(), timeout, command.response)
    };
    let req_opt = command.response.is_structured().then_some(&req);
    let g = run_gated_action(m, op_id, Some(sid), "stop", command, req_opt, None, timeout, GateAction::Stop).await;
    if !g.released {
        it = fail(it, g.describe());
        super::command::finish_command(m, op_id, sid, "stop", command, &mut it).await;
        return it;
    }
    let (ok, desc) = script_outcome(&g, command, req_opt);
    let cleaned = g.res.as_ref().map(|r| r.cleaned).unwrap_or(true);
    let indeterminate = g.res.as_ref().map(|r| r.timed_out || r.cancelled).unwrap_or(false) || desc.starts_with("Unknown");
    it.action_result = Some(if ok { "success".into() } else { desc.clone() });
    let after = confirm_daemon(m, sid, d, op_id, false, None, None).await;
    it.observed = Some(after.live.as_str().into());
    it.cleanup = Some(if cleaned { "confirmed".into() } else { "incomplete".into() });
    if after.live == Live::Absent {
        if ok {
            it.outcome = Some(Outcome::Success);
        } else if indeterminate {
            it.outcome = Some(Outcome::Unknown);
            it.message = Some(format!("stop {desc}; instance is absent but the action result is indeterminate"));
        } else {
            it.outcome = Some(Outcome::Failed);
            it.message = Some(format!("stopped, but stop action failed ({desc})"));
        }
        super::command::finish_command(m, op_id, sid, "stop", command, &mut it).await;
        return it;
    }
    it.outcome = Some(Outcome::Failed);
    super::command::finish_command(m, op_id, sid, "stop", command, &mut it).await;
    // still present: force stop only if the original identity is still confirmable and
    // the stop executor finished its cleanup
    let still_same = after.live == Live::Alive
        && after
            .instance
            .as_ref()
            .map(|i| expected.as_ref().map(|e| e.instance_id == i.instance_id).unwrap_or(false))
            .unwrap_or(false);
    let Some(fs) = d.force_stop.as_ref() else {
        return fail(
            it,
            format!("stop: {desc}; instance still {} and no force_stop is declared", after.live.as_str()),
        );
    };
    if !cleaned || it.cleanup.as_deref() == Some("incomplete") || !(still_same || after.live == Live::Zombie) {
        return fail(
            it,
            format!("stop: {desc}; instance {} ({}) – force stop not attempted", after.live.as_str(), after.reason),
        );
    }
    let ftimeout = fs.timeout_or(10_000).dur();
    if let Err(e) = super::gate::run_steps(m, op_id, Some(sid), "before", &fs.before, true).await {
        let mut failed = fail(it, e);
        super::command::finish_command(m, op_id, sid, "force_stop", fs, &mut failed).await;
        return failed;
    }
    let freq = {
        let c = m.lock();
        build_request(m, &c, sid, ScriptAction::ForceStop, Some(op_id), None, expected.clone(), ftimeout, fs.response)
    };
    let freq_opt = fs.response.is_structured().then_some(&freq);
    let fg = run_gated(m, op_id, Some(sid), "force_stop", fs, freq_opt, None, ftimeout, true).await;
    let (fok, fdesc) = script_outcome(&fg, fs, freq_opt);
    it.via_force = true;
    it.action_result = Some(format!("stop: {desc}; force_stop: {fdesc}"));
    it.cleanup = Some(
        if fg.res.as_ref().is_some_and(|r| !r.cleaned) {
            "incomplete"
        } else {
            "confirmed"
        }
        .into(),
    );
    let after2 = confirm_daemon(m, sid, d, op_id, false, None, None).await;
    it.observed = Some(after2.live.as_str().into());
    if fok && after2.live == Live::Absent {
        it.outcome = Some(Outcome::Success);
        it.message = Some(format!("stopped via force_stop (stop: {desc})"));
    } else {
        it.outcome = Some(Outcome::Failed);
        it.message = Some(format!("stop: {desc}; force_stop: {fdesc}; instance {}", after2.live.as_str()));
    }
    super::command::finish_command(m, op_id, sid, "force_stop", fs, &mut it).await;
    it
}

/// Daemon dedicated restart (single independent target) or reload.
pub async fn daemon_simple_action(m: &M, op_id: &str, sid: &str, action: ScriptAction, fence: Fence) -> TargetResult {
    let cfg = m.cfg();
    let uid = uid_of(m, sid);
    let mut it = item(sid, &uid);
    let Some(d) = cfg.services.get(sid).and_then(|s| s.daemon.clone()) else {
        return fail(it, "not a daemon service");
    };
    let spec = match action {
        ScriptAction::Reload => d.reload.clone(),
        ScriptAction::Restart => d.restart.clone(),
        _ => None,
    };
    let Some(spec) = spec else { return fail(it, "capability not declared") };
    let ins = inspect_daemon(m, sid, &d, Some(op_id)).await;
    record_inspection(m, sid, &ins, Some(op_id)).await;
    if ins.live != Live::Alive {
        return fail(it, format!("requires a running instance (currently {})", ins.live.as_str()));
    }
    let old = ins.instance.clone();
    if action == ScriptAction::Restart {
        mark_expected_end(m, sid, op_id).await;
    }
    let timeout = spec.timeout_or(30_000).dur();
    let req = {
        let c = m.lock();
        build_request(m, &c, sid, action, Some(op_id), None, old.clone(), timeout, spec.response)
    };
    let req_opt = spec.response.is_structured().then_some(&req);
    let (spec, digest) = if action == ScriptAction::Restart {
        let (launch, digest) = super::service::launch_command(m, op_id, sid, &spec);
        (launch, Some(digest))
    } else {
        (spec, None)
    };
    let effect = if action == ScriptAction::Restart {
        GateAction::Restart
    } else {
        GateAction::Command { allow_cancelled: false }
    };
    let g = run_gated_action(m, op_id, Some(sid), action.as_str(), &spec, req_opt, Some(fence), timeout, effect).await;
    if !g.released {
        return fail(it, g.describe());
    }
    let (ok, desc) = script_outcome(&g, &spec, req_opt);
    it.action_result = Some(if ok { "success".into() } else { desc.clone() });
    let old_id = old.as_ref().map(|o| o.instance_id.clone());
    let after = match action {
        ScriptAction::Restart => confirm_daemon(m, sid, &d, op_id, true, old_id.as_deref(), digest.as_deref().filter(|_| ok)).await,
        _ => {
            let a = inspect_daemon(m, sid, &d, Some(op_id)).await;
            record_inspection(m, sid, &a, Some(op_id)).await;
            a
        }
    };
    it.observed = Some(after.live.as_str().into());
    let new_id = after.instance.as_ref().map(|i| i.instance_id.clone());
    let cond = match action {
        ScriptAction::Restart => after.live == Live::Alive && new_id != old_id,
        _ => after.live == Live::Alive && new_id == old_id,
    };
    it.outcome = Some(if ok && cond { Outcome::Success } else { Outcome::Failed });
    if !(ok && cond) {
        it.message = Some(format!("{}: {desc}; post-condition {}", action.as_str(), if cond { "met" } else { "not met" }));
    }
    it
}
