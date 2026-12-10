//! Decode `sequences.<name>`: ordered multi-stage operations (0.7.0).
//!
//! A sequence is not a script. It fixes one target set for every stage, forbids nesting, and
//! caps the stage count so the construct cannot grow into a scheduler. Cross-references to
//! `actions` are validated here, which is why sequences are decoded after actions.

use super::diagnostics::Ctx;
use super::fields::Obj;
use crate::config::model::*;
use crate::config::yaml::NodeKind;

/// Built-in commands a bare `dw service <verb>` already owns. A sequence may not reuse
/// one of these names: the CLI routes built-ins first, so the declaration would be unreachable.
pub(super) const RESERVED_VERBS: &[&str] = &["start", "stop", "restart", "reload", "include", "exclude", "list", "plan", "deps", "help"];

pub(super) fn decode_sequence(
    cx: &mut Ctx,
    sid: &str,
    n: &crate::config::yaml::Node,
    actions: &std::collections::BTreeMap<String, ActionConfig>,
) -> Option<SequenceConfig> {
    let path = format!("sequences.{sid}");
    let o = Obj::new(cx, n, &path, &["stages", "pause_recovery", "on_stage_failure", "targets_from", "timeout"])?;

    // A sequence always takes the caller's targets: every stage must act on the same set, so a
    // static list adds nothing and would only create a second source of truth.
    if let Some(r) = o.str_opt(cx, "targets_from")
        && r != "runtime"
    {
        cx.err(
            "unsupported_capability",
            o.get("targets_from").map(|n| &n.loc),
            &o.p("targets_from"),
            "a sequence always derives its targets from the call; declare 'targets_from: runtime' or omit it",
        );
    }

    let on_stage_failure = match o.str_opt(cx, "on_stage_failure").as_deref() {
        None | Some("stop") => StageFailure::Stop,
        Some("continue") => StageFailure::Continue,
        Some(x) => {
            cx.err(
                "invalid_value",
                o.get("on_stage_failure").map(|n| &n.loc),
                &o.p("on_stage_failure"),
                format!("unknown on_stage_failure '{x}' (stop|continue)"),
            );
            StageFailure::Stop
        }
    };

    let mut stages = Vec::new();
    match o.get("stages") {
        None => {
            if !cx.partial {
                cx.err("missing_field", Some(&n.loc), &o.p("stages"), "a sequence needs at least one stage");
            }
        }
        Some(sn) => match &sn.kind {
            NodeKind::Seq(items) => {
                if items.is_empty() && !cx.partial {
                    cx.err("invalid_value", Some(&sn.loc), &o.p("stages"), "a sequence needs at least one stage");
                }
                if items.len() > MAX_SEQUENCE_STAGES {
                    cx.err(
                        "limit_exceeded",
                        Some(&sn.loc),
                        &o.p("stages"),
                        format!("a sequence allows at most {MAX_SEQUENCE_STAGES} stages (got {})", items.len()),
                    );
                }
                for (i, item) in items.iter().enumerate() {
                    let field = format!("{}[{i}]", o.p("stages"));
                    if let Some(stage) = decode_stage(cx, item, &field, actions) {
                        stages.push(stage);
                    }
                }
            }
            _ => cx.err("invalid_type", Some(&sn.loc), &o.p("stages"), "expected a list of stages"),
        },
    }

    Some(SequenceConfig {
        id: sid.to_string(),
        stages,
        pause_recovery: o.bool_or(cx, "pause_recovery", true),
        on_stage_failure,
        targets_from: TargetsFrom::Runtime,
        timeout: o.dur_or(cx, "timeout", 10 * 60_000, true),
    })
}

fn decode_stage(cx: &mut Ctx, n: &crate::config::yaml::Node, field: &str, actions: &std::collections::BTreeMap<String, ActionConfig>) -> Option<StageSpec> {
    let o = Obj::new(cx, n, field, &["task", "operation"])?;
    let task = o.str_opt(cx, "task");
    let operation = o.str_opt(cx, "operation");
    match (task, operation) {
        (Some(t), None) => {
            // A layer may refer to an action declared or completed in another layer. Resolve
            // references and parameter requirements only against the merged configuration.
            if !cx.partial {
                match actions.get(&t) {
                    None => cx.err(
                        "unknown_reference",
                        o.get("task").map(|n| &n.loc),
                        &o.p("task"),
                        format!("unknown action '{t}'; declare it under 'actions'"),
                    ),
                    Some(action) => {
                        let required: Vec<&str> = action.params.iter().filter(|(_, p)| p.required).map(|(name, _)| name.as_str()).collect();
                        if !required.is_empty() {
                            cx.err(
                                "unsupported_capability",
                                o.get("task").map(|n| &n.loc),
                                &o.p("task"),
                                format!(
                                    "action '{t}' requires parameters ({}); sequence stages do not accept parameters",
                                    required.join(", ")
                                ),
                            );
                        }
                    }
                }
            }
            Some(StageSpec::Task { task: t })
        }
        (None, Some(op)) => {
            let operation = match op.as_str() {
                "start" => SeqOperation::Start,
                "restart" => SeqOperation::Restart,
                other => {
                    cx.err(
                        "invalid_value",
                        o.get("operation").map(|n| &n.loc),
                        &o.p("operation"),
                        format!("unknown operation '{other}' (start|restart)"),
                    );
                    return None;
                }
            };
            Some(StageSpec::Operation { operation })
        }
        (Some(_), Some(_)) => {
            cx.err("invalid_value", Some(&n.loc), field, "a stage declares either 'task' or 'operation', not both");
            None
        }
        (None, None) => {
            cx.err("missing_field", Some(&n.loc), field, "a stage needs 'task' or 'operation'");
            None
        }
    }
}
