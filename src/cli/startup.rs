use super::args::{InternalServe, StartArgs};
use super::entry::{dur, rt};
use super::render::Out;
use crate::app::lifecycle::{self, BootOpts, Handoff};
use crate::client::{Client, ClientError};
use crate::store::model::LaunchMode;
use serde_json::{Value, json};
use std::time::Duration;

fn boot_and_serve(opts: BootOpts) -> i32 {
    let runtime = rt();
    let res = runtime.block_on(lifecycle::serve(opts));
    // Stop the runtime (joins worker threads) before a possible exec.
    runtime.shutdown_timeout(Duration::from_secs(5));
    match res {
        Ok(crate::app::ServeOutcome::Exit(c)) => c,
        Ok(crate::app::ServeOutcome::Exec { argv, keep_fds }) => exec_successor(argv, keep_fds),
        Err(e) => {
            eprintln!("dw: {e}");
            e.exit_code
        }
    }
}

/// Controlled exec handoff: keep PID and all three manager lease descriptors.
fn exec_successor(argv: Vec<String>, keep_fds: Vec<i32>) -> i32 {
    use std::ffi::CString;
    for fd in &keep_fds {
        if let Err(e) = crate::platform::set_cloexec(*fd, false) {
            eprintln!("dw: exec handoff failed preparing lock fds: {e}");
            return 6;
        }
    }
    let c_argv: Vec<CString> = argv.iter().map(|a| CString::new(a.as_str()).unwrap()).collect();
    let mut ptrs: Vec<*const libc::c_char> = c_argv.iter().map(|c| c.as_ptr()).collect();
    ptrs.push(std::ptr::null());
    unsafe {
        libc::execv(ptrs[0], ptrs.as_ptr());
    }
    let e = std::io::Error::last_os_error();
    for fd in &keep_fds {
        let _ = crate::platform::set_cloexec(*fd, true);
    }
    eprintln!("dw: exec handoff failed: {e}; the previous run has already stopped its foreground services. Start the manager again explicitly.");
    6
}

pub(super) fn cmd_run(a: StartArgs) -> i32 {
    // The deployment lease (in serve) is authoritative. A stale discovery file
    // after a crash must not block foreground startup, e.g. on systemd restart.
    let opts = BootOpts {
        expected_project: a.c.project.clone(),
        files: a.files.clone(),
        services: a.services.clone(),
        launch_mode: LaunchMode::Foreground,
        nonce: crate::util::random_hex128(),
        expected_digest: None,
        candidate: None,
        handoff: None,
        handshake_fd: None,
        origin: "run".into(),
        root: None,
        ready: None,
    };
    boot_and_serve(opts)
}

pub(super) fn cmd_internal_serve(a: InternalServe, successor: bool) -> i32 {
    let handoff = a.apply_op.clone().map(|op| Handoff {
        apply_op: op,
        nonce: a.nonce.clone().unwrap_or_default(),
        lock_fds: a.lock_fds.as_ref().and_then(|s| {
            let v: Vec<i32> = s.split(',').filter_map(|x| x.parse().ok()).collect();
            (v.len() == 3).then(|| (v[0], v[1], v[2]))
        }),
    });
    let mode = match a.launch_mode.as_deref() {
        Some("foreground") => LaunchMode::Foreground,
        _ => LaunchMode::Detached,
    };
    let opts = BootOpts {
        expected_project: a.project.clone(),
        files: a.files.clone(),
        services: a.services.clone(),
        launch_mode: mode,
        nonce: a.nonce.clone().unwrap_or_else(crate::util::random_hex128),
        expected_digest: a.digest.clone(),
        candidate: a.candidate.clone(),
        handoff,
        handshake_fd: a.handshake_fd,
        root: None,
        ready: None,
        origin: if successor {
            format!("apply:{}", a.apply_op.clone().unwrap_or_default())
        } else if a.apply_op.is_some() {
            "apply-helper".into()
        } else {
            "start".into()
        },
    };
    boot_and_serve(opts)
}

pub(super) fn cmd_start(a: StartArgs) -> i32 {
    let out = Out::new(&a.c);
    // validate locally first (no side effects)
    let cand = match crate::config::load(&crate::config::LoadOptions::from_process_env(a.files.clone())) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    if let Some(p) = &a.c.project
        && p != &cand.config.project_id
    {
        eprintln!("dw: configuration declares project '{}', not '{p}'", cand.config.project_id);
        return 2;
    }
    let selected = match a.services.as_deref() {
        Some(names) => match cand.config.resolve_selection(names) {
            Ok(ids) => Some(cand.config.with_sidecars(ids)),
            Err(error) => {
                eprintln!("dw: service selection: {error}");
                return 2;
            }
        },
        None => None,
    };
    // existing manager?
    match rt().block_on(Client::connect(None, false)) {
        Ok(cl) => {
            let h = &cl.hello;
            if h["project_id"] != cand.config.project_id.as_str() {
                eprintln!(
                    "dw: deployment is occupied by project '{}' (run {}); stop it explicitly before starting another project",
                    h["project_id"].as_str().unwrap_or(""),
                    h["manager_run_id"].as_str().unwrap_or("")
                );
                start_conflict(&out, "project_mismatch", h, &cand.config_revision, "stop the existing project explicitly");
                return 8;
            }
            if h["config_revision"] != cand.config_revision.as_str() {
                eprintln!(
                    "dw: a manager for project '{}' runs with a different effective configuration ({}); use 'dw config reload' for compatible changes or 'dw config apply' for manager replacement",
                    cand.config.project_id,
                    h["config_revision"].as_str().unwrap_or("")
                );
                start_conflict(
                    &out,
                    "config_mismatch",
                    h,
                    &cand.config_revision,
                    "dw config reload -f <files> --yes; use config apply if reload requires manager replacement",
                );
                return 8;
            }
            if let Some(sel) = &selected {
                let svc = rt().block_on(cl.get("/v1/services")).unwrap_or(Value::Null);
                let included: std::collections::BTreeSet<String> = svc["items"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter(|s| s["included"] == true)
                            .filter_map(|s| s["service_id"].as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();
                let want: std::collections::BTreeSet<String> = sel.iter().cloned().collect();
                if want != included {
                    eprintln!("dw: the explicit service scope {want:?} differs from the managed scope {included:?}; use 'dw service include/exclude'");
                    start_conflict(&out, "scope_mismatch", h, &cand.config_revision, "dw service include/exclude");
                    return 8;
                }
            }
            let v = json!({"output_version": 1, "outcome": "existing", "deployment_id": h["deployment_id"], "project_id": h["project_id"], "manager_run_id": h["manager_run_id"], "launch_mode": h["launch_mode"], "manager_status": h["manager_status"]});
            out.print(&v, |v| {
                format!(
                    "existing: manager run {} ({} mode) already manages project {} [{}]; nothing was started or changed",
                    v["manager_run_id"].as_str().unwrap_or(""),
                    v["launch_mode"].as_str().unwrap_or(""),
                    v["project_id"].as_str().unwrap_or(""),
                    v["manager_status"].as_str().unwrap_or("")
                )
            });
            return 0;
        }
        Err(ClientError::NotRunning(_)) => {}
        Err(e) => {
            eprintln!("dw: cannot determine the state of the existing manager: {e}");
            return e.exit_code();
        }
    }
    let nonce = crate::util::random_hex128();
    let mut args: Vec<String> = vec![
        "--nonce".into(),
        nonce.clone(),
        "--digest".into(),
        cand.candidate_digest.clone(),
        "--project".into(),
        cand.config.project_id.clone(),
    ];
    for f in &a.files {
        let abs = if f.is_absolute() {
            f.clone()
        } else {
            std::env::current_dir().unwrap().join(f)
        };
        args.push("-f".into());
        args.push(abs.display().to_string());
    }
    if let Some(s) = &a.services {
        args.push("--services".into());
        args.push(s.join(","));
    }
    let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    match lifecycle::spawn_detached_manager(&refs, dur(&a.timeout)) {
        Ok(v) => {
            if v["nonce"] != nonce.as_str() {
                eprintln!("dw: handshake nonce mismatch");
                return 6;
            }
            let o = json!({"output_version": 1, "outcome": "started", "deployment_id": v["deployment_id"], "project_id": v["project_id"], "manager_run_id": v["manager_run_id"], "launch_mode": "detached", "pid": v["pid"], "restricted": v["restricted"]});
            out.print(&o, |o| {
                format!(
                    "started: manager run {} (pid {}) for project {}{}",
                    o["manager_run_id"].as_str().unwrap_or(""),
                    o["pid"],
                    o["project_id"].as_str().unwrap_or(""),
                    if o["restricted"].is_null() {
                        String::new()
                    } else {
                        format!(" [RESTRICTED: {}]", o["restricted"].as_str().unwrap_or(""))
                    }
                )
            });
            0
        }
        Err(e) => {
            eprintln!("dw: start failed: {e}");
            if e.contains("busy") || e.contains("already") || e.contains("runtime_args_conflict") {
                8
            } else if e.contains("timed out") {
                6
            } else {
                1
            }
        }
    }
}

fn start_conflict(out: &Out, code: &str, hello: &Value, requested: &str, suggestion: &str) {
    if out.json {
        out.print(&json!({"output_version":1,"outcome":"error","items":[],"operation_id":null,"manager_run_id":hello["manager_run_id"],"current_config_revision":hello["config_revision"],"requested_config_revision":requested,"error":{"code":code,"message":suggestion}}), |_| String::new());
    }
}
