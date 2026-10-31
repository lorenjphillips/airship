use super::*;
use airship_engine::{
    config::document,
    runtimes::{
        ReadAdapter,
        roster::{self, Roster},
    },
};
use std::collections::BTreeMap;

fn defaults(
    config: &Value,
    host: &str,
    adapters: &BTreeMap<String, ReadAdapter>,
) -> Result<Value, ErrorRecord> {
    let mut role_runtimes = json!({});
    for role in ["orchestrator", "lane", "agent"] {
        let key = format!("{role}_runtime");
        if let Some(runtime) = config["hosts"][host]["defaults"][&key]
            .as_str()
            .or(config["defaults"][&key].as_str())
        {
            role_runtimes[role] = json!(runtime);
        }
    }
    let mut runtimes = json!({});
    for (runtime, adapter) in adapters {
        let mut rows = json!({});
        for role in ["default", "orchestrator", "lane", "agent"] {
            rows[role] =
                roster::defaults_row(config, host, runtime, role, *adapter, &Roster::default())?;
        }
        runtimes[runtime] = rows;
    }
    Ok(json!({"host":host, "role_runtimes":role_runtimes, "runtimes":runtimes}))
}

pub async fn dispatch(service: &Service) -> DispatchResult {
    let home = service.home.clone();
    let host = service.host.clone();
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "runtime context is unavailable"))?;
    let adapters: BTreeMap<_, _> = context
        .read_adapters
        .iter()
        .filter(|(name, _)| {
            roster::visible(name, std::env::var("AIRSHIP_TEST").as_deref() == Ok("1"))
        })
        .map(|(name, adapter)| (name.clone(), *adapter))
        .collect();
    let document = document::Document::load(&home)?;
    let mut config = document::defaults("")?;
    document::merge(&mut config, &document.raw);
    let mut result = defaults(&config, &host, &adapters)?;
    for (runtime, adapter) in &adapters {
        let cached = cached_roster(service, runtime).await?;
        for role in ["default", "orchestrator", "lane", "agent"] {
            result["runtimes"][runtime][role] =
                roster::defaults_row(&config, &host, runtime, role, *adapter, &cached)?;
        }
    }
    Ok((result, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_defaults_and_unknown_runtime_window() -> Result<(), ErrorRecord> {
        let config = json!({"defaults":{"agent_runtime":"synthetic"},
            "models":{"synthetic":{"default":{"model":"synthetic-model","effort":"high"}}},
            "context":{"synthetic":{"limit":100000}}});
        let adapters = BTreeMap::from([("synthetic".into(), ReadAdapter::Codex)]);
        let result = defaults(&config, "box-a", &adapters)?;
        assert_eq!(result["role_runtimes"]["agent"], "synthetic");
        assert_eq!(
            result["runtimes"]["synthetic"]["agent"]["model"],
            "synthetic-model"
        );
        assert_eq!(
            result["runtimes"]["synthetic"]["agent"]["ctx_limit"],
            100000
        );
        assert!(result["runtimes"]["synthetic"]["agent"]["ctx_window"].is_null());
        Ok(())
    }
}

pub async fn providers(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
    secret_input: Option<airship_protocol::ipc::SecretInput>,
) -> DispatchResult {
    use airship_engine::{runtimes::providers, secrets};
    if invocation.command == CommandId::InternalProviderExec {
        provider_execution_identity(service, caller)?;
        return Ok((json!({"accepted":true}), None));
    }
    if invocation.command == CommandId::InternalProviderInUse {
        let providers::Reply::InUse(in_use) = provider_request(
            service,
            providers::Request::InUse(text(invocation, "id").into()),
        )
        .await?
        else {
            return Err(error("internal", "unexpected provider reference reply"));
        };
        return Ok((json!({"id":text(invocation,"id"),"in_use":in_use}), None));
    }
    let document = document::Document::load(&service.home)?;
    let config = document.resolved(Some(&service.host), "", &service.home)?;
    let records = providers::configured(&config)?;
    if invocation.command == CommandId::ProvidersLs {
        let mut rows = Vec::new();
        for provider in records.values() {
            let DbReply::Secrets(present) = service
                .writer
                .submit(DbRequest::Secrets(secrets::Request::Present(
                    provider.id.clone(),
                )))
                .await
                .map_err(|_| {
                    error(
                        "provider_secret_unavailable",
                        "provider credential store is unavailable",
                    )
                })?
            else {
                return Err(error("internal", "unexpected credential store reply"));
            };
            let mut row = serde_json::to_value(provider)
                .map_err(|_| error("internal", "provider metadata serialization failed"))?;
            row["key_present"] = present["key_present"].clone();
            let fetched = match provider_request(
                service,
                providers::Request::Cached {
                    id: provider.id.clone(),
                    endpoint: provider.base_url.clone(),
                },
            )
            .await?
            {
                providers::Reply::Cached(models) => models,
                _ => return Err(error("internal", "unexpected provider cache reply")),
            };
            row["models"] = json!(provider.model_rows_with(&fetched));
            rows.push(row);
        }
        return Ok((json!({"providers":rows}), None));
    }
    if invocation.command == CommandId::ProvidersRm && !records.contains_key(text(invocation, "id"))
    {
        return Err(error(
            "provider_not_found",
            "provider metadata is not configured",
        ));
    }
    if matches!(
        invocation.command,
        CommandId::ProvidersAdd | CommandId::ProvidersRm
    ) {
        return provider_metadata(service, caller, invocation, key, secret_input, &document).await;
    }
    let id = text(invocation, "id");
    if invocation.command == CommandId::ProvidersKey {
        let stdin = flag(invocation, "stdin");
        if stdin && !records.contains_key(id) {
            return Err(error(
                "provider_not_found",
                "provider metadata is not configured",
            ));
        }
        let remove = flag(invocation, "remove");
        let dry_run = flag(invocation, "dry_run");
        if stdin == remove || !dry_run && stdin != secret_input.is_some() {
            return Err(error(
                "bad_args",
                "select exactly one of --stdin or --remove",
            ));
        }
        let key =
            key.ok_or_else(|| error("bad_args", "provider key mutation requires a request key"))?;
        let authorization = Authorization::for_caller(caller, true, None)
            .map_err(storage_error)?
            .at_policy(framework::policy(service).await?);
        let reply = service
            .writer
            .submit(DbRequest::Secrets(secrets::Request::Change(
                secrets::Mutation {
                    authorization,
                    generation: service.generation.clone(),
                    key: RequestKey {
                        random: key.random,
                        issued_at: key.issued_at,
                    },
                    id: id.into(),
                    value: secret_input,
                    dry_run,
                },
            )))
            .await
            .map_err(|_| {
                error(
                    "provider_secret_unavailable",
                    "provider credential store is unavailable",
                )
            })?;
        return match reply {
            DbReply::Secrets(data) => Ok((data, None)),
            _ => Err(error("internal", "unexpected credential store reply")),
        };
    }
    let provider = records
        .get(id)
        .ok_or_else(|| error("provider_not_found", "provider metadata is not configured"))?;
    if matches!(
        invocation.command,
        CommandId::ProvidersModels | CommandId::ProvidersTest
    ) {
        let mut fetched = match provider_request(
            service,
            providers::Request::Cached {
                id: id.into(),
                endpoint: provider.base_url.clone(),
            },
        )
        .await?
        {
            providers::Reply::Cached(models) => models,
            _ => return Err(error("internal", "unexpected provider cache reply")),
        };
        if invocation.command == CommandId::ProvidersTest || flag(invocation, "refresh") {
            if flag(invocation, "dry_run") {
                return Ok((json!({"id":id,"dry_run":true}), None));
            }
            let providers::Reply::Prepared(probe) =
                provider_request(service, providers::Request::Prepare(id.into())).await?
            else {
                return Err(error("internal", "unexpected provider probe reply"));
            };
            fetched = probe.execute().await?;
            if invocation.command == CommandId::ProvidersTest {
                return Ok((
                    json!({"id":id,"connected":true,"model_count":fetched.len()}),
                    None,
                ));
            }
            provider_request(
                service,
                providers::Request::Save {
                    id: id.into(),
                    endpoint: provider.base_url.clone(),
                    models: fetched.clone(),
                },
            )
            .await?;
        }
        return Ok((
            json!({"id":id,"models":provider.model_rows_with(&fetched)}),
            None,
        ));
    }
    Err(ErrorRecord::not_implemented(invocation.command.wire()))
}

async fn provider_request(
    service: &Service,
    request: airship_engine::runtimes::providers::Request,
) -> Result<airship_engine::runtimes::providers::Reply, ErrorRecord> {
    match service
        .writer
        .submit(DbRequest::Providers(request))
        .await
        .map_err(storage_error)?
    {
        DbReply::Providers(reply) => reply,
        _ => Err(error("internal", "unexpected provider writer reply")),
    }
}

fn provider_from_invocation(
    invocation: &Invocation,
) -> Result<airship_engine::runtimes::providers::Provider, ErrorRecord> {
    let mut headers = BTreeMap::new();
    for header in invocation
        .arguments
        .get("header")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let (name, value) = header
            .as_str()
            .and_then(|header| header.split_once('='))
            .ok_or_else(|| error("invalid_value", "provider headers require NAME=VALUE"))?;
        if headers
            .keys()
            .any(|previous: &String| previous.eq_ignore_ascii_case(name))
        {
            return Err(error("invalid_value", "duplicate provider header"));
        }
        headers.insert(name.into(), value.into());
    }
    let provider = airship_engine::runtimes::providers::Provider {
        id: text(invocation, "id").into(),
        name: text(invocation, "name").into(),
        base_url: text(invocation, "base_url").into(),
        wire_api: text(invocation, "wire_api").into(),
        headers,
        models: invocation
            .arguments
            .get("model")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(String::from)
            .collect(),
    };
    provider.validate()?;
    Ok(provider)
}

async fn provider_metadata(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
    secret_input: Option<airship_protocol::ipc::SecretInput>,
    document: &document::Document,
) -> DispatchResult {
    use airship_engine::{config::write, secrets};
    if !document.controller {
        return Err(error(
            "not_controller",
            "provider metadata changes require the controller",
        ));
    }
    if caller.restrictions().read_only {
        return Err(error(
            "operator_only",
            "read-only callers cannot change providers",
        ));
    }
    let id = text(invocation, "id");
    if !secrets::valid_id(id) {
        return Err(error("invalid_value", "invalid provider id"));
    }
    let host = invocation
        .options
        .get("host")
        .and_then(Value::as_str)
        .map(String::from);
    let remove = invocation.command == CommandId::ProvidersRm;
    let dry_run = flag(invocation, "dry_run");
    let value = if remove {
        let targets = host
            .as_ref()
            .map(|host| vec![host.clone()])
            .unwrap_or_else(|| {
                document.raw["hosts"]
                    .as_object()
                    .into_iter()
                    .flat_map(|hosts| hosts.keys().cloned())
                    .collect()
            });
        for target in targets.into_iter().filter(|target| target != &service.host) {
            let query = Invocation {
                command: CommandId::InternalProviderInUse,
                arguments: json!({"id":id}).as_object().cloned().unwrap_or_default(),
                options: Default::default(),
            };
            let result = config::remote(service, caller, query, &target, None).await?;
            if result["in_use"] == true {
                return Err(error(
                    "provider_in_use",
                    "provider is used by a managed unit on an inventory host",
                ));
            }
            if !result["in_use"].is_boolean() {
                return Err(error(
                    "unreachable",
                    "provider reference check is incomplete",
                ));
            }
        }
        None
    } else {
        if flag(invocation, "stdin") && secret_input.is_none() && !dry_run {
            return Err(error("bad_args", "provider key input is missing"));
        }
        Some(
            serde_json::to_value(provider_from_invocation(invocation)?)
                .map_err(|_| error("internal", "provider serialization failed"))?,
        )
    };
    let key = key.ok_or_else(|| error("bad_args", "provider metadata requires a request key"))?;
    let key = RequestKey {
        random: key.random,
        issued_at: key.issued_at,
    };
    caller
        .admit_with_helpers(
            &NativeProcessInspector,
            &scope(&service.host, service.uid, &service.current_roots().await?),
            &framework::roots(service).await?,
        )
        .map_err(|failure| error(failure.code(), failure.to_string()))?;
    let target = host.clone().unwrap_or_else(|| service.host.clone());
    let authorization = Authorization::for_caller(caller, true, None)
        .map_err(storage_error)?
        .at_policy(framework::policy(service).await?);
    let reply = service
        .writer
        .submit(DbRequest::ConfigWrite(write::Request {
            authorization: authorization.clone(),
            generation: service.generation.clone(),
            key: key.clone(),
            action: write::Action::Edit(write::Edit {
                key: format!("providers.{id}"),
                value: value.clone(),
                host,
            }),
            dry_run,
        }))
        .await
        .map_err(storage_error)?;
    let DbReply::ConfigWritten(saved) = reply else {
        return Err(error("internal", "unexpected provider metadata reply"));
    };
    let mut data = match saved {
        Ok(data) => data,
        Err(failure) if failure.code == "partial" => failure.details,
        Err(failure) => return Err(failure),
    };
    if dry_run {
        return Ok((data, None));
    }
    let (pushed, failed) = config::push_pending(service, caller, false).await?;
    let mut acknowledged = pushed.clone();
    for host in data["stale"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if acknowledged.iter().any(|pushed| pushed == host) {
            continue;
        }
        let DbReply::ConfigControlled(state) = service
            .writer
            .submit(DbRequest::ConfigControl(
                airship_engine::config::control::Request::PublicationState(host.into()),
            ))
            .await
            .map_err(storage_error)?
        else {
            return Err(error("internal", "unexpected provider publication state"));
        };
        if state["stale"] == false && state["digest"].is_string() {
            acknowledged.push(host.into());
        }
    }
    let stale = provider_publication_stale(&data, &acknowledged, failed);
    data["remote_pushed"] = json!(pushed);
    data["stale"] = json!(stale);
    if (secret_input.is_some() || remove) && !stale.iter().any(|host| host == &target) {
        let key = secrets::metadata_key(key);
        if target == service.host {
            service
                .writer
                .submit(DbRequest::Secrets(secrets::Request::Change(
                    secrets::Mutation {
                        authorization,
                        generation: service.generation.clone(),
                        key,
                        id: id.into(),
                        value: secret_input,
                        dry_run: false,
                    },
                )))
                .await
                .map_err(|_| {
                    error(
                        "provider_secret_unavailable",
                        "provider metadata saved; credential store change is incomplete",
                    )
                })?;
        } else {
            let invocation = Invocation {
                command: CommandId::ProvidersKey,
                arguments: json!({"id":id,"stdin":!remove,"remove":remove})
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
                options: json!({"host":target})
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
            };
            provider_remote(
                service,
                caller,
                invocation,
                &target,
                secret_input,
                airship_protocol::ipc::RequestKey {
                    random: key.random,
                    issued_at: key.issued_at,
                },
            )
            .await?;
        }
    }
    if remove {
        data["removed"] = json!(id);
    } else {
        data["provider"] = value.unwrap_or(Value::Null);
    }
    if !stale.is_empty() {
        let mut failure = error(
            "partial",
            "provider metadata saved; some hosts remain stale",
        );
        failure.details = data;
        return Err(failure);
    }
    Ok((data, None))
}

fn provider_publication_stale(
    saved: &Value,
    pushed: &[String],
    failed: Vec<String>,
) -> Vec<String> {
    let mut stale: std::collections::BTreeSet<String> = failed.into_iter().collect();
    for host in saved["stale"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if !pushed.iter().any(|pushed| pushed == host) {
            stale.insert(host.into());
        }
    }
    stale.into_iter().collect()
}

#[cfg(test)]
mod provider_metadata_tests {
    use super::*;

    #[test]
    fn remote_credentials_wait_for_metadata_publication_acknowledgment() {
        let saved = json!({"stale":["box-a","box-b","box-c"]});
        assert_eq!(
            provider_publication_stale(&saved, &["box-a".into()], vec!["box-b".into()]),
            vec!["box-b", "box-c"]
        );
        assert!(
            provider_publication_stale(
                &saved,
                &["box-a".into(), "box-b".into(), "box-c".into()],
                Vec::new()
            )
            .is_empty()
        );
    }

    #[test]
    fn metadata_never_accepts_credential_headers() -> Result<(), ErrorRecord> {
        let mut invocation = Invocation {command:CommandId::ProvidersAdd,
            arguments:json!({"id":"example","name":"Example","base_url":"https://example.invalid/v1","wire_api":"responses","model":["manual-model"],"header":["X-Client=example"]}).as_object().cloned().unwrap_or_default(),options:Default::default()};
        let provider = provider_from_invocation(&invocation)?;
        assert_eq!(provider.models, ["manual-model"]);
        for header in [
            "Authorization=private",
            "X-Api-Key=private",
            "Cookie=private",
            "missing-delimiter",
        ] {
            invocation
                .arguments
                .insert("header".into(), json!([header]));
            let failure = provider_from_invocation(&invocation)
                .err()
                .ok_or_else(|| error("internal", "credential header accepted"))?;
            assert!(!failure.message.contains("private"));
        }
        invocation
            .arguments
            .insert("header".into(), json!(["X-Client=a", "x-client=b"]));
        assert!(provider_from_invocation(&invocation).is_err());
        Ok(())
    }
}

fn model_edits(
    invocation: &Invocation,
    adapter: ReadAdapter,
) -> Result<Vec<airship_engine::config::write::Edit>, ErrorRecord> {
    use airship_engine::{
        config::{models::Limit, write::Edit},
        runtimes::providers,
    };
    let runtime = text(invocation, "runtime");
    let host = invocation
        .options
        .get("host")
        .and_then(Value::as_str)
        .map(String::from);
    let edit = |key: String, value| Edit {
        key,
        value,
        host: host.clone(),
    };
    if invocation.command == CommandId::ModelsCtx {
        let prefix = format!("context.{runtime}");
        let mut edits = vec![
            edit(format!("{prefix}.limit"), None),
            edit(format!("{prefix}.limit_pct"), None),
        ];
        let value = text(invocation, "limit");
        if value != "auto" {
            match Limit::parse(value)? {
                Limit::Tokens(tokens) => edits[0].value = Some(json!(tokens)),
                Limit::Percent(percent) => edits[1].value = Some(json!(percent)),
            }
        }
        return Ok(edits);
    }
    let role = text(invocation, "role");
    let tier = text(invocation, "tier");
    if !tier.is_empty()
        && (!tier
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            || tier.len() > 64)
    {
        return Err(error("invalid_value", "invalid tier name"));
    }
    let prefix = if tier.is_empty() {
        format!("models.{runtime}.{role}")
    } else {
        format!("tiers.{tier}.{runtime}")
    };
    let model = text(invocation, "model");
    if model.is_empty() || model.len() > 1024 || model.chars().any(char::is_control) {
        return Err(error("invalid_value", "invalid model id"));
    }
    let mut edits = vec![edit(
        format!("{prefix}.model"),
        Some(if model == "default" {
            Value::Null
        } else {
            json!(model)
        }),
    )];
    if let Some(effort) = invocation.arguments.get("effort").and_then(Value::as_str) {
        if effort.is_empty() || effort.len() > 128 || effort.chars().any(char::is_control) {
            return Err(error("invalid_effort", "invalid effort value"));
        }
        edits.push(edit(format!("{prefix}.effort"), Some(json!(effort))));
    }
    if let Some(provider) = invocation.arguments.get("provider").and_then(Value::as_str) {
        if !provider.is_empty() && !providers::supports(adapter) {
            return Err(error(
                "provider_unsupported",
                "runtime does not support custom providers",
            ));
        }
        if !provider.is_empty() && !airship_engine::secrets::valid_id(provider) {
            return Err(error("invalid_value", "invalid provider id"));
        }
        edits.push(edit(format!("{prefix}.provider"), Some(json!(provider))));
    }
    Ok(edits)
}

pub async fn model_write(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> DispatchResult {
    use airship_engine::config::write;
    caller
        .require_verified()
        .map_err(|failure| error(failure.code(), failure.to_string()))?;
    if caller.restrictions().read_only {
        return Err(error(
            "operator_only",
            "read-only callers cannot change model settings",
        ));
    }
    let runtime = text(invocation, "runtime");
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "runtime context is unavailable"))?;
    let adapter = *context
        .read_adapters
        .get(runtime)
        .ok_or_else(|| error("runtime_not_installed", "runtime adapter is unavailable"))?;
    let edits = model_edits(invocation, adapter)?;
    let document = document::Document::load(&service.home)?;
    if let Some(provider) = invocation
        .arguments
        .get("provider")
        .and_then(Value::as_str)
        .filter(|provider| !provider.is_empty())
    {
        let config = document.resolved(
            invocation.options.get("host").and_then(Value::as_str),
            "",
            &service.home,
        )?;
        if !airship_engine::runtimes::providers::configured(&config)?.contains_key(provider) {
            return Err(error(
                "provider_not_found",
                "provider metadata is not configured",
            ));
        }
    }
    let cached = if invocation
        .options
        .get("host")
        .and_then(Value::as_str)
        .is_none_or(|host| host == service.host)
    {
        cached_roster(service, runtime).await?
    } else {
        Roster::default()
    };
    let mut proposed = document;
    for edit in &edits {
        proposed.raw = proposed.changed(&edit.key, edit.value.clone(), edit.host.as_deref())?;
    }
    let mut proposed_config = document::defaults("")?;
    document::merge(&mut proposed_config, &proposed.raw);
    let selected_host = invocation
        .options
        .get("host")
        .and_then(Value::as_str)
        .unwrap_or(&service.host);
    let selected_role = invocation
        .arguments
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or("default");
    roster::defaults_row(
        &proposed_config,
        selected_host,
        runtime,
        selected_role,
        adapter,
        &cached,
    )?;
    if invocation
        .arguments
        .get("provider")
        .and_then(Value::as_str)
        .filter(|provider| !provider.is_empty())
        .is_none()
        && let Some(effort) = invocation.arguments.get("effort").and_then(Value::as_str)
        && let Some(model) = cached
            .models
            .iter()
            .find(|model| model.id == text(invocation, "model"))
        && !model.efforts.is_empty()
        && !model.efforts.iter().any(|valid| valid == effort)
    {
        let mut failure = error(
            "invalid_effort",
            "effort is not supported by the selected model",
        );
        failure.details = json!({"valid":model.efforts});
        return Err(failure);
    }
    let key = key.ok_or_else(|| error("bad_args", "model settings require a request key"))?;
    let authorization = Authorization::for_caller(caller, false, None)
        .map_err(storage_error)?
        .at_policy(framework::policy(service).await?);
    let DbReply::ConfigWritten(result) = service
        .writer
        .submit(DbRequest::ConfigWrite(write::Request {
            authorization,
            generation: service.generation.clone(),
            key: RequestKey {
                random: key.random,
                issued_at: key.issued_at,
            },
            action: write::Action::Batch(edits),
            dry_run: flag(invocation, "dry_run"),
        }))
        .await
        .map_err(storage_error)?
    else {
        return Err(error("internal", "unexpected model settings reply"));
    };
    let mut data = match result {
        Ok(data) => data,
        Err(failure) if failure.code == "partial" => failure.details,
        Err(failure) => return Err(failure),
    };
    if !flag(invocation, "dry_run") {
        let (pushed, stale) = config::push_pending(service, caller, false).await?;
        data["remote_pushed"] = json!(pushed);
        data["stale"] = json!(stale);
        if !stale.is_empty() {
            let mut failure = error("partial", "model settings saved; some hosts remain stale");
            failure.details = data;
            return Err(failure);
        }
        let document = document::Document::load(&service.home)?;
        let mut config = document::defaults("")?;
        document::merge(&mut config, &document.raw);
        let host = invocation
            .options
            .get("host")
            .and_then(Value::as_str)
            .unwrap_or(&service.host);
        data["effective"] =
            roster::defaults_row(&config, host, runtime, selected_role, adapter, &cached)?;
    }
    Ok((data, None))
}

#[cfg(test)]
mod model_write_tests {
    use super::*;
    #[test]
    fn shorthand_edits_keep_settings_in_one_publication() -> Result<(), ErrorRecord> {
        let mut invocation = Invocation {command:CommandId::ModelsUse,arguments:json!({"runtime":"codex","model":"synthetic-model","role":"agent","effort":"high","provider":"example"}).as_object().cloned().unwrap_or_default(),options:Default::default()};
        let edits = model_edits(&invocation, ReadAdapter::Codex)?;
        assert_eq!(edits.len(), 3);
        assert_eq!(edits[0].key, "models.codex.agent.model");
        invocation.command = CommandId::ModelsCtx;
        invocation.arguments = json!({"runtime":"codex","limit":"70%"})
            .as_object()
            .cloned()
            .unwrap_or_default();
        let edits = model_edits(&invocation, ReadAdapter::Codex)?;
        assert!(edits[0].value.is_none());
        assert_eq!(edits[1].value, Some(json!(70.0)));
        invocation.arguments.insert("limit".into(), json!("auto"));
        assert!(
            model_edits(&invocation, ReadAdapter::Codex)?
                .iter()
                .all(|edit| edit.value.is_none())
        );
        Ok(())
    }
}

pub(super) async fn gather<F: std::future::Future>(futures: Vec<F>) -> Vec<F::Output> {
    use std::task::Poll;
    let mut pending = futures
        .into_iter()
        .map(|future| Some(Box::pin(future)))
        .collect::<Vec<_>>();
    let mut results = (0..pending.len()).map(|_| None).collect::<Vec<_>>();
    std::future::poll_fn(|context| {
        for (index, future) in pending.iter_mut().enumerate() {
            if let Some(work) = future
                && let Poll::Ready(value) = work.as_mut().poll(context)
            {
                results[index] = Some(value);
                *future = None;
            }
        }
        if pending.iter().all(Option::is_none) {
            Poll::Ready(results.iter_mut().filter_map(Option::take).collect())
        } else {
            Poll::Pending
        }
    })
    .await
}
async fn runtime_cache(
    service: &Service,
    request: roster::CacheRequest,
) -> Result<Option<Value>, ErrorRecord> {
    match service
        .writer
        .submit(DbRequest::RuntimeCache(request))
        .await
        .map_err(storage_error)?
    {
        DbReply::RuntimeCache(value) => Ok(value),
        _ => Err(error("internal", "unexpected runtime cache reply")),
    }
}
fn probe_context(
    service: &Service,
) -> Result<(&airship_engine::units::Launcher, std::path::PathBuf), ErrorRecord> {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "runtime context is unavailable"))?;
    let executable = std::env::current_exe()
        .map_err(|_| error("internal", "native helper executable is unavailable"))?;
    Ok((&context.launcher, executable))
}
pub(super) async fn native_probe(
    service: &Service,
    adapter: ReadAdapter,
    kind: &str,
    cwd: Option<&Path>,
) -> Result<airship_engine::host::probe::Output, ErrorRecord> {
    probe_argv(service, roster::native_argv(adapter, kind), kind, cwd).await
}
async fn probe_argv(
    service: &Service,
    argv: Vec<String>,
    kind: &str,
    cwd: Option<&Path>,
) -> Result<airship_engine::host::probe::Output, ErrorRecord> {
    let (launcher, executable) = probe_context(service)?;
    let spec = airship_engine::host::probe::Spec {
        argv,
        cwd: cwd.unwrap_or(&service.home).to_owned(),
        environment: BTreeMap::new(),
        timeout_ms: if kind == "status" { 8000 } else { 5000 },
        byte_limit: if kind == "roster" {
            2 * 1024 * 1024
        } else {
            65536
        },
        terminal: false,
        read_environment: Vec::new(),
        input: None,
    };
    airship_engine::host::probe::run(launcher.server.clone(), &launcher.paths, &executable, spec)
        .await
        .map_err(|_| {
            error(
                "not_ready",
                "managed runtime probe failed; a running managed server is required",
            )
        })
}
async fn native_environment(service: &Service) -> Result<BTreeMap<String, String>, ErrorRecord> {
    let (launcher, executable) = probe_context(service)?;
    let spec = airship_engine::host::probe::Spec {
        argv: Vec::new(),
        cwd: service.home.clone(),
        environment: BTreeMap::new(),
        timeout_ms: 5000,
        byte_limit: 65536,
        terminal: false,
        read_environment: ["HOME", "CODEX_HOME", "CLAUDE_CONFIG_DIR", "ANTHROPIC_MODEL"]
            .into_iter()
            .map(String::from)
            .collect(),
        input: None,
    };
    let output = airship_engine::host::probe::run(
        launcher.server.clone(),
        &launcher.paths,
        &executable,
        spec,
    )
    .await
    .map_err(|_| error("not_ready", "managed runtime context is unavailable"))?;
    serde_json::from_slice(&output.stdout)
        .map_err(|_| error("not_ready", "managed runtime environment is unavailable"))
}
async fn runtime_tools(
    service: &Service,
    runtime: &str,
    adapter: ReadAdapter,
    refresh: bool,
) -> Result<Value, ErrorRecord> {
    let key = format!("tools:{runtime}");
    if !refresh
        && let Some(value) = runtime_cache(
            service,
            roster::CacheRequest::Get {
                key: key.clone(),
                version: None,
                max_age: 600,
            },
        )
        .await?
    {
        return Ok(value);
    }
    let runtime_adapter = service
        .units
        .as_ref()
        .and_then(|context| context.runtimes.get(runtime))
        .ok_or_else(|| error("runtime_not_installed", "runtime adapter is unavailable"))?;
    let mut results = gather(
        ["version", "status", "help"]
            .into_iter()
            .map(|kind| probe_argv(service, runtime_adapter.probe_argv(kind), kind, None))
            .collect(),
    )
    .await
    .into_iter();
    let version = results
        .next()
        .ok_or_else(|| error("internal", "missing runtime version probe"))??;
    let installed = version.exit != Some(127);
    let native_version = if version.exit == Some(0) {
        roster::native_version(&version.stdout, &version.stderr)
    } else {
        None
    };
    let status = results.next().and_then(Result::ok).and_then(|output| {
        airship_engine::runtimes::signin::status(
            adapter,
            output.exit,
            &output.stdout,
            &output.stderr,
        )
    });
    let help = results
        .next()
        .and_then(Result::ok)
        .filter(|output| output.exit == Some(0))
        .map(|output| roster::help_metadata(&output.stdout))
        .unwrap_or_else(|| json!({}));
    let mut value = roster::tool_row(
        adapter,
        runtime,
        installed,
        native_version.as_deref(),
        status,
    );
    if help["auto"] != true {
        value["permission_modes"] = json!(["ask", "unattended"]);
    }
    value["discovery"] = help;
    runtime_cache(
        service,
        roster::CacheRequest::Put {
            key,
            version: native_version.unwrap_or_default(),
            data: value.clone(),
        },
    )
    .await?;
    Ok(value)
}
async fn runtime_roster(
    service: &Service,
    runtime: &str,
    adapter: ReadAdapter,
    refresh: bool,
) -> Result<(Value, Roster), ErrorRecord> {
    let mut tools = runtime_tools(service, runtime, adapter, refresh).await?;
    let version = tools["version"].as_str().unwrap_or_default().to_owned();
    let key = format!("models:{runtime}");
    if !refresh
        && let Some(saved) = runtime_cache(
            service,
            roster::CacheRequest::Get {
                key: key.clone(),
                version: Some(version.clone()),
                max_age: 600,
            },
        )
        .await?
    {
        tools["roster_at"] = saved.get("_roster_at").cloned().unwrap_or(Value::Null);
        if let Ok(roster) = serde_json::from_value(saved) {
            return Ok((tools, roster));
        }
    }
    if tools["installed"] == false {
        return Ok((tools, Roster::default()));
    }
    let environment = native_environment(service).await?;
    let native = if roster::has_native_roster(adapter) {
        native_probe(service, adapter, "roster", None)
            .await
            .ok()
            .filter(|output| output.exit == Some(0))
            .and_then(|output| serde_json::from_slice::<Value>(&output.stdout).ok())
    } else {
        None
    };
    let help = tools["discovery"].clone();
    let roster = tokio::task::spawn_blocking(move || {
        roster::load_native(adapter, &environment, &help, native.as_ref())
    })
    .await
    .map_err(|_| error("internal", "native metadata worker failed"))??;
    let fetched_at = now();
    tools["roster_at"] = json!(fetched_at);
    let mut saved = serde_json::to_value(&roster)
        .map_err(|_| error("internal", "roster serialization failed"))?;
    saved["_roster_at"] = json!(fetched_at);
    runtime_cache(
        service,
        roster::CacheRequest::Put {
            key,
            version,
            data: saved,
        },
    )
    .await?;
    Ok((tools, roster))
}
pub async fn runtime_reads(service: &Service, invocation: &Invocation) -> DispatchResult {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "runtime context is unavailable"))?;
    let requested = text(invocation, "runtime");
    let refresh = flag(invocation, "refresh");
    let adapters = context
        .read_adapters
        .iter()
        .filter(|(name, _)| requested.is_empty() || requested == name.as_str())
        .map(|(name, adapter)| (name.clone(), *adapter))
        .collect::<Vec<_>>();
    if invocation.command == CommandId::RuntimesLs {
        let results = gather(
            adapters
                .iter()
                .map(|(name, adapter)| runtime_tools(service, name, *adapter, false))
                .collect(),
        )
        .await;
        let runtimes = results.into_iter().collect::<Result<Vec<_>, _>>()?;
        return Ok((json!({"runtimes":runtimes}), None));
    }
    let document = document::Document::load(&service.home)?;
    let config = document.resolved(Some(&service.host), "", &service.home)?;
    let results = gather(
        adapters
            .iter()
            .map(|(name, adapter)| runtime_roster(service, name, *adapter, refresh))
            .collect(),
    )
    .await;
    let mut rows = json!({});
    for ((name, _), result) in adapters.into_iter().zip(results) {
        let (tools, mut roster) = result?;
        for id in config["models"][&name]["extra"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            roster.include_configured(id, config["models"][&name]["windows"][id].as_u64());
        }
        for role in ["default", "orchestrator", "lane", "agent"] {
            if config["models"][&name][role]["provider"].as_str().is_none()
                && let Some(id) = config["models"][&name][role]["model"].as_str()
            {
                roster.include_configured(id, config["models"][&name]["windows"][id].as_u64());
            }
        }
        rows[&name] = json!({"installed":tools["installed"],"version":tools["version"],"min_version":tools["min_version"],"logged_in":tools["logged_in"],"roster_at":tools["roster_at"],"roster_source":"native","default_model":roster.default_model,"default_source":"runtime","models":roster.models.into_iter().filter(|model|flag(invocation,"all")||!model.hidden).collect::<Vec<_>>()});
    }
    Ok((json!({"hosts":[{"id":service.host,"runtimes":rows}]}), None))
}

use airship_engine::runtimes::signin;
enum SignInInput {
    Code(String),
    Cancel,
}
fn sign_in_workers()
-> &'static tokio::sync::Mutex<BTreeMap<String, tokio::sync::mpsc::Sender<SignInInput>>> {
    static WORKERS: std::sync::OnceLock<
        tokio::sync::Mutex<BTreeMap<String, tokio::sync::mpsc::Sender<SignInInput>>>,
    > = std::sync::OnceLock::new();
    WORKERS.get_or_init(|| tokio::sync::Mutex::new(BTreeMap::new()))
}
async fn sign_in_request(
    writer: &Writer,
    request: signin::Request,
) -> Result<signin::Reply, ErrorRecord> {
    match writer
        .submit(DbRequest::SignIn(request))
        .await
        .map_err(storage_error)?
    {
        DbReply::SignIn(reply) => reply,
        _ => Err(error("internal", "unexpected sign-in writer reply")),
    }
}
async fn current_attempt(
    writer: &Writer,
    runtime: &str,
) -> Result<Option<signin::Attempt>, ErrorRecord> {
    match sign_in_request(writer, signin::Request::Read(runtime.into())).await? {
        signin::Reply::Attempt(attempt) => Ok(attempt),
        _ => Err(error("internal", "unexpected sign-in attempt reply")),
    }
}
struct SignInJob {
    writer: Arc<Writer>,
    server: airship_engine::host::tmux::ManagedServer,
    paths: Paths,
    executable: PathBuf,
    adapter: ReadAdapter,
    runtime: String,
    attempt: signin::Attempt,
    argv: Vec<String>,
}
impl SignInJob {
    async fn run(
        &self,
        mut input: tokio::sync::mpsc::Receiver<SignInInput>,
    ) -> Result<(), ErrorRecord> {
        use airship_engine::host::probe::{Event, Helper, Spec};
        let mut helper = Helper::open(self.server.clone(), &self.paths, &self.executable)
            .await
            .map_err(|_| {
                error(
                    "sign_in_unsupported",
                    "managed sign-in context is unavailable",
                )
            })?;
        let root = storage::LaunchRoot::from_managed(
            &ManagedRoot {
                process: helper.process().clone(),
                unit_id: self.attempt.id.clone(),
                launch_id: self.attempt.id.clone(),
                restrictions: Default::default(),
                known_descendants: Vec::new(),
            },
            0,
            now(),
        );
        let claimed = sign_in_request(
            &self.writer,
            signin::Request::Claim {
                runtime: self.runtime.clone(),
                attempt: self.attempt.id.clone(),
                helper: root,
                pane: helper.pane().into(),
            },
        )
        .await;
        if claimed.is_err() {
            let _ = helper.finish().await;
            return claimed.map(|_| ());
        }
        let spec = Spec {
            argv: self.argv.clone(),
            cwd: self.paths.home().to_owned(),
            environment: BTreeMap::from([("BROWSER".into(), "/usr/bin/true".into())]),
            timeout_ms: self
                .attempt
                .expires_at
                .saturating_sub(now())
                .saturating_mul(1000)
                .clamp(1, 600000),
            byte_limit: 65536,
            terminal: true,
            read_environment: Vec::new(),
            input: None,
        };
        let outcome = async {
            helper
                .begin(&spec)
                .await
                .map_err(|_| error("sign_in_changed", "native sign-in helper failed"))?;
            let mut output = Vec::new();
            let mut progress = signin::Progress::default();
            loop {
                while let Ok(control) = input.try_recv() {
                    match control {
                        SignInInput::Code(code) => helper.code(code).await.map_err(|_| {
                            error("sign_in_changed", "native sign-in input outcome is unknown")
                        })?,
                        SignInInput::Cancel => helper.cancel().await.map_err(|_| {
                            error(
                                "sign_in_changed",
                                "native sign-in cancellation is unconfirmed",
                            )
                        })?,
                    }
                }
                match tokio::time::timeout(Duration::from_millis(100), helper.next()).await {
                    Err(_) => continue,
                    Ok(Err(_)) => {
                        return Err(error(
                            "sign_in_changed",
                            "native sign-in helper ended without a completion receipt",
                        ));
                    }
                    Ok(Ok(Event::Output { stdout, stderr })) => {
                        output.extend(stdout);
                        output.extend(stderr);
                        let parsed = signin::progress(self.adapter, &output);
                        if parsed != progress && parsed.url.is_some() {
                            progress = parsed.clone();
                            sign_in_request(
                                &self.writer,
                                signin::Request::Progress {
                                    runtime: self.runtime.clone(),
                                    attempt: self.attempt.id.clone(),
                                    progress: parsed,
                                },
                            )
                            .await?;
                        }
                    }
                    Ok(Ok(Event::Complete { exit, timed_out })) => {
                        return Ok(exit == Some(0) && !timed_out);
                    }
                }
            }
        }
        .await;
        let cleaned = helper.finish().await.is_ok();
        let current = current_attempt(&self.writer, &self.runtime).await?;
        let cancelling = current
            .as_ref()
            .is_some_and(|attempt| attempt.id == self.attempt.id && attempt.cancel_requested);
        let state = if cancelling && cleaned {
            "cancelled"
        } else if now() >= self.attempt.expires_at {
            "expired"
        } else if matches!(outcome, Ok(true)) && cleaned {
            let spec = Spec {
                argv: roster::native_argv(self.adapter, "status"),
                cwd: self.paths.home().to_owned(),
                environment: BTreeMap::new(),
                timeout_ms: 8000,
                byte_limit: 65536,
                terminal: false,
                read_environment: Vec::new(),
                input: None,
            };
            let signed_in = airship_engine::host::probe::run(
                self.server.clone(),
                &self.paths,
                &self.executable,
                spec,
            )
            .await
            .ok()
            .and_then(|output| {
                signin::status(self.adapter, output.exit, &output.stdout, &output.stderr)
            });
            if signed_in == Some(true) {
                "signed_in"
            } else {
                "failed"
            }
        } else {
            "failed"
        };
        sign_in_request(
            &self.writer,
            signin::Request::Complete {
                runtime: self.runtime.clone(),
                attempt: self.attempt.id.clone(),
                state: state.into(),
            },
        )
        .await?;
        if state == "signed_in" {
            runtime_cache_writer(&self.writer, format!("tools:{}", self.runtime)).await?;
        }
        Ok(())
    }
}
async fn runtime_cache_writer(writer: &Writer, key: String) -> Result<(), ErrorRecord> {
    writer
        .submit(DbRequest::RuntimeCache(roster::CacheRequest::Put {
            key,
            version: String::new(),
            data: Value::Null,
        }))
        .await
        .map_err(storage_error)?;
    Ok(())
}
async fn launch_sign_in(
    service: &Service,
    adapter: ReadAdapter,
    attempt: signin::Attempt,
    argv: Vec<String>,
) -> Result<(), ErrorRecord> {
    let (launcher, executable) = probe_context(service)?;
    let worker_key = format!("{}:{}", service.generation, attempt.id);
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    let mut workers = sign_in_workers().lock().await;
    if workers.contains_key(&worker_key) {
        return Ok(());
    }
    workers.insert(worker_key.clone(), tx);
    drop(workers);
    let job = SignInJob {
        writer: service.writer.clone(),
        server: launcher.server.clone(),
        paths: launcher.paths.clone(),
        executable,
        adapter,
        runtime: attempt.runtime.clone(),
        attempt,
        argv,
    };
    let mut jobs = service.jobs.lock().await;
    while jobs.try_join_next().is_some() {}
    jobs.spawn(async move {
        if job.run(rx).await.is_err() {
            let _ = sign_in_request(
                &job.writer,
                signin::Request::Complete {
                    runtime: job.runtime.clone(),
                    attempt: job.attempt.id.clone(),
                    state: "failed".into(),
                },
            )
            .await;
        }
        sign_in_workers().lock().await.remove(&worker_key);
    });
    Ok(())
}
pub async fn sign_in(
    service: &Service,
    caller: &VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> DispatchResult {
    let runtime = text(invocation, "runtime");
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "runtime context is unavailable"))?;
    let adapter = *context
        .read_adapters
        .get(runtime)
        .ok_or_else(|| error("runtime_not_installed", "runtime is unavailable"))?;
    if invocation.command == CommandId::RuntimesSignInStatus {
        let tools = runtime_tools(service, runtime, adapter, true).await?;
        let installed = tools["installed"] == true;
        let logged_in = tools["logged_in"].as_bool();
        return Ok((
            if let Some(attempt) = current_attempt(&service.writer, runtime).await? {
                attempt.public(installed, logged_in)
            } else {
                json!({"runtime":runtime,"installed":installed,"logged_in":logged_in,"state":if !installed{"not_installed"}else if logged_in==Some(true){"signed_in"}else if logged_in==Some(false){"signed_out"}else{"unknown"},"attempt":null,"expires_at":null,"url":null,"device_code":null,"manual_code":false,"input_required":false})
            },
            None,
        ));
    }
    caller
        .require_verified()
        .map_err(|failure| error(failure.code(), failure.to_string()))?;
    if caller.restrictions().read_only {
        return Err(error(
            "operator_only",
            "read-only callers cannot start sign-in",
        ));
    }
    if invocation.command == CommandId::InternalSignIn {
        external(caller)?;
    }
    if flag(invocation, "dry_run") {
        return Ok((json!({"runtime":runtime,"dry_run":true}), None));
    }
    let code = invocation.arguments.get("code").and_then(Value::as_str);
    let cancel = flag(invocation, "cancel");
    let attempt_id = text(invocation, "attempt");
    if code.is_some() || cancel {
        if attempt_id.is_empty() {
            return Err(error("bad_args", "sign-in input requires --attempt"));
        }
        if code.is_some_and(|code| {
            code.is_empty() || code.len() > 8192 || code.chars().any(char::is_control)
        }) {
            return Err(error("bad_args", "invalid sign-in code"));
        }
        let request = if cancel {
            signin::Request::Cancel {
                runtime: runtime.into(),
                attempt: attempt_id.into(),
            }
        } else {
            signin::Request::Submit {
                runtime: runtime.into(),
                attempt: attempt_id.into(),
            }
        };
        let signin::Reply::Attempt(Some(attempt)) =
            sign_in_request(&service.writer, request).await?
        else {
            return Err(error("sign_in_changed", "sign-in attempt changed"));
        };
        let worker_key = format!("{}:{}", service.generation, attempt.id);
        let sender = sign_in_workers().lock().await.get(&worker_key).cloned();
        if let Some(sender) = sender {
            sender
                .try_send(if cancel {
                    SignInInput::Cancel
                } else {
                    SignInInput::Code(code.unwrap_or_default().into())
                })
                .map_err(|_| {
                    error(
                        "sign_in_changed",
                        "sign-in input delivery is unconfirmed; inspect status",
                    )
                })?;
        } else if cancel {
            let process = attempt
                .helper
                .as_ref()
                .map(storage::LaunchRoot::managed)
                .transpose()
                .map_err(storage_error)?
                .map(|root| root.process);
            if let Some(process) = process {
                context
                    .launcher
                    .server
                    .on_blocking_pool(move |server| server.confirm_stopped_tree(&process))
                    .await
                    .map_err(|_| error("sign_in_changed", "sign-in cancellation is unconfirmed"))?;
            }
            sign_in_request(
                &service.writer,
                signin::Request::Complete {
                    runtime: runtime.into(),
                    attempt: attempt.id.clone(),
                    state: "cancelled".into(),
                },
            )
            .await?;
        } else {
            return Err(error(
                "sign_in_changed",
                "sign-in helper is unavailable; submission will not replay",
            ));
        }
        return Ok((attempt.public(true, None), None));
    }
    let tools = runtime_tools(service, runtime, adapter, false).await?;
    if tools["installed"] != true {
        return Err(error("runtime_not_installed", "runtime is not installed"));
    }
    let device_auth = if roster::has_native_roster(adapter) {
        let output = native_probe(service, adapter, "login-help", None).await?;
        output.exit == Some(0) && signin::device_auth_supported(&output.stdout)
    } else {
        false
    };
    let argv = signin::login_argv(adapter, device_auth)?;
    if invocation.command == CommandId::InternalSignIn {
        let attempt = current_attempt(&service.writer, runtime)
            .await?
            .filter(|attempt| attempt.id == attempt_id && attempt.active())
            .ok_or_else(|| error("sign_in_changed", "sign-in attempt changed"))?;
        if attempt.helper.is_none() {
            launch_sign_in(service, adapter, attempt.clone(), argv).await?;
        }
        return Ok((attempt.public(true, None), None));
    }
    if !attempt_id.is_empty() {
        return Err(error("bad_args", "--attempt requires --code or --cancel"));
    }
    let key = key.ok_or_else(|| error("bad_args", "sign-in requires a request key"))?;
    let authorization = Authorization::for_caller(caller, false, None)
        .map_err(storage_error)?
        .at_policy(framework::policy(service).await?);
    let signin::Reply::Began { attempt, created } = sign_in_request(
        &service.writer,
        signin::Request::Begin {
            authorization,
            generation: service.generation.clone(),
            key: RequestKey {
                random: key.random,
                issued_at: key.issued_at,
            },
            runtime: runtime.into(),
        },
    )
    .await?
    else {
        return Err(error("internal", "unexpected sign-in begin reply"));
    };
    if created {
        launch_sign_in(service, adapter, attempt.clone(), argv).await?;
    }
    Ok((attempt.public(true, None), None))
}

pub async fn unit_commands(service: &Service, invocation: &Invocation) -> DispatchResult {
    let name = text(invocation, "target");
    let name = name
        .strip_prefix(&format!("{}:", service.host))
        .unwrap_or(name);
    let unit = units::snapshot(service)
        .await?
        .units
        .into_iter()
        .find(|unit| unit.closed.is_none() && (unit.name == name || unit.id == name))
        .ok_or_else(|| error("unit_not_found", "unit was not found"))?;
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "runtime context is unavailable"))?;
    let Some(adapter) = context.read_adapters.get(&unit.spec.runtime).copied() else {
        if roster::no_runtime(&unit.spec.runtime) {
            return Ok((
                json!({"unit":unit.name,"host":service.host,"runtime":null,"cwd":unit.spec.cwd,"commands":[],"mid_message":false}),
                None,
            ));
        }
        return Err(error(
            "runtime_not_installed",
            "unit runtime adapter is unavailable",
        ));
    };
    let tools = runtime_tools(service, &unit.spec.runtime, adapter, false).await?;
    if tools["installed"] != true {
        return Err(error(
            "runtime_not_installed",
            "unit runtime is not installed",
        ));
    }
    let version = tools["version"].as_str().unwrap_or_default().to_owned();
    let digest = document::digest(&json!({"runtime":unit.spec.runtime,"cwd":unit.spec.cwd}))?;
    let key = format!("commands:{digest}");
    let mut data = if !flag(invocation, "refresh") {
        runtime_cache(
            service,
            roster::CacheRequest::Get {
                key: key.clone(),
                version: Some(version.clone()),
                max_age: 30,
            },
        )
        .await?
    } else {
        None
    };
    if data.is_none() {
        let environment = native_environment(service).await?;
        let cwd = PathBuf::from(&unit.spec.cwd);
        let (argv, input) = roster::discovery_request(adapter, &cwd);
        let (launcher, executable) = probe_context(service)?;
        let spec = airship_engine::host::probe::Spec {
            argv,
            cwd: cwd.clone(),
            environment: BTreeMap::new(),
            timeout_ms: 12000,
            byte_limit: 2 * 1024 * 1024,
            terminal: false,
            read_environment: Vec::new(),
            input: Some(input),
        };
        let output = airship_engine::host::probe::run(
            launcher.server.clone(),
            &launcher.paths,
            &executable,
            spec,
        )
        .await
        .map_err(|_| error("timeout", "native command metadata probe failed"))?;
        let discovered = tokio::task::spawn_blocking(move || {
            roster::discovery(adapter, &cwd, &environment, &output.stdout)
        })
        .await
        .map_err(|_| error("timeout", "native command metadata worker failed"))??;
        runtime_cache(
            service,
            roster::CacheRequest::Put {
                key,
                version,
                data: discovered.clone(),
            },
        )
        .await?;
        data = Some(discovered);
    }
    let mut data = data.ok_or_else(|| error("internal", "command metadata is unavailable"))?;
    data["unit"] = json!(unit.name);
    data["host"] = json!(service.host);
    data["runtime"] = json!(unit.spec.runtime);
    data["cwd"] = json!(unit.spec.cwd);
    Ok((data, None))
}

pub(super) async fn cached_roster(service: &Service, runtime: &str) -> Result<Roster, ErrorRecord> {
    let tools = runtime_cache(
        service,
        roster::CacheRequest::Get {
            key: format!("tools:{runtime}"),
            version: None,
            max_age: 600,
        },
    )
    .await?;
    let version = tools
        .as_ref()
        .and_then(|tools| tools["version"].as_str())
        .map(String::from);
    let value = runtime_cache(
        service,
        roster::CacheRequest::Get {
            key: format!("models:{runtime}"),
            version,
            max_age: 600,
        },
    )
    .await?;
    Ok(value
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default())
}

fn provider_execution_identity(
    service: &Service,
    caller: &VerifiedCaller,
) -> Result<
    (
        String,
        String,
        airship_engine::host::process::ProcessIdentity,
    ),
    ErrorRecord,
> {
    if caller.restrictions().read_only {
        return Err(error(
            "operator_only",
            "read-only callers cannot execute a provider launch",
        ));
    }
    let Principal::Unit {
        unit_id,
        launch_id,
        origin_host,
        ..
    } = caller.principal()
    else {
        return Err(error(
            "not_managed",
            "provider executor requires a saved managed launch",
        ));
    };
    if origin_host != &service.host {
        return Err(error(
            "not_managed",
            "provider executor requires local launch identity",
        ));
    }
    let evidence = caller
        .evidence()
        .map_err(|failure| error(failure.code(), failure.to_string()))?;
    let peer = evidence
        .ancestry
        .first()
        .filter(|process| Some(process.identity.pid) == evidence.peer.pid)
        .map(|process| process.identity.clone())
        .ok_or_else(|| error("caller_unverified", "provider execution peer is unverified"))?;
    Ok((unit_id.clone(), launch_id.clone(), peer))
}
pub(super) async fn provider_execution(
    service: &Service,
    caller: &VerifiedCaller,
    invocation: &Invocation,
) -> Result<airship_engine::runtimes::providers::ExecutionPermit, ErrorRecord> {
    let (unit, launch, peer) = provider_execution_identity(service, caller)?;
    let argv = invocation
        .arguments
        .get("argv")
        .and_then(Value::as_array)
        .ok_or_else(|| error("bad_args", "provider execution requires saved runtime argv"))?
        .iter()
        .map(|value| {
            value
                .as_str()
                .map(String::from)
                .ok_or_else(|| error("bad_args", "invalid runtime argv"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let authorization = Authorization::for_caller(caller, false, None)
        .map_err(storage_error)?
        .at_policy(framework::policy(service).await?);
    match provider_request(
        service,
        airship_engine::runtimes::providers::Request::Execution {
            authorization,
            unit,
            launch,
            step: invocation
                .arguments
                .get("key")
                .and_then(Value::as_str)
                .map(String::from),
            peer,
            provider: text(invocation, "id").into(),
            argv,
        },
    )
    .await?
    {
        airship_engine::runtimes::providers::Reply::Execution(permit) => Ok(permit),
        _ => Err(error("internal", "unexpected provider execution permit")),
    }
}

async fn provider_remote(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: Invocation,
    host: &str,
    secret: Option<airship_protocol::ipc::SecretInput>,
    key: airship_protocol::ipc::RequestKey,
) -> Result<Value, ErrorRecord> {
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let forwarded = bridge::forward_secret(
        service,
        caller,
        bridge::ForwardInput {
            invocation,
            key,
            body: None,
        },
        host,
        secret,
        tx,
    );
    let mut forwarded = Box::pin(forwarded);
    loop {
        match race(forwarded.as_mut(), rx.recv()).await {
            Left(reply) => {
                return match reply? {
                    Message::Reply { envelope, .. } if envelope.ok => Ok(envelope.data),
                    Message::Reply { envelope, .. } => Err(envelope
                        .error
                        .unwrap_or_else(|| error("internal", "remote provider request failed"))),
                    _ => Err(error("delegation_invalid", "unexpected provider reply")),
                };
            }
            Right(Some((_, ack))) => {
                let _ = ack.send(());
            }
            Right(None) => {
                return Err(error(
                    "operation_outcome_unknown",
                    "remote provider result is unknown; inspect before retrying",
                ));
            }
        }
    }
}
