//! In-process configuration replacement. Control admission is fenced while observers
//! drain and the candidate reference commits; the public configuration changes after ACK.

use crate::app::{Core, HangState, M, observe};
use crate::config::{self, FrozenCandidate, LoadOptions, ProjectConfig};
use crate::store::model::ConfigRef;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;

type Error = (String, String);

fn load_candidate(m: &M, files: &[PathBuf]) -> Result<FrozenCandidate, Error> {
    config::load(&LoadOptions {
        files: files.to_vec(),
        base_env: m.launch_env.clone(),
    })
    .map_err(|e| ("config_invalid".into(), e.to_string()))
}

/// Resources allocated once at manager startup cannot silently retain old limits.
fn requires_restart(c: &Core, next: &ProjectConfig) -> Vec<String> {
    let old = &c.cfg;
    let mut reasons = vec![];
    if old.project_id != next.project_id {
        reasons.push("project_id cannot change within a manager run".into());
    }
    if old.root_dir != next.root_dir {
        reasons.push("root_dir requires config apply".into());
    }
    if old.frontend_sessions != next.frontend_sessions {
        reasons.push("frontend_sessions requires config apply".into());
    }
    if old.access != next.access {
        reasons.push("access requires config apply to reauthorize existing streaming connections".into());
    }
    macro_rules! fixed_limits {
        ($($field:ident),+ $(,)?) => { $(
            if old.limits.$field != next.limits.$field {
                reasons.push(concat!("limits.", stringify!($field), " requires config apply").into());
            }
        )+ };
    }
    fixed_limits!(
        log_history_bytes,
        log_history_records,
        max_line_bytes,
        max_operations_in_flight,
        max_sessions,
        check_concurrency,
        max_state_bytes,
        manager_log_bytes,
        manager_log_keep
    );
    for (sid, rec) in &c.state.services {
        let changed_mode = next.services.get(sid).is_some_and(|s| s.mode != rec.mode);
        if next.services.contains_key(sid) && !changed_mode {
            continue;
        }
        let retained = rec.included
            || rec.instance.is_some()
            || c.rt.get(sid).is_some_and(|rt| rt.fg.is_some())
            || c.state.safety_blocks.iter().any(|b| b.service_uid == rec.uid)
            || c.state.pending_cleanups.iter().any(|p| p.service_uid == rec.uid);
        if retained {
            reasons.push(format!("service '{sid}' cannot be removed or change mode while included or retaining an instance/cleanup responsibility; stop and exclude it first, or use config apply"));
        }
    }
    reasons
}

fn idle(c: &Core) -> Result<(), Error> {
    if let Some(reason) = &c.restricted {
        return Err(("manager_restricted".into(), reason.clone()));
    }
    if c.reloading || c.exiting.is_some() || c.bootstrapping {
        return Err(("conflict".into(), "manager is starting, exiting or reloading; retry afterwards".into()));
    }
    if c.state.operations.iter().any(|op| !op.is_terminal())
        || c.state.tasks.iter().any(|t| t.ended_ms.is_none() || t.status.contains("CleanupIncomplete"))
        || c.rt.values().any(|rt| rt.claim.as_ref().is_some_and(|owner| c.claim_active(owner)))
    {
        return Err((
            "conflict".into(),
            "configuration reload requires idle operations and tools; wait for them to finish".into(),
        ));
    }
    Ok(())
}

fn check(c: &Core, candidate: &FrozenCandidate) -> Result<(), Error> {
    crate::app::ops::check_config(&c.state, &candidate.config).map_err(|msg| ("conflict".into(), msg))?;
    let reasons = requires_restart(c, &candidate.config);
    if !reasons.is_empty() {
        return Err(("unsupported".into(), reasons.join("; ")));
    }
    Ok(())
}

pub fn preview_reload(m: &M, files: &[PathBuf]) -> Result<(FrozenCandidate, Value), Error> {
    let candidate = load_candidate(m, files)?;
    let c = m.lock();
    check(&c, &candidate)?;
    let new_services: Vec<_> = candidate
        .config
        .services
        .keys()
        .filter(|sid| !candidate.config.services[*sid].sidecar && !c.state.services.get(*sid).is_some_and(|r| r.included))
        .collect();
    let changed_services: Vec<_> = candidate
        .config
        .services
        .iter()
        .filter(|(sid, service)| c.cfg.services.get(*sid) != Some(*service))
        .map(|(sid, _)| sid)
        .collect();
    let sidecars = super::sidecars::reload_targets(&c, &candidate.config);
    let preview = json!({
        "candidate_digest": candidate.candidate_digest,
        "config_revision": candidate.config_revision,
        "current_config_revision": c.candidate.config_revision,
        "unchanged": candidate.config_revision == c.candidate.config_revision,
        "manager_run_id": m.ident.manager_run_id,
        "restarts_manager": false,
        "restarts_services": false,
        "changed_services": changed_services,
        "sidecars_to_activate": sidecars,
        "new_services_not_included": new_services,
        "log_fds": super::log_limits::preflight(&c, &candidate.config),
        "sources": candidate.sources,
        "note": "reload keeps the manager, sessions and service instances; new launch commands/environment apply on the next service start; new sidecars are included and initially started; other new services require explicit include",
    });
    Ok((candidate, preview))
}

pub async fn submit_reload(m: &M, files: &[PathBuf], confirm_digest: &str, expected_config_revision: &str) -> Result<Value, Error> {
    let (manager, files) = (m.clone(), files.to_vec());
    let candidate = super::config_io::blocking(move || load_candidate(&manager, &files)).await?;
    if candidate.candidate_digest != confirm_digest {
        return Err(("stale_plan".into(), "candidate changed since preview; preview again".into()));
    }
    let m = m.clone();
    let expected = expected_config_revision.to_string();
    // The transaction must finish even if an HTTP client disconnects or times out.
    tokio::spawn(async move { replace(&m, candidate, &expected).await })
        .await
        .map_err(|e| ("internal_error".into(), format!("reload worker failed: {e}")))?
}

async fn replace(m: &M, candidate: FrozenCandidate, expected: &str) -> Result<Value, Error> {
    let validate = |c: &Core, candidate: &FrozenCandidate| {
        if c.candidate.config_revision != expected {
            return Err(("stale_plan".into(), "running configuration changed since preview; preview again".into()));
        }
        idle(c)?;
        check(c, candidate)
    };
    validate(&m.lock(), &candidate)?;
    // The immutable file has no public effect until its reference commits.
    // Recheck everything after the unlocked write, including concurrent reloads.
    let candidate = super::config_io::publish(m, candidate).await?;
    m.hooks().point("reload_candidate_written").await;
    let log_fds = {
        let mut c = m.lock();
        validate(&c, &candidate)?;
        let log_fds = super::log_limits::preflight(&c, &candidate.config);
        c.reloading = true;
        m.touch(&mut c);
        log_fds
    };
    observe::stop_watchers(m).await;
    let sidecar_targets = {
        let c = m.lock();
        super::sidecars::reload_targets(&c, &candidate.config)
    };
    let mut result = commit_and_publish(m, candidate).await;
    if let Ok(value) = &mut result {
        if let Some(warning) = log_fds.warning
            && let Some(warnings) = value["warnings"].as_array_mut()
        {
            m.event("output", &warning);
            warnings.push(json!(warning));
        }
        let admission = super::sidecars::activate(m, &sidecar_targets).await;
        if let Some(crate::app::ops::Admission::Rejected { message, .. }) = &admission
            && let Some(warnings) = value["warnings"].as_array_mut()
        {
            warnings.push(json!(format!("configuration loaded; sidecar startup not admitted: {message}")));
        }
        value["sidecar_startup"] = serde_json::to_value(admission).unwrap();
    }
    // Both success and failure resume observation using the actual published config.
    observe::restart_watchers(m).await;
    {
        let mut c = m.lock();
        c.reloading = false;
        m.touch(&mut c);
    }
    let manager = m.clone();
    tokio::spawn(async move {
        observe::reconsider_all(&manager).await;
    });
    result
}

async fn commit_and_publish(m: &M, candidate: FrozenCandidate) -> Result<Value, Error> {
    let (old_ref, old_metadata, previous_sidecars) = {
        let c = m.lock();
        (
            c.state.current_config.clone(),
            c.state
                .services
                .iter()
                .map(|(sid, r)| (sid.clone(), r.budget.limit, r.mode))
                .collect::<Vec<_>>(),
            candidate
                .config
                .ordered_services()
                .filter(|s| s.sidecar && !c.state.services.get(&s.id).is_some_and(|r| r.included))
                .map(|s| (s.id.clone(), c.state.services.get(&s.id).cloned()))
                .collect::<Vec<_>>(),
        )
    };
    let committed = m
        .persist(|c| {
            c.state.current_config = Some(ConfigRef {
                candidate_digest: candidate.candidate_digest.clone(),
                config_revision: candidate.config_revision.clone(),
            });
            super::sidecars::include(c, &candidate.config);
            for (sid, rec) in &mut c.state.services {
                if let Some(service) = candidate.config.services.get(sid) {
                    rec.budget.limit = service.recovery.max_attempts;
                    if !rec.included && rec.instance.is_none() {
                        rec.mode = service.mode;
                    }
                }
            }
        })
        .await;
    if let Err(error) = committed {
        // Storage recovery is fenced by reloading until the old metadata is restored.
        // Keep concurrent facts (e.g. an unexpected process exit) and manual intent.
        let mut c = m.lock();
        c.state.current_config = old_ref;
        for (sid, old) in previous_sidecars {
            match old {
                Some(record) => {
                    c.state.services.insert(sid, record);
                }
                None => {
                    c.state.services.remove(&sid);
                }
            }
        }
        for (sid, limit, mode) in old_metadata {
            if let Some(rec) = c.state.services.get_mut(&sid) {
                rec.budget.limit = limit;
                rec.mode = mode;
            }
        }
        return Err(("storage_unavailable".into(), format!("reload was not published: {error}")));
    }
    let revision = candidate.config_revision.clone();
    let digest = candidate.candidate_digest.clone();
    {
        let mut c = m.lock();
        let old = c.cfg.clone();
        for (sid, service) in &candidate.config.services {
            if old.services.get(sid).map(|s| &s.hang_check) != Some(&service.hang_check) {
                let generation = c.rt.get(sid).and_then(|rt| rt.hang.as_ref()).map_or(0, |h| h.generation + 1);
                c.rt(sid).hang = service.hang_check.as_ref().map(|_| {
                    let mut state = HangState::new(true);
                    state.generation = generation;
                    state
                });
            }
        }
        c.cfg = Arc::new(candidate.config.clone());
        c.candidate = Arc::new(candidate);
        m.touch(&mut c);
    }
    let mut warnings = vec![];
    let paths = super::Paths::new(&m.ident.deployment_root);
    if let Some(mut discovery) = super::read_discovery(&paths) {
        discovery.config_revision = revision.clone();
        if let Err(error) = crate::util::atomic_write(&paths.discovery(), &serde_json::to_vec_pretty(&discovery).unwrap(), 0o644) {
            warnings.push(format!("configuration loaded, but discovery metadata refresh failed: {error}"));
        }
    }
    m.event("config", &format!("reloaded {revision} without restarting manager or service instances"));
    Ok(
        json!({"config_revision": revision, "candidate_digest": digest, "manager_run_id": m.ident.manager_run_id,
        "pid": m.ident.pid, "reloaded": true, "warnings": warnings}),
    )
}
