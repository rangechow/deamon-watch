//! Resolve public names once against the manager's effective configuration.
use crate::{app::Core, config::ProjectConfig, store::model::Action};
use serde_json::{Value, json};

/// Include must be able to reach services outside the current management scope.
pub(super) fn resolve_service_targets(c: &Core, action: &Action, names: &[String]) -> Result<Vec<String>, String> {
    if *action == Action::Include {
        c.cfg.resolve_selection(names)
    } else {
        c.resolve_included_selection(names)
    }
}

pub fn resolve(cfg: &ProjectConfig, name: &str) -> Option<Action> {
    super::admission::parse_action(name).or_else(|| {
        if cfg.sequences.contains_key(name) {
            Some(Action::Sequence(name.into()))
        } else if cfg.actions.contains_key(name) {
            Some(Action::Task(name.into()))
        } else {
            None
        }
    })
}
pub fn catalog(cfg: &ProjectConfig) -> Vec<Value> {
    let mut out = vec![];
    for name in ["start", "stop", "restart", "reload", "include", "exclude"] {
        out.push(json!({"name":name,"action":name,"kind":"lifecycle","bare_available":true}));
    }
    for (name, action) in &cfg.actions {
        let available = ![
            "start",
            "stop",
            "restart",
            "reload",
            "include",
            "exclude",
            "list",
            "plan",
            "deps",
            "help",
            "stop_until_recovery",
            "recovery_reset",
        ]
        .contains(&name.as_str())
            && !["task:", "sequence:", "tool:"].iter().any(|prefix| name.starts_with(prefix));
        out.push(json!({"name":name,"action":format!("task:{name}"),"kind":"action","bare_available":available,"targets_from":action.targets_from,"params":action.params,"warning":if available {None} else {Some("use explicit task namespace; bare name is reserved")} }));
    }
    for name in cfg.sequences.keys() {
        out.push(json!({"name":name,"action":format!("sequence:{name}"),"kind":"sequence","bare_available":super::admission::parse_action(name).is_none(),"targets_from":"runtime"}));
    }
    out
}
