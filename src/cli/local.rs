//! Commands that inspect local configuration and state.

use super::args::{Common, DeploymentCmd, StateCmd};
use super::render::Out;
use crate::app::lifecycle::{self, Paths};
use serde_json::{Value, json};
use std::path::PathBuf;

pub(super) fn cmd_validate(files: &[PathBuf], c: &Common) -> i32 {
    let out = Out::new(c);
    match crate::config::load(&crate::config::LoadOptions::from_process_env(files.to_vec())) {
        Ok(cand) => {
            let warnings: Vec<_> = crate::app::ops::verb_catalog(&cand.config)
                .into_iter()
                .filter(|v| v["bare_available"] == false)
                .collect();
            if !out.json {
                for warning in &warnings {
                    eprintln!(
                        "warning: action {} is available as {}: {}",
                        warning["name"], warning["action"], warning["warning"]
                    );
                }
            }
            let v = json!({"warnings":warnings,"output_version": 1, "outcome": "valid", "project_id": cand.config.project_id, "config_revision": cand.config_revision, "candidate_digest": cand.candidate_digest, "services": cand.config.services.keys().collect::<Vec<_>>(), "sources": cand.sources});
            out.print(&v, |v| {
                format!(
                    "valid: project {} ({} services), config {}",
                    v["project_id"].as_str().unwrap_or(""),
                    v["services"].as_array().map(|a| a.len()).unwrap_or(0),
                    v["config_revision"].as_str().unwrap_or("")
                )
            });
            0
        }
        Err(e) => {
            if out.json {
                println!("{}", json!({"output_version": 1, "outcome": "invalid", "errors": e.0}));
            } else {
                eprintln!("{e}");
            }
            2
        }
    }
}

pub(super) fn cmd_deployment(d: DeploymentCmd) -> i32 {
    let root = crate::platform::deployment_root();
    let paths = Paths::new(&root.path);
    match d {
        DeploymentCmd::Init(c) => match lifecycle::init_deployment(&paths) {
            Ok(r) => {
                Out::new(&c.c).print(&json!({"deployment_root": root.path, "deployment": r}), |v| {
                    format!(
                        "deployment {} ready at {}",
                        v["deployment"]["deployment_id"].as_str().unwrap_or(""),
                        root.path.display()
                    )
                });
                0
            }
            Err(e) => {
                eprintln!("dw: cannot initialise deployment root {}: {e}", root.path.display());
                8
            }
        },
        DeploymentCmd::Show(c) => {
            let held = crate::platform::lock_held(&paths.manager_lock()).ok();
            let dep: Option<Value> = std::fs::read(paths.deployment()).ok().and_then(|b| serde_json::from_slice(&b).ok());
            Out::new(&c.c).print(&json!({"deployment_root": root.path, "source": root.source, "deployment": dep, "manager_lock_held": held, "discovery": lifecycle::read_discovery(&paths)}), |v| serde_json::to_string_pretty(v).unwrap());
            0
        }
    }
}

pub(super) fn cmd_state(s: StateCmd) -> i32 {
    use crate::store::Store;
    let root = crate::platform::deployment_root();
    let paths = Paths::new(&root.path);
    let project = match &s {
        StateCmd::Check { project, .. } | StateCmd::Restore { project, .. } | StateCmd::Reinit { project, .. } => project.clone(),
    };
    let dir = paths.project_dir(&project);
    if !dir.is_dir() {
        eprintln!("dw: no state directory for project '{project}' at {}", dir.display());
        return 2;
    }
    // Repair requires that no manager owns the deployment or the project.
    let _dl = match crate::platform::FileLock::try_acquire(&paths.manager_lock()) {
        Ok(Some(l)) => l,
        Ok(None) => {
            eprintln!("dw: a manager is running in this deployment; stop it first (state commands work offline only)");
            return 8;
        }
        Err(e) => {
            eprintln!("dw: {e}");
            return 8;
        }
    };
    let _pl = match crate::platform::FileLock::try_acquire(&dir.join("project.lock")) {
        Ok(Some(l)) => l,
        _ => {
            eprintln!("dw: project lock is held");
            return 8;
        }
    };
    let confirm = |yes: bool, what: &str| -> bool {
        if yes {
            return true;
        }
        if unsafe { libc::isatty(0) } != 1 {
            eprintln!("dw: {what} requires --yes");
            return false;
        }
        eprint!("{what}? [y/N] ");
        let mut l = String::new();
        let _ = std::io::stdin().read_line(&mut l);
        l.trim().eq_ignore_ascii_case("y")
    };
    match s {
        StateCmd::Check { format, .. } => {
            let r = Store::check(&dir, &project);
            if format == "json" {
                println!("{}", serde_json::to_string_pretty(&r).unwrap());
            } else {
                println!(
                    "state dir: {}\nstate.json: {}{}",
                    r.state_dir.display(),
                    r.state,
                    r.revision.map(|x| format!(" (revision {x})")).unwrap_or_default()
                );
                for b in &r.backups {
                    println!(
                        "  backup {} {} {}",
                        b.file,
                        if b.valid { "valid" } else { "INVALID" },
                        b.revision.map(|x| format!("revision {x}")).or(b.error.clone()).unwrap_or_default()
                    );
                }
                if !r.temp_files.is_empty() {
                    println!("  leftover temp files (never promoted): {:?}", r.temp_files);
                }
            }
            // "older format … migration pending" is a healthy state, not damage
            if r.state.starts_with("ok") || r.state.starts_with("new") || r.state.contains("migration pending") {
                0
            } else {
                1
            }
        }
        StateCmd::Restore { backup, yes, .. } => {
            eprintln!(
                "WARNING: restoring an older snapshot loses later control records (stop intents, budget usage, pending operations). Instances started after that snapshot will be re-verified by the next run, not trusted."
            );
            if !confirm(yes, &format!("restore {backup}")) {
                return 5;
            }
            match Store::restore_backup(&dir, &project, &backup) {
                Ok(m) => {
                    println!("{m}");
                    0
                }
                Err(e) => {
                    eprintln!("dw: {e}");
                    1
                }
            }
        }
        StateCmd::Reinit { yes, .. } => {
            eprintln!(
                "WARNING: all control state of '{project}' (service registrations, intents, budgets, suppressions, history) is discarded. Running daemons are re-adopted via inspect; foreground processes of old runs are NOT tracked anymore — stop them manually first."
            );
            if !confirm(yes, &format!("discard state of {project}")) {
                return 5;
            }
            match Store::reinit(&dir) {
                Ok(p) => {
                    println!("old state moved to {}", p.display());
                    0
                }
                Err(e) => {
                    eprintln!("dw: {e}");
                    1
                }
            }
        }
    }
}
