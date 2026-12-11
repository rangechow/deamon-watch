//! Public configuration projection, separate from the private persisted representation.

use super::model::ProjectConfig;
use serde_json::Value;

/// Redacted effective config with `command` at each command declaration.
///
/// Walk only schema-defined positions: service/tool/action IDs, parameter names and
/// environment keys may themselves be `argv`, `command` or `env`.
pub fn redacted(cfg: &ProjectConfig) -> Value {
    let mut value = serde_json::to_value(cfg).expect("config serializes");
    if let Some(services) = value.get_mut("services").and_then(Value::as_object_mut) {
        for service in services.values_mut() {
            if let Some(foreground) = service.get_mut("foreground") {
                for key in ["run", "stop"] {
                    if let Some(command) = foreground.get_mut(key) {
                        project_command(command);
                    }
                }
            }
            if let Some(daemon) = service.get_mut("daemon") {
                if let Some(command) = daemon.pointer_mut("/inspect/command") {
                    project_command(command);
                }
                for key in ["start", "stop", "force_stop", "restart", "reload"] {
                    if let Some(command) = daemon.get_mut(key) {
                        project_command(command);
                    }
                }
            }
            if let Some(command) = service.pointer_mut("/hang_check/kind/command") {
                project_command(command);
            }
            if let Some(hooks) = service.get_mut("hooks").and_then(Value::as_object_mut) {
                for hook in hooks.values_mut() {
                    let Some(object) = hook.as_object_mut() else { continue };
                    if let Some(mut command) = object.remove("command") {
                        project_command(&mut command);
                        if let Some(fields) = command.as_object() {
                            object.extend(fields.iter().map(|(key, value)| (key.clone(), value.clone())));
                        }
                    }
                }
            }
        }
    }
    if let Some(tools) = value.get_mut("tools").and_then(Value::as_object_mut) {
        for tool in tools.values_mut() {
            project_command(tool);
        }
    }
    if let Some(actions) = value.get_mut("actions").and_then(Value::as_object_mut) {
        for action in actions.values_mut() {
            project_steps(action.get_mut("steps"));
            project_steps(action.get_mut("cleanup"));
        }
    }
    value
}

fn project_command(command: &mut Value) {
    let Some(object) = command.as_object_mut() else { return };
    if object.remove("runtime_template").is_some() {
        object.insert("runtime_binding".into(), Value::String("service_id".into()));
    }
    if let Some(args) = object.remove("argv") {
        object.insert("command".into(), args);
    }
    if let Some(env) = object.get_mut("env").and_then(Value::as_object_mut) {
        for value in env.values_mut() {
            *value = Value::String("***".into());
        }
    }
    for key in ["before", "after_success", "after_failure", "cleanup"] {
        project_steps(object.get_mut(key));
    }
}

fn project_steps(value: Option<&mut Value>) {
    if let Some(steps) = value.and_then(Value::as_array_mut) {
        for step in steps {
            project_command(step);
        }
    }
}
