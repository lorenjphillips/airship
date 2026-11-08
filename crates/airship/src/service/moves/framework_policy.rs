use super::*;

pub(super) fn move_framework(
    service: &Service,
    saved: &airship_engine::units::Unit,
) -> Result<airship_engine::framework::Framework, ErrorRecord> {
    let raw = units::raw_config(&service.home)?;
    let mut loader = airship_engine::framework::Loader::new(&service.home);
    loader.native_modes = airship_framework_default::NATIVE_MODES
        .iter()
        .copied()
        .collect();
    loader.bundled = airship_framework_default::RESOURCES
        .iter()
        .map(|resource| (resource.path, resource.bytes))
        .collect();
    loader.setting_overrides = raw["framework_settings"].clone();
    let framework = loader.active(
        saved.spec.framework.split('@').next().unwrap_or("none"),
        &raw["framework_overrides"],
    );
    if framework.failure.is_some() {
        return Ok(loader.active("none", &Value::Null));
    }
    Ok(framework)
}

pub(super) fn move_policy(
    service: &Service,
    saved: &airship_engine::units::Unit,
) -> Result<(String, String), ErrorRecord> {
    let framework = move_framework(service, saved)?;
    let role = framework.roles.get(&saved.spec.role);
    let policy = role
        .and_then(|role| role.fields.get("on_move"))
        .and_then(Value::as_str)
        .unwrap_or(if saved.spec.runner.is_some() || saved.spec.oneshot {
            "restart"
        } else {
            "resume"
        });
    if !matches!(policy, "resume" | "restart" | "refuse") {
        return Err(error("preflight_failed", "invalid role move policy"));
    }
    let note = framework
        .read_text("/move/resume_note")
        .map_err(|e| error(&e.code, e.message))?
        .unwrap_or_default();
    let variables = json!({"unit":{"name":saved.name,"role":saved.spec.role},"host":{"id":service.host},"from":service.host});
    let note = airship_engine::framework::render(&note, &variables)
        .map_err(|e| error(&e.code, e.message))?;
    Ok((policy.into(), note))
}

pub(super) fn move_brief(
    service: &Service,
    saved: &airship_engine::units::Unit,
    spec: &airship_engine::units::Spec,
    name: &str,
) -> Result<String, ErrorRecord> {
    let framework = move_framework(service, saved)?;
    let raw = airship_engine::config::document::Document::load(&service.home)?.resolved(
        Some(&service.host),
        "",
        &service.home,
    )?;
    let mut context =
        airship_engine::units::brief::context(&framework, &raw, &service.host, &service.home);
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
    context["vars"] = spec
        .runner
        .as_ref()
        .map(|runner| runner.specification["vars"].clone())
        .unwrap_or_else(|| json!({}));
    airship_engine::units::brief::compose(&framework, &spec.role, kind, &context)
        .map_err(|e| error(&e.code, e.message))
}
