//! Service-scoped values share one context pass, while identifiers and project data stay literal.

use super::{ConfigErrors, LoadOptions, load};
use crate::config::{CheckKind, CommandSpec, FrozenCandidate, Inspector};
use std::collections::BTreeMap;
use std::path::Path;

fn load_layers(dir: &Path, layers: &[&str]) -> Result<FrozenCandidate, ConfigErrors> {
    let files = layers
        .iter()
        .enumerate()
        .map(|(i, body)| {
            let path = dir.join(format!("{i}.yaml"));
            std::fs::write(&path, body).unwrap();
            path
        })
        .collect();
    load(&LoadOptions {
        files,
        base_env: BTreeMap::new(),
    })
}

fn assert_context(command: &CommandSpec, cwd: &Path, sid: &str) {
    assert_eq!(command.cwd, cwd);
    assert_eq!(command.env["CONTEXT"], sid);
}

#[test]
fn service_and_every_command_context_resolve_after_defaults_and_overrides() {
    let dir = tempfile::tempdir().unwrap();
    let config = r#"
schema_version: 2
project_id: service-context
env: {DW_SERVICE_ID: spoofed, INSTALL_ROOT: /data/home/user00/next}
defaults:
  mode: daemon
  daemon:
    inspect:
      command: [/bin/true]
      response: dw-script-v2
      cwd: 'inspect/${DW_SERVICE_ID}'
      env: {CONTEXT: '${DW_SERVICE_ID}'}
    start:
      command: [bash, '${INSTALL_ROOT}/${DW_SERVICE_ID}/script/admin.sh', start]
      response: exit_code
      cwd: '${INSTALL_ROOT}/${DW_SERVICE_ID}/script'
      env: {CONTEXT: '${DW_SERVICE_ID}'}
      before: [{command: [/bin/true], cwd: 'before/${DW_SERVICE_ID}', env: {CONTEXT: '${DW_SERVICE_ID}'}}]
      after_success: [{command: [/bin/true], cwd: 'success/${DW_SERVICE_ID}', env: {CONTEXT: '${DW_SERVICE_ID}'}}]
      after_failure: [{command: [/bin/true], cwd: 'failure/${DW_SERVICE_ID}', env: {CONTEXT: '${DW_SERVICE_ID}'}}]
      cleanup: [{command: [/bin/true], cwd: 'cleanup/${DW_SERVICE_ID}', env: {CONTEXT: '${DW_SERVICE_ID}'}}]
    stop: {command: [/bin/true], response: exit_code, cwd: 'stop/${DW_SERVICE_ID}', env: {CONTEXT: '${DW_SERVICE_ID}'}}
    force_stop: {command: [/bin/true], response: exit_code, cwd: 'force/${DW_SERVICE_ID}', env: {CONTEXT: '${DW_SERVICE_ID}'}}
    restart: {command: [/bin/true], response: exit_code, cwd: 'restart/${DW_SERVICE_ID}', env: {CONTEXT: '${DW_SERVICE_ID}'}}
    reload: {command: [/bin/true], response: exit_code, cwd: 'reload/${DW_SERVICE_ID}', env: {CONTEXT: '${DW_SERVICE_ID}'}}
  checks:
    hang:
      exec: {command: [/bin/true], response: dw-script-v2, cwd: 'check/${DW_SERVICE_ID}', env: {CONTEXT: '${DW_SERVICE_ID}'}}
  hooks:
    on_down: {command: [/bin/true], cwd: 'down/${DW_SERVICE_ID}', env: {CONTEXT: '${DW_SERVICE_ID}'}}
    on_up: {command: [/bin/true], cwd: 'up/${DW_SERVICE_ID}', env: {CONTEXT: '${DW_SERVICE_ID}'}}
    on_hang: {command: [/bin/true], cwd: 'hang/${DW_SERVICE_ID}', env: {CONTEXT: '${DW_SERVICE_ID}'}}
    on_recovery_exhausted: {command: [/bin/true], cwd: 'exhausted/${DW_SERVICE_ID}', env: {CONTEXT: '${DW_SERVICE_ID}'}}
services:
  scenesvr:
    cwd: 'work/${DW_SERVICE_ID}'
  zonesvr:
    cwd: 'work/${DW_SERVICE_ID}'
"#;
    let overlay = "services:\n  zonesvr:\n    daemon:\n      start: {cwd: '${INSTALL_ROOT}/override/${DW_SERVICE_ID}'}\n";
    let candidate = load_layers(dir.path(), &[config, overlay]).unwrap();
    for sid in ["scenesvr", "zonesvr"] {
        let service = &candidate.config.services[sid];
        let cwd = dir.path().join("work").join(sid);
        let daemon = service.daemon.as_ref().unwrap();
        let Inspector::Script { command } = &daemon.inspect else { panic!("script") };
        assert_context(command, &cwd.join("inspect").join(sid), sid);
        let start = daemon.start.as_ref().unwrap();
        let start_cwd = if sid == "zonesvr" {
            format!("/data/home/user00/next/override/{sid}")
        } else {
            format!("/data/home/user00/next/{sid}/script")
        };
        assert_context(start, Path::new(&start_cwd), sid);
        assert_eq!(start.argv[1], format!("/data/home/user00/next/{sid}/script/admin.sh"));
        for (steps, subdir) in [
            (&start.before, "before"),
            (&start.after_success, "success"),
            (&start.after_failure, "failure"),
            (&start.cleanup, "cleanup"),
        ] {
            assert_context(&steps[0], &cwd.join(subdir).join(sid), sid);
        }
        for (command, subdir) in [
            (&daemon.stop, "stop"),
            (&daemon.force_stop, "force"),
            (&daemon.restart, "restart"),
            (&daemon.reload, "reload"),
        ] {
            assert_context(command.as_ref().unwrap(), &cwd.join(subdir).join(sid), sid);
        }
        let CheckKind::Exec { command } = &service.hang_check.as_ref().unwrap().kind else {
            panic!("exec")
        };
        assert_context(command, &cwd.join("check").join(sid), sid);
        for (hook, subdir) in [
            (&service.hooks.on_down, "down"),
            (&service.hooks.on_up, "up"),
            (&service.hooks.on_hang, "hang"),
            (&service.hooks.on_recovery_exhausted, "exhausted"),
        ] {
            assert_context(&hook.as_ref().unwrap().command, &cwd.join(subdir).join(sid), sid);
        }
    }
    candidate.verify().unwrap();
    let restored: FrozenCandidate = serde_json::from_slice(&serde_json::to_vec(&candidate).unwrap()).unwrap();
    restored.verify().unwrap();
    assert_eq!(candidate.config, restored.config);
}

#[test]
fn service_environment_files_and_values_expand_once_with_quote_semantics() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("env")).unwrap();
    for sid in ["alpha", "beta"] {
        std::fs::write(
            dir.path().join(format!("env/{sid}.env")),
            "FILE_ID=${DW_SERVICE_ID}\nFILE_DIR=work/${DW_SERVICE_ID}\nESCAPED=$${DW_SERVICE_ID}\nSINGLE='${DW_SERVICE_ID}'\nINDIRECT=${PROJECT_LITERAL}\n",
        )
        .unwrap();
    }
    let config = r#"
schema_version: 2
project_id: environment-context
env: {DW_SERVICE_ID: spoofed, PROJECT_LITERAL: '$${DW_SERVICE_ID}'}
services:
  alpha:
    mode: foreground
    env_files: ['env/${DW_SERVICE_ID}.env']
    cwd: '${FILE_DIR}'
    env: {SERVICE_ID: '${DW_SERVICE_ID}', YAML_LITERAL: '$${DW_SERVICE_ID}'}
    foreground:
      run:
        command: [echo, '${INDIRECT}', '${DW_SERVICE_ID}']
        cwd: '${DW_SERVICE_ID}'
        env: {CONTEXT: '${DW_SERVICE_ID}', FROM_FILE: '${FILE_ID}'}
  beta:
    mode: foreground
    env_files: ['env/${DW_SERVICE_ID}.env']
    cwd: '${FILE_DIR}'
    foreground: {run: {command: [/bin/true]}}
"#;
    let candidate = load_layers(dir.path(), &[config]).unwrap();
    for sid in ["alpha", "beta"] {
        let run = &candidate.config.services[sid].foreground.as_ref().unwrap().run;
        for key in ["ESCAPED", "SINGLE", "INDIRECT", "PROJECT_LITERAL"] {
            assert_eq!(run.env[key], "${DW_SERVICE_ID}", "{sid}: {key}");
        }
        assert_eq!(run.env["FILE_ID"], sid);
        assert!(candidate.sources.iter().any(|s| s.path == dir.path().join(format!("env/{sid}.env"))));
    }
    let run = &candidate.config.services["alpha"].foreground.as_ref().unwrap().run;
    assert_eq!(run.cwd, dir.path().join("work/alpha/alpha"));
    assert_eq!(run.env["SERVICE_ID"], "alpha");
    assert_eq!(run.env["CONTEXT"], "alpha");
    assert_eq!(run.env["FROM_FILE"], "alpha");
    assert_eq!(run.env["YAML_LITERAL"], "${DW_SERVICE_ID}");
    assert_eq!(run.argv, ["echo", "${DW_SERVICE_ID}", "alpha"]);
    assert_eq!(
        candidate.config.services["beta"].foreground.as_ref().unwrap().run.cwd,
        dir.path().join("work/beta")
    );
}

#[test]
fn http_pid_and_service_text_values_bind_without_rewriting_keys_or_other_variables() {
    let dir = tempfile::tempdir().unwrap();
    let config = r#"
schema_version: 2
project_id: literal-context
env: {DW_SERVICE_ID: spoofed, HOST: localhost}
defaults:
  mode: daemon
  daemon:
    pid_file: {path: 'run/${DW_SERVICE_ID}.pid', expect_exe: '${DW_SERVICE_ID}'}
    start: {command: [/bin/true], response: exit_code}
    stop: {command: [/bin/true], response: exit_code}
  checks:
    hang:
      http:
        url: 'http://${HOST}/${DW_SERVICE_ID}/health'
        body_contains: '${DW_SERVICE_ID}:$${DW_SERVICE_ID}:${OTHER}:$${OTHER}:$$literal'
services:
  alpha:
    display_name: '${DW_SERVICE_ID} / $${DW_SERVICE_ID}'
    resource_key: '${DW_SERVICE_ID}:${OTHER}'
    depends_on: {beta: {coupling: after}}
    logs: [{id: '${DW_SERVICE_ID}', path: '${DW_SERVICE_ID}.log'}]
  beta:
    display_name: '$$literal ${OTHER}'
groups:
  all: [alpha, beta]
tools:
  shell: {command: [echo, '$${DW_SERVICE_ID}'], cwd: '$${DW_SERVICE_ID}'}
actions:
  work:
    targets: [alpha]
    steps: [{command: [echo, '$${DW_SERVICE_ID}'], cwd: '$${DW_SERVICE_ID}'}]
"#;
    let candidate = load_layers(dir.path(), &[config]).unwrap();
    let alpha = &candidate.config.services["alpha"];
    assert_eq!(alpha.display_name, "alpha / ${DW_SERVICE_ID}");
    assert_eq!(alpha.resource_key.as_deref(), Some("alpha:${OTHER}"));
    assert!(alpha.depends_on.contains_key("beta"));
    assert_eq!(alpha.logs[0].id, "${DW_SERVICE_ID}");
    assert_eq!(candidate.config.services["beta"].display_name, "$$literal ${OTHER}");
    for sid in ["alpha", "beta"] {
        let service = &candidate.config.services[sid];
        let Inspector::PidFile { path, expect_exe, .. } = &service.daemon.as_ref().unwrap().inspect else {
            panic!("PID file")
        };
        assert_eq!(path, &dir.path().join(format!("run/{sid}.pid")));
        assert_eq!(expect_exe.as_deref(), Some(sid));
        let CheckKind::Http { url, body_contains, .. } = &service.hang_check.as_ref().unwrap().kind else {
            panic!("HTTP")
        };
        assert_eq!(url, &format!("http://localhost/{sid}/health"));
        assert_eq!(
            body_contains.as_deref(),
            Some(format!("{sid}:${{DW_SERVICE_ID}}:${{OTHER}}:$${{OTHER}}:$$literal").as_str())
        );
    }
    assert_eq!(candidate.config.tools["shell"].cwd, dir.path().join("${DW_SERVICE_ID}"));
    assert_eq!(candidate.config.actions["work"].steps[0].cwd, dir.path().join("${DW_SERVICE_ID}"));
}

#[test]
fn context_paths_keep_escapes_and_do_not_rebind_environment_results() {
    let dir = tempfile::tempdir().unwrap();
    let config = r#"
schema_version: 2
project_id: escaped-context
env: {INDIRECT: '$${DW_SERVICE_ID}'}
services:
  worker:
    mode: foreground
    cwd: 'work/$${DW_SERVICE_ID}'
    foreground:
      run:
        command: [echo, '${DW_SERVICE_ID}']
        cwd: '${INDIRECT}/${DW_SERVICE_ID}/$${DW_SERVICE_ID}'
        env: {V: '${INDIRECT}/${DW_SERVICE_ID}/$${DW_SERVICE_ID}'}
      stop:
        command: [sh, -c, 'echo ${DW_SERVICE_ID} $$']
        literal_args: [2]
        cwd: '${DW_SERVICE_ID}'
"#;
    let candidate = load_layers(dir.path(), &[config]).unwrap();
    let fg = candidate.config.services["worker"].foreground.as_ref().unwrap();
    let cwd = dir.path().join("work/${DW_SERVICE_ID}");
    assert_eq!(fg.run.cwd, cwd.join("${DW_SERVICE_ID}/worker/${DW_SERVICE_ID}"));
    assert_eq!(fg.run.env["V"], "${DW_SERVICE_ID}/worker/${DW_SERVICE_ID}");
    assert_eq!(fg.stop.as_ref().unwrap().cwd, cwd.join("worker"));
    assert_eq!(fg.stop.as_ref().unwrap().argv[2], "echo ${DW_SERVICE_ID} $$");
}

#[test]
fn missing_environment_and_original_layer_errors_still_report_the_field() {
    let dir = tempfile::tempdir().unwrap();
    let base = "schema_version: 2\nproject_id: errors\nservices:\n  worker:\n    mode: foreground\n    foreground: {run: {command: [/bin/true], cwd: '${MISSING}/${DW_SERVICE_ID}'}}\n";
    let errors = load_layers(dir.path(), &[base]).unwrap_err();
    assert!(
        errors
            .0
            .iter()
            .any(|e| e.code == "missing_env" && e.field == "services.worker.foreground.run.cwd"),
        "{errors}"
    );
    let invalid = base.replace("'${MISSING}/${DW_SERVICE_ID}'", "false");
    let overlay = "services:\n  worker:\n    foreground:\n      run: {cwd: '${DW_SERVICE_ID}'}\n";
    let errors = load_layers(dir.path(), &[&invalid, overlay]).unwrap_err();
    assert!(
        errors
            .0
            .iter()
            .any(|e| e.code == "invalid_type" && e.field == "services.worker.foreground.run.cwd" && e.location.as_ref().is_some_and(|l| l.contains("0.yaml:"))),
        "{errors}"
    );
}
