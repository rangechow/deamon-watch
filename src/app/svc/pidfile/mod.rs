//! PID-file locators: text/identity validation and bounded dynamic glob selection.

mod inspection;
mod pattern;

pub(super) use inspection::inspect_pidfile;
pub(super) use pattern::inspect_pid_glob;
