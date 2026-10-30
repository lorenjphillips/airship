use crate::{
    config::models::{self, Limit, Overrides, RuntimePolicy, Saved},
    units::Spec,
};
use airship_protocol::public::{ErrorRecord, Warning};
use serde_json::Value;

pub fn apply(
    config: &Value,
    host: &str,
    spec: &mut Spec,
    arguments: &Value,
) -> Result<Vec<Warning>, ErrorRecord> {
    let string = |key: &str| {
        arguments[key]
            .as_str()
            .filter(|value| !value.is_empty())
            .map(String::from)
    };
    let context = spec
        .inputs
        .ctx_limit_source
        .as_deref()
        .and_then(|source| source.strip_prefix("derived:"))
        .map(Limit::parse)
        .transpose()?
        .or(spec.inputs.ctx_limit.map(Limit::Tokens));
    let saved = Saved {
        model: spec.model.clone(),
        effort: spec.effort.clone(),
        model_source: spec
            .inputs
            .model_source
            .clone()
            .unwrap_or_else(|| "explicit".into()),
        effort_source: spec
            .inputs
            .effort_source
            .clone()
            .unwrap_or_else(|| "explicit".into()),
        context,
        context_source: spec.inputs.ctx_limit_source.clone(),
    };
    let overrides = Overrides {
        model: string("model"),
        effort: string("effort"),
        context: arguments
            .get("ctx_limit")
            .filter(|value| !value.is_null() && *value != "")
            .map(Limit::parse_value)
            .transpose()?,
        environment_context: None,
    };
    let model_changed = overrides
        .model
        .as_ref()
        .is_some_and(|model| Some(model) != spec.model.as_ref());
    let efforts: Vec<String> = config["models"][&spec.runtime]["efforts"]
        .as_array()
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_else(|| {
            vec![
                "minimal".into(),
                "low".into(),
                "medium".into(),
                "high".into(),
                "xhigh".into(),
                "max".into(),
            ]
        });
    let mut resolution = models::Request {
        config,
        host,
        runtime: &spec.runtime,
        role: &spec.role,
        tier: spec.tier.as_deref(),
        framework_tier: None,
        overrides: &overrides,
        saved: Some(&saved),
        moving: true,
        policy: RuntimePolicy {
            efforts: &efforts,
            default_percent: None,
            window: if model_changed {
                None
            } else {
                spec.inputs.ctx_window
            },
            window_source: if model_changed {
                "unknown"
            } else {
                spec.inputs.window_source.as_deref().unwrap_or("unknown")
            },
            ceiling: None,
            roster: &[],
        },
    }
    .resolve()?;
    if resolution.saved.model != saved.model && !model_changed {
        resolution = models::Request {
            config,
            host,
            runtime: &spec.runtime,
            role: &spec.role,
            tier: spec.tier.as_deref(),
            framework_tier: None,
            overrides: &overrides,
            saved: Some(&saved),
            moving: true,
            policy: RuntimePolicy {
                efforts: &efforts,
                default_percent: None,
                window: None,
                window_source: "unknown",
                ceiling: None,
                roster: &[],
            },
        }
        .resolve()?;
    }
    if overrides.context.is_none()
        && saved
            .context_source
            .as_deref()
            .is_some_and(|source| source == "explicit" || source == "environment")
        && let (Some(Limit::Tokens(original)), Some(window)) = (saved.context, resolution.window)
        && original > window
    {
        let mut failure =
            ErrorRecord::usage("carried explicit context exceeds the destination window");
        failure.code = "invalid_ctx_limit".into();
        failure.details = serde_json::json!({"min":50000,"max":window});
        return Err(failure);
    }
    let changed = resolution.saved.model != spec.model;
    spec.model = resolution.saved.model.clone();
    spec.effort = resolution.saved.effort.clone();
    spec.launch.model = spec.model.clone();
    spec.launch.effort = spec.effort.clone();
    spec.inputs.model_source = Some(resolution.saved.model_source);
    spec.inputs.effort_source = Some(resolution.saved.effort_source);
    spec.inputs.ctx_limit = resolution.context_limit;
    spec.inputs.ctx_window = resolution.window;
    spec.inputs.ctx_limit_source = resolution.saved.context_source;
    spec.inputs.window_source = Some(resolution.window_source);
    if changed {
        spec.launch.env.remove("AIRSHIP_OBSERVED_CONTEXT_WINDOW");
    }
    Ok(resolution.warnings)
}

pub fn continuation(
    source: &super::Record,
    cwd: &str,
    model: Option<&str>,
    deps: &[String],
) -> String {
    let old = &source.spec["unit"]["spec"];
    let args = &source.spec["request"]["arguments"];
    let mut lines = vec![format!(
        "Your session moved from {} to {}. Your work is intact; the source workspace was retained.",
        source.binding.source, source.binding.destination
    )];
    if old["cwd"].as_str() != Some(cwd) {
        lines.push(format!(
            "Paths changed: {} is now {cwd}.",
            old["cwd"].as_str().unwrap_or_default()
        ));
    }
    if args["when"] == "now" {
        lines.push("Your last turn was interrupted; re-run that step.".into());
    }
    if old["model"].as_str() != model {
        lines.push(format!(
            "The model is now {}.",
            model.unwrap_or("the destination default")
        ));
    }
    if let Some(leave) = args["leave"].as_array().filter(|leave| !leave.is_empty()) {
        lines.push(format!(
            "Items left on the source: {}.",
            leave
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    lines.extend(deps.iter().cloned());
    if let Some(note) = source.spec["resume_note"]
        .as_str()
        .filter(|note| !note.is_empty())
    {
        lines.push(note.into());
    }
    if let Some(note) = args["note"].as_str().filter(|note| !note.is_empty()) {
        lines.push(note.into());
    }
    if source.spec["orchestrator"] == true {
        lines.push("Your lanes did not move; your open decisions moved with you.".into());
    }
    lines.push("Continue the previous task.".into());
    lines.join("\n")
}

pub fn remap(value: &mut Value, from: &str, to: &str) {
    if from.is_empty() || from == to {
        return;
    }
    match value {
        Value::String(value) => {
            if value == from
                || value
                    .strip_prefix(from)
                    .is_some_and(|suffix| suffix.starts_with('/'))
            {
                *value = format!("{to}{}", &value[from.len()..]);
            }
        }
        Value::Array(values) => {
            for value in values {
                remap(value, from, to);
            }
        }
        Value::Object(values) => {
            for value in values.values_mut() {
                remap(value, from, to);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn path_mapping_respects_component_boundaries() {
        let mut value = serde_json::json!({"argv":["/source/work/run","/source/workbench","--flag"],"cwd":"/source/work"});
        remap(&mut value, "/source/work", "/destination/work");
        assert_eq!(value["argv"][0], "/destination/work/run");
        assert_eq!(value["argv"][1], "/source/workbench");
        assert_eq!(value["cwd"], "/destination/work");
    }
}

pub fn leaves(value: &Value) -> std::collections::BTreeSet<String> {
    match value {
        Value::String(value) => value
            .split(',')
            .filter(|value| !value.is_empty())
            .map(String::from)
            .collect(),
        Value::Array(values) => values.iter().flat_map(leaves).collect(),
        _ => Default::default(),
    }
}
