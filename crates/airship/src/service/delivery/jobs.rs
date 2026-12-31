use super::*;

pub(in crate::service) async fn admit(
    service: &Service,
    caller: &VerifiedCaller,
    action: Action,
    key: airship_protocol::ipc::RequestKey,
    dry_run: bool,
    client: &str,
) -> DispatchResult {
    let mutation = prepare(service, caller, action, key, dry_run, client).await?;
    admission(service, request(service, Request::Mutate(mutation)).await?)
}

pub(super) async fn prepare(
    service: &Service,
    caller: &VerifiedCaller,
    action: Action,
    key: airship_protocol::ipc::RequestKey,
    dry_run: bool,
    client: &str,
) -> Result<Box<Mutation>, ErrorRecord> {
    let operator = matches!(
        action,
        Action::Answer { .. }
            | Action::HostApproved { .. }
            | Action::SettingsApproved { .. }
            | Action::Resolve { .. }
            | Action::AnswerBatch { .. }
    ) || matches!(&action,Action::Control{kind,..} if kind=="dialog");
    let mutation = Mutation {
        authorization: Authorization::for_caller(caller, operator, None)
            .map_err(storage_error)?
            .at_policy(framework::policy(service).await?),
        generation: service.generation.clone(),
        key: RequestKey {
            random: key.random,
            issued_at: key.issued_at,
        },
        action,
        dry_run,
        answered_by: if operator {
            let host = match caller.principal() {
                Principal::External { origin_host, .. } => origin_host,
                _ => &service.host,
            };
            Some(json!({"kind":"operator","client":client,"host":host}))
        } else {
            None
        },
    };
    Ok(Box::new(mutation))
}

pub(super) fn admission(service: &Service, reply: Reply) -> DispatchResult {
    match reply {
        Reply::Accepted {
            operation,
            result,
            seq,
        } => Ok((
            result,
            Some(Receipt {
                operation: OperationId::try_from(operation.clone())
                    .map_err(|failure| error("internal", failure.to_string()))?,
                cursor: Cursor {
                    generation: service.generation.clone(),
                    seq,
                },
                shutdown: false,
                job: None,
                policy: None,
                delivery: Some(operation),
                delivery_async: false,
            }),
        )),
        Reply::Result(value) => Ok((value, None)),
        _ => Err(error("internal", "delivery admission reply")),
    }
}

pub(in crate::service) async fn arm(service: &Service, operation: &str) -> Result<(), ErrorRecord> {
    request(service, Request::Arm(operation.into())).await?;
    Ok(())
}

pub async fn run_job(service: &Service, operation: &str) -> Result<Value, ErrorRecord> {
    arm(service, operation).await?;
    let Reply::Result(job) = request(service, Request::Job(operation.into())).await? else {
        return Err(error("internal", "delivery job reply"));
    };
    let action: Action = serde_json::from_value(job["action"].clone())
        .map_err(|failure| error("internal", failure.to_string()))?;
    let mut result = job["result"].clone();
    if result["result"] == "cancelled" {
        return Ok(result);
    }
    match action {
        Action::Send { unit, .. } => {
            if let Ok(unit) = find_unit(service, &unit).await {
                if result["result"] == "queued" && result["status"] == "pending" {
                    flush(service, &unit).await?;
                } else if result["result"] == "unconfirmed" && result["status"] != "dismissed" {
                    reconcile(service, &unit).await?;
                }
                let until = tokio::time::Instant::now() + Duration::from_secs(5);
                let revision = loop {
                    let queue = queue(service, &unit.id).await?;
                    let Some(message) = queue
                        .messages
                        .iter()
                        .find(|message| message.operation == operation)
                    else {
                        break queue.revision;
                    };
                    if message.draft
                        && message.status == "pending"
                        && tokio::time::Instant::now() < until
                    {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        flush(service, &unit).await?;
                        continue;
                    }
                    if message.status != "delivering"
                        || message.draft
                        || tokio::time::Instant::now() >= until
                    {
                        break queue.revision;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    let current = find_unit(service, &unit.id).await?;
                    observations::request_input_observation(service, &current)?;
                    reconcile(service, &current).await?;
                };
                let Reply::Result(saved) = request(service, Request::Job(operation.into())).await?
                else {
                    return Err(error("internal", "delivery job reply"));
                };
                result = saved["result"].clone();
                result["revision"] = json!(revision);
                if let Some(attachments) = job["result"].get("attachments") {
                    result["attachments"] = attachments.clone();
                }
            }
        }
        Action::Answer { id, .. }
        | Action::HostApproved { id, .. }
        | Action::SettingsApproved { id, .. } => {
            let started = tokio::time::Instant::now();
            let saved = decisions(service)
                .await?
                .into_iter()
                .find(|decision| decision.id == id)
                .ok_or_else(|| error("decision_not_found", "decision unavailable"))?;
            if let Asker::Unit { unit } = &saved.input.asker
                && let Ok(unit) = find_unit(service, unit).await
            {
                flush(service, &unit).await?;
            }
            let until = started + Duration::from_secs(10);
            loop {
                let saved = decisions(service)
                    .await?
                    .into_iter()
                    .find(|decision| decision.id == id)
                    .ok_or_else(|| error("decision_not_found", "decision unavailable"))?;
                result["decision"] = public_decision(service, &saved).await?;
                result["delivery"] = json!(if saved.delivery == "poll" {
                    "poll"
                } else if saved.delivered {
                    "sent"
                } else if saved.status == "delivery_unknown" {
                    "unconfirmed"
                } else {
                    "queued"
                });
                if saved.status != "delivery_unknown"
                    || saved.delivered
                    || tokio::time::Instant::now() >= until
                    || saved.updated_at.saturating_add(10) <= now()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
                if let Asker::Unit { unit } = &saved.input.asker
                    && let Ok(unit) = find_unit(service, unit).await
                {
                    reconcile(service, &unit).await?;
                }
            }
        }
        Action::AnswerBatch { .. } => {
            let started = tokio::time::Instant::now();
            let selected: Vec<String> = result["answered"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            for unit in units::snapshot(service)
                .await?
                .units
                .iter()
                .filter(|unit| unit.closed.is_none())
            {
                flush(service, unit).await?;
            }
            loop {
                let current = decisions(service).await?;
                let mut waiting = false;
                for saved in current
                    .iter()
                    .filter(|decision| selected.contains(&decision.id))
                {
                    waiting |= saved.status == "delivery_unknown"
                        && saved.updated_at.saturating_add(10) > now();
                }

                if !waiting || started.elapsed() >= Duration::from_secs(10) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
                reconcile_all(service).await?;
            }
        }
        Action::Control {
            conversation_revision,
            unit: id,
            launch,
            session,
            kind,
            choice,
            fingerprint,
        } => {
            let unit = find_unit(service, &id).await?;
            if unit.id != id || unit.launch_id != launch || unit.session_id != session {
                return Err(error(
                    "not_running",
                    "control target launch or session changed",
                ));
            }
            if conversation_revision.is_some_and(|expected| unit.conversation_revision != expected)
            {
                return Err(units::live_conversation_changed());
            }
            result = run_control(
                service,
                operation,
                &unit,
                &kind,
                choice,
                fingerprint.as_deref().unwrap_or_default(),
            )
            .await?;
            if kind == "dialog" {
                result["unit_id"] = json!(unit.id);
                result["fingerprint"] = json!(fingerprint);
            }
        }
        _ => {}
    }
    if let Action::Send { unit, text, .. } = serde_json::from_value::<Action>(job["action"].clone())
        .map_err(|_| error("internal", "delivery job action"))?
    {
        result["bytes"] = json!(text.len());
        if let Ok(unit) = find_unit(service, &unit).await {
            result["unit"] = json!(unit.name);
            if result["result"] == "queued" && result["status"] != "pending" {
                result["reason"] = json!("delivering");
            } else if result["result"] == "queued" {
                result["reason"] = json!(
                    gate(service, &unit)
                        .await
                        .map(|(reason, _)| if reason.is_empty() {
                            "busy".into()
                        } else {
                            reason
                        })
                        .unwrap_or_else(|failure| failure.code)
                );
            }
        }
    }
    if let Some(id) = result["decision"]["id"].as_str().map(String::from)
        && let Some(saved) = decisions(service)
            .await?
            .iter()
            .find(|saved| saved.id == id)
    {
        result["decision"] = public_decision(service, saved).await?;
    }
    if let Some(id) = result["unit"].as_str().map(String::from)
        && let Ok(unit) = find_unit(service, &id).await
    {
        result["unit"] = json!(unit.name);
    }
    if result["skipped"]
        .as_array()
        .is_some_and(|skipped| !skipped.is_empty())
    {
        let mut failure = error("partial", "some requested decisions could not be answered");
        failure.details = json!({"data":result,"skipped":result["skipped"]});
        return Err(failure);
    }
    if result["result"] == "unconfirmed" {
        let mut failure = error(
            "operation_outcome_unknown",
            "Delivery is unconfirmed. Check the original operation and Terminal before sending again.",
        );
        failure.details = json!({
            "operation_id":operation,
            "message_id":result["message_id"],
            "attempt_id":result["attempt_id"],
            "submitted_at":result["submitted_at"],
            "delivery":"unknown",
            "status":result["status"],
            "retry":false,
        });
        return Err(failure);
    }
    Ok(result)
}

pub(super) async fn prepare_intent(
    service: &Service,
    unit: &Unit,
    projection: &Projection,
    channel: &str,
    message: Option<String>,
    native_text: Option<String>,
    attachments: Vec<attachments::Attachment>,
) -> Result<Intent, ErrorRecord> {
    let process = units::snapshot(service)
        .await?
        .launches
        .iter()
        .find(|launch| launch.id == unit.launch_id)
        .cloned()
        .and_then(|launch| launch.root)
        .ok_or_else(|| error("not_running", "launch root unavailable"))?;
    let control = if message.is_some() && matches!(channel, "terminal" | "tick") {
        adapter(service, unit)?
            .input_control(native_text.as_deref().unwrap_or_default())
            .map_err(|failure| error(&failure.code, failure.message))?
    } else {
        None
    };
    let intent = Intent {
        control,
        receipt_rule: if matches!(channel, "terminal" | "tick") {
            adapter(service, unit)?.receipt_rule()
        } else {
            delivery::ReceiptRule::Exact
        },
        fence: projection.fence.clone(),
        channel: channel.into(),
        source: source(projection),
        process,
        pane: unit
            .pane
            .clone()
            .ok_or_else(|| error("not_running", "pane unavailable"))?,
        socket: unit.spec.socket.clone(),
        runtime: unit.spec.runtime.clone(),
        message,
        native_text,
        attachments,
        turn: None,
    };
    Ok(intent)
}

pub(super) async fn make_intent(
    service: &Service,
    unit: &Unit,
    projection: &Projection,
    channel: &str,
    message: Option<String>,
    native_text: Option<String>,
    attachments: Vec<attachments::Attachment>,
) -> Result<Option<Attempt>, ErrorRecord> {
    let intent = prepare_intent(
        service,
        unit,
        projection,
        channel,
        message,
        native_text,
        attachments,
    )
    .await?;
    match request(service, Request::Intent(Box::new(intent))).await? {
        Reply::Attempt(attempt) => Ok(attempt.map(|attempt| *attempt)),
        _ => Err(error("internal", "intent reply")),
    }
}
