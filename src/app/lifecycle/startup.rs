use super::deployment::{DeploymentRecord, Discovery, Paths, ensure_deployment, read_discovery};
use super::reconcile::{complete_handoff, reconcile};
use super::shutdown::begin_exit;
use crate::app::ops::{Internal, admit};
use crate::app::{BUILD_VERSION, Core, M, Manager, ManagerIdent, ServeOutcome, observe};
use crate::config::{self, LoadOptions};
use crate::platform::{self, FileLock};
use crate::store::model::*;
use crate::store::{LoadResult, Store};
use crate::util::{atomic_write, new_id, now_ms, now_rfc3339};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug)]
pub struct BootError {
    pub exit_code: i32,
    pub code: &'static str,
    pub message: String,
}

impl std::fmt::Display for BootError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.message, self.code)
    }
}

pub(super) fn berr(exit_code: i32, code: &'static str, message: impl Into<String>) -> BootError {
    BootError {
        exit_code,
        code,
        message: message.into(),
    }
}

#[derive(Clone, Debug, Default)]
pub struct Handoff {
    pub apply_op: String,
    pub nonce: String,
    /// Inherited lock fds (foreground exec handoff): (domain, deployment, project)
    pub lock_fds: Option<(i32, i32, i32)>,
}

#[derive(Clone, Debug)]
pub struct BootOpts {
    pub expected_project: Option<String>,
    pub files: Vec<PathBuf>,
    pub services: Option<Vec<String>>,
    pub launch_mode: LaunchMode,
    pub nonce: String,
    pub expected_digest: Option<String>,
    /// Load this frozen candidate from the project store instead of files.
    pub candidate: Option<String>,
    pub handoff: Option<Handoff>,
    pub handshake_fd: Option<i32>,
    pub origin: String,
    /// Deployment root override (embedded/test use); default: platform::deployment_root().
    pub root: Option<PathBuf>,
    /// Receives the manager handle once serving (embedded/test use).
    pub ready: Option<std::sync::mpsc::Sender<M>>,
}

fn handshake(fd: Option<i32>, v: &serde_json::Value) {
    let Some(fd) = fd else { return };
    let mut s = v.to_string();
    s.push('\n');
    unsafe {
        libc::write(fd, s.as_ptr() as *const libc::c_void, s.len());
        libc::close(fd);
    }
}

/// Bootstrap and serve until shutdown. Returns what `main` should do afterwards.
pub async fn serve(opts: BootOpts) -> Result<ServeOutcome, BootError> {
    let root = opts.root.clone().unwrap_or_else(|| platform::deployment_root().path);
    let paths = Paths::new(&root);
    let dep = match ensure_deployment(&paths) {
        Ok(d) => d,
        Err(e) => {
            handshake(opts.handshake_fd, &serde_json::json!({"ok": false, "code": e.code, "message": e.message}));
            return Err(e);
        }
    };
    let res = serve_inner(opts.clone(), paths, dep).await;
    if let Err(e) = &res {
        handshake(opts.handshake_fd, &serde_json::json!({"ok": false, "code": e.code, "message": e.message}));
    }
    res
}

async fn serve_inner(opts: BootOpts, paths: Paths, dep: DeploymentRecord) -> Result<ServeOutcome, BootError> {
    let inherited_domain = opts.handoff.as_ref().and_then(|h| h.lock_fds.map(|(fd, _, _)| fd));
    let domain = platform::DomainLease::acquire(&paths.root, inherited_domain)
        .map_err(|e| berr(8, "permission_denied", format!("cannot acquire machine/container manager lease: {e}")))?
        .ok_or_else(|| {
            berr(
                8,
                "manager_busy",
                "a manager already owns this machine/container; changing --root does not create another deployment domain",
            )
        })?;
    // 1. Deployment lease (or adopt inherited one).
    let dlock = match opts.handoff.as_ref().and_then(|h| h.lock_fds) {
        Some((_, dfd, _)) => FileLock::adopt(dfd, &paths.manager_lock()).map_err(|e| berr(6, "handoff_failed", format!("adopt deployment lock: {e}")))?,
        None => match FileLock::try_acquire(&paths.manager_lock()) {
            Ok(Some(l)) => l,
            Ok(None) => {
                let d = read_discovery(&paths);
                return Err(berr(
                    8,
                    "manager_busy",
                    match d {
                        Some(d) => format!(
                            "a manager is already running in this deployment (project '{}', run {}, pid {}, mode {:?})",
                            d.project_id, d.manager_run_id, d.pid, d.launch_mode
                        ),
                        None => "the deployment lock is held but no discovery record is published (manager starting, exiting or unreachable)".into(),
                    },
                ));
            }
            Err(e) => return Err(berr(8, "permission_denied", format!("{}: {e}", paths.manager_lock().display()))),
        },
    };
    // 2. Configuration.
    let candidate = match &opts.candidate {
        Some(digest) => {
            let pid = opts
                .expected_project
                .clone()
                .ok_or_else(|| berr(2, "invalid_request", "--project is required with a candidate"))?;
            let bytes =
                Store::read_config(&paths.project_dir(&pid), digest).map_err(|e| berr(2, "candidate_missing", format!("frozen candidate {digest}: {e}")))?;
            let c: crate::config::FrozenCandidate = serde_json::from_slice(&bytes).map_err(|e| berr(2, "candidate_corrupt", e.to_string()))?;
            c.verify().map_err(|e| berr(2, "candidate_corrupt", e))?;
            c
        }
        None => config::load(&LoadOptions::from_process_env(opts.files.clone())).map_err(|e| berr(2, "config_invalid", e.to_string()))?,
    };
    if let Some(d) = &opts.expected_digest
        && d != &candidate.candidate_digest
    {
        return Err(berr(2, "candidate_changed", "configuration changed between validation and start; retry"));
    }
    let project_id = candidate.config.project_id.clone();
    if let Some(p) = &opts.expected_project
        && p != &project_id
    {
        return Err(berr(
            2,
            "project_mismatch",
            format!("configuration declares project '{project_id}', expected '{p}'"),
        ));
    }
    // 3. Project lease.
    let state_dir = paths.project_dir(&project_id);
    Store::ensure_dirs(&state_dir).map_err(|e| berr(8, "permission_denied", format!("{}: {e}", state_dir.display())))?;
    let plock = match opts.handoff.as_ref().and_then(|h| h.lock_fds) {
        Some((_, _, pfd)) => {
            FileLock::adopt(pfd, &state_dir.join("project.lock")).map_err(|e| berr(6, "handoff_failed", format!("adopt project lock: {e}")))?
        }
        None => match FileLock::try_acquire(&state_dir.join("project.lock")) {
            Ok(Some(l)) => l,
            Ok(None) => return Err(berr(8, "project_busy", "project lock is held by another process")),
            Err(e) => return Err(berr(8, "permission_denied", e.to_string())),
        },
    };
    Store::sweep_temp(&state_dir);
    // publish the frozen candidate (content addressed)
    let cbytes = serde_json::to_vec(&candidate).unwrap();
    Store::publish_config(&state_dir, &candidate.candidate_digest, &cbytes).map_err(|e| berr(1, "storage_unavailable", format!("publish candidate: {e}")))?;
    // 4. State.
    let max_bytes = candidate.config.limits.max_state_bytes;
    let (store, state, revision, restricted) = match Store::load(&state_dir, &project_id) {
        LoadResult::New => {
            let (st, s) = Store::initialize(&state_dir, &dep.deployment_id, &project_id, max_bytes).map_err(|e| berr(1, "storage_unavailable", e))?;
            let r = st.revision();
            (Some(st), s, r, None)
        }
        LoadResult::Loaded { state, revision, .. } => {
            let st = Store::open(&state_dir, &project_id, &state.store_id, revision, max_bytes);
            (Some(st), *state, revision, None)
        }
        LoadResult::NeedsMigration { from, state, revision } => {
            // Upgrade before any business side effect, always keeping the old file.
            match Store::migrate(&state_dir, &project_id, from, &state, revision, max_bytes) {
                Ok(m) => {
                    eprintln!("[store] migrated state format {} → {} (backup {})", m.from, m.to, m.backup.display());
                    let st = Store::open(&state_dir, &project_id, &state.store_id, revision + 1, max_bytes);
                    (Some(st), *state, revision + 1, None)
                }
                Err(e) => (None, *state, revision, Some(format!("{}{e}", crate::app::RESTRICT_LOAD))),
            }
        }
        LoadResult::Restricted(r) => (
            None,
            State::new(&dep.deployment_id, &project_id, "unknown"),
            0,
            Some(format!("{}{r}", crate::app::RESTRICT_LOAD)),
        ),
    };
    let (writer_tx, writer_join) = match store {
        Some(st) => {
            let (tx, h) = crate::store::spawn_writer(st);
            (tx, Some(h))
        }
        None => {
            let (tx, _rx) = std::sync::mpsc::sync_channel(1);
            (tx, None)
        }
    };
    let _ = writer_join;
    let (fwd_tx, fwd_rx) = std::sync::mpsc::channel::<crate::store::CommitRequest>();
    {
        let wtx = writer_tx.clone();
        std::thread::Builder::new()
            .name("dw-store-fwd".into())
            .spawn(move || {
                while let Ok(r) = fwd_rx.recv() {
                    if wtx.send(r).is_err() {
                        break;
                    }
                }
            })
            .ok();
    }
    let run_id = new_id("run");
    let me = std::process::id() as i32;
    let ident = ManagerIdent {
        deployment_id: dep.deployment_id.clone(),
        deployment_scope: dep.scope.clone(),
        project_id: project_id.clone(),
        store_id: state.store_id.clone(),
        manager_run_id: run_id.clone(),
        launch_mode: opts.launch_mode,
        pid: me,
        process_identity: platform::self_identity(),
        build_version: BUILD_VERSION.into(),
        state_dir: state_dir.clone(),
        deployment_root: paths.root.clone(),
        read_socket: paths.read_sock(),
        control_socket: paths.control_sock(),
        uid: platform::current_uid(),
        started_ms: now_ms(),
    };
    let core = Core {
        bootstrapping: true,
        mutation_seq: 0,
        commits_in_flight: 0,
        snapshot_bytes: 0,
        cfg: Arc::new(candidate.config.clone()),
        candidate: Arc::new(candidate.clone()),
        state,
        rt: BTreeMap::new(),
        restricted: restricted.clone(),
        view_rev: 0,
        exiting: None,
        state_revision: revision,
    };
    let m = Manager::new(core, fwd_tx, ident, std::env::vars().collect());
    {
        // seed the snapshot-size estimate so the first admission already accounts for the
        // state that is on disk
        let bytes = serde_json::to_vec(&m.lock().state).map(|b| b.len() as u64).unwrap_or(0);
        m.lock().snapshot_bytes = bytes;
    }
    *m.lock_fds.lock().unwrap() = vec![domain.raw_fd(), dlock.raw_fd(), plock.raw_fd()];
    // durable copies of events, operation/action output and business output (rotated)
    match crate::output::disk::DiskSink::start(&state_dir.join("output"), &run_id, crate::output::disk::DiskLimits::default()) {
        Ok(sink) => m.logs.set_disk(sink, |id| id == "events" || id.starts_with("op:") || id.starts_with("svc:")),
        Err(e) => eprintln!("[output] cannot persist output under {}: {e}", state_dir.join("output").display()),
    }
    m.event(
        "manager",
        &format!("run {run_id} starting (mode {:?}, project {project_id}, pid {me})", opts.launch_mode),
    );
    // 5. New run + reconciliation (only with usable state).
    let mut initial_starts = vec![];
    if restricted.is_none() {
        initial_starts = reconcile(&m, &opts, &candidate).await.map_err(|e| berr(1, "storage_unavailable", e))?;
        super::tools::reconcile_tools(&m).await;
    } else {
        m.event("manager", &format!("RESTRICTED: {}", restricted.clone().unwrap_or_default()));
    }
    // 6. Serve API.
    std::fs::create_dir_all(paths.run_dir()).ok();
    for p in [paths.read_sock(), paths.control_sock()] {
        let _ = std::fs::remove_file(&p); // we hold the deployment lock: these are stale
    }
    let api = crate::api::start(m.clone()).await.map_err(|e| berr(7, "socket_error", e))?;
    // First inclusion is an initial start, even when recovery is explicitly disabled.
    // Bind control sockets first (a bind failure must not leave business processes),
    // but reserve initial claims before publishing discovery or starting observers.
    if restricted.is_none() && !initial_starts.is_empty() {
        let int = Internal {
            action: Action::Start,
            source: Source::Initial,
            targets: initial_starts.clone(),
            attempt: false,
            params: BTreeMap::new(),
            extra: serde_json::json!({"reason": "first inclusion"}),
        };
        let r = admit(&m, int, None, None, None).await;
        m.event("manager", &format!("initial start of {initial_starts:?}: {r:?}"));
    }
    m.lock().bootstrapping = false;
    let disc = Discovery {
        deployment_id: dep.deployment_id.clone(),
        deployment_scope: dep.scope.clone(),
        project_id: project_id.clone(),
        store_id: m.ident.store_id.clone(),
        manager_run_id: run_id.clone(),
        launch_mode: opts.launch_mode,
        pid: me,
        process_identity: m.ident.process_identity.clone(),
        read_socket: paths.read_sock(),
        control_socket: paths.control_sock(),
        build_version: BUILD_VERSION.into(),
        config_revision: candidate.config_revision.clone(),
        state_dir: state_dir.clone(),
        diagnostics: paths.diag_log(),
        published_at: now_rfc3339(),
    };
    atomic_write(&paths.discovery(), &serde_json::to_vec_pretty(&disc).unwrap(), 0o644).map_err(|e| berr(7, "discovery_error", e.to_string()))?;
    // 7. Background work.
    if restricted.is_none() {
        observe::spawn_watchers(&m);
        spawn_diag_rotation(&m);
        spawn_housekeeping(&m);
        spawn_storage_retry(&m);
        // complete config-apply handoff
        if let Some(h) = &opts.handoff {
            complete_handoff(&m, h).await;
        }
        let m2 = m.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            observe::reconsider_all(&m2).await;
        });
    }
    handshake(
        opts.handshake_fd,
        &serde_json::json!({"ok": true, "deployment_id": dep.deployment_id, "project_id": project_id, "manager_run_id": run_id, "nonce": opts.nonce, "pid": me, "launch_mode": opts.launch_mode, "restricted": restricted}),
    );
    if let Some(tx) = &opts.ready {
        let _ = tx.send(m.clone());
    }
    // 8. Signals → normal exit (not for embedded managers: the host owns its signals).
    if opts.ready.is_none() {
        spawn_signal_handler(&m);
    }
    m.shutdown.cancelled().await;
    m.event("manager", "shutting down: closing entry points");
    api.stop().await;
    let _ = std::fs::remove_file(paths.discovery());
    for p in [paths.read_sock(), paths.control_sock()] {
        let _ = std::fs::remove_file(&p);
    }
    // keep locks until the very end (or hand them to the exec successor)
    let outcome = m.outcome.lock().unwrap().take().unwrap_or(ServeOutcome::Exit(0));
    if let ServeOutcome::Exec { .. } = &outcome {
        std::mem::forget(domain);
        std::mem::forget(dlock);
        std::mem::forget(plock);
    } else {
        drop(dlock);
        drop(plock);
        drop(domain);
    }
    Ok(outcome)
}

fn spawn_signal_handler(m: &M) {
    let m = m.clone();
    tokio::spawn(async move {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).expect("sigterm");
        let mut int = signal(SignalKind::interrupt()).expect("sigint");
        let mut hup = signal(SignalKind::hangup()).expect("sighup");
        loop {
            let name = tokio::select! {
                _ = term.recv() => "SIGTERM",
                _ = int.recv() => "SIGINT",
                _ = hup.recv() => "SIGHUP",
            };
            let exiting = m.lock().exiting.clone();
            if let Some(op) = exiting {
                m.event("signal", &format!("{name}: exit {op} already in progress"));
                continue;
            }
            m.event("signal", &format!("{name}: starting normal manager exit"));
            if m.is_restricted().is_some() && m.lock().state.services.is_empty() {
                m.request_shutdown(ServeOutcome::Exit(0));
                return;
            }
            let r = begin_exit(&m, vec![], false, None, None).await;
            m.event("signal", &format!("exit request: {r:?}"));
        }
    });
}

/// Automatic retry of failed state commits with exponential backoff (1s … 30s).
fn spawn_storage_retry(m: &M) {
    let m = m.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = m.storage_retry_wake.notified() => {}
                _ = m.shutdown.cancelled() => return,
            }
            let mut delay = Duration::from_secs(1);
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {}
                    _ = m.shutdown.cancelled() => return,
                }
                let r = m.lock().restricted.clone();
                match r {
                    None => break,
                    Some(r) if !r.starts_with(crate::app::RESTRICT_STORAGE) || r.contains("writer stopped") => break,
                    _ => {}
                }
                match m.storage_retry().await {
                    Ok(_) => {
                        crate::app::ops::spawn_reconsider(m.clone());
                        break;
                    }
                    Err(e) => {
                        m.event(
                            "storage",
                            &format!(
                                "automatic commit retry failed: {e}; next retry in {}s",
                                (delay * 2).min(Duration::from_secs(30)).as_secs()
                            ),
                        );
                        delay = (delay * 2).min(Duration::from_secs(30));
                    }
                }
            }
        }
    });
}

/// Bound `manager.log` from the writer side only (TECHNICAL-DESIGN §13.4).
///
/// The manager's stdout/stderr are this file, so the manager itself is its writer. Checks
/// run on a timer; client queries, re-connections, TUI restarts and service operations never
/// reach this code, so they can never truncate anything another client is reading. A failed
/// rotation keeps the current file, records the failure and retries after a bounded delay
/// instead of stopping service management.
fn spawn_diag_rotation(m: &super::super::M) {
    let m = m.clone();
    tokio::spawn(async move {
        let limits = {
            let cfg = m.cfg();
            crate::output::DiagLimits {
                max_bytes: cfg.limits.manager_log_bytes,
                keep: cfg.limits.manager_log_keep as usize,
                retry_ms: 60_000,
            }
        };
        let path = m.ident.deployment_root.join("manager.log");
        loop {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(5)) => {}
                _ = m.shutdown.cancelled() => return,
            }
            let mut state = m.diag.lock().unwrap().clone();
            match crate::output::rotate_if_needed(&path, &limits, &mut state) {
                Ok(true) => {
                    *m.diag.lock().unwrap() = state;
                    m.event("diagnostics", &format!("manager.log rotated at {} bytes", limits.max_bytes));
                }
                Ok(false) => {}
                Err(e) => {
                    let changed = m.diag.lock().unwrap().last_error.as_deref() != Some(e.as_str());
                    *m.diag.lock().unwrap() = state;
                    if changed {
                        // Diagnostics only: the manager keeps running and keeps managing.
                        m.event("diagnostics", &format!("manager.log rotation failed (will retry): {e}"));
                    }
                }
            }
        }
    });
}

fn spawn_housekeeping(m: &M) {
    let m = m.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                _ = m.shutdown.cancelled() => return,
            }
            m.loop_progress_ms.store(now_ms(), std::sync::atomic::Ordering::Relaxed);
            m.sessions.lock().unwrap().expire();
            crate::app::lifecycle::tool_housekeeping(&m).await;
            m.prune_output_history();
        }
    });
}

/// Spawn `dw __serve <args>` detached with a handshake pipe; wait for its handshake.
pub fn spawn_detached_manager(args: &[&str], timeout: Duration) -> Result<serde_json::Value, String> {
    use std::io::Read;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::process::CommandExt;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut fds = [0i32; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    let (r, w) = (fds[0], fds[1]);
    platform::set_cloexec(r, true).map_err(|e| e.to_string())?;
    platform::set_cloexec(w, true).map_err(|e| e.to_string())?;
    let root = platform::deployment_root();
    let paths = Paths::new(&root.path);
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(paths.diag_log())
        .map_err(|e| format!("{}: {e}", paths.diag_log().display()))?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("__serve").args(args).arg("--handshake-fd").arg("3");
    cmd.stdin(std::process::Stdio::null())
        .stdout(log.try_clone().map_err(|e| e.to_string())?)
        .stderr(log);
    unsafe {
        cmd.pre_exec(move || {
            libc::setsid();
            if libc::dup2(w, 3) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            libc::signal(libc::SIGHUP, libc::SIG_IGN);
            Ok(())
        });
    }
    let child = cmd.spawn().map_err(|e| e.to_string())?;
    unsafe { libc::close(w) };
    let mut f = unsafe { std::fs::File::from_raw_fd(r) };
    let _ = f.as_raw_fd();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut s = String::new();
        let _ = f.read_to_string(&mut s);
        let _ = tx.send(s);
    });
    let pid = child.id();
    match rx.recv_timeout(timeout) {
        Ok(s) if !s.trim().is_empty() => {
            let v: serde_json::Value = serde_json::from_str(s.trim()).map_err(|e| format!("bad handshake: {e}"))?;
            if v["ok"] == true {
                Ok(v)
            } else {
                Err(format!(
                    "{} ({})",
                    v["message"].as_str().unwrap_or("start failed"),
                    v["code"].as_str().unwrap_or("")
                ))
            }
        }
        Ok(_) => Err(format!(
            "manager process {pid} exited before completing the startup handshake; see {}",
            paths.diag_log().display()
        )),
        Err(_) => Err(format!(
            "startup handshake timed out (manager pid {pid} may still be starting; check 'dw instances list')"
        )),
    }
}
