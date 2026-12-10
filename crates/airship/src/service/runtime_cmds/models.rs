use super::*;

pub(super) fn model_edits(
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
    let key = key.ok_or_else(|| error("bad_args", "model settings require a request key"))?;
    let batch = write::Action::Batch(edits.clone());
    let document = document::Document::load(&service.home)?;
    if !document.controller
        && let Some(proposed) =
            super::super::settings::intercept(service, caller, invocation, &key, &batch).await?
    {
        return Ok(proposed);
    }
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
    if let Some(proposed) =
        super::super::settings::intercept(service, caller, invocation, &key, &batch).await?
    {
        return Ok(proposed);
    }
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
            action: batch,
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
