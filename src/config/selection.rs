//! Resolve explicit services, groups and the built-in all-services selector.

use super::model::ProjectConfig;

impl ProjectConfig {
    /// Sidecars supplement only manager startup scope, never a service-control selection.
    pub fn with_sidecars(&self, mut selection: Vec<String>) -> Vec<String> {
        for service in self.ordered_services().filter(|service| service.sidecar) {
            if !selection.contains(&service.id) {
                selection.push(service.id.clone());
            }
        }
        selection
    }

    /// Resolve a selection of services and groups, preserving declared and call-site order.
    /// Duplicates are dropped on first occurrence. Unknown names and empty matches are errors;
    /// an empty selection is never "all". Without an explicit groups.all, @all and
    /// group:all select every service in declaration order.
    pub fn resolve_selection(&self, names: &[String]) -> Result<Vec<String>, String> {
        self.resolve_selection_with_all_filter(names, |_| true)
    }

    /// Scope only the built-in @all expansion. Explicit IDs and declared groups
    /// must still reach validation, even when mixed with @all.
    pub(crate) fn resolve_selection_with_all_filter(&self, names: &[String], include_in_all: impl Fn(&str) -> bool) -> Result<Vec<String>, String> {
        if names.is_empty() {
            return Err("empty selection".into());
        }
        let mut out: Vec<String> = Vec::new();
        let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        for n in names {
            if let Some(g) = n.strip_prefix('@').or_else(|| n.strip_prefix("group:")) {
                match self.groups.get(g) {
                    Some(gr) if !gr.members.is_empty() => {
                        for id in &gr.members {
                            if seen.insert(id.clone()) {
                                out.push(id.clone());
                            }
                        }
                    }
                    Some(_) => return Err(format!("group '{g}' is empty")),
                    None if g == "all" => {
                        if self.services.is_empty() {
                            return Err("selection '@all' is empty (no configured services)".into());
                        }
                        for service in self.ordered_services() {
                            if include_in_all(&service.id) && seen.insert(service.id.clone()) {
                                out.push(service.id.clone());
                            }
                        }
                    }
                    None => return Err(format!("unknown group '{g}'")),
                }
            } else if self.services.contains_key(n) {
                if seen.insert(n.clone()) {
                    out.push(n.clone());
                }
            } else if let Some(gr) = self.groups.get(n) {
                if gr.members.is_empty() {
                    return Err(format!("group '{n}' is empty"));
                }
                for id in &gr.members {
                    if seen.insert(id.clone()) {
                        out.push(id.clone());
                    }
                }
            } else {
                return Err(format!("unknown service or group '{n}'"));
            }
        }
        if out.is_empty() {
            return Err("selection '@all' is empty (no included services)".into());
        }
        Ok(out)
    }
}
