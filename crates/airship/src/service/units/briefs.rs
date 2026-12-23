use super::*;
use airship_engine::{framework::Framework, units::brief};

fn failure(failure: airship_engine::framework::Failure) -> ErrorRecord {
    error(&failure.code, failure.message)
}

pub(in crate::service) fn compose(
    framework: &Framework,
    role: &str,
    spec: &Spec,
    context: &Value,
) -> Result<String, ErrorRecord> {
    if spec.runner.is_some() {
        brief::lane(framework, role, context).map(|lane| lane.system)
    } else {
        brief::compose(framework, role, &spec.role, context)
    }
    .map_err(failure)
}

pub(in crate::service) fn worktree_vars(spec: &Spec, vars: &mut Value) {
    if let Some(intent) = &spec.worktree {
        for (key, value) in [("branch", &intent.branch), ("base", &intent.base)] {
            if vars[key].as_str().is_none_or(str::is_empty) {
                vars[key] = json!(value);
            }
        }
    }
}

pub(in crate::service) fn context(
    service: &Service,
    framework: &Framework,
    spec: &Spec,
    name: &str,
) -> Result<Value, ErrorRecord> {
    let config = airship_engine::config::document::Document::load(&service.home)?.resolved(
        Some(&service.host),
        "",
        &service.home,
    )?;
    let mut context = brief::context(framework, &config, &service.host, &service.home);
    let kind = framework
        .roles
        .get(&spec.role)
        .map(|role| role.kind.as_str())
        .unwrap_or(&spec.role);
    let unit_dir = service.home.join("units").join(name);
    context["unit"] = json!({"name":name,"role":spec.role,"kind":kind,"runtime":spec.runtime,"dir":spec.cwd,"unit_dir":unit_dir,"handoff_path":unit_dir.join("handoff.md"),"parent":spec.parent,"caps":{"refresh":spec.capabilities.contains("refresh"),"inbox":spec.capabilities.contains("inbox"),"restart":spec.capabilities.contains("restart")}});
    context["ctx_limit"] = json!(spec.inputs.ctx_limit);
    context["runtime"][&spec.runtime] = json!(true);
    context["permission"] = json!({"mode":spec.permissions,"ask":spec.permissions=="ask","auto":spec.permissions=="auto","unattended":spec.permissions=="unattended"});
    context["vars"] = json!({});
    if let Some(runner) = &spec.runner {
        let saved = &runner.specification;
        context["unit"]["role"] = saved["role"].clone();
        context["ref"] = saved["ref"].clone();
        context["goal"] = json!(spec.launch.prompt.as_deref().unwrap_or_default());
        context["vars"] = json!({"title":saved["ref"],"branch":"","base":""});
        for key in ["vars", "repo", "settings"] {
            if !saved[key].is_null() {
                context[key] = saved[key].clone();
            }
        }
        worktree_vars(spec, &mut context["vars"]);
    }
    Ok(context)
}

pub(in crate::service) fn saved(
    service: &Service,
    framework: &Framework,
    spec: &Spec,
    name: &str,
) -> Result<String, ErrorRecord> {
    let context = context(service, framework, spec, name)?;
    let role = context["unit"]["role"].as_str().unwrap_or(&spec.role);
    compose(framework, role, spec, &context)
}
