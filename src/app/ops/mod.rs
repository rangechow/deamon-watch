//! Operation admission, dependency planning, execution, cancellation and recovery controls.

mod acceptance;
mod admission;
mod completion;
mod control;
mod dag;
mod drain;
mod execution;
mod history;
mod plan;
mod recovery;
mod reservation;
mod resume;
mod runtime_args;
mod sequences;
mod submission;
mod tasks;
mod verbs;
pub(crate) use drain::blocking_drain;
pub(crate) use history::protected_operations;
pub use verbs::catalog as verb_catalog;

pub(crate) use acceptance::PendingAdmissions;
pub(crate) use admission::reserve_exit;
pub use admission::{Admission, Internal, admit, parse_action};
pub use completion::{cancel, finalize};
pub(crate) use control::{interrupt_sequence_progress, record_cancellation, release_finished_task_pauses};
pub use execution::{run_op, spawn_op};
pub(crate) use plan::plan_for_args;
pub use plan::{PLAN_TTL_MS, StoredPlan, components, plan, plan_for, strong_groups, validate_plan};
pub use recovery::{recovery_control, release_suppression, reverify, spawn_reconsider, tool_concurrency_claim};
pub(crate) use runtime_args::{check_config, decode_request_args};
pub use submission::{SubmitReq, submit};
