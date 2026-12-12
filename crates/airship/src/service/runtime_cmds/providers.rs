use super::*;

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

pub(super) async fn provider_request(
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

pub(super) fn provider_from_invocation(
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
    if provider.wire_api == "chat" {
        return Err(error(
            "provider_unsupported",
            "wire_api=chat is no longer supported; use a Responses-compatible gateway such as LiteLLM/OpenRouter",
        ));
    }
    if provider.models.len() > airship_engine::runtimes::providers::MANUAL_MODEL_LIMIT {
        return Err(error(
            "invalid_value",
            "at most 50 manual provider models may be added",
        ));
    }
    provider.validate()?;
    provider.validate_endpoint()?;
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

pub(super) fn provider_publication_stale(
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
