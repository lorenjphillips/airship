use super::*;
use airship_engine::{
    config::{
        document::Document,
        tiers::valid_name,
        write::{Action, Edit},
    },
    framework::commands,
    runtimes::{Runtime, accounts::Registry, providers, signin},
    units::Launcher,
};
use airship_protocol::tiers::TierOption;
use std::collections::BTreeMap;

pub(super) fn edit(invocation: &Invocation) -> Result<Edit, ErrorRecord> {
    let (section, name, value) = if invocation.command == CommandId::TiersRole {
        (
            "role_tiers",
            text(invocation, "role"),
            invocation.arguments.get("tier").cloned(),
        )
    } else {
        let value = invocation
            .arguments
            .get("definition")
            .and_then(Value::as_str)
            .map(serde_json::from_str)
            .transpose()
            .map_err(|e| error("invalid_value", format!("invalid tier JSON: {e}")))?;
        ("tiers", text(invocation, "name"), value)
    };
    if !valid_name(name) {
        return Err(error("invalid_value", "invalid role or tier name"));
    }
    Ok(Edit {
        key: format!("{section}.{name}"),
        value,
        host: None,
    })
}

pub(super) fn validate(document: &Document, action: &Action) -> Result<(), ErrorRecord> {
    let edit = match action {
        Action::Edit(edit) => edit,
        Action::Batch(edits) if !edits.is_empty() => &edits[0],
        _ => return Ok(()),
    };
    if !matches!(edit.key.split('.').next(), Some("tiers" | "role_tiers")) {
        return Ok(());
    }
    let mut config = document.changed(&edit.key, edit.value.clone(), edit.host.as_deref())?;
    if let Some(host) = edit.host.as_ref() {
        let overlay = config["hosts"][host]["tiers"].clone();
        airship_engine::config::document::merge(&mut config["tiers"], &overlay);
    }
    if let Action::Batch(_) = action
        && let Some(name) = edit.key.split('.').nth(1)
        && config["tiers"][name]["options"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
    {
        return Err(error(
            "invalid_value",
            "edit ordered model options with tiers set",
        ));
    }
    let home = document
        .path
        .parent()
        .ok_or_else(|| error("internal", "missing config directory"))?;
    let framework = crate::framework_builtin::loader(home, &config, false).active(
        config["framework"].as_str().unwrap_or("default"),
        &config["framework_overrides"],
    );
    let order = commands::checked_order(&framework, &config)?;
    for (role, name) in config["role_tiers"].as_object().into_iter().flatten() {
        if !framework.roles.contains_key(role)
            && !["agent", "lane", "orchestrator"].contains(&role.as_str())
        {
            return Err(error("role_not_found", format!("unknown role {role}")));
        }
        if !order.iter().any(|tier| name == tier) {
            return Err(error(
                "tier_not_found",
                format!("unknown default tier for {role}; reset it with airship tiers role {role}"),
            ));
        }
    }
    Ok(())
}

pub(super) fn select(
    invocation: &Invocation,
    config: &Value,
    tier: Option<&str>,
    runtimes: &BTreeMap<String, Arc<dyn Runtime + Send + Sync>>,
    launcher: &Launcher,
) -> Result<Option<TierOption>, ErrorRecord> {
    let Some(name) = tier else { return Ok(None) };
    let options = airship_engine::config::tiers::options(&config["tiers"][name])?;
    if options.is_empty() {
        return Ok(None);
    }
    let matches =
        |key: &str, value: &str| invocation.arguments.get(key).is_none_or(|arg| arg == value);
    let test = std::env::var("AIRSHIP_TEST").as_deref() == Ok("1");
    let configured = providers::configured(config)?;
    let mut available = BTreeMap::new();
    let mut matched = false;
    for item in options {
        if !matches("runtime", &item.runtime)
            || !matches("model", &item.model)
            || !matches("provider", item.provider.as_deref().unwrap_or(""))
        {
            continue;
        }
        matched = true;
        if !airship_engine::runtimes::roster::visible(&item.runtime, test) {
            continue;
        }
        let Some(runtime) = runtimes.get(&item.runtime) else {
            continue;
        };
        if let Some(id) = &item.provider
            && (configured.get(id).is_none_or(|provider| {
                !providers::supports(runtime.read_adapter(), &provider.wire_api)
            }) || providers::ensure_key(&launcher.paths, id).is_err())
        {
            continue;
        }
        if *available.entry(item.runtime.clone()).or_insert_with(|| {
            ready(launcher, invocation, &item.runtime, runtime.as_ref()).unwrap_or(false)
        }) {
            return Ok(Some(item));
        }
    }
    Err(if matched {
        error(
            "requirement_missing",
            "no matching tier option has an available signed-in runtime and provider on this host",
        )
    } else {
        error(
            "invalid_value",
            "runtime, model or provider is not listed for this tier",
        )
    })
}

fn ready(
    launcher: &Launcher,
    request: &Invocation,
    name: &str,
    runtime: &dyn Runtime,
) -> Option<bool> {
    let home = launcher.paths.home();
    let registry = Registry::load(home).ok()?.with_runtimes([name]);
    let selector = request.arguments.get("account").and_then(Value::as_str);
    let account = registry.select(name, selector).ok()?;
    let adapter = runtime.read_adapter();
    let mut spec = runtime_cmds::probe_spec(runtime.probe_argv("status"), adapter, "status", home);
    if let Some(home) = &account.home {
        spec.environment
            .insert(adapter.home_variable().into(), home.display().to_string());
        spec.argv.truncate(1);
        spec.argv.extend(adapter.status_arguments(true));
    }
    if request.options.get("dry_run") != Some(&Value::Bool(true)) {
        launcher.server.ensure().ok()?;
    }
    let executable = std::env::current_exe().ok()?;
    let probe = airship_engine::host::probe::run(
        launcher.server.clone(),
        &launcher.paths,
        &executable,
        spec,
    );
    let output = tokio::runtime::Handle::current().block_on(probe).ok()?;
    let explicit = ["model", "runtime"]
        .iter()
        .any(|key| request.arguments.contains_key(*key));
    Some(
        signin::status(adapter, output.exit, &output.stdout, &output.stderr) == Some(true)
            || (explicit && !adapter.identity_probe() && output.exit == Some(0)),
    )
}
