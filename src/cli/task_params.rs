//! Parameter values shared by the legacy task entry and custom service verbs.

use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

pub(super) fn load(params: Vec<(String, String)>, file: Option<&Path>) -> Result<BTreeMap<String, String>, String> {
    let mut values: BTreeMap<String, String> = params.into_iter().collect();
    if let Some(file) = file {
        let contents = std::fs::read(file)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<BTreeMap<String, Value>>(&bytes).ok())
            .ok_or_else(|| format!("cannot read params file {}", file.display()))?;
        for (key, value) in contents {
            values.insert(key, value.as_str().map(String::from).unwrap_or_else(|| value.to_string()));
        }
    }
    Ok(values)
}
