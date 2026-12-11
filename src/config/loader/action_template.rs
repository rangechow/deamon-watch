//! Compile action service references through the existing command decoder. The temporary
//! marker is collision-free across the input and environment, then replaced by typed parts.
use super::{
    command::{CmdKind, Steps, decode_command},
    diagnostics::Ctx,
    paths::Res,
    service_template::expand_command,
};
use crate::config::{CommandSpec, yaml::Node};
use std::{collections::BTreeMap, path::Path};

pub(super) fn decode(cx: &mut Ctx, node: &Node, field: &str, root: &Path, env: &BTreeMap<String, String>, res: &Res) -> Option<CommandSpec> {
    let input = format!("{node:?}{env:?}{}", root.display());
    let mut marker = "__DW_RUNTIME_SERVICE_ID__".to_string();
    while input.contains(&marker) {
        marker.push('_');
    }
    let mut node = node.clone();
    expand_command(&mut node, &marker);
    let mut command = decode_command(cx, &node, field, CmdKind::Plain, Steps::Allowed, root, env, res)?;
    command.capture_template(&marker);
    Some(command)
}

#[cfg(test)]
mod tests {
    use crate::config::{FrozenCandidate, LoadOptions, load};
    use std::collections::BTreeMap;
    #[test]
    fn target_templates_preserve_escapes_indirection_and_frozen_commands() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("dw.yaml");
        std::fs::write(
            &file,
            r#"schema_version: 2
project_id: templates
services:
  a: {mode: foreground, foreground: {run: {command: [/bin/true]}}}
  b: {mode: foreground, foreground: {run: {command: [/bin/true]}}}
actions:
  prep:
    targets_from: runtime
    steps:
      - command: ['./admin.sh', '${DW_SERVICE_ID}', '$${DW_SERVICE_ID}', '${INDIRECT}', '${DW_SERVICE_ID}']
        literal_args: [4]
        cwd: 'work/${DW_SERVICE_ID}'
        env: {ACTUAL: '${DW_SERVICE_ID}', LITERAL: '$${DW_SERVICE_ID}'}
        before: [{command: [echo, '${ACTUAL}', '${LITERAL}']}]
    cleanup: [{command: [/bin/true], cwd: 'cleanup/${DW_SERVICE_ID}'}]
"#,
        )
        .unwrap();
        let candidate = load(&LoadOptions {
            files: vec![file],
            base_env: BTreeMap::from([("INDIRECT".into(), "${DW_SERVICE_ID}".into()), ("DW_SERVICE_ID".into(), "spoof".into())]),
        })
        .unwrap();
        assert_eq!(candidate.format, 2);
        let frozen: FrozenCandidate = serde_json::from_slice(&serde_json::to_vec(&candidate).unwrap()).unwrap();
        frozen.verify().unwrap();
        for sid in ["a", "b"] {
            let command = frozen.config.actions["prep"].steps[0].for_service(sid);
            assert_eq!(command.cwd, dir.path().join(format!("work/{sid}")));
            assert_eq!(command.argv[0], dir.path().join(format!("work/{sid}/admin.sh")).to_str().unwrap());
            assert_eq!(&command.argv[1..], &[sid, "${DW_SERVICE_ID}", "${DW_SERVICE_ID}", "${DW_SERVICE_ID}"]);
            assert_eq!(command.env["ACTUAL"], sid);
            assert_eq!(command.env["LITERAL"], "${DW_SERVICE_ID}");
            assert_eq!(command.before[0].argv, ["echo", sid, "${DW_SERVICE_ID}"]);
            assert_eq!(command.before[0].cwd, dir.path());
            assert!(!command.has_runtime_template());
            assert_eq!(
                frozen.config.actions["prep"].cleanup[0].for_service(sid).cwd,
                dir.path().join(format!("cleanup/{sid}"))
            );
        }
        let view = crate::config::redacted(&candidate.config);
        assert!(view.to_string().contains("runtime_binding"));
        assert!(!view.to_string().contains("runtime_template"));
        assert_eq!(view["actions"]["prep"]["steps"][0]["env"]["ACTUAL"], "***");
    }
}
