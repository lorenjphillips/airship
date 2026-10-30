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
    let adapters = context
        .read_adapters
        .iter()
        .filter(|(name, _)| {
            roster::visible(name, std::env::var("AIRSHIP_TEST").as_deref() == Ok("1"))
        })
        .map(|(name, adapter)| (name.clone(), *adapter))
        .collect();
    let result = tokio::task::spawn_blocking(move || {
        let document = document::Document::load(&home)?;
        let mut config = document::defaults("")?;
        document::merge(&mut config, &document.raw);
        defaults(&config, &host, &adapters)
    })
    .await
    .map_err(|failure| error("internal", failure.to_string()))??;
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
    caller: &VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
    secret_input: Option<airship_protocol::ipc::SecretInput>,
) -> DispatchResult {
    use airship_engine::{runtimes::providers, secrets};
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
            row["models"] = json!(provider.model_rows());
            rows.push(row);
        }
        return Ok((json!({"providers":rows}), None));
    }
    let id = text(invocation, "id");
    let provider = records
        .get(id)
        .ok_or_else(|| error("provider_not_found", "provider metadata is not configured"))?;
    if invocation.command == CommandId::ProvidersModels && !flag(invocation, "refresh") {
        return Ok((json!({"id":id,"models":provider.model_rows()}), None));
    }
    if invocation.command == CommandId::ProvidersKey {
        let stdin = flag(invocation, "stdin");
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
    Err(ErrorRecord::not_implemented(invocation.command.wire()))
}
