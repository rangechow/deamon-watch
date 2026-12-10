//! Operation admission, dependency planning, execution, cancellation and recovery controls.

mod admission;
mod completion;
mod control;
mod dag;
mod execution;
mod plan;
mod recovery;
mod sequences;
mod tasks;

pub use admission::{Admission, Internal, SubmitReq, admit, parse_action, submit};
pub use completion::{cancel, finalize};
pub(crate) use control::{interrupt_sequence_progress, record_cancellation, release_finished_task_pauses};
pub use execution::{run_op, spawn_op};
pub use plan::{PLAN_TTL_MS, StoredPlan, components, plan, plan_for, strong_groups, validate_plan};
pub use recovery::{recovery_control, release_suppression, reverify, spawn_reconsider, tool_concurrency_claim};
