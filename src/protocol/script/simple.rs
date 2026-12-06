use super::{MAX_RESPONSE_BYTES, response::check_duplicate_keys};
use serde::{Deserialize, Serialize};

/// The complete v2 response. `pid` is required, but may be null.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SimpleResponse {
    pub ret_code: u8,
    pub message: String,
    pub pid: Option<i32>,
}

pub fn parse_simple_response(stdout: &[u8]) -> Result<SimpleResponse, String> {
    if stdout.len() > MAX_RESPONSE_BYTES {
        return Err("response exceeds size limit".into());
    }
    let s = std::str::from_utf8(stdout).map_err(|_| "response is not UTF-8")?;
    if !s.starts_with('{') {
        return Err("response must start with a JSON object".into());
    }
    check_duplicate_keys(s)?;
    let value: serde_json::Value = serde_json::from_str(s).map_err(|e| e.to_string())?;
    if value.get("pid").is_none() {
        return Err("missing field `pid` (use null when unavailable)".into());
    }
    let response: SimpleResponse = serde_json::from_value(value).map_err(|e| e.to_string())?;
    if response.ret_code > 2 {
        return Err("ret_code must be 0, 1 or 2".into());
    }
    if response.pid.is_some_and(|pid| pid <= 0) {
        return Err("pid must be a positive integer or null".into());
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_three_field_response() {
        for valid in [
            r#"{"ret_code":0,"message":"running","pid":123}"#,
            "{\"ret_code\":1,\"message\":\"stopped\",\"pid\":null}\n",
        ] {
            assert!(parse_simple_response(valid.as_bytes()).is_ok());
        }
        for invalid in [
            r#"{"ret_code":0,"message":"ok"}"#,
            r#"{"ret_code":3,"message":"bad","pid":null}"#,
            r#"{"ret_code":0,"message":"ok","pid":0}"#,
            r#"{"ret_code":0,"message":"ok","pid":-1}"#,
            r#"{"ret_code":0,"message":"ok","pid":"123"}"#,
            r#"{"ret_code":0,"message":"ok","pid":null,"extra":1}"#,
            r#"{"ret_code":0,"ret_code":1,"message":"ok","pid":null}"#,
            r#"{"ret_code":true,"message":"ok","pid":null}"#,
            r#"log {"ret_code":0,"message":"ok","pid":null}"#,
            r#"{"ret_code":0,"message":"ok","pid":null}{}"#,
        ] {
            assert!(parse_simple_response(invalid.as_bytes()).is_err(), "{invalid}");
        }
        assert!(parse_simple_response(&vec![b' '; MAX_RESPONSE_BYTES + 1]).is_err());
    }
}
