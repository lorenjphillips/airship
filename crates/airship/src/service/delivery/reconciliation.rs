use super::*;
use std::collections::BTreeMap;

const HOLD_GRACE: u64 = 10;
const RETRY_FLOOR: Duration = Duration::from_secs(1);

type Seen = (String, u64, tokio::time::Instant);

#[derive(Default)]
pub(in crate::service) struct Held(std::sync::Mutex<BTreeMap<String, Seen>>);

impl Held {
    fn keep(&self, pending: impl Fn(&str) -> bool) {
        if let Ok(mut seen) = self.0.lock() {
            seen.retain(|unit, _| pending(unit));
        }
    }

    fn clear(&self, unit: &str) {
        if let Ok(mut seen) = self.0.lock() {
            seen.remove(unit);
        }
    }

    fn record(&self, projection: &Projection) {
        if let Ok(mut seen) = self.0.lock() {
            let fence = &projection.fence;
            seen.insert(
                fence.unit.clone(),
                (
                    fence.launch.clone(),
                    fence.revision,
                    tokio::time::Instant::now(),
                ),
            );
        }
    }

    fn retry_at(&self) -> Option<tokio::time::Instant> {
        let seen = self.0.lock().ok()?;
        seen.values().map(|(_, _, at)| *at + RETRY_FLOOR).min()
    }

    fn still(&self, projection: &Projection) -> bool {
        let fence = &projection.fence;
        self.0.lock().is_ok_and(|seen| {
            seen.get(&fence.unit).is_some_and(|(launch, revision, at)| {
                *launch == fence.launch && *revision == fence.revision && at.elapsed() < RETRY_FLOOR
            })
        })
    }
}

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
    let mut read_enough = false;
    for attempt in attempts(service, &unit.id).await?.into_iter().rev() {
        let current = attempt.fence.launch == unit.launch_id
            && attempt.fence.session == unit.session_id
            && attempt.belongs_to(unit.conversation_revision);
        if !attempt.can_reconcile() || !current {
            if !current || unit.phase == "stopped" {
                end_hold(service, &attempt, "The conversation ended first").await?;
            }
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
        if read_enough {
            continue;
        }
        let session = unit.session_id.clone().unwrap_or_default();
        let cursor = attempt.receipt_position(&source);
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
        read_enough = read.used_the_pass(cursor);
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
        if !handled && let Some(issue) = read.issue.filter(|issue| !issue.catching_up()) {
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
async fn end_hold(service: &Service, attempt: &Attempt, reason: &str) -> Result<(), ErrorRecord> {
    if attempt.turn == Some(delivery::Turn::Held) {
        let (attempt, reason) = (attempt.id.clone(), reason.into());
        request(service, Request::HoldEnded { attempt, reason }).await?;
    }
    Ok(())
}

async fn end_idle_holds(service: &Service, unit: &Unit, gate: &Gate) -> Result<(), ErrorRecord> {
    if !matches!(gate.reason.as_str(), "" | "draft_in_input") {
        return Ok(());
    }
    let idle = gate.projection.data["observation"]["since"].as_u64();
    for attempt in attempts(service, &unit.id).await? {
        if now() >= idle.unwrap_or(0).max(attempt.created_at) + HOLD_GRACE {
            let reason = "The turn ended and the runtime did not record this message";
            end_hold(service, &attempt, reason).await?;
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

pub(in crate::service) async fn work_units(service: &Service) -> Result<Vec<String>, ErrorRecord> {
    let Reply::PendingUnits(pending) = request(service, Request::WorkUnits).await? else {
        return Err(error("internal", "delivery work units unavailable"));
    };
    Ok(pending)
}

pub async fn poll(service: &Service) -> Result<(), ErrorRecord> {
    let pending = work_units(service).await?;
    poll_units(service, &pending, now).await.map(|_| ())
}

pub(in crate::service) async fn poll_units(
    service: &Service,
    pending: &[String],
    wall_time: impl Fn() -> u64,
) -> Result<Option<tokio::time::Instant>, ErrorRecord> {
    let Some(context) = &service.units else {
        return Ok(None);
    };
    context
        .held
        .keep(|unit| pending.binary_search_by(|id| id.as_str().cmp(unit)).is_ok());
    if pending.is_empty() {
        return Ok(None);
    }
    for unit in units::snapshot(service).await?.units.iter().filter(|unit| {
        unit.closed.is_none() && unit.phase == "live" && pending.binary_search(&unit.id).is_ok()
    }) {
        if context
            .held
            .still(&observations::projection(service, unit).await?)
        {
            continue;
        }
        if let Some(detail) = flush_channel(service, unit, "tick").await? {
            report_stall(service, unit, wall_time(), &detail).await?;
        }
    }
    Ok(context.held.retry_at())
}

async fn report_stall(
    service: &Service,
    unit: &Unit,
    at: u64,
    detail: &str,
) -> Result<(), ErrorRecord> {
    let queue = queue(service, &unit.id).await?;
    let Some(message) = queue.next_message(unit.conversation_revision) else {
        return Ok(());
    };
    if message.status != "pending" || at < message.created_at.saturating_add(delivery::STALLED) {
        return Ok(());
    }
    let error = message.error.as_ref().unwrap_or(&Value::Null);
    let reason = format!("Delivery stalled after a minute idle. {detail}.");
    if error["code"] == delivery::STALLED_CODE && error["message"] == reason {
        return Ok(());
    }
    let shown = observations::unit_with_queue_at(service, unit, at).await?;
    if shown["queue"]["waiting"]["fault"] == true {
        let report = Request::MessageError {
            unit: unit.id.clone(),
            id: message.id.clone(),
            code: delivery::STALLED_CODE.into(),
            message: reason,
        };
        request(service, report).await?;
    }
    Ok(())
}

pub async fn flush(service: &Service, unit: &Unit) -> Result<(), ErrorRecord> {
    flush_channel(service, unit, "terminal").await.map(|_| ())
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

async fn flush_channel(
    service: &Service,
    unit: &Unit,
    channel: &str,
) -> Result<Option<String>, ErrorRecord> {
    let Some(context) = &service.units else {
        return Ok(None);
    };
    refresh_nudge(service, unit).await?;
    let _guard = context.gate.lock().await;
    context.held.clear(&unit.id);
    let unit = find_unit(service, &unit.id).await?;
    reconcile(service, &unit).await?;
    let gate = match live_gate(service, &unit).await {
        Ok(gate) => gate,
        Err(failure) => {
            let detail = match failure.code.as_str() {
                "not_running" => "The managed pane or process is unavailable",
                _ => "The runtime readiness check failed",
            };
            return Ok(Some(detail.into()));
        }
    };
    end_idle_holds(service, &unit, &gate).await?;
    let during_turn = gate.reason == "busy";
    let open = gate.open_during_turn();
    let projection = gate.projection;
    if gate.reason == "draft_in_input" || during_turn && gate.turn == "draft_in_input" {
        drop(_guard);
        let published = projection.data["observation"]["draft"].as_str();
        let submitted = last_submitted(service, &unit).await?;
        if published.is_none_or(str::is_empty)
            || !delivery::screen_follows(&projection.data, submitted.as_ref())
        {
            observations::request_input_observation(service, &unit)?;
        }
        submit_leftover(service, &unit, &projection, during_turn).await?;
        return Ok(Some(gate.detail.into()));
    }
    if matches!(gate.reason.as_str(), "busy" | "dialog_open" | "starting") {
        context.held.record(&projection);
    }
    if !gate.reason.is_empty() && !open {
        return Ok(Some(gate.detail.into()));
    }

    let attempt = if !open
        && let Some(attempt) =
            make_intent(service, &unit, &projection, channel, None, None, vec![]).await?
    {
        attempt
    } else {
        let queue = queue(service, &unit.id).await?;
        let next = if open {
            queue.next_during_turn(unit.conversation_revision)
        } else {
            queue.next_message(unit.conversation_revision)
        };
        let Some(message) = next.filter(|message| message.status == "pending") else {
            return Ok(open.then(|| gate.detail.into()));
        };
        let adapter = adapter(service, &unit)?;
        let takes_turn = message.takes_turn() && adapter.takes_during_turn(&message.text);
        if open && !takes_turn {
            return Ok(Some(gate.detail.into()));
        }
        if let Some(nudge) = &message.nudge {
            let known = session_cmds::framework_host_status(service).await?;
            if nudge.stale(&known["units"]) {
                let (unit, id) = (unit.id.clone(), message.id.clone());
                request(service, Request::Withdraw { unit, id }).await?;
                return Ok(None);
            }
        }
        let invalid = match adapter.input_control(&message.text) {
            Err(failure) => Some((failure.code, failure.message)),
            Ok(Some(_)) if !message.attachments.is_empty() => Some((
                "invalid_value".into(),
                "Native conversation controls cannot carry attachments".into(),
            )),
            Ok(Some(_)) if source(&projection).is_none() => Some((
                "busy".into(),
                "Conversation control requires an authenticated current transcript; no control input was attempted".into(),
            )),
            _ => None,
        };
        if let Some((code, reason)) = invalid {
            request(
                service,
                Request::MessageError {
                    unit: unit.id.clone(),
                    id: message.id.clone(),
                    code,
                    message: reason,
                },
            )
            .await?;
            return Ok(None);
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
                return Ok(None);
            }
        };
        let native = adapter.attachment_text(&message.text, &snapshots);
        let mut intent = prepare_intent(
            service,
            &unit,
            &projection,
            if message.draft { "draft" } else { channel },
            Some(message.id.clone()),
            Some(native),
            snapshots,
        )
        .await?;
        intent.turn = match (takes_turn, open) {
            (true, true) => Some(delivery::Turn::Open),
            (true, false) => Some(delivery::Turn::Allowed),
            _ => None,
        };
        let Reply::Attempt(Some(attempt)) =
            request(service, Request::Intent(Box::new(intent))).await?
        else {
            return Ok(Some("The delivery reservation was declined".into()));
        };
        *attempt
    };
    drop(_guard);
    input(service, &unit, &projection, &attempt).await
}

#[cfg(test)]
#[path = "reconciliation_tests.rs"]
mod tests;
