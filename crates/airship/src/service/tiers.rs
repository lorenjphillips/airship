use super::*;
use airship_engine::{
    config::{
        document::Document,
        tiers::valid_name,
        write::{Action, Edit},
    },
    framework::{Framework, commands},
    runtimes::{Runtime, accounts::Registry, providers, signin},
    units::Launcher,
};
use airship_protocol::tiers::{MAX_TIERS, TierOption};
use std::collections::BTreeMap;

pub(super) fn edit(invocation: &Invocation) -> Result<Edit, ErrorRecord> {
    let (section, name, value) = match invocation.command {
        CommandId::TiersRole => (
            "role_tiers",
            text(invocation, "role"),
            invocation.arguments.get("tier").cloned(),
        ),
        CommandId::TiersRm => ("tiers", text(invocation, "name"), None),
        CommandId::TiersSet => {
            let definition = invocation
                .arguments
                .get("definition")
                .and_then(Value::as_str)
                .ok_or_else(|| error("invalid_value", "expected a serialized tier definition"))?;
            let value: serde_json::Map<String, Value> = serde_json::from_str(definition)
                .map_err(|e| error("invalid_value", format!("invalid tier JSON object: {e}")))?;
            (
                "tiers",
                text(invocation, "name"),
                Some(Value::Object(value)),
            )
        }
        _ => return Err(error("bad_args", "unknown tier edit")),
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

fn section(edit: &Edit) -> Option<&str> {
    let mut path = edit.key.split('.');
    match path.next()? {
        "hosts" => {
            path.next()?;
            path.next()
        }
        name => Some(name),
    }
}

fn host_tiers(config: &Value, order: &[String], host: &str) -> usize {
    let extra = config["hosts"][host]["tiers"]
        .as_object()
        .into_iter()
        .flat_map(|tiers| tiers.keys())
        .filter(|name| !order.contains(name))
        .count();
    order.len() + extra
}

#[derive(PartialEq)]
struct Conflict {
    host: Option<String>,
    role: String,
    tier: String,
    runtime: String,
    options: Value,
}

impl Conflict {
    fn refusal(self) -> ErrorRecord {
        let Self {
            host,
            role,
            tier,
            runtime,
            ..
        } = self;
        let prefix = host.map_or_else(String::new, |host| format!("hosts.{host}."));
        let mut failure = if runtime == "none" {
            error(
                "invalid_value",
                format!("role {role} has no runtime and cannot use options from tier {tier}"),
            )
        } else {
            error(
                "invalid_value",
                format!("role {role} only runs on {runtime}, which tier {tier} does not offer"),
            )
        };
        failure.details = json!({"key":format!("{prefix}tiers.{tier}.options"),"role":role});
        failure.hint = Some(if runtime == "none" {
            format!("Put the options in a tier that {role} does not use")
        } else {
            format!(
                "Add a {runtime} option to {tier} or choose another tier with airship tiers role {role} TIER"
            )
        });
        failure
    }
}

fn conflicts(framework: &Framework, config: &Value) -> Vec<Conflict> {
    let mut found = Vec::new();
    for (role, tier) in commands::role_tiers(framework, config) {
        let Some(runtime) = framework
            .roles
            .get(&role)
            .and_then(|role| role.runtime.as_ref())
        else {
            continue;
        };
        let hosts = config["hosts"].as_object().into_iter().flatten();
        for (host, options) in std::iter::once((None, &config["tiers"][&tier]["options"])).chain(
            hosts.map(|(host, entry)| (Some(host.clone()), &entry["tiers"][&tier]["options"])),
        ) {
            let Some(items) = options.as_array().filter(|items| !items.is_empty()) else {
                continue;
            };
            if runtime == "none" || !items.iter().any(|item| item["runtime"] == **runtime) {
                found.push(Conflict {
                    host,
                    role: role.clone(),
                    tier: tier.clone(),
                    runtime: runtime.clone(),
                    options: options.clone(),
                });
            }
        }
    }
    found
}

pub(super) fn validate(mut document: Document, action: &Action) -> Result<(), ErrorRecord> {
    let edits = match action {
        Action::Edit(edit) => std::slice::from_ref(edit),
        Action::Batch(edits) => edits.as_slice(),
        _ => return Ok(()),
    };
    if !edits
        .iter()
        .any(|edit| matches!(section(edit), Some("tiers" | "role_tiers")))
    {
        return Ok(());
    }
    let home = document
        .path
        .parent()
        .ok_or_else(|| error("internal", "missing config directory"))?
        .to_owned();
    let before = document.raw.clone();
    for edit in edits {
        document.raw = document.changed(&edit.key, edit.value.clone(), edit.host.as_deref())?;
    }
    let config = document.raw;
    let framework = crate::framework_builtin::loader(&home, &config, false).active(
        config["framework"].as_str().unwrap_or("default"),
        &config["framework_overrides"],
    );
    let known = conflicts(&framework, &before);
    if let Some(conflict) = conflicts(&framework, &config)
        .into_iter()
        .find(|conflict| !known.contains(conflict))
    {
        return Err(conflict.refusal());
    }
    if let [edit] = edits
        && edit.key.starts_with("role_tiers.")
        && edit.value.is_none()
    {
        return Ok(());
    }
    if matches!(action, Action::Batch(_)) {
        for edit in edits {
            let Some((name, _)) = edit
                .key
                .strip_prefix("tiers.")
                .and_then(|key| key.split_once('.'))
            else {
                continue;
            };
            let options = edit
                .host
                .as_ref()
                .and_then(|host| config["hosts"][host]["tiers"][name].get("options"))
                .unwrap_or(&config["tiers"][name]["options"]);
            if options.as_array().is_some_and(|items| !items.is_empty()) {
                return Err(error(
                    "invalid_value",
                    "edit ordered model options with tiers set",
                ));
            }
        }
    }
    let order = commands::tier_order(&framework, &config);
    let prior = commands::tier_order(&framework, &before);
    if order.len() > MAX_TIERS.max(prior.len()) {
        return Err(error(
            "invalid_value",
            format!("at most {MAX_TIERS} tiers including framework defaults"),
        ));
    }
    for host in config["hosts"]
        .as_object()
        .into_iter()
        .flat_map(|h| h.keys())
    {
        if host_tiers(&config, &order, host) > MAX_TIERS.max(host_tiers(&before, &prior, host)) {
            return Err(error(
                "invalid_value",
                format!(
                    "hosts.{host}.tiers exceeds {MAX_TIERS} tiers including framework and global defaults"
                ),
            ));
        }
    }
    for (role, name) in config["role_tiers"].as_object().into_iter().flatten() {
        let invalid = |code, message| {
            let mut failure = error(code, message);
            failure.details = json!({"key":format!("role_tiers.{role}")});
            failure.hint = Some(format!("Reset it with airship tiers role {role}"));
            failure
        };
        if !framework.roles.contains_key(role)
            && !["agent", "lane", "orchestrator"].contains(&role.as_str())
        {
            return Err(invalid("role_not_found", format!("unknown role {role}")));
        }
        if framework
            .roles
            .get(role)
            .and_then(|role| role.runtime.as_deref())
            == Some("none")
        {
            return Err(invalid(
                "invalid_value",
                format!("role {role} has no runtime"),
            ));
        }
        if !order.iter().any(|tier| name == tier) {
            return Err(invalid(
                "tier_not_found",
                format!("unknown default tier {name} for {role}"),
            ));
        }
    }
    Ok(())
}

pub(super) fn select(
    invocation: &Invocation,
    config: &Value,
    tier: Option<&str>,
    role_runtime: Option<&str>,
    runtimes: &BTreeMap<String, Arc<dyn Runtime + Send + Sync>>,
    launcher: &Launcher,
) -> Result<Option<TierOption>, ErrorRecord> {
    let Some(name) = tier else { return Ok(None) };
    let options =
        airship_engine::config::tiers::options(&config["tiers"][name], &format!("tiers.{name}"))?;
    if options.is_empty() {
        return Ok(None);
    }
    if role_runtime == Some("none") {
        return Err(error(
            "invalid_value",
            "a role without a runtime cannot use tier options",
        ));
    }
    let matches =
        |key: &str, value: &str| invocation.arguments.get(key).is_none_or(|arg| arg == value);
    let test = std::env::var("AIRSHIP_TEST").as_deref() == Ok("1");
    let configured = providers::configured(config)?;
    let mut available = BTreeMap::new();
    let mut matched = false;
    for item in options {
        if role_runtime.is_some_and(|runtime| runtime != item.runtime)
            || !matches("runtime", &item.runtime)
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
                providers::require_support(runtime.read_adapter(), provider).is_err()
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
