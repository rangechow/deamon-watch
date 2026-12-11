//! Service-state notifications: synchronous event capture and bounded asynchronous delivery.
//!
//! These notifications are independent of lifecycle command steps and recovery admission.
//! Delivery history is run-local; restarting a manager re-evaluates confirmed current state.

mod dispatch;
mod model;
mod runner;

pub(crate) use dispatch::Dispatcher;
pub(crate) use runner::spawn;

#[cfg(test)]
mod tests;
