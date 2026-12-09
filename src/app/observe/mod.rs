//! Service observation: replaceable watchers, foreground exit facts, business hang
//! checks, and automatic recovery decisions.

mod checks;
mod foreground;
mod recovery;
mod watchers;

pub use checks::{confirm_hang_recovery, fold_verdict};
pub use foreground::on_foreground_exit;
pub use recovery::{consider_recovery, reconsider, reconsider_all};
pub use watchers::{Watchers, restart_watchers, spawn_watchers, stop_watchers};
