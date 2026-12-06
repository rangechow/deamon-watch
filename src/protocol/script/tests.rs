use super::*;

fn req(action: ScriptAction) -> Request {
    Request {
        protocol: PROTOCOL.into(),
        invocation_id: "inv-1".into(),
        project_id: "p".into(),
        service_id: "db".into(),
        service_uid: "u1".into(),
        manager_run_id: "run-1".into(),
        operation_id: None,
        step_id: None,
        action,
        config_revision: "c".into(),
        intent_revision: "1".into(),
        deadline_at: "2026-01-01T00:00:00Z".into(),
        timeout_ms: 1000,
        expected_state: "observe".into(),
        expected_instance: None,
        params: Default::default(),
    }
}

const HDR: &str = r#""protocol":"dw-script-v1","invocation_id":"inv-1","project_id":"p","service_id":"db","service_uid":"u1""#;

#[test]
fn inspect_ok() {
    let s = format!(
        r#"{{{HDR},"action":"inspect","action_result":"success","data":{{"liveness":"absent","instance":null,"reason_code":"none","reason":"no pid","evidence":{{"source":"x","reference":"y"}}}},"error":null}}"#
    );
    let r = parse_response(s.as_bytes(), &req(ScriptAction::Inspect)).unwrap();
    assert!(matches!(
        r.data,
        ResponseData::Inspect(InspectData {
            liveness: Liveness::Absent,
            ..
        })
    ));
}

#[test]
fn strictness() {
    let ok = format!(r#"{{{HDR},"action":"stop","action_result":"success","data":{{"effect":"changed","instance":null}},"error":null}}"#);
    assert!(parse_response(ok.as_bytes(), &req(ScriptAction::Stop)).is_ok());
    // log prefix
    assert!(parse_response(format!("starting...\n{ok}").as_bytes(), &req(ScriptAction::Stop)).is_err());
    // two objects
    assert!(parse_response(format!("{ok}{ok}").as_bytes(), &req(ScriptAction::Stop)).is_err());
    // unknown field
    let unk = ok.replace(r#""error":null"#, r#""error":null,"x":1"#);
    assert!(parse_response(unk.as_bytes(), &req(ScriptAction::Stop)).is_err());
    // duplicate key
    let dup = ok.replace(r#""error":null"#, r#""error":null,"error":null"#);
    assert!(parse_response(dup.as_bytes(), &req(ScriptAction::Stop)).unwrap_err().contains("duplicate"));
    // wrong echo
    assert!(parse_response(ok.replace("inv-1", "inv-2").as_bytes(), &req(ScriptAction::Stop)).is_err());
    // failure with error
    let f = format!(r#"{{{HDR},"action":"stop","action_result":"failure","data":null,"error":{{"code":"action_failed","message":"m"}}}}"#);
    assert_eq!(
        parse_response(f.as_bytes(), &req(ScriptAction::Stop)).unwrap().action_result,
        ActionResult::Failure
    );
}
