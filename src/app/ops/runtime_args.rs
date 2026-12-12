//! Validation and snapshots for service launch arguments, separate from action parameters.
use crate::{
    app::{Core, Live, M, svc},
    config::{ActionKind, Management, Mode, ProjectConfig},
    store::model::{Action, LaunchArgs, Operation, Outcome, State, TargetResult},
};
use serde::{Deserialize, Deserializer};
use std::collections::BTreeMap;

const MAX_ARGS: usize = 128;
const MAX_BYTES: usize = 16 * 1024;

/// An absent field inherits. A present value must be an array, including for a reset.
pub(crate) fn decode_request_args<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Vec<String>>, D::Error> {
    Vec::<String>::deserialize(deserializer).map(Some)
}

fn validate_values(args: &[String]) -> Result<(), String> {
    if args.len() > MAX_ARGS || args.iter().map(String::len).sum::<usize>() > MAX_BYTES {
        return Err(format!("runtime_args allows at most {MAX_ARGS} arguments and {MAX_BYTES} UTF-8 bytes"));
    }
    if args.iter().any(|arg| arg.contains('\0')) {
        return Err("runtime_args cannot contain NUL".into());
    }
    Ok(())
}

pub(crate) fn check_config(state: &State, config: &ProjectConfig) -> Result<(), String> {
    for (sid, record) in &state.services {
        if !record.included || record.runtime_args.is_empty() {
            continue;
        }
        let Some(service) = config.services.get(sid) else { continue };
        validate_values(&record.runtime_args)?;
        if !service.allow_runtime_args {
            return Err(format!(
                "'{sid}' has saved runtime arguments; keep allow_runtime_args enabled until 'dw service restart -s {sid} --reset-args' or 'dw service stop -s {sid}' clears them"
            ));
        }
    }
    Ok(())
}

pub(super) fn snapshot(c: &Core, action: &Action, targets: &[String], requested: Option<&[String]>) -> Result<LaunchArgs, String> {
    if let Some(args) = requested {
        if !matches!(action, Action::Start | Action::Restart) {
            return Err("runtime_args requires service start or restart".into());
        }
        validate_values(args)?;
    } else if !matches!(action, Action::Start | Action::Restart | Action::Include | Action::Sequence(_)) {
        return Ok(LaunchArgs::default());
    }
    let mut inherited = BTreeMap::new();
    for sid in targets {
        let Some(service) = c.cfg.services.get(sid) else {
            return Err(format!("unknown service '{sid}'"));
        };
        let saved = c
            .state
            .services
            .get(sid)
            .filter(|r| r.included)
            .map(|r| r.runtime_args.as_slice())
            .unwrap_or_default();
        if requested.is_some() || !saved.is_empty() {
            if !service.allow_runtime_args {
                return Err(format!(
                    "'{sid}' does not allow runtime arguments; enable allow_runtime_args in the service configuration"
                ));
            }
            if service.management != Management::Managed || service.action_command(ActionKind::Start).is_none() {
                return Err(format!("'{sid}' does not support managed startup"));
            }
        }
        if requested.is_none() && !saved.is_empty() {
            inherited.insert(sid.clone(), saved.to_vec());
        }
    }
    Ok(LaunchArgs {
        requested: requested.map(<[String]>::to_vec),
        inherited,
    })
}

/// The tail is stored once in the operation and once per updated service. Account
/// for JSON escaping and fan-out before an oversized group could restrict storage.
pub(super) fn check_capacity(c: &Core, launch: &LaunchArgs, target_count: usize) -> Result<(), String> {
    if launch.is_empty() {
        return Ok(());
    }
    let bytes = serde_json::to_vec(launch).expect("argument snapshot").len() as u64;
    let growth = if launch.requested.is_some() {
        bytes.saturating_mul(1 + target_count as u64)
    } else {
        bytes
    };
    let limits = &c.cfg.limits;
    let slots = c.state.operations.iter().filter(|o| !o.is_terminal()).count() as u64 + 2;
    let headroom = slots.saturating_mul(limits.operation_state_bytes);
    if c.snapshot_bytes.saturating_add(growth).saturating_add(headroom) > limits.max_state_bytes {
        return Err("runtime arguments for these targets exceed the available state snapshot budget".into());
    }
    Ok(())
}

/// Explicit start must not change intent on a live instance with different or unknown
/// arguments. A fresh read-only daemon inspection also catches an external adoption
/// before the first periodic observation. Never run an inspector during preview.
pub(super) async fn check_daemons(m: &M, targets: &[String], args: &[String]) -> Result<(), String> {
    let cfg = m.cfg();
    let digest = LaunchArgs::digest(args);
    for sid in targets {
        let Some(service) = cfg.services.get(sid) else {
            return Err(format!("'{sid}' changed during startup"));
        };
        let Some(daemon) = &service.daemon else { continue };
        {
            let c = m.lock();
            if !c.state.services.get(sid).is_some_and(|r| r.included) || c.rt.get(sid).and_then(|rt| rt.claim.as_ref()).is_some_and(|id| c.claim_active(id)) {
                continue;
            }
        }
        let observed = svc::inspect_daemon(m, sid, daemon, None).await;
        match observed.live {
            Live::Absent => {}
            Live::Alive => {
                let c = m.lock();
                let known = c.state.services.get(sid).and_then(|r| r.instance.as_ref());
                if !known.is_some_and(|i| {
                    observed
                        .instance
                        .as_ref()
                        .is_some_and(|w| w.instance_id == i.instance_id && w.os_identity == i.os_identity && w.pid == i.pid)
                        && i.launch_args_digest.as_ref() == Some(&digest)
                }) {
                    return Err(conflict(sid));
                }
            }
            _ => {
                return Err(format!(
                    "cannot confirm the current instance of '{sid}'; check service status before starting with arguments"
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn check_running(c: &Core, targets: &[String], args: &[String]) -> Result<(), String> {
    let digest = LaunchArgs::digest(args);
    for sid in targets {
        let Some(r) = c.state.services.get(sid) else { continue };
        let live =
            c.rt.get(sid)
                .is_some_and(|rt| rt.obs.liveness == Live::Alive || rt.fg.as_ref().is_some_and(|fg| fg.exited.borrow().is_none()));
        if live && r.instance.as_ref().and_then(|i| i.launch_args_digest.as_ref()) != Some(&digest) {
            return Err(conflict(sid));
        }
        if r.mode == Mode::Foreground && !live && r.instance.is_some() && c.rt.get(sid).is_none_or(|rt| rt.fg.is_none()) {
            return Err(conflict(sid));
        }
    }
    Ok(())
}

fn conflict(sid: &str) -> String {
    format!("service '{sid}' is already running with different or unverified runtime arguments; use 'dw service restart -s {sid}' to apply new arguments")
}

/// A repeated explicit start with matching arguments already satisfied its intent.
/// Avoid rerunning setup/cleanup for a launch that will not happen.
pub(super) fn running_noop(c: &Core, op: &Operation, sid: &str) -> Option<TargetResult> {
    if op.action != Action::Start {
        return None;
    }
    let requested = op.launch_args.requested.as_deref()?;
    let service = c.state.services.get(sid)?;
    let instance = service.instance.as_ref()?;
    if instance.launch_args_digest.as_ref() != Some(&LaunchArgs::digest(requested))
        || !svc::start_blockers(c, sid).is_empty()
        || !matches!(crate::platform::verify(instance.pid, &instance.os_identity), crate::platform::ProcLookup::Found(p) if !p.zombie)
        || c.rt.get(sid)?.obs.liveness != Live::Alive
    {
        return None;
    }
    Some(TargetResult {
        service_id: sid.into(),
        uid: service.uid.clone(),
        outcome: Some(Outcome::Success),
        action_result: Some("noop".into()),
        observed: Some("alive".into()),
        message: Some("already running with the requested runtime arguments".into()),
        ..Default::default()
    })
}
