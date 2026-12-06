use super::types::*;

/// Reject duplicate keys anywhere in a JSON document (serde_json silently keeps the last).
pub(super) fn check_duplicate_keys(s: &str) -> Result<(), String> {
    use serde::de::{Deserializer, MapAccess, SeqAccess, Visitor};
    struct V;
    impl<'de> Visitor<'de> for V {
        type Value = ();
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("json")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<(), A::Error> {
            let mut seen = std::collections::HashSet::new();
            while let Some(k) = m.next_key::<String>()? {
                if !seen.insert(k.clone()) {
                    return Err(serde::de::Error::custom(format!("duplicate key '{k}'")));
                }
                m.next_value_seed(Seed)?;
            }
            Ok(())
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut s: A) -> Result<(), A::Error> {
            while s.next_element_seed(Seed)?.is_some() {}
            Ok(())
        }
        fn visit_bool<E>(self, _: bool) -> Result<(), E> {
            Ok(())
        }
        fn visit_i64<E>(self, _: i64) -> Result<(), E> {
            Ok(())
        }
        fn visit_u64<E>(self, _: u64) -> Result<(), E> {
            Ok(())
        }
        fn visit_f64<E>(self, _: f64) -> Result<(), E> {
            Ok(())
        }
        fn visit_str<E>(self, _: &str) -> Result<(), E> {
            Ok(())
        }
        fn visit_unit<E>(self) -> Result<(), E> {
            Ok(())
        }
    }
    struct Seed;
    impl<'de> serde::de::DeserializeSeed<'de> for Seed {
        type Value = ();
        fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
            d.deserialize_any(V)
        }
    }
    let mut de = serde_json::Deserializer::from_str(s);
    de.deserialize_any(V).map_err(|e| e.to_string())?;
    de.end().map_err(|e| e.to_string())
}

/// Parse and validate a structured response against the request it answers.
pub fn parse_response(stdout: &[u8], req: &Request) -> Result<Response, String> {
    if stdout.len() > MAX_RESPONSE_BYTES {
        return Err("response exceeds size limit".into());
    }
    if stdout.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Err("response must not start with a BOM".into());
    }
    let s = std::str::from_utf8(stdout).map_err(|_| "response is not UTF-8".to_string())?;
    let t = s.trim_end();
    if t.trim_start().len() != t.len() {
        return Err("unexpected output before the response object".into());
    }
    check_duplicate_keys(t)?;
    let raw: RawResponse = serde_json::from_str(t).map_err(|e| format!("invalid response: {e}"))?;
    if raw.protocol != PROTOCOL {
        return Err(format!("protocol mismatch '{}'", raw.protocol));
    }
    if raw.invocation_id != req.invocation_id
        || raw.project_id != req.project_id
        || raw.service_id != req.service_id
        || raw.service_uid != req.service_uid
        || raw.action != req.action
    {
        return Err("response identity echo does not match the request".into());
    }
    match raw.action_result {
        ActionResult::Success => {
            if raw.error.is_some() {
                return Err("success response must have error=null".into());
            }
            let d = raw.data.ok_or("success response requires data")?;
            let data = match req.action {
                ScriptAction::Inspect => {
                    let d: InspectData = serde_json::from_value(d).map_err(|e| format!("invalid inspect data: {e}"))?;
                    match (d.liveness, &d.instance) {
                        (Liveness::Alive | Liveness::Zombie, None) => return Err("alive/zombie requires instance".into()),
                        (Liveness::Absent | Liveness::Unknown, Some(_)) => return Err("absent/unknown requires instance=null".into()),
                        _ => {}
                    }
                    if d.reason_code.is_empty() || d.reason.is_empty() {
                        return Err("reason_code/reason must be non-empty".into());
                    }
                    if let Some(i) = &d.instance {
                        validate_instance(i)?;
                    }
                    ResponseData::Inspect(d)
                }
                ScriptAction::Check => {
                    let d: CheckData = serde_json::from_value(d).map_err(|e| format!("invalid check data: {e}"))?;
                    ResponseData::Check(d)
                }
                _ => {
                    let d: ActionData = serde_json::from_value(d).map_err(|e| format!("invalid action data: {e}"))?;
                    match req.action {
                        ScriptAction::Start | ScriptAction::Restart | ScriptAction::Reload if d.instance.is_none() => {
                            return Err("start/restart/reload success must report an instance".into());
                        }
                        ScriptAction::Stop | ScriptAction::ForceStop if d.instance.is_some() => return Err("stop success must report instance=null".into()),
                        _ => {}
                    }
                    ResponseData::Action(d)
                }
            };
            Ok(Response {
                action_result: raw.action_result,
                data,
                error: None,
            })
        }
        _ => {
            if raw.data.is_some() {
                return Err("non-success response must have data=null".into());
            }
            let e = raw.error.ok_or("non-success response requires error")?;
            if e.code.is_empty() || e.message.is_empty() {
                return Err("error code/message must be non-empty".into());
            }
            Ok(Response {
                action_result: raw.action_result,
                data: ResponseData::None,
                error: Some(e),
            })
        }
    }
}

fn validate_instance(i: &WireInstance) -> Result<(), String> {
    if i.instance_id.is_empty() || i.pid <= 0 {
        return Err("instance requires non-empty instance_id and positive pid".into());
    }
    let mut seen = std::collections::HashSet::new();
    for m in &i.members {
        if m.pid <= 0 || !seen.insert(m.pid) || m.pid == i.pid {
            return Err("invalid or duplicate member pid".into());
        }
    }
    Ok(())
}
