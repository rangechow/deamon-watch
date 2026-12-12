//! Manager core: authoritative domain state, runtime observations, fences and persistence.
//!
//! Concurrency model (documented deviation from the "single coordinator task" wording):
//! the domain state lives in one `std::sync::Mutex<Core>` that is never held across an
//! `.await`. Every durable mutation is applied and its complete snapshot is enqueued to
//! the single store-writer thread while the lock is held, so commits are totally ordered;
//! callers then await the CommitAck *before* causing any external side effect. Gate
//! release (the linearisation point of an execution permit) happens inside the lock right
//! after re-checking fences, intents and cancellation.

pub mod budget;
mod commits;
pub mod hooks;
pub mod lifecycle;
mod manager;
pub mod observe;
pub mod ops;
mod resources;
pub mod sessions;
mod state;
mod state_hooks;
pub mod svc;
mod views;

pub use manager::{M, Manager, ManagerIdent, ServeOutcome, capacity_error_locked};
pub use resources::ProcessMetrics;
pub use state::{
    BUILD_VERSION, Core, ExitInfo, FgRuntime, HangState, HangStatus, Live, Observation, PROTOCOL_VERSION, RESTRICT_LOAD, RESTRICT_STORAGE, SvcRt,
    register_service,
};
pub use views::{ServiceView, op_view, service_views};
