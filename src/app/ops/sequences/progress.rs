//! Durable sequence progress and outcome aggregation.

use crate::app::M;
use crate::config::{SeqOperation, StageFailure, StageSpec};
use crate::store::model::Outcome;
use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
pub(super) struct StageRecord {
    pub index: usize,
    pub kind: &'static str,
    pub name: String,
    pub outcome: Outcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl StageRecord {
    pub fn new(index: usize, stage: &StageSpec, outcome: Outcome, message: Option<String>) -> Self {
        let (kind, name) = stage_label(stage);
        Self {
            index,
            kind,
            name,
            outcome,
            message,
        }
    }
}

pub(super) fn stage_label(stage: &StageSpec) -> (&'static str, String) {
    match stage {
        StageSpec::Task { task } => ("task", task.clone()),
        StageSpec::Operation { operation } => (
            "operation",
            match operation {
                SeqOperation::Start => "start".into(),
                SeqOperation::Restart => "restart".into(),
            },
        ),
    }
}

pub(super) async fn persist_stages(m: &M, op_id: &str, stages: &[StageRecord]) -> Result<(), String> {
    let list = serde_json::to_value(stages).expect("stage records serialize");
    m.persist(move |c| {
        if let Some(o) = c.state.op_mut(op_id) {
            if !o.extra.is_object() {
                o.extra = serde_json::json!({});
            }
            let extra = o.extra.as_object_mut().unwrap();
            extra.insert("stages".into(), list);
            extra.remove("stage_running");
            extra.remove("stage_deadline_ms");
        }
    })
    .await
}

pub(super) fn aggregate(stages: &[StageRecord], policy: StageFailure) -> Outcome {
    let ran: Vec<Outcome> = stages.iter().map(|s| s.outcome).filter(|o| *o != Outcome::Skipped).collect();
    if ran.is_empty() {
        return Outcome::Failed;
    }
    if ran.iter().all(|o| *o == Outcome::Success) {
        return Outcome::Success;
    }
    if ran.contains(&Outcome::Unknown) {
        return Outcome::Unknown;
    }
    if ran.contains(&Outcome::Cancelled) {
        return Outcome::Cancelled;
    }
    if ran.contains(&Outcome::TimedOut) {
        return Outcome::TimedOut;
    }
    if policy == StageFailure::Continue && ran.contains(&Outcome::Success) {
        return Outcome::Partial;
    }
    Outcome::Failed
}

pub(super) fn detail(name: &str, stages: &[StageRecord]) -> String {
    let stages = stages
        .iter()
        .map(|s| {
            let outcome = serde_json::to_value(s.outcome).unwrap();
            format!("{}:{}={}", s.index, s.name, outcome.as_str().unwrap())
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!("sequence '{name}' [{stages}]")
}
