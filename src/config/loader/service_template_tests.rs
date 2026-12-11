use super::{LoadOptions, load};
use crate::config::{CheckKind, FrozenCandidate, Inspector};
use std::collections::BTreeMap;

fn candidate(layers: &[&str]) -> FrozenCandidate {
    let dir = tempfile::tempdir().unwrap();
    let files = layers
        .iter()
        .enumerate()
        .map(|(i, body)| {
            let path = dir.path().join(format!("{i}.yaml"));
            std::fs::write(&path, body).unwrap();
            path
        })
        .collect();
    load(&LoadOptions {
        files,
        base_env: BTreeMap::new(),
    })
    .unwrap()
}

const BASE: &str = r#"
schema_version: 2
project_id: templates
env: {DW_SERVICE_ID: environment, VALUE: '$${DW_SERVICE_ID}'}
defaults:
  mode: daemon
  daemon:
    inspect: {command: [inspect, '${DW_SERVICE_ID}'], response: dw-script-v2}
    start:
      command: [bash, '/data/home/user00/next/${DW_SERVICE_ID}/script/admin.sh', start]
      response: exit_code
      timeout: 150s
      before: [{command: [prepare, '${DW_SERVICE_ID}']}]
      after_success: [{command: [success, '${DW_SERVICE_ID}']}]
      after_failure: [{command: [failure, '${DW_SERVICE_ID}']}]
      cleanup: [{command: [cleanup, '${DW_SERVICE_ID}']}]
    stop: {command: [stop, '${DW_SERVICE_ID}'], response: exit_code}
    force_stop: {command: [force_stop, '${DW_SERVICE_ID}'], response: exit_code}
    restart: {command: [restart, '${DW_SERVICE_ID}'], response: exit_code}
    reload: {command: [reload, '${DW_SERVICE_ID}'], response: exit_code}
  checks:
    hang:
      exec: {command: [check, '${DW_SERVICE_ID}'], response: dw-script-v2}
services:
  zonesvr: {display_name: display-only}
  teamsvr: {}
tools:
  shell: {command: [echo, '$${DW_SERVICE_ID}']}
actions:
  maintain:
    targets_from: runtime
    steps: [{command: [echo, '$${DW_SERVICE_ID}']}]
"#;

#[test]
fn defaults_bind_to_each_service_before_config_is_frozen() {
    let c = candidate(&[BASE]);
    for sid in ["zonesvr", "teamsvr"] {
        let service = &c.config.services[sid];
        let daemon = service.daemon.as_ref().unwrap();
        assert_eq!(
            daemon.start.as_ref().unwrap().argv,
            ["bash", &format!("/data/home/user00/next/{sid}/script/admin.sh"), "start"]
        );
        let Inspector::Script { command } = &daemon.inspect else { panic!("script") };
        assert_eq!(command.argv[1], sid);
        for command in [&daemon.stop, &daemon.force_stop, &daemon.restart, &daemon.reload] {
            assert_eq!(command.as_ref().unwrap().argv[1], sid);
        }
        let start = daemon.start.as_ref().unwrap();
        for steps in [&start.before, &start.after_success, &start.after_failure, &start.cleanup] {
            assert_eq!(steps[0].argv[1], sid);
        }
        let CheckKind::Exec { command } = &service.hang_check.as_ref().unwrap().kind else {
            panic!("exec")
        };
        assert_eq!(command.argv[1], sid);
    }
    assert_eq!(c.config.tools["shell"].argv[1], "${DW_SERVICE_ID}");
    assert_eq!(c.config.actions["maintain"].steps[0].argv[1], "${DW_SERVICE_ID}");
    c.verify().unwrap();
    let restored: FrozenCandidate = serde_json::from_slice(&serde_json::to_vec(&c).unwrap()).unwrap();
    restored.verify().unwrap();
    assert_eq!(restored.config, c.config);
    let without_user_env = BASE.replace("env: {DW_SERVICE_ID: environment, VALUE: '$${DW_SERVICE_ID}'}\n", "");
    let c = candidate(&[&without_user_env]);
    assert_eq!(
        c.config.services["zonesvr"].daemon.as_ref().unwrap().start.as_ref().unwrap().argv[1],
        "/data/home/user00/next/zonesvr/script/admin.sh"
    );
}

#[test]
fn merged_literal_args_override_and_service_commands_take_precedence() {
    let over = r#"
services:
  zonesvr:
    daemon:
      start:
        command: [bash, '/custom/${DW_SERVICE_ID}/admin.sh', start]
        timeout: 260s
        before: []
  teamsvr:
    daemon:
      start:
        literal_args: [1]
        before: [{command: [echo, '${DW_SERVICE_ID}'], literal_args: [1]}]
"#;
    let c = candidate(&[BASE, over]);
    let start = c.config.services["zonesvr"].daemon.as_ref().unwrap().start.as_ref().unwrap();
    assert_eq!(start.argv[1], "/custom/zonesvr/admin.sh");
    assert_eq!(start.timeout.unwrap().0, 260_000);
    assert!(start.before.is_empty());
    let start = c.config.services["teamsvr"].daemon.as_ref().unwrap().start.as_ref().unwrap();
    assert_eq!(start.argv[1], "/data/home/user00/next/${DW_SERVICE_ID}/script/admin.sh");
    assert_eq!(start.before[0].argv[1], "${DW_SERVICE_ID}");
}

#[test]
fn service_context_environment_and_shell_bodies_have_distinct_meanings() {
    let body = r#"
schema_version: 2
project_id: escapes
env: {VALUE: '$${DW_SERVICE_ID}'}
services:
  worker-1:
    mode: foreground
    env: {DW_SERVICE_ID: spoofed, SERVER: service-env}
    foreground:
      run:
        command: [echo, '${DW_SERVICE_ID}', '${DW_SERVICE_ID}/${DW_SERVICE_ID}', '$${DW_SERVICE_ID}', '${SERVER}', '${VALUE}', '中文/${DW_SERVICE_ID}', '{SERVER}', '$DW_SERVICE_ID']
      stop:
        command: [sh, -c, 'echo "$DW_SERVICE_ID" "${DW_SERVICE_ID}"', '${DW_SERVICE_ID}']
        literal_args: [2]
"#;
    let c = candidate(&[body]);
    let fg = c.config.services["worker-1"].foreground.as_ref().unwrap();
    assert_eq!(
        fg.run.argv,
        [
            "echo",
            "worker-1",
            "worker-1/worker-1",
            "${DW_SERVICE_ID}",
            "service-env",
            "${DW_SERVICE_ID}",
            "中文/worker-1",
            "{SERVER}",
            "$DW_SERVICE_ID"
        ]
    );
    assert_eq!(
        fg.stop.as_ref().unwrap().argv,
        ["sh", "-c", "echo \"$DW_SERVICE_ID\" \"${DW_SERVICE_ID}\"", "worker-1"]
    );
    let c = candidate(&[&body.replace("command: [echo,", "command: ['./${DW_SERVICE_ID}/run',")]);
    assert!(c.config.services["worker-1"].foreground.as_ref().unwrap().run.argv[0].ends_with("/worker-1/run"));
}
