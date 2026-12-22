use super::*;

pub async fn hook(
    service: &Service,
    unit: &Unit,
    event: &str,
    _payload: &Value,
) -> Result<Value, ErrorRecord> {
    reconcile(service, unit).await?;
    if event == "UserPromptSubmit" {
        let projection = observations::projection(service, unit).await?;
        request(
            service,
            Request::Supersede {
                fence: projection.fence,
            },
        )
        .await?;
    }
    if !matches!(event, "Stop" | "SessionStart") || !unit.spec.capabilities.contains("inbox") {
        return Ok(Value::Null);
    }
    let projection = observations::projection(service, unit).await?;
    let Some(attempt) = make_intent(service, unit, &projection, event, None, None, vec![]).await?
    else {
        return Ok(Value::Null);
    };
    Ok(if event == "Stop" {
        json!({"decision":"block","reason":attempt.text})
    } else {
        json!({"hookSpecificOutput":{"hookEventName":"SessionStart","additionalContext":attempt.text}})
    })
}

pub async fn reconcile(service: &Service, unit: &Unit) -> Result<(), ErrorRecord> {
    let projection = observations::projection(service, unit).await?;
    let adapter = adapter(service, unit)?;
    for attempt in attempts(service, &unit.id).await? {
        if !attempt.can_reconcile()
            || attempt.fence.launch != unit.launch_id
            || attempt.fence.session != unit.session_id
            || !attempt.belongs_to(unit.conversation_revision)
        {
            continue;
        }
        let Some(source) = attempt.source.clone() else {
            if let Some(diagnostic) = projection.data["degraded"]
                .as_str()
                .or_else(|| projection.data["diagnostic"].as_str())
            {
                request(
                    service,
                    Request::ReceiptIssue {
                        attempt: attempt.id.clone(),
                        reason: format!("Native receipt source is not authenticated: {diagnostic}"),
                        terminal: false,
                    },
                )
                .await?;
            }
            continue;
        };
        let session = unit.session_id.clone().unwrap_or_default();
        let cursor = attempt.receipt_cursor.unwrap_or(delivery::ReceiptCursor {
            offset: source.offset,
            skipping: false,
        });
        let read =
            tokio::task::spawn_blocking(move || adapter.receipt_page(&source, &session, cursor))
                .await
                .map_err(|_| error("internal", "receipt reader failed"))?;
        let read = match read {
            Ok(read) => read,
            Err(failure) => {
                request(
                    service,
                    Request::ReceiptIssue {
                        attempt: attempt.id.clone(),
                        reason: format!(
                            "Native receipt source is unavailable ({:?})",
                            failure.kind()
                        ),
                        terminal: false,
                    },
                )
                .await?;
                continue;
            }
        };
        let mut handled = false;
        for entry in read.events {
            if attempt.message.is_some()
                && attempt.control.is_none()
                && !attempt.receipt_matches(&entry.event.text, entry.body_v1.as_deref())
            {
                continue;
            }
            let event = entry.event;
            let confirmed = request(
                service,
                Request::Confirm(Box::new(Evidence {
                    attempt: attempt.id.clone(),
                    unit: unit.id.clone(),
                    launch: unit.launch_id.clone(),
                    session: unit.session_id.clone().unwrap_or_default(),
                    source: Some(entry.source),
                    native_id: event.id,
                    ts: event.ts,
                    text: event.text,
                    native_body: entry.body_v1,
                    user: true,
                    token: None,
                })),
            )
            .await?;
            if matches!(confirmed, Reply::Updated(true)) {
                if let Some(context) = &service.units {
                    let _ = context.observers.transcripts.send(unit.id.clone());
                }
                handled = true;
                break;
            }
        }
        if !handled && let Some(issue) = read.issue {
            request(
                service,
                Request::ReceiptIssue {
                    attempt: attempt.id.clone(),
                    reason: issue.reason().into(),
                    terminal: false,
                },
            )
            .await?;
        }
        if !handled && let Some(cursor) = read.cursor {
            request(
                service,
                Request::ReceiptProgress {
                    attempt: attempt.id,
                    cursor,
                },
            )
            .await?;
        }
    }
    Ok(())
}
pub async fn reconcile_all(service: &Service) -> Result<(), ErrorRecord> {
    if service.units.is_none() {
        return Ok(());
    }
    let Reply::PendingUnits(pending) = request(service, Request::PendingUnits).await? else {
        return Err(error("internal", "pending delivery units unavailable"));
    };
    if pending.is_empty() {
        return Ok(());
    }
    for unit in units::snapshot(service)
        .await?
        .units
        .iter()
        .filter(|unit| unit.closed.is_none() && pending.contains(&unit.id))
    {
        reconcile(service, unit).await?;
    }
    Ok(())
}
pub(in crate::service) async fn seal_clear(
    service: &Service,
    unit: &Unit,
    session: &str,
) -> Result<(), ErrorRecord> {
    let Reply::Attempts(attempts) = request(service, Request::Attempts(unit.id.clone())).await?
    else {
        return Err(error("internal", "clear attempts unavailable"));
    };
    for attempt in attempts.into_iter().filter(|attempt| {
        attempt.control == Some(delivery::InputControl::Clear)
            && attempt.fence.launch == unit.launch_id
            && attempt.fence.session == unit.session_id
            && attempt.belongs_to(unit.conversation_revision)
            && !attempt.receipt_closed
            && attempt.submit_intended
    }) {
        let Some(source) = attempt.source.clone() else {
            continue;
        };
        let adapter = adapter(service, unit)?;
        let previous = unit.session_id.clone().unwrap_or_default();
        let read = tokio::task::spawn_blocking(move || adapter.receipt_events(&source, &previous))
            .await
            .map_err(|_| error("internal", "clear receipt window inspection failed"))?;
        let reason = match read {
            Ok(read) if !read.events.is_empty() => Some(
                "Native user input intervened before the authenticated clear boundary".to_owned(),
            ),
            Ok(read) => read.issue.map(|issue| {
                format!(
                    "Clear attribution could not verify the original source: {}",
                    issue.reason()
                )
            }),
            Err(failure) => Some(format!(
                "Clear attribution source unavailable ({:?})",
                failure.kind()
            )),
        };
        if let Some(reason) = reason {
            request(
                service,
                Request::ReceiptIssue {
                    attempt: attempt.id,
                    reason,
                    terminal: true,
                },
            )
            .await?;
        } else {
            request(
                service,
                Request::SealClear {
                    attempt: attempt.id,
                    session: session.into(),
                },
            )
            .await?;
        }
    }
    Ok(())
}

pub async fn poll(service: &Service) -> Result<(), ErrorRecord> {
    if service.units.is_none() {
        return Ok(());
    }
    let Reply::PendingUnits(pending) = request(service, Request::WorkUnits).await? else {
        return Err(error("internal", "delivery work units unavailable"));
    };
    if pending.is_empty() {
        return Ok(());
    }
    for unit in
        units::snapshot(service).await?.units.iter().filter(|unit| {
            unit.closed.is_none() && unit.phase == "live" && pending.contains(&unit.id)
        })
    {
        flush_channel(service, unit, "tick").await?;
    }
    Ok(())
}
pub async fn flush(service: &Service, unit: &Unit) -> Result<(), ErrorRecord> {
    flush_channel(service, unit, "terminal").await
}
async fn refresh_nudge(service: &Service, unit: &Unit) -> Result<(), ErrorRecord> {
    let queue = queue(service, &unit.id).await?;
    let next = queue.next_message(unit.conversation_revision);
    if next.is_some_and(|message| message.nudge.is_some() && message.status == "pending")
        && gate(service, unit)
            .await
            .is_ok_and(|(reason, _)| reason.is_empty())
    {
        let _ = session_cmds::collect_status(service).await;
    }
    Ok(())
}

async fn flush_channel(service: &Service, unit: &Unit, channel: &str) -> Result<(), ErrorRecord> {
    let Some(context) = &service.units else {
        return Ok(());
    };
    refresh_nudge(service, unit).await?;
    let _guard = context.gate.lock().await;
    let unit = find_unit(service, &unit.id).await?;
    reconcile(service, &unit).await?;
    let (reason, projection) = match gate(service, &unit).await {
        Ok(result) => result,
        Err(_) => return Ok(()),
    };
    if reason == "draft_in_input" {
        drop(_guard);
        let published = projection.data["observation"]["draft"].as_str();
        let submitted = last_submitted(service, &unit).await?;
        if published.is_none_or(str::is_empty)
            || !delivery::screen_follows(&projection.data, submitted.as_ref())
        {
            observations::request_input_observation(service, &unit)?;
        }
        return submit_leftover(service, &unit, &projection).await;
    }
    if !reason.is_empty() {
        return Ok(());
    }

    let attempt = if let Some(attempt) =
        make_intent(service, &unit, &projection, channel, None, None, vec![]).await?
    {
        attempt
    } else {
        let queue = queue(service, &unit.id).await?;
        let Some(message) = queue.next_message(unit.conversation_revision) else {
            return Ok(());
        };
        if message.status != "pending" {
            return Ok(());
        }
        if let Some(nudge) = &message.nudge {
            let known = session_cmds::framework_host_status(service).await?;
            if nudge.stale(&known["units"]) {
                let (unit, id) = (unit.id.clone(), message.id.clone());
                request(service, Request::Withdraw { unit, id }).await?;
                return Ok(());
            }
        }
        if let Err(failure) = adapter(service, &unit)?.input_control(&message.text) {
            request(
                service,
                Request::MessageError {
                    unit: unit.id.clone(),
                    id: message.id.clone(),
                    code: failure.code,
                    message: failure.message,
                },
            )
            .await?;
            return Ok(());
        }
        if !message.attachments.is_empty()
            && adapter(service, &unit)?
                .input_control(&message.text)
                .ok()
                .flatten()
                .is_some()
        {
            request(
                service,
                Request::MessageError {
                    unit: unit.id.clone(),
                    id: message.id.clone(),
                    code: "invalid_value".into(),
                    message: "Native conversation controls cannot carry attachments".into(),
                },
            )
            .await?;
            return Ok(());
        }
        if adapter(service, &unit)?
            .input_control(&message.text)
            .ok()
            .flatten()
            .is_some()
            && source(&projection).is_none()
        {
            request(service, Request::MessageError { unit: unit.id.clone(), id: message.id.clone(), code: "busy".into(), message: "Conversation control requires an authenticated current transcript; no control input was attempted".into() }).await?;
            return Ok(());
        }
        let paths = context.launcher.paths.clone();
        let selected = message.attachments.clone();
        let host = service.host.clone();
        let snapshots = tokio::task::spawn_blocking(move || {
            let retained = attachments::validate(&selected, &host)?;
            attachments::snapshots(&paths, &selected, retained)
        })
        .await
        .map_err(|_| error("internal", "attachment snapshot failed"))?;
        let snapshots = match snapshots {
            Ok(snapshots) => snapshots,
            Err(failure) => {
                let failure = storage_error(failure);
                request(
                    service,
                    Request::MessageError {
                        unit: unit.id.clone(),
                        id: message.id.clone(),
                        code: failure.code,
                        message:
                            "Queued attachment validation failed; cancel and reattach the source"
                                .into(),
                    },
                )
                .await?;
                return Ok(());
            }
        };
        let native = adapter(service, &unit)?.attachment_text(&message.text, &snapshots);
        let Some(attempt) = make_intent(
            service,
            &unit,
            &projection,
            if message.draft { "draft" } else { channel },
            Some(message.id.clone()),
            Some(native),
            snapshots,
        )
        .await?
        else {
            return Ok(());
        };
        attempt
    };
    drop(_guard);
    input(service, &unit, &projection, &attempt).await
}
