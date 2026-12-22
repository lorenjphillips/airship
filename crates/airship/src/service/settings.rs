use super::*;
use airship_engine::{
    config::{
        document::{self, Document},
        proposals,
        write::{Action, Request},
    },
    operations::hash,
};

pub(super) fn delegated(caller: &VerifiedCaller) -> bool {
    matches!(
        caller.verification_evidence(),
        identity::VerificationEvidence::Delegated(_)
    )
}

pub(super) async fn service_caller(service: &Service) -> Result<VerifiedCaller, ErrorRecord> {
    let own = NativeProcessInspector
        .inspect(std::process::id())
        .map_err(|e| error("caller_unverified", e.to_string()))?;
    let roots = service.current_roots().await?;
    let caller = identity::verify_local(
        PeerCredentials {
            uid: own.identity.uid,
            gid: own.gid,
            pid: Some(own.identity.pid),
        },
        &NativeProcessInspector,
        &scope(&service.host, service.uid, &roots),
    )
    .map_err(|e| error(e.code(), e.to_string()))?;
    external(&caller)?;
    Ok(caller)
}

pub(super) fn summary(invocation: &Invocation) -> String {
    let quote = |text: String| {
        if text.chars().any(proposals::invisible) {
            let escape = |c: char| match c {
                '\\' | '\'' => format!("\\{c}"),
                c if proposals::invisible(c) => format!("\\u{:04x}", u32::from(c)),
                c => c.into(),
            };
            format!("$'{}'", text.chars().map(escape).collect::<String>())
        } else if text.is_empty()
            || !text
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c))
        {
            format!("'{}'", text.replace('\'', "'\\''"))
        } else {
            text
        }
    };
    let mut parts = vec!["airship".to_owned(), invocation.command.wire().to_owned()];
    let spec = catalog::COMMANDS
        .iter()
        .find(|spec| spec.id == invocation.command);
    for arg in spec.into_iter().flat_map(|spec| spec.args) {
        match invocation.arguments.get(arg.name) {
            None | Some(Value::Null | Value::Bool(false)) => {}
            Some(value) => {
                parts.extend(arg.flags.first().map(|flag| (*flag).to_owned()));
                if !value.is_boolean() {
                    parts.push(quote(
                        value
                            .as_str()
                            .map_or_else(|| value.to_string(), String::from),
                    ));
                }
            }
        }
    }
    if invocation.command != CommandId::HostSet
        && let Some(host) = invocation.options.get("host").and_then(Value::as_str)
    {
        parts.extend(["--host".to_owned(), quote(host.to_owned())]);
    }
    parts.join(" ")
}

pub(super) async fn intercept(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: &airship_protocol::ipc::RequestKey,
    action: &Action,
) -> Result<Option<(Value, Option<Receipt>)>, ErrorRecord> {
    let document = Document::load(&service.home)?;
    let controller = document.controller;
    if controller {
        super::tiers::validate(document, action)?;
    }
    let remote = delegated(caller);
    if !matches!(
        invocation.command,
        CommandId::ConfigSet
            | CommandId::ConfigUnset
            | CommandId::HostSet
            | CommandId::TiersSet
            | CommandId::TiersRm
            | CommandId::TiersRole
            | CommandId::ModelsUse
            | CommandId::ModelsCtx
    ) || (controller && !remote && !matches!(caller.principal(), Principal::Unit { .. }))
    {
        return Ok(None);
    }
    let summary = if invocation.command == CommandId::TiersSet
        && let Action::Edit(edit) = action
        && let Some(value) = &edit.value
    {
        let mut canonical = invocation.clone();
        canonical
            .arguments
            .insert("definition".into(), value.clone());
        summary(&canonical)
    } else {
        summary(invocation)
    };
    let proposal = json!({"kind":proposals::KIND,"summary":summary,"change":action});
    proposals::validate(&proposal).map_err(|_| {
        error(
            "operator_only",
            "this change cannot be proposed; the operator makes it on the controller",
        )
    })?;
    if invocation.options.get("dry_run") == Some(&json!(true)) {
        let preview = json!({"proposed":false,"would_propose":true,"change":summary});
        return Ok(Some((preview, None)));
    }
    if !controller {
        let enrolled = document::read(&service.home.join("host.json"))?;
        let target = enrolled["controller"]
            .as_str()
            .filter(|id| !id.is_empty() && !remote)
            .ok_or_else(|| {
                error(
                    "not_controller",
                    "settings proposals are recorded on the controller",
                )
            })?;
        let data = super::config::remote(service, caller, invocation.clone(), target, None).await?;
        return Ok(Some((data, None)));
    }
    if caller.restrictions().oneshot {
        return Err(error(
            "lane_cannot_ask",
            "oneshot units cannot propose setting changes",
        ));
    }
    let label = |host: &str, unit: Option<&String>| {
        let proposer = format!("{host}\n{}", unit.map_or("", String::as_str));
        format!("settings-{}", &hash(proposer.as_bytes())[..12])
    };
    let external = |host: &str, unit: Option<&String>| Asker::External {
        label: label(host, unit),
        caller_host: host.into(),
        via_unit: unit.cloned(),
    };
    let asker = match caller.principal() {
        Principal::Unit {
            origin_host,
            unit_id,
            ..
        } => {
            let inbox = *origin_host == service.host
                && units::snapshot(service).await?.units.iter().any(|unit| {
                    unit.id == *unit_id
                        && unit.closed.is_none()
                        && unit.spec.capabilities.contains("inbox")
                });
            if inbox {
                Asker::Unit {
                    unit: unit_id.clone(),
                }
            } else {
                external(origin_host, Some(unit_id))
            }
        }
        Principal::External { origin_host, .. } => external(origin_host, None),
        _ => return Err(error("operator_only", "caller cannot propose settings")),
    };
    let proposer = match &asker {
        Asker::External { label, .. } => label.clone(),
        _ => "settings".into(),
    };
    let policy = framework::policy(service).await?;
    let authorization = Authorization::for_caller(caller, false, Some(&proposer))
        .map_err(storage_error)?
        .at_policy(policy);
    let preview = service
        .writer
        .submit(DbRequest::ConfigWrite(Request {
            authorization: authorization.clone(),
            generation: service.generation.clone(),
            key: RequestKey::generate(SystemClock.now()).map_err(storage_error)?,
            action: action.clone(),
            dry_run: true,
        }))
        .await
        .map_err(storage_error)?;
    let DbReply::ConfigWritten(preview) = preview else {
        return Err(error("internal", "unexpected settings preview reply"));
    };
    preview?;
    let mut question = match proposals::runs(&proposal) {
        Some(host) => format!("Changes what runs on {host}. Apply {summary}?"),
        None => format!("Apply {summary}?"),
    };
    if question.chars().count() > 200 {
        question = question.chars().take(199).chain(['…']).collect();
    }
    let reply = service
        .writer
        .submit(DbRequest::CreateDecision(CreateDecision {
            authorization,
            generation: service.generation.clone(),
            key: RequestKey {
                random: key.random.clone(),
                issued_at: key.issued_at,
            },
            expected_policy_revision: policy,
            input: DecisionInput {
                asker,
                question,
                recommendation: "Apply change".into(),
                options: vec!["Not now".into()],
                context: "Approving applies this on the controller and pushes host.json to every host; any other answer changes nothing.".into(),
                action: Some(proposal),
            },
        }))
        .await
        .map_err(storage_error)?;
    let DbReply::Committed(receipt) = reply else {
        return Err(error("internal", "unexpected settings proposal reply"));
    };
    let id = &receipt.result.id;
    let hint = format!(
        "Nothing changed yet. Only the operator can approve (airship answer {id} --accept --operator). Wait for [answer {id}] or poll airship decisions get {id} --wait 60 --host {} --json",
        service.host
    );
    let data = json!({"proposed":true,"change":summary,"decision":public_decision(&receipt.result),"hint":hint});
    Ok(Some((
        data,
        Some(Receipt {
            operation: OperationId::try_from(receipt.operation_id)
                .map_err(|e| error("internal", e.to_string()))?,
            cursor: cursor(receipt.cursor),
            shutdown: false,
            job: None,
            policy: None,
            delivery: None,
            delivery_async: false,
        }),
    )))
}

pub(super) fn approvable(decision: &Decision) -> bool {
    matches!(&decision.input.action, Some(action) if action["kind"] == proposals::KIND
        && (decision.status == "open" || action["applied"]["approved"].is_object()))
}

pub(super) async fn approve(
    service: &Service,
    caller: &mut VerifiedCaller,
    decision: &Decision,
    key: airship_protocol::ipc::RequestKey,
    invocation: &Invocation,
) -> DispatchResult {
    external(caller)?;
    if caller.restrictions().read_only {
        return Err(error(
            "operator_only",
            "read-only callers cannot approve setting changes",
        ));
    }
    if !Document::load(&service.home)?.controller {
        return Err(error(
            "not_controller",
            "settings proposals are approved on the controller",
        ));
    }
    let applied = decision
        .input
        .action
        .as_ref()
        .map(|action| &action["applied"]);
    let prior = applied.map(|applied| &applied["approved"]);
    let hosts = |value: &Value| serde_json::from_value::<Vec<String>>(value.clone()).ok();
    let approved = if let Some(prior) = prior.filter(|_| decision.status != "open") {
        airship_engine::delivery::Action::SettingsApproved {
            id: decision.id.clone(),
            revision: prior["revision"].as_u64().unwrap_or_default(),
            key: applied
                .and_then(|applied| applied["key"].as_str())
                .unwrap_or_default()
                .into(),
            pushed: hosts(&prior["pushed"]).unwrap_or_default(),
            pending: hosts(&prior["pending"]).unwrap_or_default(),
        }
    } else {
        apply(service, caller, decision).await?
    };
    let client = invocation.options.get("client").and_then(Value::as_str);
    super::delivery::admit(
        service,
        caller,
        approved,
        key,
        false,
        client.unwrap_or("cli"),
    )
    .await
}

async fn apply(
    service: &Service,
    caller: &mut VerifiedCaller,
    decision: &Decision,
) -> Result<airship_engine::delivery::Action, ErrorRecord> {
    if let Some(action) = decision
        .input
        .action
        .as_ref()
        .filter(|a| a["applied"].is_null())
    {
        let change = serde_json::from_value(action["change"].clone())
            .map_err(|_| error("invalid_value", "invalid settings change"))?;
        super::tiers::validate(Document::load(&service.home)?, &change)?;
    }
    let reply = service
        .writer
        .submit(DbRequest::SettingsProposalApply(proposals::Apply {
            authorization: Authorization::for_caller(caller, true, None)
                .map_err(storage_error)?
                .at_policy(framework::policy(service).await?),
            generation: service.generation.clone(),
            decision: decision.id.clone(),
            revision: decision.revision,
        }))
        .await
        .map_err(storage_error)?;
    let DbReply::ConfigControlled(applied) = reply else {
        return Err(error("internal", "unexpected settings approval reply"));
    };
    if !applied["error"].is_null() {
        return Err(serde_json::from_value(applied["error"].clone())
            .map_err(|_| error("internal", "invalid settings approval failure"))?);
    }
    super::titles::refresh_path(service).await?;
    let reached = super::config::push_approved(service, caller, Duration::from_secs(5))
        .await
        .unwrap_or_default();
    let (pushed, pending) = applied["result"]["stale"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .take(64)
        .map(String::from)
        .partition(|host| reached.contains(host));
    Ok(airship_engine::delivery::Action::SettingsApproved {
        id: decision.id.clone(),
        revision: applied["revision"]
            .as_u64()
            .ok_or_else(|| error("internal", "approval revision is missing"))?,
        key: applied["key"]
            .as_str()
            .ok_or_else(|| error("internal", "approval binding is missing"))?
            .into(),
        pushed,
        pending,
    })
}

#[cfg(test)]
mod tests;
