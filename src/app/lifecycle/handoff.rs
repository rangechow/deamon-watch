use super::deployment::Paths;
use super::startup::spawn_detached_manager;
use crate::app::M;
use crate::platform::{self, OsIdentity, ProcLookup};
use std::time::Duration;

pub(super) fn spawn_handoff_helper(m: &M, digest: &str, op_id: &str, nonce: &str) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;
    let exe = std::env::current_exe()?;
    let ident = serde_json::to_string(&m.ident.process_identity).unwrap_or_default();
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(m.ident.deployment_root.join("manager.log"))?;
    let mut cmd = std::process::Command::new(exe);
    cmd.args([
        "__handoff",
        "--project",
        &m.ident.project_id,
        "--candidate",
        digest,
        "--apply-op",
        op_id,
        "--nonce",
        nonce,
        "--old-pid",
        &m.ident.pid.to_string(),
        "--old-identity",
        &ident,
    ]);
    cmd.arg("--root").arg(&m.ident.deployment_root);
    cmd.stdin(std::process::Stdio::null()).stdout(log.try_clone()?).stderr(log);
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    crate::exec::with_spawn_guard(|| cmd.spawn())?;
    Ok(())
}

/// The detached handoff helper: wait for the old manager to really end, then start the
/// successor with the frozen candidate. It holds no locks and manages no business.
pub fn handoff_helper_main(project: &str, digest: &str, apply_op: &str, nonce: &str, old_pid: i32, old_ident: &str) -> i32 {
    let ident: Option<OsIdentity> = serde_json::from_str(old_ident).ok().flatten();
    let deadline = std::time::Instant::now() + Duration::from_secs(300);
    loop {
        let gone = match &ident {
            Some(id) => matches!(platform::verify(old_pid, id), ProcLookup::Absent),
            None => matches!(platform::proc_lookup(old_pid), ProcLookup::Absent),
        };
        if gone {
            break;
        }
        if std::time::Instant::now() > deadline {
            eprintln!("[handoff] old manager pid {old_pid} did not exit in time; not starting a successor");
            return 6;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    // exit receipt must exist
    let root = platform::deployment_root();
    let paths = Paths::new(&root.path);
    let has_receipt = std::fs::read_dir(paths.receipts())
        .map(|rd| {
            rd.flatten().any(|e| {
                std::fs::read(e.path())
                    .ok()
                    .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                    .map(|v| v["operation_id"] == apply_op)
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false);
    if !has_receipt {
        eprintln!("[handoff] no successful exit receipt for {apply_op}; not starting a successor");
        return 6;
    }
    match spawn_detached_manager(
        &["--project", project, "--candidate", digest, "--apply-op", apply_op, "--nonce", nonce],
        Duration::from_secs(60),
    ) {
        Ok(v) => {
            eprintln!("[handoff] successor started: {v}");
            0
        }
        Err(e) => {
            eprintln!("[handoff] successor failed: {e}");
            6
        }
    }
}
