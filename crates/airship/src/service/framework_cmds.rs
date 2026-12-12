use super::{Service, error, flag, text};
use airship_engine::{
    config::document::Document,
    framework::{Framework, commands},
};
use airship_protocol::{CommandId, ipc::Invocation, public::ErrorRecord};
use serde_json::{Value, json};
use std::path::Path;

fn failure(value: airship_engine::framework::Failure) -> ErrorRecord {
    let mut result = error(&value.code, value.message);
    result.hint = Some(value.hint);
    result
}

use crate::framework_builtin::loader;

pub(super) async fn dispatch(
    service: &Service,
    caller: &mut airship_engine::identity::VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> super::DispatchResult {
    let home = service.home.clone();
    let host = service.host.clone();
    let invocation = invocation.clone();
    if invocation.command == CommandId::FrameworkSettings
        && invocation
            .arguments
            .get("value")
            .is_some_and(|value| !value.is_null())
    {
        let edit = tokio::task::spawn_blocking(move || settings_edit(&home, &host, &invocation))
            .await
            .map_err(|e| error("internal", e.to_string()))??;
        return super::config::dispatch(service, caller, &edit, key).await;
    }
    if matches!(
        invocation.command,
        CommandId::FrameworkUse | CommandId::FrameworkNew | CommandId::FrameworkEject
    ) {
        return mutate(service, caller, &invocation, key).await;
    }
    let request = invocation.clone();
    let result = tokio::task::spawn_blocking(move || read(&home, &host, &invocation))
        .await
        .map_err(|e| error("internal", e.to_string()))?;
    let result = if request.command == CommandId::FrameworkValidate {
        validate_runtime(service, &request, result).await
    } else {
        result
    };
    result.map(|data| (data, None))
}

fn settings_edit(
    home: &Path,
    host: &str,
    invocation: &Invocation,
) -> Result<Invocation, ErrorRecord> {
    let document = Document::load(home)?;
    let config = document.resolved(Some(host), "operator", home)?;
    let framework = loader(home, &config, false)
        .load(
            config["framework"].as_str().unwrap_or("default"),
            &config["framework_overrides"],
        )
        .map_err(failure)?;
    let key = text(invocation, "key");
    if !framework.settings.contains_key(key) {
        return Err(error("unknown_key", format!("unknown setting: {key}")));
    }
    let source = text(invocation, "value");
    let value = serde_json::from_str(source).unwrap_or_else(|_| json!(source));
    let mut values = json!(framework.values);
    values[key] = value;
    framework.setting_values(&values).map_err(failure)?;
    let mut edit = invocation.clone();
    edit.command = CommandId::ConfigSet;
    edit.arguments
        .insert("key".into(), json!(format!("framework_settings.{key}")));
    Ok(edit)
}

fn read(home: &Path, host: &str, invocation: &Invocation) -> Result<Value, ErrorRecord> {
    let document = Document::load(home)?;
    let config = document.resolved(Some(host), "operator", home)?;
    let active_name = config["framework"].as_str().unwrap_or("default");
    let name = invocation
        .arguments
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(active_name);
    let loader = loader(home, &config, flag(invocation, "strict"));
    let active = loader.active(active_name, &config["framework_overrides"]);
    match invocation.command {
        CommandId::TiersLs => Ok(commands::tier_listing(&active, &config)),
        CommandId::RoleLs => Ok(json!({"roles":commands::roles(&active,&config)})),
        CommandId::FrameworkDescribe => Ok(commands::describe(&active, &config)),
        CommandId::FrameworkLs => {
            commands::list(&loader, &active, host, &config["framework_overrides"])
        }
        CommandId::FrameworkSettings => {
            if invocation
                .arguments
                .get("value")
                .is_some_and(|value| !value.is_null())
            {
                return Err(error(
                    "bad_args",
                    "framework settings writes require writer dispatch",
                ));
            }
            if invocation.options.get("dry_run") == Some(&Value::Bool(true)) {
                return Err(error(
                    "bad_args",
                    "reading framework settings does not take --dry-run",
                ));
            }
            let key = invocation.arguments.get("key").and_then(Value::as_str);
            if let Some(key) = key
                && !active.settings.contains_key(key)
            {
                return Err(error("unknown_key", format!("unknown setting: {key}")));
            }
            Ok(
                json!({"key":key.map(|key|format!("framework_settings.{key}")).unwrap_or_else(||"framework_settings".into()),"value":key.map(|key|active.values.get(key).cloned().unwrap_or(Value::Null)).unwrap_or_else(||json!(active.values)),"source":if key.is_some_and(|key|config["framework_settings"].get(key).is_some()){"config"}else{"default"}}),
            )
        }
        CommandId::FrameworkValidate => {
            let loaded = loader.load(name, &config["framework_overrides"]);
            let mut checks = Vec::new();
            let identity;
            match loaded {
                Ok(framework) => {
                    identity = json!(framework.identity);
                    checks.push(check(
                        "framework.manifest",
                        "pass",
                        "Framework API and inheritance valid",
                        "",
                    ));
                    for warning in &framework.warnings {
                        checks.push(check(
                            &format!("framework.{}", warning.code),
                            "warn",
                            &warning.message,
                            warning.hint.as_deref().unwrap_or(""),
                        ));
                    }
                    let context = context(&framework, &config, host, home);
                    match framework.validate(&context) {
                        Ok(()) => checks.push(check(
                            "framework.files",
                            "pass",
                            "Framework files and templates valid",
                            "",
                        )),
                        Err(e) => {
                            checks.push(check("framework.files", "fail", &e.message, &e.hint))
                        }
                    }
                    write_directories(&framework, &context, &mut checks);
                    if flag(invocation, "deep") {
                        checks.push(check(
                            "framework.effort",
                            "warn",
                            "Adapter effort compatibility unavailable",
                            "No adapter-known effort roster was supplied to validation.",
                        ));
                        checks.extend(hook_checks(&framework, &config, host, home, &context)?);
                    }
                    if invocation
                        .options
                        .get("host")
                        .is_some_and(|value| !value.is_null())
                        && framework.document.get("requires").is_some()
                    {
                        checks.push(check(
                            "framework.host",
                            "warn",
                            "Host requirements were not probed",
                            "Host validation requires bounded adapter-owned requirement probes.",
                        ));
                    }
                }
                Err(e) => {
                    identity = Value::Null;
                    checks.push(check("framework.manifest", "fail", &e.message, &e.hint));
                }
            }
            let verdict = if checks.iter().any(|row| row["level"] == "fail") {
                "fail"
            } else if checks.iter().any(|row| row["level"] == "warn") {
                "warn"
            } else {
                "ok"
            };
            let result = json!({"identity":identity,"verdict":verdict,"checks":checks});
            if verdict == "fail" {
                let mut error = error("framework_checks_failed", "framework validation failed");
                error.details = json!({"checks":checks,"report":result});
                return Err(error);
            }
            Ok(result)
        }
        CommandId::FrameworkShow | CommandId::FrameworkDiff => {
            let framework = loader
                .load(name, &config["framework_overrides"])
                .map_err(failure)?;
            if invocation.command == CommandId::FrameworkDiff {
                let parent = framework
                    .document
                    .get("extends")
                    .or_else(|| framework.document.get("ejected_from"))
                    .and_then(Value::as_str);
                let base = if let Some(parent) = parent {
                    loader
                        .load(
                            parent.split('@').next().unwrap_or(parent),
                            &config["framework_overrides"],
                        )
                        .map_err(failure)?
                        .document
                } else {
                    json!({})
                };
                return Ok(
                    json!({"identity":framework.identity,"against":parent,"changes":commands::changes(&base,&framework.document),"diff":commands::unified_diff(&base,&framework.document,framework.document["name"].as_str().unwrap_or("framework"))?}),
                );
            }
            if !text(invocation, "render").is_empty() {
                if flag(invocation, "resolved") || !text(invocation, "block").is_empty() {
                    return Err(error(
                        "bad_args",
                        "--render cannot be combined with --resolved or --block",
                    ));
                }
                let role_name = text(invocation, "render");
                let role = framework.require_role(role_name).map_err(failure)?;
                let mut inputs = context(&framework, &config, host, home);
                let cwd =
                    std::env::current_dir().map_err(|e| error("invalid_value", e.to_string()))?;
                let runtime = role
                    .runtime
                    .as_deref()
                    .or_else(|| config["defaults"][format!("{}_runtime", role.kind)].as_str())
                    .unwrap_or("claude");
                inputs["unit"]["name"] = json!("preview");
                inputs["unit"]["role"] = json!(role_name);
                inputs["unit"]["kind"] = json!(role.kind);
                inputs["unit"]["runtime"] = json!(runtime);
                inputs["unit"]["dir"] = json!(cwd);
                inputs["unit"]["parent"] = Value::Null;
                inputs["ref"] = json!("");
                inputs["goal"] = json!("");
                inputs["vars"] = json!({"title":"","branch":"","base":""});
                inputs["unit"]["unit_dir"] = json!(home.join("units/preview"));
                inputs["unit"]["handoff_path"] = json!(home.join("units/preview/handoff.md"));
                inputs["unit"]["caps"] = json!({"refresh":role.kind=="orchestrator","inbox":role.kind=="orchestrator","restart":role.kind=="orchestrator"});
                inputs["runtime"][runtime] = json!(true);
                let mut tier_section = None;
                let brief = airship_engine::units::brief::compose_with_sections(
                    &framework,
                    role_name,
                    &role.kind,
                    &inputs,
                    |id, text| {
                        if id == "tiers" {
                            tier_section = Some(text.to_owned());
                        }
                    },
                )
                .map_err(failure)?;
                return Ok(
                    json!({"identity":framework.identity,"role":role_name,"host":host,"brief":brief,"tier_section":tier_section,"inputs":{"name":"preview","cwd":cwd,"runtime":runtime,"ref":"","vars":inputs["vars"],"resolver":"skipped"}}),
                );
            }
            let resolved = if text(invocation, "block").is_empty() {
                framework.document.clone()
            } else {
                commands::block(&framework.document, text(invocation, "block"))?
            };
            Ok(
                json!({"identity":framework.identity,"resolved":resolved,"readme":readme(&framework)?}),
            )
        }
        CommandId::FrameworkUse | CommandId::FrameworkNew | CommandId::FrameworkEject => Err(
            error("bad_args", "framework mutations require writer dispatch"),
        ),
        _ => Err(error("bad_args", "unknown framework command")),
    }
}
fn readme(framework: &Framework) -> Result<String, ErrorRecord> {
    let Some(origin) = framework.chain.last() else {
        return Ok(String::new());
    };
    match std::fs::read_to_string(origin.directory.join("README.md")) {
        Ok(value) => Ok(value),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let name = framework.document["name"].as_str().unwrap_or("");
            Ok(airship_framework_default::RESOURCES
                .iter()
                .find(|resource| resource.path == format!("{name}/README.md"))
                .filter(|_| framework.source == "builtin" && !origin.directory.exists())
                .map(|resource| String::from_utf8_lossy(resource.bytes).into_owned())
                .unwrap_or_default())
        }
        Err(e) => Err(error("framework_invalid", e.to_string())),
    }
}
fn check(id: &str, level: &str, title: &str, detail: &str) -> Value {
    json!({"id":id,"area":"framework","level":level,"title":title,"detail":detail,"remedy":null,"command":null,"operator_only":false,"leavable":false})
}
fn hook_checks(
    framework: &Framework,
    config: &Value,
    host: &str,
    home: &Path,
    sample: &Value,
) -> Result<Vec<Value>, ErrorRecord> {
    let context = super::framework::context(
        home,
        host,
        config["frameworks"]["python"].as_str().map(Into::into),
    )?;
    let mut hooks = vec![
        ("/refresh/busy_probe/exec".to_owned(), "refresh.busy"),
        ("/status/exec".to_owned(), "status.collect"),
        ("/move/preflight/exec".to_owned(), "move.preflight"),
        ("/move/rehydrate/exec".to_owned(), "move.rehydrate"),
    ];
    for name in framework.roles.keys() {
        hooks.push((
            format!(
                "/roles/{}/resolve",
                name.replace('~', "~0").replace('/', "~1")
            ),
            "role.resolve",
        ));
    }
    for (index, _) in framework.document["ticks"]["checks"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        hooks.push((format!("/ticks/checks/{index}/exec"), "tick.check"));
    }
    let mut checks = Vec::new();
    for (pointer, hook) in hooks {
        let Some(entry) = framework.entry_point(&pointer).map_err(failure)? else {
            continue;
        };
        for mode in ["describe", hook] {
            let id = format!("framework.hooks{pointer}.{mode}");
            let result = crate::framework_builtin::invocation(
                &entry,
                &context.airship_bin,
                context.python.as_deref(),
                &context.path,
            )
            .map_err(|failure| airship_engine::framework::hooks::HookFailure {
                failure,
                stderr_tail: String::new(),
            })
            .and_then(|invocation| {
                airship_engine::framework::validate::dry_run(
                    invocation,
                    &entry,
                    mode,
                    sample,
                    &context,
                    std::time::Duration::from_secs(10),
                )
            });
            let (level, detail) = match result {
                Ok(reply) => ("pass", format!("{}\n{}", reply.response, reply.stderr_tail)),
                Err(failed) => (
                    "fail",
                    format!("{}\n{}", failed.failure.message, failed.stderr_tail),
                ),
            };
            let detail: String = detail
                .chars()
                .rev()
                .take(4096)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            checks.push(check(&id, level, &format!("Hook {mode} dry-run"), &detail));
        }
    }
    if checks.is_empty() {
        checks.push(check(
            "framework.hooks",
            "pass",
            "No executable hooks declared",
            "",
        ));
    }
    Ok(checks)
}
fn context(framework: &Framework, config: &Value, host: &str, home: &Path) -> Value {
    airship_engine::units::brief::context(framework, config, host, home)
}
fn write_directories(framework: &Framework, context: &Value, checks: &mut Vec<Value>) {
    for (name, role) in &framework.roles {
        for directory in role
            .fields
            .get("permissions")
            .and_then(|value| value.pointer("/allow/write_dirs"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let result = directory
                .as_str()
                .ok_or_else(|| "write directory must be a string".to_string())
                .and_then(|source| {
                    airship_engine::framework::render(source, context).map_err(|e| e.message)
                });
            let valid = result.as_ref().is_ok_and(|value| {
                let path = Path::new(value);
                path.is_absolute()
                    && !path
                        .components()
                        .any(|part| matches!(part, std::path::Component::ParentDir))
                    && ["dir", "unit_dir"].iter().any(|key| {
                        context["unit"][key]
                            .as_str()
                            .is_some_and(|root| path.starts_with(root))
                    })
            });
            checks.push(check(
                &format!("framework.write_dirs.{name}"),
                if valid { "pass" } else { "fail" },
                if valid {
                    "Write directory stays in the workspace or unit directory"
                } else {
                    "Write directory escapes the workspace and unit directory"
                },
                result.as_ref().err().map(String::as_str).unwrap_or(""),
            ));
        }
    }
}

pub(super) fn is_read(command: CommandId) -> bool {
    matches!(
        command,
        CommandId::TiersLs
            | CommandId::RoleLs
            | CommandId::FrameworkDescribe
            | CommandId::FrameworkLs
            | CommandId::FrameworkSettings
            | CommandId::FrameworkShow
            | CommandId::FrameworkDiff
            | CommandId::FrameworkValidate
    )
}

pub(super) fn warnings(
    home: &Path,
    host: &str,
    invocation: &Invocation,
) -> Vec<airship_protocol::public::Warning> {
    let Ok(document) = Document::load(home) else {
        return Vec::new();
    };
    let Ok(config) = document.resolved(Some(host), "operator", home) else {
        return Vec::new();
    };
    let name = invocation
        .arguments
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_else(|| config["framework"].as_str().unwrap_or("default"));
    loader(home, &config, false)
        .active(name, &config["framework_overrides"])
        .warnings
}

fn publication(
    home: &Path,
    host: &str,
    invocation: &Invocation,
) -> Result<airship_engine::framework::publish::Publication, ErrorRecord> {
    use airship_engine::framework::publish;
    let document = Document::load(home)?;
    let config = document.resolved(Some(host), "operator", home)?;
    let loader = loader(home, &config, false);
    let active = config["framework"].as_str().unwrap_or("default");
    let name = invocation
        .arguments
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(active);
    let mut publication = publish::Publication {
        input: json!(invocation),
        command: invocation.command.wire().into(),
        directories: Vec::new(),
        chain: Vec::new(),
        select: None,
        host: invocation
            .options
            .get("host")
            .and_then(Value::as_str)
            .map(String::from),
        result: json!({}),
    };
    match invocation.command {
        CommandId::FrameworkUse => {
            let framework = loader
                .load(name, &config["framework_overrides"])
                .map_err(failure)?;
            framework
                .validate(&context(&framework, &config, host, home))
                .map_err(failure)?;
            publication.chain = publish::chain(&loader, &framework).map_err(failure)?;
            publication.select = Some(name.into());
            publication.result = json!({"framework":name,"identity":framework.identity,"keep_launch_framework":[],"synced":[],"stale":[]});
        }
        CommandId::FrameworkNew => {
            let extends = invocation
                .arguments
                .get("extends")
                .and_then(Value::as_str)
                .unwrap_or("default");
            let parent = loader
                .load(extends, &config["framework_overrides"])
                .map_err(failure)?;
            let blocks: Vec<String> = invocation
                .arguments
                .get("block")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect();
            let directory =
                publish::scaffold(&loader, &parent, name, extends, &blocks).map_err(failure)?;
            publish::validate_manifest(&directory).map_err(failure)?;
            publication.result = json!({"path":directory.path,"files":directory.files.keys().map(|name|directory.path.join(name)).collect::<Vec<_>>()});
            publication.directories.push(directory);
        }
        CommandId::FrameworkEject => {
            let framework = loader
                .load(name, &config["framework_overrides"])
                .map_err(failure)?;
            let destination = if text(invocation, "to").is_empty() {
                home.join("frameworks").join(format!(
                    "{}-ejected",
                    framework.document["name"].as_str().unwrap_or("framework")
                ))
            } else {
                let path = std::path::PathBuf::from(text(invocation, "to"));
                if path.is_absolute() {
                    path
                } else {
                    std::env::current_dir()
                        .map_err(|e| error("invalid_value", e.to_string()))?
                        .join(path)
                }
            };
            let directory = publish::eject(&framework, destination).map_err(failure)?;
            publish::validate_manifest(&directory).map_err(failure)?;
            publication.result = json!({"path":directory.path,"ejected_from":framework.identity,"validate":{"verdict":"ok","checks":[check("framework.manifest","pass","Flattened framework manifest and assets valid","")]}});
            if flag(invocation, "use") {
                let manifest: Value =
                    serde_json::from_slice(&directory.files["framework.json"].bytes)
                        .map_err(|e| error("framework_invalid", e.to_string()))?;
                publication.select = Some(directory.path.display().to_string());
                publication.chain.push(publish::ChainEntry {
                    name: manifest["name"].as_str().unwrap_or("").into(),
                    source: directory.path.display().to_string(),
                    builtin: false,
                    files: directory.files.clone(),
                });
            }
            publication.directories.push(directory);
        }
        _ => return Err(error("bad_args", "unknown framework publication")),
    }
    Ok(publication)
}
async fn mutate(
    service: &Service,
    caller: &mut airship_engine::identity::VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> super::DispatchResult {
    use airship_engine::{
        config::write::{Action, Request},
        operations::{Authorization, RequestKey},
        storage::{DbReply, DbRequest},
    };
    super::external(caller)?;
    if caller.restrictions().read_only {
        return Err(error(
            "operator_only",
            "read-only callers cannot publish frameworks",
        ));
    }
    let key = key.ok_or_else(|| error("bad_args", "framework mutation requires a request key"))?;
    let authorization = Authorization::for_caller(caller, false, None)
        .map_err(super::storage_error)?
        .at_policy(super::framework::policy(service).await?);
    let home = service.home.clone();
    let host = service.host.clone();
    let invocation_copy = invocation.clone();
    let publication =
        tokio::task::spawn_blocking(move || publication(&home, &host, &invocation_copy))
            .await
            .map_err(|e| error("internal", e.to_string()))??;
    let changes_selection = publication.select.is_some();
    let dry_run = invocation.options.get("dry_run") == Some(&Value::Bool(true));
    let reply = service
        .writer
        .submit(DbRequest::ConfigWrite(Request {
            authorization,
            generation: service.generation.clone(),
            key: RequestKey {
                random: key.random,
                issued_at: key.issued_at,
            },
            action: Action::Framework(publication),
            dry_run,
        }))
        .await
        .map_err(super::storage_error)?;
    let DbReply::ConfigWritten(result) = reply else {
        return Err(error("internal", "unexpected framework publication reply"));
    };
    let mut data = match result {
        Ok(data) => data,
        Err(e) if e.code == "partial" => e.details,
        Err(e) => return Err(e),
    };
    if dry_run {
        return Ok((data, None));
    }
    if changes_selection {
        let (remote, stale) = super::config::push_pending(service, caller, false).await?;
        let mut synced = data["pushed"].as_array().cloned().unwrap_or_default();
        synced.extend(remote.into_iter().map(Value::String));
        data["synced"] = json!(synced);
        data["stale"] = json!(stale);
        data["keep_launch_framework"] = json!(
            super::units::snapshot(service)
                .await?
                .units
                .iter()
                .filter(|unit| unit.closed.is_none())
                .map(|unit| format!("{}:{}", unit.host, unit.name))
                .collect::<Vec<_>>()
        );
        if !stale.is_empty() {
            let mut failure = error("partial", "framework saved; some hosts remain stale");
            failure.details = json!({"report":data});
            return Err(failure);
        }
    }
    Ok((data, None))
}

pub(super) fn validate_sync(body: &str) -> Result<(), ErrorRecord> {
    let raw: Value =
        serde_json::from_str(body).map_err(|e| error("config_invalid", e.to_string()))?;
    let Some(sync) = raw.get("framework_sync") else {
        return Ok(());
    };
    let sync: airship_engine::framework::publish::Sync = serde_json::from_value(sync.clone())
        .map_err(|e| error("framework_invalid", e.to_string()))?;
    for entry in sync.entries.iter().filter(|entry| entry.builtin) {
        let expected: std::collections::BTreeMap<String, (&[u8], bool)> =
            airship_framework_default::RESOURCES
                .iter()
                .filter_map(|resource| {
                    resource
                        .path
                        .strip_prefix(&format!("{}/", entry.name))
                        .map(|name| (name.into(), (resource.bytes, resource.executable)))
                })
                .collect();
        if expected.is_empty()
            || expected.len() != entry.files.len()
            || !entry.files.iter().all(|(name, file)| {
                expected.get(name).is_some_and(|(bytes, executable)| {
                    *bytes == file.bytes.as_slice() && *executable == file.executable
                })
            })
        {
            return Err(error(
                "version_skew",
                "synchronized builtin differs from this executable's resources",
            ));
        }
    }
    Ok(())
}

fn verdict(report: &mut Value) -> Result<(), ErrorRecord> {
    let checks = report["checks"]
        .as_array()
        .ok_or_else(|| error("internal", "validation checks missing"))?;
    let verdict = if checks.iter().any(|row| row["level"] == "fail") {
        "fail"
    } else if checks.iter().any(|row| row["level"] == "warn") {
        "warn"
    } else {
        "ok"
    };
    report["verdict"] = json!(verdict);
    if verdict == "fail" {
        let mut failure = error("framework_checks_failed", "framework validation failed");
        failure.details = json!({"checks":report["checks"],"report":report});
        Err(failure)
    } else {
        Ok(())
    }
}
fn effort_checks(framework: &Framework, config: &Value, rosters: &Value) -> Vec<Value> {
    let mut checks = Vec::new();
    for tier in commands::tiers(framework, config) {
        for (runtime, effort) in tier["effort"].as_object().into_iter().flatten() {
            let Some(effort) = effort.as_str() else {
                continue;
            };
            let roster = &rosters["hosts"][0]["runtimes"][runtime];
            let model = tier["model"][runtime]
                .as_str()
                .or_else(|| roster["default_model"].as_str());
            let known = roster["models"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|row| row["id"].as_str() == model)
                .and_then(|row| row["efforts"].as_array())
                .filter(|efforts| !efforts.is_empty());
            let level = match known {
                Some(efforts) if efforts.iter().any(|value| value == effort) => "pass",
                Some(_) => "fail",
                None => "warn",
            };
            checks.push(check(
                &format!(
                    "framework.effort.{}.{}",
                    tier["name"].as_str().unwrap_or("tier"),
                    runtime
                ),
                level,
                &format!("Tier effort {runtime}:{effort}"),
                if known.is_some() {
                    "Checked against the adapter's model roster."
                } else {
                    "No adapter-known effort list is available for the effective model."
                },
            ));
        }
    }
    checks
}
async fn validate_runtime(
    service: &Service,
    invocation: &Invocation,
    result: Result<Value, ErrorRecord>,
) -> Result<Value, ErrorRecord> {
    if !flag(invocation, "deep")
        && !invocation
            .options
            .get("host")
            .is_some_and(|value| !value.is_null())
    {
        return result;
    }
    let mut report = match result {
        Ok(report) => report,
        Err(failure) if failure.details.get("report").is_some() => {
            failure.details["report"].clone()
        }
        Err(failure) => return Err(failure),
    };
    let document = Document::load(&service.home)?;
    let config = document.resolved(Some(&service.host), "operator", &service.home)?;
    let name = invocation
        .arguments
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_else(|| config["framework"].as_str().unwrap_or("default"));
    let framework = match loader(&service.home, &config, flag(invocation, "strict"))
        .load(name, &config["framework_overrides"])
    {
        Ok(framework) => framework,
        Err(_) => return verdict(&mut report).map(|()| report),
    };
    let checks = report["checks"]
        .as_array_mut()
        .ok_or_else(|| error("internal", "validation checks missing"))?;
    if flag(invocation, "deep") {
        let roster_request = Invocation {
            command: CommandId::ModelsLs,
            arguments: Default::default(),
            options: Default::default(),
        };
        match super::runtime_cmds::runtime_reads(service, &roster_request).await {
            Ok((rosters, _)) => {
                checks.retain(|row| row["id"] != "framework.effort");
                checks.extend(effort_checks(&framework, &config, &rosters));
            }
            Err(failure) => checks.push(check(
                "framework.effort.probe",
                "warn",
                "Runtime effort roster unavailable",
                &failure.message,
            )),
        }
    }
    if invocation
        .options
        .get("host")
        .is_some_and(|value| !value.is_null())
    {
        let requirements = framework.document["requires"]["commands"].as_object();
        if let Some(context) = &service.units {
            checks.retain(|row| row["id"] != "framework.host");
            for (name, requirement) in requirements.into_iter().flatten() {
                let argv = requirement["check"]
                    .as_array()
                    .map(|values| {
                        values
                            .iter()
                            .filter_map(Value::as_str)
                            .map(String::from)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_else(|| vec![name.clone(), "--version".into()]);
                let executable =
                    std::env::current_exe().map_err(|e| error("internal", e.to_string()))?;
                let mut environment = std::collections::BTreeMap::new();
                if std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() == Ok("1") {
                    environment.insert("AIRSHIP_TEST_NO_SERVICES".into(), "1".into());
                }
                let probe = airship_engine::host::probe::Spec {
                    argv,
                    cwd: service.home.clone(),
                    environment,
                    timeout_ms: 5000,
                    byte_limit: 65536,
                    terminal: false,
                    read_environment: Vec::new(),
                    input: None,
                };
                let result = airship_engine::host::probe::run(
                    context.launcher.server.clone(),
                    &context.launcher.paths,
                    &executable,
                    probe,
                )
                .await;
                let (level, detail) = match result {
                    Ok(output) if output.exit == Some(0) => ("pass", String::new()),
                    Ok(output) => ("fail", String::from_utf8_lossy(&output.stderr).into_owned()),
                    Err(failure) => ("warn", failure.to_string()),
                };
                checks.push(check(
                    &format!("framework.command.{name}"),
                    level,
                    &format!("Host requirement {name}"),
                    &detail,
                ));
            }
        }
    }
    verdict(&mut report)?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    #[test]
    fn deep_validation_executes_hooks_and_reports_failure_output()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt;
        let fixture = Fixture::new()?;
        let root = fixture.0.join("frameworks/synthetic-check");
        std::fs::create_dir_all(&root)?;
        std::fs::write(root.join("framework.json"), json!({"api":1,"name":"synthetic-check","version":"1.0.0","summary":"Synthetic validation","requires_core":">=1.0","status":{"exec":"check.sh"}}).to_string())?;
        let script = root.join("check.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\ncat >/dev/null\nprintf 'hook executed' >&2\nprintf '%s' '{\"api\":1,\"ok\":true,\"result\":{}}'\n",
        )?;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700))?;
        let request = Invocation {
            command: CommandId::FrameworkValidate,
            arguments: serde_json::from_value(json!({"name":"synthetic-check","deep":true}))?,
            options: Default::default(),
        };
        let report = read(&fixture.0, "fixture", &request).map_err(io_error)?;
        let rows = report["checks"].as_array().ok_or("checks")?;
        assert_eq!(
            rows.iter()
                .filter(|row| row["id"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("framework.hooks"))
                    && row["level"] == "pass"
                    && row["detail"]
                        .as_str()
                        .is_some_and(|detail| detail.contains("hook executed")))
                .count(),
            2
        );
        std::fs::write(
            &script,
            "#!/bin/sh\ncat >/dev/null\nprintf 'synthetic hook failure' >&2\nexit 4\n",
        )?;
        let failed = read(&fixture.0, "fixture", &request)
            .err()
            .ok_or("hook failure accepted")?;
        assert_eq!(failed.code, "framework_checks_failed");
        assert!(
            failed.details["checks"]
                .as_array()
                .ok_or("failure checks")?
                .iter()
                .any(|row| row["level"] == "fail"
                    && row["detail"]
                        .as_str()
                        .is_some_and(|detail| detail.contains("synthetic hook failure")))
        );
        Ok(())
    }
    struct Fixture(std::path::PathBuf);
    impl Fixture {
        fn new() -> Result<Self, Box<dyn std::error::Error>> {
            let path = std::env::temp_dir().join(format!(
                "airship-test-framework-commands-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path)?;
            let path = path.canonicalize()?;
            std::fs::write(
                path.join("config.json"),
                json!({"version":1,"self":"fixture","hosts":{"fixture":{}},"framework":"none"})
                    .to_string(),
            )?;
            Ok(Self(path))
        }
        fn read(&self, command: CommandId, arguments: Value) -> Result<Value, ErrorRecord> {
            read(
                &self.0,
                "fixture",
                &Invocation {
                    command,
                    arguments: serde_json::from_value(arguments)
                        .map_err(|e| error("internal", e.to_string()))?,
                    options: Default::default(),
                },
            )
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn io_error(error: ErrorRecord) -> std::io::Error {
        std::io::Error::other(format!("{}: {}", error.code, error.message))
    }
    #[test]
    fn read_commands_use_bundled_data_without_extracting() -> Result<(), Box<dyn std::error::Error>>
    {
        let fixture = Fixture::new()?;
        let description = fixture
            .read(CommandId::FrameworkDescribe, json!({}))
            .map_err(io_error)?;
        assert_eq!(description["roles"], json!([]));
        assert_eq!(
            fixture
                .read(CommandId::TiersLs, json!({}))
                .map_err(io_error)?["tiers"],
            json!([])
        );
        let listing = fixture
            .read(CommandId::FrameworkLs, json!({}))
            .map_err(io_error)?;
        assert!(
            listing["frameworks"]
                .as_array()
                .ok_or("rows")?
                .iter()
                .any(|row| row["name"] == "none" && row["active"] == true)
        );
        let show = fixture
            .read(
                CommandId::FrameworkShow,
                json!({"name":"default","block":"roles.build"}),
            )
            .map_err(io_error)?;
        assert!(show["resolved"]["roles"]["build"].is_object());
        assert!(!show["readme"].as_str().ok_or("readme")?.is_empty());
        assert!(!fixture.0.join("lib").exists());
        let report = fixture
            .read(CommandId::FrameworkValidate, json!({"deep":true}))
            .map_err(io_error)?;
        assert_eq!(report["verdict"], "warn");
        Ok(())
    }
    #[test]
    fn broken_validation_and_mutations_are_explicit() -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new()?;
        let missing = fixture
            .read(CommandId::FrameworkValidate, json!({"name":"missing"}))
            .err()
            .ok_or("expected failure")?;
        assert_eq!(missing.code, "framework_checks_failed");
        assert_eq!(missing.details["checks"][0]["level"], "fail");
        let invalid = fixture
            .read(CommandId::FrameworkSettings, json!({"key":"missing"}))
            .err()
            .ok_or("expected failure")?;
        assert_eq!(invalid.code, "unknown_key");
        for command in [
            CommandId::FrameworkUse,
            CommandId::FrameworkNew,
            CommandId::FrameworkEject,
        ] {
            assert_eq!(
                fixture
                    .read(command, json!({"name":"sample"}))
                    .err()
                    .ok_or("expected failure")?
                    .code,
                "bad_args"
            );
        }
        assert!(!fixture.0.join("frameworks").exists());
        Ok(())
    }
    #[test]
    fn native_effort_validation_distinguishes_failure_and_missing_metadata()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new()?;
        let config = Document::load(&fixture.0)
            .map_err(io_error)?
            .resolved(Some("fixture"), "operator", &fixture.0)
            .map_err(io_error)?;
        let framework = loader(&fixture.0, &config, false)
            .load("default", &Value::Null)
            .map_err(|failure| std::io::Error::other(failure.message))?;
        let rosters = json!({"hosts":[{"runtimes":{"claude":{"default_model":"synthetic-model","models":[{"id":"synthetic-model","efforts":["synthetic-effort"]}]}}}]});
        let checks = effort_checks(&framework, &config, &rosters);
        assert!(checks.iter().any(|row| row["level"] == "fail"));
        assert!(checks.iter().any(|row| row["level"] == "warn"));
        Ok(())
    }
    #[test]
    fn preview_renders_without_resolvers_or_extraction() -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new()?;
        let preview = fixture
            .read(
                CommandId::FrameworkShow,
                json!({"name":"default","render":"orchestrator"}),
            )
            .map_err(io_error)?;
        assert_eq!(preview["inputs"]["name"], "preview");
        assert_eq!(preview["inputs"]["resolver"], "skipped");
        let section = preview["tier_section"].as_str().ok_or("tier section")?;
        assert!(section.starts_with("Role defaults "));
        assert!(section.ends_with("product question.\n"));
        let brief = preview["brief"].as_str().ok_or("brief")?;
        assert!(brief.contains("preview") && brief.contains(section));
        let lane = fixture
            .read(
                CommandId::FrameworkShow,
                json!({"name":"default","render":"build"}),
            )
            .map_err(io_error)?;
        assert!(lane["tier_section"].is_null());
        assert!(!fixture.0.join("units").exists());
        assert!(!fixture.0.join("lib").exists());
        Ok(())
    }
    #[test]
    fn framework_publication_plans_validate_without_writing()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new()?;
        let invocation = Invocation {
            command: CommandId::FrameworkNew,
            arguments: serde_json::from_value(
                json!({"name":"sample","extends":"default","block":["roles.build","brief.pipeline"]}),
            )?,
            options: Default::default(),
        };
        let plan = publication(&fixture.0, "fixture", &invocation).map_err(io_error)?;
        let directory = plan.directories.first().ok_or("directory")?;
        let manifest: Value = serde_json::from_slice(&directory.files["framework.json"].bytes)?;
        assert_eq!(manifest["extends"], "default");
        assert!(manifest["roles"]["build"]["run"].is_string());
        assert!(!directory.path.exists());
        assert!(directory.files.contains_key("brief/20-pipeline.md"));
        assert!(directory.files.contains_key("prompts/build.md"));
        assert!(!directory.files.contains_key("prompts/review.md"));
        assert!(
            directory
                .files
                .values()
                .any(|file| file.executable && file.bytes.starts_with(b"#!/bin/sh"))
        );
        let eject = Invocation {
            command: CommandId::FrameworkEject,
            arguments: serde_json::from_value(json!({"name":"default","use":true}))?,
            options: Default::default(),
        };
        let plan = publication(&fixture.0, "fixture", &eject).map_err(io_error)?;
        let manifest: Value =
            serde_json::from_slice(&plan.directories[0].files["framework.json"].bytes)?;
        assert!(manifest.get("extends").is_none());
        assert_eq!(manifest["name"], "default-ejected");
        let skill = manifest["skills"]["handoff"]["dir"]
            .as_str()
            .ok_or("skill directory")?;
        assert!(
            plan.directories[0]
                .files
                .contains_key(&format!("{skill}/SKILL.md"))
        );
        assert!(plan.select.is_some());
        assert_eq!(plan.chain.len(), 1);
        assert!(!fixture.0.join("frameworks").exists());
        Ok(())
    }
    #[test]
    fn settings_tier_resolution_and_write_scope() -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new()?;
        let home = &fixture.0;
        std::fs::create_dir_all(home.join("frameworks/sample"))?;
        std::fs::write(home.join("frameworks/sample/framework.json"),json!({"api":1,"name":"sample","summary":"Synthetic framework","version":"1.0.0","requires_core":">=1.0,<2","settings":{"limit":{"type":"int","default":2}},"roles":{"work":{"kind":"lane","runtime":"fixture","permissions":{"allow":{"write_dirs":["/outside"]}}}},"tiers":{"default":"normal","order":["normal"],"levels":{"normal":{"effort":{"fixture":"low"}}}}}).to_string())?;
        std::fs::write(home.join("config.json"),json!({"version":1,"self":"fixture","hosts":{"fixture":{}},"framework":"sample","framework_settings":{"limit":3},"models":{"fixture":{"default":{"model":"synthetic-model"}}},"tiers":{"normal":{"fixture":{"effort":"medium"}}}}).to_string())?;
        assert_eq!(
            fixture
                .read(CommandId::FrameworkSettings, json!({"key":"limit"}))
                .map_err(io_error)?,
            json!({"key":"framework_settings.limit","value":3,"source":"config"})
        );
        let edit = Invocation {
            command: CommandId::FrameworkSettings,
            arguments: serde_json::from_value(json!({"key":"limit","value":"4"}))?,
            options: Default::default(),
        };
        let mapped = settings_edit(home, "fixture", &edit).map_err(io_error)?;
        assert_eq!(mapped.command, CommandId::ConfigSet);
        assert_eq!(mapped.arguments["key"], "framework_settings.limit");
        assert_eq!(mapped.arguments["value"], "4");
        let mut invalid = edit;
        invalid.arguments.insert("value".into(), json!("false"));
        assert!(settings_edit(home, "fixture", &invalid).is_err());
        let tiers = fixture
            .read(CommandId::TiersLs, json!({}))
            .map_err(io_error)?;
        assert_eq!(tiers["tiers"][0]["effort"]["fixture"], "medium");
        assert_eq!(tiers["tiers"][0]["model"]["fixture"], "synthetic-model");
        let report = fixture
            .read(CommandId::FrameworkValidate, json!({}))
            .err()
            .ok_or("expected scope failure")?;
        assert!(
            report.details["checks"]
                .as_array()
                .ok_or("checks")?
                .iter()
                .any(|row| row["id"] == "framework.write_dirs.work" && row["level"] == "fail")
        );
        Ok(())
    }
}
