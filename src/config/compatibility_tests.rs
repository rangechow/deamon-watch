//! Fixed schema-1 wire data protects private storage from public field renaming.

use super::{FrozenCandidate, redacted};
use crate::store::model::{PendingCleanup, State};
use serde_json::Value;

fn legacy_fixture() -> Value {
    serde_json::from_str(include_str!("../../tests/fixtures/command-schema-v1.json")).unwrap()
}

#[test]
fn legacy_candidate_retains_its_wire_bytes_and_verified_digests() {
    // The fixture carries literal pre-migration field names and precomputed digests;
    // generating its expected digest from the current serializer would hide breakage.
    let fixture = legacy_fixture();
    let candidate: FrozenCandidate = serde_json::from_value(fixture["candidate"].clone()).unwrap();
    assert_eq!(candidate.config.schema_version, 1);
    candidate.verify().unwrap();
    assert_eq!(serde_json::to_value(&candidate).unwrap(), fixture["candidate"]);

    let public = redacted(&candidate.config);
    assert_eq!(public["tools"]["shell"]["command"][0], "/bin/sh");
    assert!(public["tools"]["shell"].get("argv").is_none());
    assert_eq!(public["actions"]["maintenance"]["steps"][0]["cleanup"][0]["command"][0], "/bin/sh");
    assert_eq!(public["tools"]["shell"]["env"]["TOKEN"], "***");
    assert_eq!(public["actions"]["maintenance"]["steps"][0]["cleanup"][0]["env"]["TOKEN"], "***");
    candidate.verify().unwrap();
}

#[test]
fn legacy_pending_cleanup_survives_state_roundtrip_with_its_command() {
    let fixture = legacy_fixture();
    let pending: PendingCleanup = serde_json::from_value(fixture["pending_cleanup"].clone()).unwrap();
    assert_eq!(pending.command.argv, ["/bin/sh", "-c", "printf legacy"]);
    assert_eq!(serde_json::to_value(&pending).unwrap(), fixture["pending_cleanup"]);
    let mut state = State::new("deployment", "legacy-commands", "store");
    state.pending_cleanups.push(pending.clone());
    let bytes = serde_json::to_vec(&state).unwrap();
    let restored: State = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(restored.pending_cleanups, [pending]);
}
