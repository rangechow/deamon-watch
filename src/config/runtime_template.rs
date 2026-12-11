//! Typed runtime service bindings. Literal fragments are never rescanned.
use super::CommandSpec;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub(crate) enum Fragment {
    Literal(String),
    ServiceId,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RuntimeCommand {
    pub(crate) argv: BTreeMap<usize, Vec<Fragment>>,
    pub(crate) cwd: Option<Vec<Fragment>>,
    pub(crate) env: BTreeMap<String, Vec<Fragment>>,
}
fn fragments(s: &str, marker: &str) -> Vec<Fragment> {
    let mut out = vec![];
    for (i, part) in s.split(marker).enumerate() {
        if i > 0 {
            out.push(Fragment::ServiceId);
        }
        if !part.is_empty() {
            out.push(Fragment::Literal(part.into()));
        }
    }
    out
}
fn render(parts: &[Fragment], sid: &str) -> String {
    parts
        .iter()
        .map(|p| match p {
            Fragment::Literal(s) => s.as_str(),
            Fragment::ServiceId => sid,
        })
        .collect()
}
impl CommandSpec {
    pub(crate) fn capture_template(&mut self, marker: &str) {
        let mut template = RuntimeCommand {
            argv: BTreeMap::new(),
            cwd: None,
            env: BTreeMap::new(),
        };
        for (i, arg) in self.argv.iter_mut().enumerate() {
            if arg.contains(marker) {
                let parts = fragments(arg, marker);
                *arg = render(&parts, "${DW_SERVICE_ID}");
                template.argv.insert(i, parts);
            }
        }
        let cwd = self.cwd.to_string_lossy();
        if cwd.contains(marker) {
            let parts = fragments(&cwd, marker);
            self.cwd = render(&parts, "${DW_SERVICE_ID}").into();
            template.cwd = Some(parts);
        }
        for (key, value) in &mut self.env {
            if value.contains(marker) {
                let parts = fragments(value, marker);
                *value = render(&parts, "${DW_SERVICE_ID}");
                template.env.insert(key.clone(), parts);
            }
        }
        if !template.argv.is_empty() || template.cwd.is_some() || !template.env.is_empty() {
            self.runtime_template = Some(template);
        }
        for child in self
            .before
            .iter_mut()
            .chain(&mut self.after_success)
            .chain(&mut self.after_failure)
            .chain(&mut self.cleanup)
        {
            child.capture_template(marker);
        }
    }
    pub(crate) fn has_runtime_template(&self) -> bool {
        self.runtime_template.is_some()
            || self
                .before
                .iter()
                .chain(&self.after_success)
                .chain(&self.after_failure)
                .chain(&self.cleanup)
                .any(Self::has_runtime_template)
    }
    pub(crate) fn for_service(&self, sid: &str) -> Self {
        let mut command = self.clone();
        if let Some(t) = command.runtime_template.take() {
            for (i, parts) in t.argv {
                command.argv[i] = render(&parts, sid);
            }
            if let Some(parts) = t.cwd {
                command.cwd = render(&parts, sid).into();
            }
            for (key, parts) in t.env {
                command.env.insert(key, render(&parts, sid));
            }
        }
        for child in command
            .before
            .iter_mut()
            .chain(&mut command.after_success)
            .chain(&mut command.after_failure)
            .chain(&mut command.cleanup)
        {
            *child = child.for_service(sid);
        }
        command
    }
}
