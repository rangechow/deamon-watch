use super::shutdown::begin_checked_exit;
use crate::app::M;
use crate::app::ops::Admission;
use crate::config::{self, LoadOptions, Mode};
use crate::store::Store;
use crate::store::model::*;
use std::path::PathBuf;

// Config apply (preview / submit)

pub fn preview_apply(m: &M, files: &[PathBuf]) -> Result<(crate::config::FrozenCandidate, serde_json::Value), (String, String)> {
    let cand = config::load(&LoadOptions {
        files: files.to_vec(),
        base_env: m.launch_env.clone(),
    })
    .map_err(|e| ("config_invalid".to_string(), e.to_string()))?;
    let c = m.lock();
    if cand.config.project_id != m.ident.project_id {
        return Err((
            "conflict".into(),
            format!(
                "candidate project '{}' differs from the running project '{}'; config apply cannot switch projects",
                cand.config.project_id, m.ident.project_id
            ),
        ));
    }
    crate::app::ops::check_config(&c.state, &cand.config).map_err(|msg| ("conflict".into(), msg))?;
    let mut interrupted = vec![];
    let mut kept = vec![];
    let mut removed = vec![];
    let mut mode_changed = vec![];
    for (sid, r) in &c.state.services {
        if !r.included {
            continue;
        }
        let old_fg = c.cfg.services.get(sid).map(|s| s.mode == Mode::Foreground).unwrap_or(false);
        if old_fg {
            interrupted.push(sid.clone());
        } else {
            kept.push(sid.clone());
        }
        match cand.config.services.get(sid) {
            None => removed.push(sid.clone()),
            Some(n) if Some(n.mode) != c.cfg.services.get(sid).map(|s| s.mode) => mode_changed.push(sid.clone()),
            _ => {}
        }
    }
    let new_not_included: Vec<_> = cand.config.services.keys().filter(|k| !c.state.services.contains_key(*k)).cloned().collect();
    let preview = serde_json::json!({
        "candidate_digest": cand.candidate_digest,
        "config_revision": cand.config_revision,
        "current_config_revision": c.candidate.config_revision,
        "unchanged": cand.config_revision == c.candidate.config_revision,
        "launch_mode": m.ident.launch_mode,
        "handoff_kind": if m.ident.launch_mode == LaunchMode::Foreground { "exec_replacement" } else { "process_exit" },
        "interrupted_foreground": interrupted,
        "kept_daemons": kept,
        "removed_services": removed,
        "mode_changed": mode_changed,
        "new_services_not_included": new_not_included,
        "sources": cand.sources,
        "note": "applying restarts the manager: all managed foreground services are stopped and restarted by the new run; daemons keep running",
    });
    Ok((cand, preview))
}

pub async fn submit_apply(m: &M, files: &[PathBuf], confirm_digest: &str, request_id: Option<String>) -> Result<Admission, (String, String)> {
    let (cand, _) = preview_apply(m, files)?;
    if cand.candidate_digest != confirm_digest {
        return Err(("stale_plan".into(), "candidate changed since preview; preview again".into()));
    }
    let bytes = serde_json::to_vec(&cand).unwrap();
    Store::publish_config(&m.ident.state_dir, &cand.candidate_digest, &bytes).map_err(|e| ("storage_unavailable".to_string(), e.to_string()))?;
    let apply = serde_json::json!({"candidate_digest": cand.candidate_digest, "config_revision": cand.config_revision, "old_run_id": m.ident.manager_run_id});
    Ok(begin_checked_exit(m, vec![], false, Some(apply), request_id, Some(&cand.config)).await)
}
