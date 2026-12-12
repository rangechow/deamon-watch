//! Process execution: the gate runner, gated spawns, finite (bounded) command execution.
//!
//! Every mutating external command is started through the gate runner: a minimal
//! synchronous mode of the same `dw` binary which waits on an inherited pipe for a single
//! release byte before `exec`-ing the declared command. The process (and its pid / birth
//! identity / process group) therefore exists before any business side effect, which lets
//! the manager persist the executor record and re-check fences before releasing it.

mod finite;
mod gate;
mod spawn;

pub(crate) use finite::run_readonly_cancellable;
pub use finite::{FiniteResult, LineSink, finish_finite, kill_group, run_readonly};
pub(crate) use gate::with_spawn_guard;
pub use gate::{ERR_FD, GATE_FD, GATE_SUBCOMMAND, GateHandle, Release, gate_main};
pub use spawn::{AttemptResult, GATE_EXE, Prepared, StdioMode, prepare, self_exe};
