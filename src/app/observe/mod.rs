//! Service observation: replaceable watchers, foreground exit facts, business hang
//! checks, and automatic recovery decisions.

mod checks;
mod file_logs;
mod foreground;
mod hang;
mod recovery;
mod watchers;

pub use checks::{confirm_hang_recovery, fold_verdict};
pub(crate) use file_logs::sync_file_logs;
pub use foreground::on_foreground_exit;
pub(crate) use hang::{hang_admissible, hang_stop_allowed};
pub use recovery::{consider_recovery, reconsider, reconsider_all};
pub(crate) use watchers::drain_state_hooks;
pub use watchers::{Watchers, restart_watchers, spawn_watchers, stop_watchers};
