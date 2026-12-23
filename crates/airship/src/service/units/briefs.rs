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
    let mut context = context.clone();
    spec_workspace(&mut context, spec);
    if spec.runner.is_some() {
        brief::lane(framework, role, &context).map(|lane| lane.system)
    } else {
        brief::compose(framework, role, &spec.role, &context)
    }
    .map_err(failure)
}

fn spec_workspace(context: &mut Value, spec: &Spec) {
    let cwd = Path::new(&spec.cwd);
    let source = spec.worktree.as_ref().filter(|_| !cwd.exists());
    workspace(
        context,
        source.map_or(cwd, |intent| intent.source.as_path()),
    );
    context["unit"]["dir"] = json!(cwd);
}

pub(in crate::service) fn workspace(context: &mut Value, cwd: &Path) {
    context["unit"]["dir"] = json!(cwd);
    let mut repo = context["repo"].as_object().cloned().unwrap_or_default();
    if let Value::Object(discovered) = brief::repository(&executable("git"), cwd) {
        repo.extend(discovered);
    }
    context["repo"] = Value::Object(repo);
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
    spec_workspace(&mut context, spec);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_worktree_brief_uses_source_metadata() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "airship-worktree-brief-{}",
            airship_engine::units::new_launch_id()?
        ));
        std::fs::create_dir_all(&root)?;
        let source = root.join("widget");
        let destination = root.join("planned");
        let git = executable("git");
        airship_engine::units::plain::git(&git, &root, &["init", "-b", "trunk", "widget"])?;
        airship_engine::units::plain::git(
            &git,
            &source,
            &["remote", "add", "origin", "https://example.test/widget.git"],
        )?;
        airship_engine::units::plain::git(
            &git,
            &source,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/trunk",
            ],
        )?;
        let mut spec: Spec = serde_json::from_value(json!({
            "role":"orchestrator","runtime":"stub","cwd":destination,
            "permissions":"ask","framework":"default","tags":{},"capabilities":[],
            "oneshot":false,"launch":{"unit":"planner","cwd":destination,
                "unit_dir":root.join("unit"),"mode":"tui","permission":"ask",
                "allow":[],"extra_dirs":[],"env":{}}
        }))?;
        spec.worktree = Some(serde_json::from_value(json!({
            "source":source,"path":destination,"branch":"topic","base":"trunk",
            "git":git,"common":source.join(".git"),"common_identity":[0,0]
        }))?);
        let mut context = json!({"repo":{"name":"widget","default_branch":"trunk"}});
        spec_workspace(&mut context, &spec);
        assert!(!destination.exists());
        assert_eq!(context["repo"]["name"], "widget");
        assert_eq!(context["repo"]["default_branch"], "trunk");
        assert_eq!(context["unit"]["dir"], json!(destination));
        let mut loader = airship_engine::framework::Loader::new(&root);
        loader.bundled = airship_framework_default::RESOURCES
            .iter()
            .map(|resource| (resource.path, resource.bytes))
            .collect();
        loader.native_modes = airship_framework_default::NATIVE_MODES
            .iter()
            .copied()
            .collect();
        let framework = loader.active("default", &Value::Null);
        assert!(framework.failure.is_none(), "{:?}", framework.failure);
        let config = airship_engine::config::document::defaults("fixture")
            .map_err(|failure| std::io::Error::other(failure.message))?;
        let mut full_context = brief::context(&framework, &config, "fixture", &root);
        full_context["unit"]["dir"] = context["unit"]["dir"].clone();
        full_context["unit"]["name"] = json!("planner");
        full_context["repo"] = context["repo"].clone();
        context = full_context;
        context["host"]["label"] = json!("Fixture");
        let rendered = compose(&framework, "orchestrator", &spec, &context)
            .map_err(|failure| std::io::Error::other(failure.message))?;
        assert!(rendered.contains("orchestrator for widget on Fixture."));
        assert!(rendered.contains("merged PRs on trunk."));
        std::fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn bundled_brief_omits_unknown_values_and_formats_lists()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "airship-bundled-brief-{}",
            airship_engine::units::new_launch_id()?
        ));
        let mut loader = airship_engine::framework::Loader::new(&root);
        loader.native_modes = airship_framework_default::NATIVE_MODES
            .iter()
            .copied()
            .collect();
        loader.bundled = airship_framework_default::RESOURCES
            .iter()
            .map(|resource| (resource.path, resource.bytes))
            .collect();
        let framework = loader.active("default", &Value::Null);
        assert!(framework.failure.is_none(), "{:?}", framework.failure);
        let mut config = airship_engine::config::document::defaults("fixture")
            .map_err(|failure| std::io::Error::other(failure.message))?;
        config["hosts"]["fixture"] = json!({"label":"Fixture"});
        let mut input = brief::context(&framework, &config, "fixture", &root);
        input["unit"]["name"] = json!("chief");
        input["repo"] = json!({"name":"widget","default_branch":"trunk"});
        input["roles"] = json!([
            {"name":"build","summary":"Build work","default_tier":null},
            {"name":"review","summary":"Review work","default_tier":"careful"}
        ]);
        input["tiers"] = json!([
            {"name":"quick","use":"Small work","effort":{"one":"low","two":"low"},"options":[],"model":{}},
            {"name":"careful","use":"Hard work","effort":{"one":"low","two":"high"},"options":[],"model":{}}
        ]);
        let known = brief::compose(&framework, "orchestrator", "orchestrator", &input)?;
        assert!(known.contains("orchestrator for widget on Fixture."));
        assert!(known.contains("merged PRs on trunk."));
        assert!(known.contains("Build work.\n- airship lane review"));
        assert!(known.contains("Review work; tier careful."));
        assert!(known.contains("effort low\n- careful"));
        assert!(known.contains("effort one low, two high"));
        assert!(!known.contains("weight ."));
        assert!(!known.contains("tier ."));
        assert!(!known.contains("\n\n\n"));
        assert!(!known.contains("{{"));
        input["repo"] = json!({"name":null,"default_branch":null});
        let unknown = brief::compose(&framework, "orchestrator", "orchestrator", &input)?;
        assert!(unknown.contains("orchestrator on Fixture."));
        assert!(unknown.contains("merged PRs."));
        assert!(!unknown.contains("for sample"));
        input["repo"] = json!({"name":"widget","default_branch":null});
        let partial = brief::compose(&framework, "orchestrator", "orchestrator", &input)?;
        assert!(partial.contains("orchestrator for widget on Fixture."));
        assert!(partial.contains("merged PRs."));
        Ok(())
    }
}
