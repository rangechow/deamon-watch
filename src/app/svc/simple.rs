//! Adapt the small v2 wire response to the existing internal observation types.

use crate::config::ResponseKind;
use crate::platform::{self, ProcInfo, ProcLookup};
use crate::protocol::script::*;

pub(super) fn instance_from_process(p: ProcInfo) -> WireInstance {
    let identity = serde_json::to_string(&p.identity).expect("OS identity serializes");
    WireInstance {
        instance_id: format!("pid-{}-{}", p.pid, &crate::util::sha256_hex(identity.as_bytes())[..12]),
        pid: p.pid,
        uid: p.uid,
        os_identity: p.identity,
        members: vec![],
    }
}

fn resolve(pid: Option<i32>) -> Result<(WireInstance, bool), String> {
    let pid = pid.ok_or("this result requires a business pid")?;
    match platform::proc_lookup(pid) {
        ProcLookup::Found(p) => {
            let zombie = p.zombie;
            Ok((instance_from_process(p), zombie))
        }
        ProcLookup::Absent => Err(format!("reported pid {pid} does not exist")),
        ProcLookup::Unknown(e) => Err(format!("pid {pid}: {e}")),
    }
}

pub(crate) fn parse_script_response(stdout: &[u8], req: &Request, kind: ResponseKind) -> Result<Response, String> {
    if kind != ResponseKind::DwScriptV2 {
        return parse_response(stdout, req);
    }
    let r = parse_simple_response(stdout)?;
    let evidence = Evidence {
        source: "script".into(),
        reference: req.invocation_id.clone(),
    };
    let reason_code = format!("ret_code_{}", r.ret_code);
    let data = match req.action {
        ScriptAction::Inspect => {
            let (liveness, instance) = match r.ret_code {
                0 => {
                    let (instance, zombie) = resolve(r.pid)?;
                    (if zombie { Liveness::Zombie } else { Liveness::Alive }, Some(instance))
                }
                code => {
                    if r.pid.is_some() {
                        return Err("absent/unknown inspect result requires pid=null".into());
                    }
                    (if code == 1 { Liveness::Absent } else { Liveness::Unknown }, None)
                }
            };
            ResponseData::Inspect(InspectData {
                liveness,
                instance,
                reason_code,
                reason: r.message,
                evidence,
            })
        }
        ScriptAction::Check => {
            let expected = req.expected_instance.as_ref().ok_or("check requires an expected instance")?;
            if r.pid != Some(expected.pid) && !(r.ret_code == 2 && r.pid.is_none()) {
                return Err("check pid does not match the expected instance".into());
            }
            match platform::verify(expected.pid, &expected.os_identity) {
                ProcLookup::Found(p) if !p.zombie && p.uid == expected.uid => {}
                _ => return Err("check instance changed, exited or could not be verified".into()),
            }
            ResponseData::Check(CheckData {
                verdict: match r.ret_code {
                    0 => Verdict::Pass,
                    1 => Verdict::Fail,
                    _ => Verdict::Unknown,
                },
                instance_id: expected.instance_id.clone(),
                os_identity: expected.os_identity.clone(),
                reason_code,
                reason: r.message,
                evidence,
            })
        }
        action => {
            if r.ret_code != 0 {
                return Ok(Response {
                    action_result: if r.ret_code == 1 { ActionResult::Failure } else { ActionResult::Unknown },
                    data: ResponseData::None,
                    error: Some(WireError {
                        code: reason_code,
                        message: r.message,
                    }),
                });
            }
            let instance = match action {
                ScriptAction::Stop | ScriptAction::ForceStop => {
                    if r.pid.is_some() {
                        return Err("successful stop requires pid=null".into());
                    }
                    None
                }
                _ => {
                    let (instance, zombie) = resolve(r.pid)?;
                    if zombie {
                        return Err("action reported a zombie process".into());
                    }
                    if action == ScriptAction::Reload {
                        let old = req.expected_instance.as_ref().ok_or("reload requires an expected instance")?;
                        if old.pid != instance.pid || old.os_identity != instance.os_identity || old.uid != instance.uid {
                            return Err("reload refers to a different instance".into());
                        }
                    }
                    Some(instance)
                }
            };
            ResponseData::Action(ActionData {
                effect: Effect::Unknown,
                instance,
            })
        }
    };
    Ok(Response {
        action_result: ActionResult::Success,
        data,
        error: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(action: ScriptAction) -> Request {
        let expected = match platform::proc_lookup(std::process::id() as i32) {
            ProcLookup::Found(p) => instance_from_process(p),
            _ => panic!("test process must exist"),
        };
        serde_json::from_value(serde_json::json!({
            "protocol": SIMPLE_PROTOCOL, "invocation_id": "inv", "project_id": "p",
            "service_id": "s", "service_uid": "uid", "manager_run_id": "run",
            "operation_id": null, "step_id": null, "action": action,
            "config_revision": "c", "intent_revision": "1", "deadline_at": "2026-12-05T00:00:00Z",
            "timeout_ms": 1000, "expected_state": "same_instance", "expected_instance": expected, "params": {}
        }))
        .unwrap()
    }

    fn parse(req: &Request, code: u8, pid: Option<i32>) -> Result<Response, String> {
        parse_script_response(
            &serde_json::to_vec(&SimpleResponse {
                ret_code: code,
                message: "test".into(),
                pid,
            })
            .unwrap(),
            req,
            ResponseKind::DwScriptV2,
        )
    }

    #[test]
    fn inspect_enriches_pid_and_enforces_state_shape() {
        let req = request(ScriptAction::Inspect);
        let pid = req.expected_instance.as_ref().unwrap().pid;
        let ResponseData::Inspect(data) = parse(&req, 0, Some(pid)).unwrap().data else {
            panic!()
        };
        assert_eq!(data.liveness, Liveness::Alive);
        assert_eq!(data.instance.unwrap(), req.expected_instance.clone().unwrap());
        let ResponseData::Inspect(data) = parse(&req, 1, None).unwrap().data else {
            panic!()
        };
        assert_eq!(data.liveness, Liveness::Absent);
        let ResponseData::Inspect(data) = parse(&req, 2, None).unwrap().data else {
            panic!()
        };
        assert_eq!(data.liveness, Liveness::Unknown);
        assert!(parse(&req, 0, None).is_err());
        assert!(parse(&req, 1, Some(pid)).is_err());
    }

    #[test]
    fn business_fail_is_successful_check_but_wrong_or_reused_pid_is_rejected() {
        let mut req = request(ScriptAction::Check);
        let pid = req.expected_instance.as_ref().unwrap().pid;
        let response = parse(&req, 1, Some(pid)).unwrap();
        assert_eq!(response.action_result, ActionResult::Success);
        let ResponseData::Check(data) = response.data else { panic!() };
        assert_eq!(data.verdict, Verdict::Fail);
        assert!(parse(&req, 0, Some(pid + 1)).is_err());
        assert!(parse(&req, 0, None).is_err());
        assert!(parse(&req, 2, None).is_ok());
        match &mut req.expected_instance.as_mut().unwrap().os_identity {
            platform::OsIdentity::Macos { start_sec, .. } => *start_sec = "0".into(),
            platform::OsIdentity::Linux { start_ticks, .. } => *start_ticks = "0".into(),
        }
        assert!(parse(&req, 0, Some(pid)).is_err());
    }

    #[test]
    fn management_results_keep_action_semantics() {
        let mut req = request(ScriptAction::Start);
        let pid = req.expected_instance.as_ref().unwrap().pid;
        assert!(parse(&req, 0, Some(pid)).is_ok());
        assert!(parse(&req, 0, None).is_err());
        assert_eq!(parse(&req, 1, None).unwrap().action_result, ActionResult::Failure);
        assert_eq!(parse(&req, 2, None).unwrap().action_result, ActionResult::Unknown);
        req.action = ScriptAction::Stop;
        assert!(parse(&req, 0, None).is_ok());
        assert!(parse(&req, 0, Some(pid)).is_err());
        req.action = ScriptAction::Reload;
        assert!(parse(&req, 0, Some(pid)).is_ok());
    }
}
