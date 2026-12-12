//! A private, immutable snapshot of the argument tail for a lifecycle operation.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LaunchArgs {
    /// Some([]) explicitly resets, None inherits each target's own saved arguments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub inherited: BTreeMap<String, Vec<String>>,
}

impl LaunchArgs {
    pub fn is_empty(&self) -> bool {
        self.requested.is_none() && self.inherited.is_empty()
    }

    pub fn for_service(&self, sid: &str) -> &[String] {
        self.requested
            .as_deref()
            .or_else(|| self.inherited.get(sid).map(Vec::as_slice))
            .unwrap_or_default()
    }

    pub fn digest(args: &[String]) -> String {
        crate::util::sha256_hex(&serde_json::to_vec(args).expect("string arguments serialize"))
    }
}
