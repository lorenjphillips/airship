use super::*;
use airship_engine::{
    delivery::{
        self, Action, Attempt, Evidence, Intent, Mutation, Reply, Request, Source, attachments,
    },
    observations::Projection,
    runtimes::{Observation, ReadAdapter},
    units::Unit,
};

#[cfg(debug_assertions)]
#[path = "delivery_move_fault.rs"]
mod move_fault;

pub(super) fn require_staged_remote_attachments(
    invocation: &Invocation,
) -> Result<(), ErrorRecord> {
    if invocation.command == CommandId::Send
        && ["attach", "attach_range"].iter().any(|key| {
            invocation
                .arguments
                .get(*key)
                .and_then(Value::as_array)
                .is_some_and(|values| !values.is_empty())
        })
    {
        let mut failure = error(
            "attachment_upload_failed",
            "Remote send requires attachments staged on the destination host",
        );
        failure.hint = Some(
            "Keep this draft. Upload the file to the destination, then send its verified host descriptor with --attachment.".into(),
        );
        return Err(failure);
    }
    Ok(())
}

enum RenderProbe {
    Ready,
    ObservationPending,
    Pending(String),
    Mismatch(String),
}

fn wait_for_paste_render(
    limit: std::time::Duration,
    mut check: impl FnMut() -> Result<RenderProbe, ErrorRecord>,
) -> Result<(), ErrorRecord> {
    let until = std::time::Instant::now() + limit;
    let mut mismatch: Option<(String, std::time::Instant)> = None;
    loop {
        let probe = check()?;
        let now = std::time::Instant::now();
        let reason = match probe {
            RenderProbe::Ready if now < until => return Ok(()),
            RenderProbe::Ready => "render completed after deadline".into(),
            RenderProbe::ObservationPending => {
                mismatch = None;
                "native input source observation is pending".into()
            }
            RenderProbe::Pending(reason) => {
                mismatch = None;
                reason
            }
            RenderProbe::Mismatch(text) => {
                if let Some((prior, since)) = &mismatch
                    && prior == &text
                    && now.duration_since(*since) >= std::time::Duration::from_millis(300)
                {
                    return Err(error(
                        "not_submitted",
                        "Composer text mismatch persisted across captures",
                    ));
                }
                if mismatch.as_ref().is_none_or(|(prior, _)| prior != &text) {
                    mismatch = Some((text, now));
                }
                "composer text mismatch has not stabilized".into()
            }
        };
        let remaining = until.saturating_duration_since(now);
        if remaining.is_zero() {
            return Err(error(
                "not_submitted",
                format!("Input render deadline expired: {reason}"),
            ));
        }
        std::thread::sleep(remaining.min(std::time::Duration::from_millis(100)));
    }
}

async fn request(service: &Service, request: Request) -> Result<Reply, ErrorRecord> {
    delivery::request(&service.writer, request)
        .await
        .map_err(storage_error)
}
async fn decisions(service: &Service) -> Result<Vec<Decision>, ErrorRecord> {
    match request(service, Request::Decisions).await? {
        Reply::Decisions(decisions) => Ok(decisions),
        _ => Err(error("internal", "decision reply")),
    }
}
async fn queue(service: &Service, unit: &str) -> Result<delivery::Queue, ErrorRecord> {
    match request(service, Request::Queue(unit.into())).await? {
        Reply::Queue(queue) => Ok(queue),
        _ => Err(error("internal", "queue reply")),
    }
}
pub(super) async fn public_queue(service: &Service, unit: &Unit) -> Result<Value, ErrorRecord> {
    let mut value = serde_json::to_value(queue(service, &unit.id).await?)
        .map_err(|failure| error("internal", failure.to_string()))?;
    value["unit"] = json!(unit.name);
    Ok(value)
}
async fn attempts(service: &Service, unit: &str) -> Result<Vec<Attempt>, ErrorRecord> {
    match request(service, Request::Attempts(unit.into())).await? {
        Reply::Attempts(attempts) => Ok(attempts),
        _ => Err(error("internal", "attempt reply")),
    }
}
pub(super) async fn public_decision(
    service: &Service,
    decision: &Decision,
) -> Result<Value, ErrorRecord> {
    let attempt = if let Asker::Unit { unit } = &decision.input.asker {
        attempts(service, unit)
            .await?
            .into_iter()
            .find(|attempt| attempt.decisions.contains(&decision.id))
    } else {
        None
    };
    let mut value = delivery::decision_public(decision, now(), attempt.as_ref());
    if let Asker::Unit { unit: id } = &decision.input.asker {
        let units = units::snapshot(service).await?;
        let unit = units.units.iter().find(|unit| unit.id == *id);
        if let Some(unit) = unit {
            value["asker"]["unit"] = json!(unit.name);
        }
        value["asker_live"] = json!(unit.is_some());
    } else if let Asker::External {
        via_unit: Some(id), ..
    } = &decision.input.asker
        && let Some(unit) = units::snapshot(service)
            .await?
            .units
            .iter()
            .find(|unit| unit.id == *id)
    {
        value["asker"]["via_unit"] = json!(unit.name);
    }
    Ok(value)
}
async fn find_unit(service: &Service, target: &str) -> Result<Unit, ErrorRecord> {
    find_retained_unit(service, target, false).await
}

async fn find_retained_unit(
    service: &Service,
    target: &str,
    retained: bool,
) -> Result<Unit, ErrorRecord> {
    let name = target
        .strip_prefix(&format!("{}:", service.host))
        .unwrap_or(target);
    airship_engine::units::resolve_target(&units::snapshot(service).await?.units, name)
        .filter(|unit| unit.closed.is_none() || retained)
        .cloned()
        .ok_or_else(|| {
            error(
                if name.contains('%') {
                    "not_managed"
                } else {
                    "unit_not_found"
                },
                "managed unit unavailable",
            )
        })
}
fn number(invocation: &Invocation, name: &str) -> Option<u64> {
    invocation.arguments.get(name).and_then(|value| {
        value
            .as_u64()
            .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
    })
}
fn strings(invocation: &Invocation, name: &str) -> Vec<String> {
    invocation
        .arguments
        .get(name)
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}
fn source(projection: &Projection) -> Option<Source> {
    let path = projection.data["observation"]["transcript"]
        .as_str()
        .or_else(|| projection.data["transcript"].as_str())?;
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    Some(Source {
        path: path.into(),
        device: metadata.dev(),
        inode: metadata.ino(),
        offset: metadata.len(),
    })
}
fn adapter(service: &Service, unit: &Unit) -> Result<ReadAdapter, ErrorRecord> {
    service
        .units
        .as_ref()
        .and_then(|context| context.read_adapters.get(&unit.spec.runtime))
        .copied()
        .ok_or_else(|| error("not_running", "runtime adapter unavailable"))
}

pub(super) async fn gate(
    service: &Service,
    unit: &Unit,
) -> Result<(String, Projection), ErrorRecord> {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("not_running", "unit context unavailable"))?;
    let projection = observations::projection(service, unit).await?;
    if airship_engine::units::move_hooks::moving(&service.writer, &unit.id)
        .await
        .map_err(storage_error)?
    {
        return Ok(("unit_moving".into(), projection));
    }
    if context
        .observers
        .retrying
        .lock()
        .map_err(|_| error("internal", "inspection retry state unavailable"))?
        .contains(&unit.launch_id)
    {
        return Ok(("runtime_observation_unavailable".into(), projection));
    }
    ready_projection(service, unit, projection).await
}

async fn ready_projection(
    service: &Service,
    unit: &Unit,
    projection: Projection,
) -> Result<(String, Projection), ErrorRecord> {
    if unit.diagnostic.is_some() {
        return Ok(("busy".into(), projection));
    }
    let mut observation: Observation =
        serde_json::from_value(projection.data["observation"].clone()).unwrap_or(Observation {
            activity: "unknown".into(),
            reason: String::new(),
            since: None,
            blocked: None,
            draft: String::new(),
            turn_active: None,
            session_id: None,
            transcript: None,
            ctx_tokens: None,
            last_message: String::new(),
            model_seen: None,
        });
    let root = units::snapshot(service)
        .await?
        .launches
        .into_iter()
        .find(|launch| launch.id == unit.launch_id)
        .and_then(|launch| launch.root)
        .ok_or_else(|| error("not_running", "launch root unavailable"))?;
    let process = root.managed().map_err(storage_error)?.process;
    let server = super::session_cmds::server(service, unit).await?;
    let saved = unit.clone();
    let adapter = adapter(service, unit)?;
    let (running, frame) = tokio::task::spawn_blocking(move || -> Result<_, ErrorRecord> {
        let pane = server
            .read()
            .panes()
            .map_err(|_| error("not_running", "pane unavailable"))?
            .into_iter()
            .find(|pane| {
                Some(&pane.id) == saved.pane.as_ref()
                    && pane.launch == saved.launch_id
                    && pane.unit == saved.name
            })
            .ok_or_else(|| error("not_running", "pane unavailable"))?;
        let running = !pane.dead && server.process_matches(&pane, &process);
        let frame = server
            .read()
            .capture_screen(&pane.id, true)
            .map_err(|_| error("not_running", "screen unavailable"))?;
        Ok((running, frame))
    })
    .await
    .map_err(|_| error("internal", "ready gate failed"))??;
    adapter.delivery_screen(&frame, &mut observation, now() as i64);
    let mut reason = input_gate(adapter, unit, &projection, &observation, &frame, running);
    if reason.is_empty() && projection.data["first_input_ready"] == true {
        let conversation =
            airship_engine::units::conversation::state(&service.writer, &unit.id, &unit.launch_id)
                .await
                .map_err(storage_error)?;
        if !conversation.first_input()
            || conversation.transcript_bound
                && (projection.data["complete"] != true || source(&projection).is_none())
        {
            reason = "busy".into();
        }
    }
    Ok((reason, projection))
}

fn input_gate(
    adapter: ReadAdapter,
    unit: &Unit,
    projection: &Projection,
    observation: &Observation,
    frame: &str,
    running: bool,
) -> String {
    let first_input = unit.session_id == projection.fence.session
        && projection.data["first_input_ready"] == true
        && projection.data["continuation"] != true
        && adapter.first_input_ready(frame, observation);
    let complete = projection.data["complete"] == true
        && projection.data["continuation"] != true
        && projection.data["reconciliation"] != true
        && observation.session_id == unit.session_id
        && unit.session_id.is_some();
    let mut reason = if first_input {
        delivery::first_input_ready(running, &unit.phase, observation)
    } else {
        delivery::ready(running, &unit.phase, complete, observation)
    }
    .to_owned();
    if reason.is_empty() && !adapter.ready(observation, &projection.data) {
        reason = "busy".into();
    }
    reason
}
async fn revalidate(service: &Service, caller: &mut VerifiedCaller) -> Result<(), ErrorRecord> {
    caller
        .revalidate_with_helpers(
            &NativeProcessInspector,
            &scope(&service.host, service.uid, &service.current_roots().await?),
            &framework::roots(service).await?,
        )
        .map_err(|failure| error(failure.code(), failure.to_string()))
}

pub async fn dispatch(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> DispatchResult {
    let dry_run = invocation.options.get("dry_run") == Some(&Value::Bool(true));
    if matches!(
        invocation.command,
        CommandId::DecisionsLs | CommandId::DecisionsGet
    ) {
        if !dry_run {
            reconcile_all(service).await?;
        }
        if invocation.command == CommandId::DecisionsLs {
            let status = text(invocation, "status");
            let asker = text(invocation, "asker");
            let mut values = Vec::new();
            for decision in decisions(service).await? {
                let matches = match status {
                    "" | "open" => matches!(
                        decision.status.as_str(),
                        "open" | "moving" | "delivery_unknown"
                    ),
                    "all" => true,
                    status => decision.status == status,
                };
                let by = match &decision.input.asker {
                    Asker::Unit { unit } => unit.as_str(),
                    Asker::External { label, .. } => label.as_str(),
                    Asker::Core { .. } => "core",
                };
                let public = public_decision(service, &decision).await?;
                if matches && (asker.is_empty() || asker == by || public["asker"]["unit"] == asker)
                {
                    values.push(public);
                }
            }
            return Ok((json!({"decisions":values}), None));
        }
        let id = text(invocation, "id");
        let waiting = invocation
            .arguments
            .get("wait")
            .is_some_and(|value| !value.is_null());
        let duration =
            delivery::wait_duration(invocation.arguments.get("wait")).map_err(storage_error)?;
        let until = tokio::time::Instant::now() + duration;
        loop {
            let decision = decisions(service)
                .await?
                .into_iter()
                .find(|decision| decision.id == id)
                .ok_or_else(|| error("decision_not_found", "decision unavailable"))?;
            if waiting && decision.status == "delivery_unknown" {
                let mut failure = error(
                    "decision_delivery_unknown",
                    "Check Terminal, then explicitly resolve the decision",
                );
                failure.details = json!({"decision":public_decision(service, &decision).await?});
                failure.hint = Some(
                    "Check Terminal, then explicitly resolve the decision with --operator".into(),
                );
                return Err(failure);
            }
            if !waiting || decision.status == "answered" || decision.status == "resolved" {
                let value =
                    if !dry_run && decision.delivery == "poll" && decision.status == "answered" {
                        match request(service, Request::Poll(id.into())).await? {
                            Reply::Result(value) => value,
                            _ => return Err(error("internal", "poll reply")),
                        }
                    } else {
                        public_decision(service, &decision).await?
                    };
                return Ok((json!({"decision":value}), None));
            }
            if tokio::time::Instant::now() >= until {
                let mut failure = error("not_answered", "decision not answered");
                failure.details = json!({"decision":public_decision(service,&decision).await?});
                return Err(failure);
            }
            tokio::time::sleep(
                Duration::from_secs(2)
                    .min(until.saturating_duration_since(tokio::time::Instant::now())),
            )
            .await;
            revalidate(service, caller).await?;
            if matches!(caller.principal(), Principal::Helper { .. }) {
                airship_engine::operations::authorize_callback(caller, invocation, None)
                    .map_err(storage_error)?;
            }
            if !dry_run {
                reconcile_all(service).await?;
            }
        }
    }
    if invocation.command == CommandId::Transcript {
        let unit = find_unit(service, text(invocation, "target")).await?;
        let full = text(invocation, "full");
        let before = text(invocation, "before");
        let around = text(invocation, "around");
        if !full.is_empty() && (flag(invocation, "follow") || !before.is_empty()) {
            return Err(error(
                "bad_args",
                "full is incompatible with follow or before",
            ));
        }
        let tail = if invocation.arguments.get("tail").is_none_or(Value::is_null) {
            Some(200)
        } else {
            number(invocation, "tail")
        }
        .filter(|tail| *tail > 0)
        .ok_or_else(|| error("invalid_value", "tail must be positive"))?;
        let requested = text(invocation, "session");
        let selected_session = if requested.is_empty() {
            unit.session_id.clone()
        } else {
            Some(requested.to_owned())
        };
        let projection = observations::projection(service, &unit).await?;
        let base = json!({"unit":unit.name,"unit_id":unit.id,"launch_id":unit.launch_id,"conversation_revision":unit.conversation_revision,"host":service.host,"runtime":unit.spec.runtime,"session_id":selected_session,"events":[],"before":null,"cursor":null});
        let Some(session) = selected_session.as_ref() else {
            let mut value = base;
            value["reason"] = json!("session_unknown");
            return Ok((value, None));
        };
        let Ok(adapter) = adapter(service, &unit) else {
            let mut value = base;
            value["reason"] = json!("runtime_unsupported");
            return Ok((value, None));
        };
        let observed = (selected_session == unit.session_id)
            .then(|| source(&projection))
            .flatten()
            .map(|source| std::path::PathBuf::from(source.path));
        let config = adapter.config_home(&unit.spec.launch.env);
        let cwd = std::path::PathBuf::from(&unit.spec.cwd);
        let saved_session = session.clone();
        let snapshot = tokio::task::spawn_blocking(move || -> storage::Result<_> {
            let path = match observed {
                Some(path) => Some(path),
                None => adapter.retained_transcript(&config, &cwd, &saved_session)?,
            };
            path.map(|path| adapter.read_transcript(&path, &saved_session))
                .transpose()
        })
        .await
        .map_err(|_| error("internal", "transcript reader failed"))?
        .map_err(storage_error)?;
        let Some(mut snapshot) = snapshot else {
            let mut value = base;
            value["reason"] = json!("transcript_missing");
            return Ok((value, None));
        };
        let Reply::Receipts(receipts) = request(
            service,
            Request::Receipts {
                unit: unit.id.clone(),
                session: session.clone(),
            },
        )
        .await?
        else {
            return Err(error("internal", "attachment receipt reply"));
        };
        for event in &mut snapshot.events {
            if event["kind"] != "user" {
                continue;
            }
            if let Some(receipt) = receipts.iter().find(|receipt| {
                receipt.source.as_ref().is_some_and(|source| {
                    source.path == snapshot.source.path
                        && source.device == snapshot.source.device
                        && source.inode == snapshot.source.inode
                        && snapshot.offsets.get(&receipt.native_id) == Some(&source.offset)
                }) && event["id"] == receipt.native_id
                    && event["text"].as_str()
                        == Some(
                            receipt
                                .display_text
                                .as_deref()
                                .unwrap_or(&receipt.attempt.text),
                        )
                    && event["ts"].as_f64() == Some(receipt.ts)
            }) {
                event["text"] = json!(receipt.attempt.original);
                event["attachments"] = json!(receipt.attempt.attachments);
            }
        }
        let mut result = base;
        let page = delivery::transcript::page(
            snapshot,
            usize::try_from(tail).unwrap_or(usize::MAX),
            before,
            full,
            around,
        )
        .map_err(storage_error)?;
        if let Some(fields) = page.as_object() {
            for (key, value) in fields {
                result[key] = value.clone();
            }
        }
        return Ok((result, None));
    }
    let unit = if matches!(
        invocation.command,
        CommandId::Send
            | CommandId::QueueLs
            | CommandId::QueueEdit
            | CommandId::QueueCancel
            | CommandId::QueueReorder
            | CommandId::Dialog
            | CommandId::Interrupt
    ) {
        Some(
            find_retained_unit(
                service,
                text(invocation, "target"),
                invocation.command == CommandId::QueueLs,
            )
            .await?,
        )
    } else {
        None
    };
    if invocation.command == CommandId::QueueLs {
        return Ok((
            public_queue(
                service,
                &unit.ok_or_else(|| error("internal", "queue target"))?,
            )
            .await?,
            None,
        ));
    }
    revalidate(service, caller).await?;
    if invocation.command == CommandId::Send
        && matches!(caller.principal(), Principal::Helper { .. })
    {
        airship_engine::operations::authorize_callback(
            caller,
            invocation,
            unit.as_ref().map(|unit| unit.id.as_str()),
        )
        .map_err(storage_error)?;
    }
    if invocation.command == CommandId::Dialog && number(invocation, "choose").is_none() {
        let unit = unit
            .as_ref()
            .ok_or_else(|| error("unit_not_found", "target unavailable"))?;
        let (_, frame, mut observed, _) = control_frame(service, unit).await?;
        adapter(service, unit)?.delivery_screen(&frame, &mut observed, now() as i64);
        let tail: String = frame
            .chars()
            .rev()
            .take(4000)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        return Ok((
            json!({"unit":unit.name,"blocked":observed.blocked,"screen_tail":tail}),
            None,
        ));
    }
    if invocation.command == CommandId::QueueEdit {
        let unit = unit
            .as_ref()
            .ok_or_else(|| error("unit_not_found", "target unavailable"))?;
        adapter(service, unit)?
            .input_control(text(invocation, "text"))
            .map_err(|failure| error(&failure.code, failure.message))?;
    }
    let action = match invocation.command {
        CommandId::Send => {
            if matches!(
                caller.verification_evidence(),
                airship_engine::identity::VerificationEvidence::Delegated(_)
            ) {
                require_staged_remote_attachments(invocation)?;
            }
            let unit = unit
                .as_ref()
                .ok_or_else(|| error("unit_not_found", "target unavailable"))?;
            if flag(invocation, "stdin") || !text(invocation, "file").is_empty() {
                return Err(error(
                    "bad_args",
                    "message file/stdin must be retained by the invoking CLI",
                ));
            }
            let text = text(invocation, "text").to_owned();
            delivery::forbid_forgery(&text).map_err(storage_error)?;
            let control = adapter(service, unit)?
                .input_control(&text)
                .map_err(|failure| error(&failure.code, failure.message))?;
            if control.is_some()
                && source(&observations::projection(service, unit).await?).is_none()
            {
                return Err(error(
                    "busy",
                    "Clear cannot yet be verified without a native transcript; no control input was accepted",
                ));
            }
            let paths = strings(invocation, "attach");
            let ranges = strings(invocation, "attach_range");
            let descriptors = strings(invocation, "attachment");
            if control.is_some()
                && (!paths.is_empty() || !ranges.is_empty() || !descriptors.is_empty())
            {
                return Err(error(
                    "invalid_value",
                    "Native conversation controls cannot carry attachments",
                ));
            }
            if paths.len() + ranges.len() + descriptors.len() > 10 {
                return Err(error(
                    "attachment_too_large",
                    "at most ten attachments are allowed",
                ));
            }
            let host = service.host.clone();
            let attachments = tokio::task::spawn_blocking(
                move || -> Result<Vec<attachments::Attachment>, ErrorRecord> {
                    let mut attachments = Vec::new();
                    for path in paths {
                        attachments.push(
                            attachments::local(Path::new(&path), &host, None)
                                .map_err(storage_error)?,
                        );
                    }
                    for range in ranges {
                        let mut parts = range.rsplitn(3, ':');
                        let end = parts
                            .next()
                            .and_then(|part| part.parse::<u64>().ok())
                            .ok_or_else(|| error("attachment_range_invalid", "invalid range"))?;
                        let start = parts
                            .next()
                            .and_then(|part| part.parse::<u64>().ok())
                            .ok_or_else(|| error("attachment_range_invalid", "invalid range"))?;
                        let path = parts
                            .next()
                            .ok_or_else(|| error("attachment_range_invalid", "invalid range"))?;
                        attachments.push(
                            attachments::local(Path::new(path), &host, Some((start, end)))
                                .map_err(storage_error)?,
                        );
                    }
                    for descriptor in descriptors {
                        attachments.push(serde_json::from_str(&descriptor).map_err(|_| {
                            error("invalid_value", "invalid attachment descriptor")
                        })?);
                    }
                    attachments::validate(&attachments, &host).map_err(storage_error)?;
                    Ok(attachments)
                },
            )
            .await
            .map_err(|_| error("internal", "attachment inspection failed"))??;
            if !flag(invocation, "queue") {
                let reason = match gate(service, unit).await {
                    Ok((reason, _)) => reason,
                    Err(failure)
                        if matches!(failure.code.as_str(), "not_running" | "busy" | "starting") =>
                    {
                        failure.code
                    }
                    Err(failure) => return Err(failure),
                };
                if reason == "unit_moving" {
                    return Err(error("unit_moving", "unit is leased by a move"));
                }
                let pending = decisions(service).await?.iter().any(|decision| {
                decision.status == "answered"
                    && !decision.delivered
                    && matches!(&decision.input.asker,Asker::Unit{unit:asker} if asker==&unit.id)
            }) || queue(service, &unit.id)
                .await?
                .next_message(unit.conversation_revision)
                .is_some();
                if !reason.is_empty() || pending {
                    return Err(error(
                        if pending { "busy" } else { &reason },
                        "input gate closed",
                    ));
                }
            }
            if flag(invocation, "draft") && flag(invocation, "queue") {
                return Err(error("bad_args", "draft cannot be queued"));
            }
            Action::Send {
                unit: unit.id.clone(),
                conversation_revision: invocation
                    .arguments
                    .get("conversation_revision")
                    .filter(|value| !value.is_null())
                    .map(|_| {
                        number(invocation, "conversation_revision").ok_or_else(|| {
                            error("invalid_value", "conversation revision must be nonnegative")
                        })
                    })
                    .transpose()?,
                launch: invocation
                    .arguments
                    .get("launch_id")
                    .and_then(Value::as_str)
                    .map(String::from),
                text,
                attachments,
                draft: flag(invocation, "draft"),
            }
        }
        CommandId::QueueEdit => Action::Edit {
            unit: unit
                .as_ref()
                .ok_or_else(|| error("unit_not_found", "target unavailable"))?
                .id
                .clone(),
            revision: number(invocation, "revision")
                .ok_or_else(|| error("invalid_value", "revision required"))?,
            id: text(invocation, "message_id").into(),
            text: text(invocation, "text").into(),
        },
        CommandId::QueueCancel => Action::Cancel {
            unit: unit
                .as_ref()
                .ok_or_else(|| error("unit_not_found", "target unavailable"))?
                .id
                .clone(),
            revision: number(invocation, "revision")
                .ok_or_else(|| error("invalid_value", "revision required"))?,
            id: text(invocation, "message_id").into(),
        },
        CommandId::QueueReorder => Action::Reorder {
            unit: unit
                .as_ref()
                .ok_or_else(|| error("unit_not_found", "target unavailable"))?
                .id
                .clone(),
            revision: number(invocation, "revision")
                .ok_or_else(|| error("invalid_value", "revision required"))?,
            ids: strings(invocation, "message_ids"),
        },
        CommandId::Dialog | CommandId::Interrupt => {
            let unit = unit
                .as_ref()
                .ok_or_else(|| error("unit_not_found", "target unavailable"))?;
            let (_, frame, observed, _) = control_frame(service, unit).await?;
            let kind = if invocation.command == CommandId::Dialog {
                "dialog"
            } else {
                "interrupt"
            };
            if kind == "dialog" {
                if text(invocation, "fingerprint").is_empty() {
                    return Err(error("bad_args", "dialog choice requires a fingerprint"));
                }
                if number(invocation, "choose").is_none_or(|choice| choice == 0) {
                    return Err(error("invalid_value", "dialog choice must be positive"));
                }
                let previous = request(
                    service,
                    Request::Control(airship_engine::delivery::controls::Request::Find {
                        unit: unit.id.clone(),
                        launch: unit.launch_id.clone(),
                        session: unit.session_id.clone(),
                        kind: "dialog".into(),
                        fingerprint: text(invocation, "fingerprint").into(),
                        choice: number(invocation, "choose").map(|choice| choice as usize),
                    }),
                )
                .await?;
                let closed_receipt = matches!(&previous,Reply::Result(value) if value["key"]=="Enter" && value["choice"].as_u64()==number(invocation,"choose"));
                let blocked = if let Some(blocked) = observed.blocked {
                    blocked
                } else if closed_receipt {
                    let key = key.ok_or_else(|| error("invalid_value", "request key required"))?;
                    let action = Action::Control {
                        unit: unit.id.clone(),
                        launch: unit.launch_id.clone(),
                        session: unit.session_id.clone(),
                        kind: "dialog".into(),
                        choice: number(invocation, "choose").map(|choice| choice as usize),
                        fingerprint: Some(text(invocation, "fingerprint").into()),
                    };
                    return admit(
                        service,
                        caller,
                        action,
                        key,
                        dry_run,
                        invocation
                            .options
                            .get("client")
                            .and_then(Value::as_str)
                            .unwrap_or("cli"),
                    )
                    .await;
                } else {
                    return Err(error(
                        "dialog_closed",
                        "dialog closed without matching receipt",
                    ));
                };
                if blocked.fingerprint != text(invocation, "fingerprint") {
                    return Err(error("dialog_changed", "dialog changed"));
                }
                if adapter(service, unit)?
                    .dialog_key(&frame, number(invocation, "choose").unwrap_or(0) as usize)
                    .is_none()
                {
                    return Err(error("dialog_unanswerable", "unsupported dialog menu"));
                }
            } else if observed.blocked.is_some() {
                return Err(error("dialog_open", "dialog open"));
            }
            if matches!(unit.phase.as_str(), "moving" | "refreshing") {
                return Err(error(
                    if unit.phase == "moving" {
                        "unit_moving"
                    } else {
                        "refreshing"
                    },
                    "unit unavailable for input",
                ));
            }
            Action::Control {
                unit: unit.id.clone(),
                launch: unit.launch_id.clone(),
                session: unit.session_id.clone(),
                kind: kind.into(),
                choice: number(invocation, "choose").map(|value| value as usize),
                fingerprint: Some(if kind == "interrupt" {
                    interrupt_fingerprint(service, unit).await?
                } else {
                    text(invocation, "fingerprint").to_owned()
                }),
            }
        }
        CommandId::Answer => {
            if flag(invocation, "accept_all")
                && (!text(invocation, "id").is_empty()
                    || invocation
                        .arguments
                        .get("text")
                        .is_some_and(|value| !value.is_null())
                    || flag(invocation, "accept")
                    || number(invocation, "choose").is_some())
            {
                return Err(error(
                    "bad_args",
                    "accept-all cannot be combined with an individual answer",
                ));
            }
            if !flag(invocation, "accept_all")
                && (!text(invocation, "ids").is_empty() || !text(invocation, "asker").is_empty())
            {
                return Err(error(
                    "bad_args",
                    "ids and asker filters require accept-all",
                ));
            }
            if flag(invocation, "accept_all") {
                Action::AnswerBatch {
                    ids: text(invocation, "ids")
                        .split(',')
                        .filter(|id| !id.is_empty())
                        .map(String::from)
                        .collect(),
                    asker: if text(invocation, "asker").is_empty() {
                        None
                    } else {
                        Some(
                            find_unit(service, text(invocation, "asker"))
                                .await
                                .map(|unit| unit.id)
                                .unwrap_or_else(|_| text(invocation, "asker").to_owned()),
                        )
                    },
                }
            } else {
                Action::Answer {
                    id: text(invocation, "id").into(),
                    text: invocation
                        .arguments
                        .get("text")
                        .and_then(Value::as_str)
                        .map(String::from),
                    accept: flag(invocation, "accept"),
                    choose: number(invocation, "choose")
                        .and_then(|value| usize::try_from(value).ok()),
                }
            }
        }
        CommandId::DecisionsResolve => Action::Resolve {
            id: text(invocation, "id").into(),
        },
        _ => return Err(error("bad_args", "unsupported delivery command")),
    };
    let key = key.ok_or_else(|| error("invalid_value", "request key required"))?;
    let (result, mut receipt) = admit(
        service,
        caller,
        action,
        key,
        dry_run,
        invocation
            .options
            .get("client")
            .and_then(Value::as_str)
            .unwrap_or("cli"),
    )
    .await?;
    if invocation.command == CommandId::Send
        && flag(invocation, "queue")
        && result["result"] == "queued"
        && let Some(receipt) = &mut receipt
    {
        receipt.delivery_async = true;
    }
    Ok((result, receipt))
}
pub(super) async fn admit(
    service: &Service,
    caller: &VerifiedCaller,
    action: Action,
    key: airship_protocol::ipc::RequestKey,
    dry_run: bool,
    client: &str,
) -> DispatchResult {
    let operator = matches!(
        action,
        Action::Answer { .. }
            | Action::HostApproved { .. }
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
    match request(service, Request::Mutate(Box::new(mutation))).await? {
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

pub(super) async fn arm(service: &Service, operation: &str) -> Result<(), ErrorRecord> {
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
                flush(service, &unit).await?;
                let until = tokio::time::Instant::now() + Duration::from_secs(5);
                loop {
                    let queue = queue(service, &unit.id).await?;
                    let Some(message) = queue
                        .messages
                        .iter()
                        .find(|message| message.operation == operation)
                    else {
                        break;
                    };
                    if message.status == "pending" {
                        result["status"] = json!("pending");
                    } else if let Some(result) = result.as_object_mut() {
                        result.remove("status");
                    }
                    result["result"] = json!(match message.status.as_str() {
                        "delivered" => "sent",
                        "delivery_unknown" => "unconfirmed",
                        _ => "queued",
                    });
                    result["revision"] = json!(queue.revision);
                    if message.draft && message.status == "delivered" {
                        result["result"] = json!("drafted");
                    }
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
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    let current = find_unit(service, &unit.id).await?;
                    observations::request_input_observation(service, &current)?;
                    reconcile(service, &current).await?;
                }
            }
        }
        Action::Answer { id, .. } | Action::HostApproved { id, .. } => {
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
            unit,
            launch,
            session,
            kind,
            choice,
            fingerprint,
        } => {
            let unit = find_unit(service, &unit).await?;
            if unit.launch_id != launch || unit.session_id != session {
                return Err(error(
                    "not_running",
                    "control target launch or session changed",
                ));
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
        }
        _ => {}
    }
    if let Action::Send { unit, text, .. } = serde_json::from_value::<Action>(job["action"].clone())
        .map_err(|_| error("internal", "delivery job action"))?
    {
        result["bytes"] = json!(text.len());
        if let Ok(unit) = find_unit(service, &unit).await {
            result["unit"] = json!(unit.name);
            if result["result"] == "queued" {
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
        return Err(error(
            "not_submitted",
            "native input outcome is unknown; inspect Terminal and the operation before sending anything else",
        ));
    }
    Ok(result)
}

async fn prepare_intent(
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
        .into_iter()
        .find(|launch| launch.id == unit.launch_id)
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
    };
    Ok(intent)
}

async fn make_intent(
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

#[path = "delivery_move.rs"]
mod move_input;
pub(super) use move_input::{move_continuation, move_trust};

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
        if attempt.receipt_closed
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
        let read = tokio::task::spawn_blocking(move || adapter.receipt_events(&source, &session))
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
        if let Some(entry) = read.events.into_iter().next() {
            let event = entry.event;
            request(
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
            handled = true;
        }
        if !handled && let Some(issue) = read.issue {
            request(
                service,
                Request::ReceiptIssue {
                    attempt: attempt.id,
                    reason: issue.reason().into(),
                    terminal: issue.terminal(),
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
pub(super) async fn seal_clear(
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
async fn flush_channel(service: &Service, unit: &Unit, channel: &str) -> Result<(), ErrorRecord> {
    let Some(context) = &service.units else {
        return Ok(());
    };
    let _guard = context.gate.lock().await;
    let unit = find_unit(service, &unit.id).await?;
    reconcile(service, &unit).await?;
    let (reason, projection) = match gate(service, &unit).await {
        Ok(result) => result,
        Err(_) => return Ok(()),
    };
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

pub(super) async fn input(
    service: &Service,
    unit: &Unit,
    projection: &Projection,
    attempt: &Attempt,
) -> Result<(), ErrorRecord> {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let prerequisites = async {
        Ok::<_, ErrorRecord>((
            super::session_cmds::server(service, unit).await?,
            adapter(service, unit)?,
        ))
    }
    .await;
    let (server, adapter) = match prerequisites {
        Ok(ready) => ready,
        Err(failure) => {
            request(
                service,
                Request::NoInputEffect {
                    attempt: attempt.id.clone(),
                    reason: failure.message.clone(),
                },
            )
            .await?;
            return Err(failure);
        }
    };
    let saved = unit.clone();
    let proof = attempt.clone();
    let draft = attempt.channel == "draft";
    let writer = service.writer.clone();
    let admitted_projection = projection.clone();
    let effect_gate = context.gate.clone();
    let inspection_retry = context.observers.retrying.clone();
    let fault_home = service.home.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<(), ErrorRecord> {
        use airship_engine::host::tmux::Error::GateClosed;
        use airship_engine::observations::{Reply as ObservationReply, Request as ObservationRequest};
        let refused = |reason: &str| error("not_submitted", reason);
        let process = proof.process.managed().map_err(storage_error)?.process;
        let owned = server.own(&proof.pane, &saved.name, &proof.fence.launch, process.clone())
            .map_err(|_| refused("Input pane or process ownership changed"))?;
        let check = |pasted: bool| -> Result<RenderProbe, ErrorRecord> {
            server.verify(&owned).map_err(|_| refused("Input pane or process ownership changed"))?;
            let storage::DbReply::Delivery(Reply::Attempt(Some(active))) = writer.submit_blocking(
                storage::DbRequest::Delivery(Request::InputAttempt(proof.id.clone())))
                .map_err(|_| refused("Input attempt authority could not be revalidated"))? else {
                    return Err(refused("Input attempt, policy or conversation ownership changed"));
                };
            if active.pane != proof.pane || active.runtime != proof.runtime
                || active.socket != proof.socket || active.text != proof.text
                || active.process.managed().map_err(storage_error)?.process != process {
                return Err(refused("Input attempt identity changed"));
            }
            if let Some(source) = &active.source
                && !std::fs::metadata(&source.path).is_ok_and(|metadata| metadata.is_file() && metadata.dev() == source.device && metadata.ino() == source.inode && metadata.len() >= source.offset) {
                return Err(refused("Native input source changed or became unavailable"));
            }
            if proof.message.is_some() {
                let storage::DbReply::Delivery(Reply::Decisions(decisions)) = writer.submit_blocking(
                    storage::DbRequest::Delivery(Request::Decisions)).map_err(|_| refused("Input decision ownership could not be revalidated"))? else {
                        return Err(refused("Input decision ownership unavailable"));
                    };
                if decisions.iter().any(|decision| decision.status == "answered" && !decision.delivered
                    && matches!(&decision.input.asker, Asker::Unit { unit } if unit == &proof.fence.unit)) {
                    return Err(refused("A pending decision superseded this input"));
                }
            }
            let storage::DbReply::Observations(ObservationReply::Projection(Some(mut latest))) = writer.submit_blocking(
                storage::DbRequest::Observations(ObservationRequest::Read(proof.fence.unit.clone()))).map_err(|_| refused("Input observation could not be revalidated"))? else {
                    return Err(refused("Input observation unavailable"));
                };
            if latest.fence.launch != active.fence.launch { return Err(refused("Input observation launch changed")); }
            let observation_pending = latest.data["input_unavailable"] == true
                || inspection_retry.lock().map_err(|_| refused("Input inspection state unavailable"))?
                    .contains(&active.fence.launch);
            let mut source_pending = None;
            if active.first_input && admitted_projection.data["first_input_ready"] == true {
                if let Some(reason) = latest.data["input_error"].as_str() {
                    return Err(refused(&format!("Native input source refused: {reason}")));
                }
                if latest.data["history_seen"] == true {
                    return Err(refused("Native input source acquired history before submit"));
                }
                source_pending = if latest.data["continuation"] == true {
                    Some("native source discovery is continuing")
                } else if latest.data["source_present"] == true && latest.data["reconciliation"] == true {
                    Some("current native source requires reconciliation")
                } else if latest.data["source_present"] == true && latest.data["complete"] != true {
                    Some("current native source observation is incomplete")
                } else { None };
                let native_state = latest.data["state"].as_str().unwrap_or_default().to_owned();
                let live_observation = latest.data["observation"].clone();
                latest = admitted_projection.clone();
                if matches!(native_state.as_str(), "working" | "compacting" | "ended" | "waiting") {
                    latest.data["observation"] = live_observation;
                    latest.data["first_input_ready"] = json!(false);
                }
                latest.fence.session = active.fence.session.clone();
                latest.data["observation"]["session_id"] = json!(active.fence.session);
            } else if latest.fence.session != active.fence.session {
                return Err(refused("Input observation session changed"));
            }
            let mut current = saved.clone();
            current.session_id = active.fence.session.clone();
            let mut frame = server.read().capture_screen(&proof.pane, true)
                .map_err(|_| refused("Native input screen capture failed"))?;
            let mut observed: Observation = serde_json::from_value(latest.data["observation"].clone())
                .map_err(|_| refused("Input observation is invalid"))?;
            adapter.delivery_screen(&frame, &mut observed, now() as i64);
            if observed.blocked.is_some() { return Err(refused("Input stopped because a native dialog opened")); }
            let mut rendered = !pasted;
            if pasted {
                match adapter.input_render(&frame, &proof.text) {
                    airship_engine::runtimes::InputRender::Ready(clean) => { frame = clean; rendered = true; }
                    airship_engine::runtimes::InputRender::Pending(clean) => { frame = clean; }
                    airship_engine::runtimes::InputRender::Mismatch => {
                        return Ok(RenderProbe::Mismatch(adapter.input_render_key(&frame)));
                    }
                }
                adapter.delivery_screen(&frame, &mut observed, now() as i64);
                observed.draft.clear();
            }
            if observation_pending {
                super::observations::fault::checked(&fault_home, &saved.id)?;
                return Ok(RenderProbe::ObservationPending);
            }
            if let Some(reason) = source_pending {
                return Ok(RenderProbe::Pending(reason.into()));
            }
            let reason = input_gate(adapter, &current, &latest, &observed, &frame, true);
            if !reason.is_empty() {
                if pasted && matches!(reason.as_str(), "busy" | "starting") {
                    Ok(RenderProbe::Pending(format!("native input gate: {reason}")))
                } else {
                    Err(refused(&format!("Native input gate closed: {reason}")))
                }
            } else if rendered {
                Ok(RenderProbe::Ready)
            } else {
                Ok(RenderProbe::Pending("waiting for complete composer text".into()))
            }
        };
        let failure = std::cell::RefCell::new(None);
        let remember = |result: Result<(), ErrorRecord>| result.map_err(|reason| {
            *failure.borrow_mut() = Some(reason);
            GateClosed
        });
        let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
        super::observations::fault::wait(&fault_home, &saved.id, "before")?;
        let before_paste = || check(false).and_then(|probe| match probe {
            RenderProbe::Pending(reason) => Err(refused(&format!("Native input is waiting before paste: {reason}"))),
            RenderProbe::Mismatch(_) => Err(refused("Native composer changed before paste")),
            probe => Ok(probe),
        });
        loop {
            wait_for_paste_render(until.saturating_duration_since(std::time::Instant::now()), before_paste)?;
            let _effect = effect_gate.blocking_lock();
            let retry = std::cell::Cell::new(false);
            let pasted = server.send_literal_attempt(&owned, &proof.text, || remember(before_paste().and_then(|probe| {
                if std::time::Instant::now() >= until {
                    return Err(refused("Input render deadline expired before paste"));
                }
                match probe {
                    RenderProbe::Ready => Ok(()),
                    RenderProbe::ObservationPending => {
                        retry.set(true);
                        Err(refused("Native input source observation is pending"))
                    }
                    RenderProbe::Pending(reason) => Err(refused(&format!("Native input is waiting before paste: {reason}"))),
                    RenderProbe::Mismatch(_) => Err(refused("Native composer changed before paste")),
                }
            })), || remember(match writer.submit_blocking(storage::DbRequest::Delivery(Request::PasteIntent(proof.id.clone()))) {
                Ok(storage::DbReply::Delivery(Reply::Updated(true))) => Ok(()),
                _ => Err(refused("Paste intent refused changed input ownership")),
            }));
            if retry.get() {
                failure.borrow_mut().take();
                continue;
            }
            pasted.map_err(|_| failure.borrow_mut().take().unwrap_or_else(|| refused("Native paste outcome is unknown")))?;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        super::observations::fault::wait(&fault_home, &saved.id, "after")?;
        loop {
            wait_for_paste_render(until.saturating_duration_since(std::time::Instant::now()), || check(true))?;
            let _effect = effect_gate.blocking_lock();
            if std::time::Instant::now() >= until {
                return Err(refused("Input render deadline expired while waiting for final ownership check"));
            }
            if !matches!(check(true)?, RenderProbe::Ready) { continue; }
            if !draft {
                server.send_key_attempt(&owned, "Enter", || remember(
                    if std::time::Instant::now() < until { Ok(()) }
                    else { Err(refused("Input render deadline expired before Enter")) }
                ), || remember(match writer.submit_blocking(storage::DbRequest::Delivery(Request::SubmitIntent(proof.id.clone()))) {
                    Ok(storage::DbReply::Delivery(Reply::Updated(true))) => Ok(()),
                    _ => Err(refused("Submit intent refused changed input ownership")),
                })).map_err(|_| failure.borrow_mut().take().unwrap_or_else(|| refused("Native Enter outcome is unknown")))?;
            }
            return Ok(());
        }
    }).await;
    let failed = !matches!(result, Ok(Ok(())));
    let no_effect = failed
        && matches!(
            request(
                service,
                Request::NoInputEffect {
                    attempt: attempt.id.clone(),
                    reason: match &result {
                        Ok(Err(failure)) => failure.message.clone(),
                        _ => "Input worker stopped before any native paste request".into(),
                    },
                }
            )
            .await?,
            Reply::Updated(true)
        );
    if failed
        && !no_effect
        && let Some(active) = attempts(service, &unit.id)
            .await?
            .into_iter()
            .find(|active| active.id == attempt.id)
        && !active.submit_intended
    {
        request(
            service,
            Request::ReceiptIssue {
                attempt: attempt.id.clone(),
                reason: match &result {
                    Ok(Err(failure)) => format!("{}; native receipt attribution is closed", failure.message),
                    _ => "Input worker stopped before the submit boundary; native receipt attribution is closed".into(),
                },
                terminal: true,
            },
        )
        .await?;
    }
    if draft
        && matches!(result, Ok(Ok(())))
        && let Reply::Attempt(Some(active)) =
            request(service, Request::InputAttempt(attempt.id.clone())).await?
    {
        request(
            service,
            Request::ConfirmDraft {
                attempt: attempt.id.clone(),
                fence: active.fence,
                text: active.text,
            },
        )
        .await?;
    }
    if !draft && attempt.message.is_some() && !no_effect {
        let reason = if failed {
            match &result {
                Ok(Err(failure)) => failure.message.clone(),
                _ => "Input worker stopped before native receipt confirmation".into(),
            }
        } else {
            match await_receipt(service, unit, attempt).await {
                Ok(()) => "Native receipt observation deadline expired".into(),
                Err(failure) => failure.message,
            }
        };
        request(
            service,
            Request::InputUncertain {
                attempt: attempt.id.clone(),
                reason,
            },
        )
        .await?;
    }
    Ok(())
}

async fn await_receipt(
    service: &Service,
    unit: &Unit,
    attempt: &Attempt,
) -> Result<(), ErrorRecord> {
    let until = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let current = find_unit(service, &unit.id).await?;
        if current.closed.is_some()
            || current.launch_id != unit.launch_id
            || current.conversation_revision != unit.conversation_revision
        {
            return Err(error(
                "not_submitted",
                "Input conversation changed before receipt confirmation",
            ));
        }
        observations::request_input_observation(service, &current)?;
        reconcile(service, &current).await?;
        if attempts(service, &unit.id)
            .await?
            .iter()
            .all(|active| active.id != attempt.id || active.receipt_closed)
            || tokio::time::Instant::now() >= until
        {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn control_frame(
    service: &Service,
    unit: &Unit,
) -> Result<
    (
        airship_engine::storage::LaunchRoot,
        String,
        Observation,
        Projection,
    ),
    ErrorRecord,
> {
    Box::pin(control_frame_scoped(service, unit, None)).await
}

async fn control_frame_scoped(
    service: &Service,
    unit: &Unit,
    move_trust: Option<&delivery::controls::MoveTrust>,
) -> Result<
    (
        airship_engine::storage::LaunchRoot,
        String,
        Observation,
        Projection,
    ),
    ErrorRecord,
> {
    let current = find_unit(service, &unit.id).await?;
    if current.launch_id != unit.launch_id
        || current.pane != unit.pane
        || current.spec.runtime != unit.spec.runtime
        || current.conversation_revision != unit.conversation_revision
        || unit
            .session_id
            .as_ref()
            .is_some_and(|session| current.session_id.as_ref() != Some(session))
    {
        return Err(error("not_running", "control conversation changed"));
    }
    let unit = &current;
    let projection = observations::projection(service, unit).await?;
    if let Some(trust) = move_trust {
        if !matches!(
            request(
                service,
                Request::Control(delivery::controls::Request::MoveAuthority {
                    trust: Box::new(trust.clone()),
                    fence: projection.fence.clone()
                })
            )
            .await?,
            Reply::Updated(true)
        ) {
            return Err(error("move_frozen", "destination trust authority changed"));
        }
    } else if airship_engine::units::move_hooks::moving(&service.writer, &unit.id)
        .await
        .map_err(storage_error)?
    {
        return Err(error("unit_moving", "unit is leased by a move"));
    }
    let mut observation: Observation =
        serde_json::from_value(projection.data["observation"].clone())
            .map_err(|_| error("busy", "observation unavailable"))?;
    let root = units::snapshot(service)
        .await?
        .launches
        .into_iter()
        .find(|launch| launch.id == unit.launch_id)
        .and_then(|launch| launch.root)
        .ok_or_else(|| error("not_running", "launch root unavailable"))?;
    let process = root.managed().map_err(storage_error)?.process;
    let server = super::session_cmds::server(service, unit).await?;
    let saved = unit.clone();
    let creation = move_trust.map(|trust| {
        (
            trust.directory.clone(),
            service.home.join("moves").join(&trust.key.move_id),
        )
    });
    let frame = tokio::task::spawn_blocking(move || -> Result<String, ErrorRecord> {
        if let Some((directory, journal)) = creation
            && !airship_engine::moves::landing::created(&directory, &journal)
                .map_err(|failure| error(&failure.code, failure.message))?
        {
            return Err(error(
                "preflight_failed",
                "destination was not created by this import",
            ));
        }
        let pane = server
            .read()
            .panes()
            .map_err(|_| error("not_running", "pane unavailable"))?
            .into_iter()
            .find(|pane| {
                Some(&pane.id) == saved.pane.as_ref()
                    && pane.launch == saved.launch_id
                    && pane.unit == saved.name
                    && !pane.dead
            })
            .ok_or_else(|| error("not_running", "pane unavailable"))?;
        if !server.process_matches(&pane, &process) {
            return Err(error("not_running", "runtime identity changed"));
        }
        server
            .read()
            .capture_screen(&pane.id, false)
            .map_err(|_| error("not_running", "screen unavailable"))
    })
    .await
    .map_err(|_| error("internal", "control observation failed"))??;
    adapter(service, unit)?.delivery_screen(&frame, &mut observation, now() as i64);
    Ok((root, frame, observation, projection))
}
async fn run_control(
    service: &Service,
    operation: &str,
    unit: &Unit,
    kind: &str,
    choice: Option<usize>,
    fingerprint: &str,
) -> Result<Value, ErrorRecord> {
    Box::pin(run_control_scoped(
        service,
        operation,
        unit,
        kind,
        choice,
        fingerprint,
        None,
    ))
    .await
}

async fn run_control_scoped(
    service: &Service,
    operation: &str,
    unit: &Unit,
    kind: &str,
    choice: Option<usize>,
    fingerprint: &str,
    move_trust: Option<&delivery::controls::MoveTrust>,
) -> Result<Value, ErrorRecord> {
    use airship_engine::delivery::controls;
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("not_running", "unit context unavailable"))?;
    let guard = context.gate.lock().await;
    let unit = find_unit(service, &unit.id).await?;
    let Reply::Result(prior) = request(
        service,
        Request::Control(if let Some(trust) = move_trust {
            controls::Request::MoveFind(trust.key.move_id.clone())
        } else {
            controls::Request::Find {
                unit: unit.id.clone(),
                launch: unit.launch_id.clone(),
                session: unit.session_id.clone(),
                kind: kind.into(),
                fingerprint: fingerprint.into(),
                choice,
            }
        }),
    )
    .await?
    else {
        return Err(error("internal", "control lookup reply"));
    };
    let adapter = adapter(service, &unit)?;
    let mut last: Option<controls::Step> = None;
    let started = tokio::time::Instant::now();
    let prior: Option<controls::Step> = if prior.is_null() {
        None
    } else {
        Some(
            serde_json::from_value(prior)
                .map_err(|_| error("internal", "invalid control receipt"))?,
        )
    };
    let fresh_turn = if kind == "interrupt" {
        if let Some(prior) = &prior {
            new_interrupt_turn(service, &unit, prior).await?
        } else {
            false
        }
    } else {
        false
    };
    if let Some(prior) = prior.filter(|_| !fresh_turn) {
        let (_, frame, observed, _) =
            Box::pin(control_frame_scoped(service, &unit, move_trust)).await?;
        let closed = if kind == "dialog" {
            observed.blocked.is_none()
        } else {
            observed.blocked.is_none()
                && (observed.turn_active == Some(false) || adapter.interrupt_complete(&frame))
        };
        if prior.choice == choice && closed && matches!(prior.key.as_str(), "Enter" | "Escape") {
            if !prior.confirmed && !confirm_control(service, &prior).await? {
                return Err(error(
                    if kind == "dialog" {
                        "dialog_unconfirmed"
                    } else {
                        "interrupt_timeout"
                    },
                    "control receipt was superseded",
                ));
            }
            return Ok(
                json!({"unit":unit.name,"result":if kind=="dialog"{"chosen"}else{"interrupted"},"chose":choice,"cleared":true}),
            );
        }
        if prior.choice != choice || !matches!(prior.key.as_str(), "Up" | "Down") {
            return Err(error(
                if kind == "dialog" {
                    "dialog_unconfirmed"
                } else {
                    "interrupt_timeout"
                },
                "previous key delivery is uncertain; inspect Terminal",
            ));
        }
        last = Some(prior);
    }
    Box::pin(run_control_keys(
        service,
        ControlInput {
            unit,
            operation,
            kind,
            choice,
            fingerprint,
            move_trust,
            started,
        },
        guard,
        last,
    ))
    .await
}

struct ControlInput<'a> {
    unit: Unit,
    operation: &'a str,
    kind: &'a str,
    choice: Option<usize>,
    fingerprint: &'a str,
    move_trust: Option<&'a delivery::controls::MoveTrust>,
    started: tokio::time::Instant,
}

async fn run_control_keys(
    service: &Service,
    input: ControlInput<'_>,
    guard: tokio::sync::MutexGuard<'_, ()>,
    mut last: Option<delivery::controls::Step>,
) -> Result<Value, ErrorRecord> {
    use airship_engine::delivery::controls;
    let ControlInput {
        unit,
        operation,
        kind,
        choice,
        fingerprint,
        move_trust,
        started,
    } = input;
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("not_running", "unit context unavailable"))?;
    let adapter = adapter(service, &unit)?;
    let mut guard = Some(guard);
    let mut keys = 0;
    while keys < 32 {
        if guard.is_none() {
            guard = Some(if move_trust.is_some() && last.is_none() {
                tokio::time::timeout_at(started + Duration::from_secs(10), context.gate.lock())
                    .await
                    .map_err(|_| {
                        error(
                            "dialog_unconfirmed",
                            "destination trust reservation deadline expired before any key intent; no key was sent",
                        )
                    })?
            } else {
                context.gate.lock().await
            });
        }
        let (root, frame, observation, projection) =
            Box::pin(control_frame_scoped(service, &unit, move_trust)).await?;
        if kind == "dialog" {
            let Some(blocked) = observation.blocked.as_ref() else {
                if let Some(step) = last.as_ref().filter(|step| step.key == "Enter") {
                    if !confirm_control(service, step).await? {
                        return Err(error(
                            if step.kind == "dialog" {
                                "dialog_unconfirmed"
                            } else {
                                "interrupt_timeout"
                            },
                            "control receipt was superseded",
                        ));
                    }
                    return Ok(
                        json!({"unit":unit.name,"result":"chosen","chose":choice,"cleared":true}),
                    );
                }
                return Err(error(
                    "dialog_closed",
                    "dialog closed without matching submit evidence",
                ));
            };
            if blocked.fingerprint != fingerprint {
                return Err(error("dialog_changed", "dialog changed"));
            }
        } else if observation.blocked.is_some() {
            return Err(error("dialog_open", "dialog open"));
        } else if observation.turn_active == Some(false) && last.is_none() {
            return Ok(json!({"unit":unit.name,"result":"not_working","cleared":true}));
        }
        let key = if kind == "dialog" {
            adapter
                .dialog_key(&frame, choice.unwrap_or(0))
                .ok_or_else(|| error("dialog_unanswerable", "unsupported menu"))?
        } else {
            "Escape"
        };
        if let Some(trust) = move_trust
            && (key != "Enter" || adapter.move_trust_choice(&frame, &trust.directory) != choice)
        {
            return Err(error(
                "dialog_unanswerable",
                "destination trust path or selection is unverified",
            ));
        }
        if let Some(previous) = &last {
            if previous.key == "Enter"
                || previous.key == "Escape"
                || observation
                    .blocked
                    .as_ref()
                    .and_then(|blocked| adapter.dialog_position(&frame, blocked.options.len()))
                    != previous.position.and_then(|position| {
                        if previous.key == "Down" {
                            position.checked_add(1)
                        } else {
                            position.checked_sub(1)
                        }
                    })
            {
                return Err(error(
                    if kind == "dialog" {
                        "dialog_unconfirmed"
                    } else {
                        "interrupt_timeout"
                    },
                    "previous key unconfirmed; inspect Terminal",
                ));
            }
            if !previous.confirmed && !confirm_control(service, previous).await? {
                return Err(error(
                    "dialog_unconfirmed",
                    "navigation receipt was superseded",
                ));
            }
        }
        let Reply::Result(turn_token) =
            request(service, Request::TurnToken(unit.id.clone())).await?
        else {
            return Err(error("internal", "control turn token reply"));
        };
        let source = source(&projection);
        let startup_trust = kind == "dialog"
            && observation
                .blocked
                .as_ref()
                .is_some_and(|blocked| blocked.kind == "trust");
        let step = controls::Step {
            move_trust: move_trust.map(|trust| Box::new(trust.clone())),
            id: String::new(),
            operation: operation.into(),
            source,
            startup_trust,
            conversation_revision: None,
            bound_session: None,
            fence: projection.fence,
            turn_token: turn_token.as_str().map(String::from),
            kind: kind.into(),
            fingerprint: fingerprint.into(),
            choice,
            key: key.into(),
            position: observation
                .blocked
                .as_ref()
                .and_then(|blocked| adapter.dialog_position(&frame, blocked.options.len())),
            process: root,
            pane: unit
                .pane
                .clone()
                .ok_or_else(|| error("not_running", "pane unavailable"))?,
            confirmed: false,
            created_at: now(),
        };
        #[cfg(debug_assertions)]
        move_fault::before_intent(service, &step).await?;
        if move_trust.is_some()
            && last.is_none()
            && tokio::time::Instant::now() >= started + Duration::from_secs(10)
        {
            return Err(error(
                "dialog_unconfirmed",
                "destination trust reservation deadline expired before any key intent; no key was sent",
            ));
        }
        let result = delivery::request(
            &service.writer,
            Request::Control(controls::Request::Intent(Box::new(step))),
        )
        .await;
        let result = match result {
            Err(storage::Error::RevisionChanged) if move_trust.is_some() && last.is_none() => {
                let remaining = (started + Duration::from_secs(10))
                    .saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    return Err(error(
                        "dialog_unconfirmed",
                        "destination trust reservation deadline expired before any key intent; no key was sent",
                    ));
                }
                drop(guard.take());
                tokio::time::sleep(remaining.min(Duration::from_millis(100))).await;
                continue;
            }
            result => result.map_err(storage_error)?,
        };
        let Reply::Result(saved) = result else {
            return Err(error("internal", "key intent reply"));
        };
        keys += 1;
        let step: controls::Step =
            serde_json::from_value(saved).map_err(|_| error("internal", "invalid key intent"))?;
        if move_trust.is_some()
            && !matches!(
                request(
                    service,
                    Request::Control(controls::Request::Current(step.id.clone()))
                )
                .await?,
                Reply::Updated(true)
            )
        {
            return Err(error(
                "dialog_unconfirmed",
                "destination trust intent was superseded",
            ));
        }
        let server = super::session_cmds::server(service, &unit).await?;
        let saved = step.clone();
        let name = unit.name.clone();
        let expected = fingerprint.to_owned();
        let kind = kind.to_owned();
        let journal = move_trust.map(|trust| service.home.join("moves").join(&trust.key.move_id));
        let _outcome = tokio::task::spawn_blocking(move || -> Result<(), ErrorRecord> {
            let owned = server
                .own(
                    &saved.pane,
                    &name,
                    &saved.fence.launch,
                    saved.process.managed().map_err(storage_error)?.process,
                )
                .map_err(|_| error("not_running", "key identity changed"))?;
            server
                .send_key(&owned, &saved.key, || {
                    let frame = server.read().capture_screen(&saved.pane, false)?;
                    let mut observed = observation.clone();
                    adapter.delivery_screen(&frame, &mut observed, now() as i64);
                    if let Some(trust) = &saved.move_trust
                        && (journal.as_ref().is_none_or(|journal| {
                            airship_engine::moves::landing::created(&trust.directory, journal).ok()
                                != Some(true)
                        }) || adapter.move_trust_choice(&frame, &trust.directory)
                            != saved.choice)
                    {
                        return Err(airship_engine::host::tmux::Error::GateClosed);
                    }
                    if kind == "dialog"
                        && (observed
                            .blocked
                            .as_ref()
                            .is_none_or(|blocked| blocked.fingerprint != expected)
                            || adapter.dialog_key(&frame, saved.choice.unwrap_or(0))
                                != Some(saved.key.as_str()))
                    {
                        return Err(airship_engine::host::tmux::Error::GateClosed);
                    }
                    if kind == "interrupt"
                        && (observed.blocked.is_some() || observed.turn_active == Some(false))
                    {
                        return Err(airship_engine::host::tmux::Error::GateClosed);
                    }
                    Ok(())
                })
                .map_err(|_| {
                    error(
                        if kind == "dialog" {
                            "dialog_unconfirmed"
                        } else {
                            "interrupt_timeout"
                        },
                        "key outcome unknown",
                    )
                })
        })
        .await;
        drop(guard.take());
        if step.key == "Enter" || step.key == "Escape" {
            let until = if step.key == "Enter" {
                tokio::time::Instant::now() + Duration::from_secs(3)
            } else {
                started + Duration::from_secs(10)
            };
            while tokio::time::Instant::now() < until {
                tokio::time::sleep(Duration::from_millis(100)).await;
                let (_, observed_frame, observed, _) =
                    Box::pin(control_frame_scoped(service, &unit, move_trust)).await?;
                let closed = if step.kind == "dialog" {
                    observed.blocked.is_none()
                } else {
                    observed.blocked.is_none()
                        && (observed.turn_active == Some(false)
                            || adapter.interrupt_complete(&observed_frame))
                };
                if closed {
                    if !confirm_control(service, &step).await? {
                        return Err(error(
                            if step.kind == "dialog" {
                                "dialog_unconfirmed"
                            } else {
                                "interrupt_timeout"
                            },
                            "control receipt was superseded",
                        ));
                    }
                    return Ok(
                        json!({"unit":unit.name,"result":if step.kind=="dialog"{"chosen"}else{"interrupted"},"chose":choice,"cleared":true}),
                    );
                }
            }
            return Err(error(
                if step.kind == "dialog" {
                    "dialog_unconfirmed"
                } else {
                    "interrupt_timeout"
                },
                "key outcome unknown; inspect Terminal",
            ));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        last = Some(step);
    }
    Err(error(
        "dialog_unconfirmed",
        "navigation bound reached; inspect Terminal",
    ))
}

async fn confirm_control(
    service: &Service,
    step: &delivery::controls::Step,
) -> Result<bool, ErrorRecord> {
    match request(
        service,
        Request::Control(delivery::controls::Request::Confirm {
            id: step.id.clone(),
            fence: step.fence.clone(),
        }),
    )
    .await?
    {
        Reply::Updated(confirmed) => Ok(confirmed),
        _ => Err(error("internal", "control confirmation reply")),
    }
}

async fn interrupt_fingerprint(service: &Service, unit: &Unit) -> Result<String, ErrorRecord> {
    let Reply::Result(token) = request(service, Request::TurnToken(unit.id.clone())).await? else {
        return Err(error("internal", "interrupt turn token reply"));
    };
    if !token.is_null() {
        return delivery::interrupt_fingerprint(
            &unit.launch_id,
            unit.session_id.as_deref(),
            None,
            &token,
        )
        .map_err(storage_error);
    }
    let projection = observations::projection(service, unit).await?;
    let airship_engine::observations::Reply::Events(events) =
        airship_engine::observations::request(
            &service.writer,
            airship_engine::observations::Request::Events {
                unit: unit.id.clone(),
                launch: unit.launch_id.clone(),
            },
        )
        .await
        .map_err(storage_error)?
    else {
        return Err(error("internal", "interrupt turn identity reply"));
    };
    let user = events
        .iter()
        .rev()
        .find(|event| event["kind"] == "user")
        .map(|event| &event["id"]);
    delivery::interrupt_fingerprint(
        &unit.launch_id,
        unit.session_id.as_deref(),
        user,
        &projection.data["submitted_at"],
    )
    .map_err(storage_error)
}

pub(super) fn failure_envelope(command: &str, host: &str, mut failure: ErrorRecord) -> Envelope {
    if failure.hint.is_none() {
        failure.hint = match failure.code.as_str() {
            "dialog_closed" | "dialog_changed" => {
                Some("Read the current dialog and use its current fingerprint.".into())
            }
            "dialog_unanswerable" => {
                Some("Open Terminal and answer this unsupported dialog there.".into())
            }
            "dialog_unconfirmed" => {
                Some("Check Terminal; the uncertain Enter will not be sent again.".into())
            }
            "interrupt_timeout" => {
                Some("Check the current turn in Terminal before issuing another interrupt.".into())
            }
            code if code.starts_with("attachment") => {
                Some("Correct the file path, type, range, or size, then reattach the file.".into())
            }
            _ => None,
        };
    }
    let data = if matches!(
        failure.code.as_str(),
        "not_answered" | "decision_delivery_unknown"
    ) && failure.details.get("decision").is_some()
    {
        json!({"decision":failure.details["decision"]})
    } else if failure.code == "partial" {
        failure.details["data"].clone()
    } else {
        Value::Null
    };
    let mut envelope = Envelope::failure(command, host, failure);
    envelope.data = data;
    envelope
}

pub(super) async fn host_status(
    service: &Service,
    status: &Status,
    brief: bool,
) -> Result<Value, ErrorRecord> {
    host_status_with_view(service, status, brief, None).await
}

pub(super) async fn host_status_with_view(
    service: &Service,
    status: &Status,
    brief: bool,
    view: Option<Arc<airship_engine::units::view::Snapshot>>,
) -> Result<Value, ErrorRecord> {
    let mut data = super::host_status(status, brief);
    super::placement::publish(service, &mut data).await?;
    data["events"] = super::session_cmds::notification_status(service).await?;
    let mut extras = super::session_cmds::framework_host_status(service).await?;
    let host = extras["host"].clone();
    extras["chips"] = host["chips"].clone();
    extras["data"] = host["data"].clone();
    if let Some(object) = extras.as_object_mut() {
        object.remove("units");
        object.remove("host");
    }
    data["framework"] = extras;
    if !brief {
        status_units(service, &mut data, view).await?;
        let mut attention = Vec::new();
        for decision in &status.decisions {
            if matches!(
                decision.status.as_str(),
                "open" | "moving" | "delivery_unknown"
            ) {
                attention.push(public_decision(service, decision).await?);
            }
        }
        data["decisions"] = json!(attention);
    }
    super::bound_status(&data)?;
    Ok(data)
}

pub(super) async fn status_units(
    service: &Service,
    data: &mut Value,
    view: Option<Arc<airship_engine::units::view::Snapshot>>,
) -> Result<(), ErrorRecord> {
    let (units, history) = match view {
        Some(view) => units::public_shared_view(service, view).await?,
        None => units::public_view(service, units::view(service).await?).await?,
    };
    data["units"] = json!(units);
    data["history"] = json!(history);
    Ok(())
}

async fn new_interrupt_turn(
    service: &Service,
    unit: &Unit,
    prior: &delivery::controls::Step,
) -> Result<bool, ErrorRecord> {
    let Reply::Result(token) = request(service, Request::TurnToken(unit.id.clone())).await? else {
        return Err(error("internal", "interrupt turn token reply"));
    };
    if (prior.turn_token.is_some() || prior.source.is_some())
        && prior.turn_token.as_deref() != token.as_str()
        && token.is_string()
    {
        return Ok(true);
    }
    let projection = observations::projection(service, unit).await?;
    let (Some(saved), Some(current), Some(session)) =
        (&prior.source, source(&projection), unit.session_id.clone())
    else {
        return Ok(false);
    };
    if current.path != saved.path
        || current.device != saved.device
        || current.inode != saved.inode
        || current.offset <= saved.offset
    {
        return Ok(false);
    }
    let adapter = adapter(service, unit)?;
    let baseline = saved.clone();
    let events = tokio::task::spawn_blocking(move || adapter.receipt_events(&baseline, &session))
        .await
        .map_err(|_| error("internal", "interrupt turn evidence reader failed"))?
        .map_err(|_| error("not_running", "interrupt turn source unavailable"))?;
    Ok(events.events.iter().any(|entry| {
        entry.event.kind == "user"
            && !entry.event.truncated
            && entry.source.offset >= saved.offset
            && entry.event.ts > prior.created_at as f64
    }))
}

#[cfg(test)]
mod render_wait_tests {
    use super::{RenderProbe, error, wait_for_paste_render};
    use std::{cell::Cell, time::Duration};

    #[test]
    fn render_check_cannot_accept_after_its_deadline() {
        assert!(
            wait_for_paste_render(Duration::from_millis(1), || {
                std::thread::sleep(Duration::from_millis(2));
                Ok(RenderProbe::Ready)
            })
            .is_err()
        );
    }

    #[test]
    fn one_torn_capture_and_busy_gate_can_recover() {
        let polls = Cell::new(0);
        assert!(
            wait_for_paste_render(Duration::from_secs(1), || {
                polls.set(polls.get() + 1);
                Ok(match polls.get() {
                    1 => RenderProbe::Mismatch("torn text".into()),
                    2 => RenderProbe::Pending("busy".into()),
                    _ => RenderProbe::Ready,
                })
            })
            .is_ok()
        );
        assert_eq!(polls.get(), 3);
    }

    #[test]
    fn stable_edit_refuses_and_changing_mismatches_keep_the_fixed_deadline() -> Result<(), String> {
        let started = std::time::Instant::now();
        let failure = wait_for_paste_render(Duration::from_secs(1), || {
            Ok(RenderProbe::Mismatch("edited text".into()))
        })
        .err()
        .ok_or("persistent edit accepted")?;
        assert!(failure.message.contains("mismatch persisted"));
        assert!(started.elapsed() >= Duration::from_millis(300));
        let polls = Cell::new(0);
        let failure = wait_for_paste_render(Duration::from_millis(350), || {
            polls.set(polls.get() + 1);
            Ok(RenderProbe::Mismatch(polls.get().to_string()))
        })
        .err()
        .ok_or("changing mismatch accepted")?;
        assert!(failure.message.contains("deadline expired"));
        assert!(polls.get() >= 4);
        Ok(())
    }

    #[test]
    fn pending_render_advances_once_and_refusal_never_retries() {
        let polls = Cell::new(0);
        assert!(
            wait_for_paste_render(Duration::from_secs(1), || {
                polls.set(polls.get() + 1);
                Ok(if polls.get() == 2 {
                    RenderProbe::Ready
                } else {
                    RenderProbe::Pending("busy".into())
                })
            })
            .is_ok()
        );
        assert_eq!(polls.get(), 2);
        polls.set(0);
        assert!(
            wait_for_paste_render(Duration::from_secs(1), || {
                polls.set(polls.get() + 1);
                if polls.get() == 1 {
                    Ok(RenderProbe::Pending("busy".into()))
                } else {
                    Err(error("not_submitted", "input ownership changed"))
                }
            })
            .is_err()
        );
        assert_eq!(polls.get(), 2);
        polls.set(0);
        assert!(
            wait_for_paste_render(Duration::ZERO, || {
                polls.set(polls.get() + 1);
                Ok(RenderProbe::Pending("busy".into()))
            })
            .is_err()
        );
        assert_eq!(polls.get(), 1);
    }

    #[test]
    fn inspection_wait_rechecks_refusals_and_keeps_its_deadline() -> Result<(), String> {
        for reason in [
            "input ownership changed",
            "native source conflict",
            "native history acquired",
        ] {
            let polls = Cell::new(0);
            let failure = wait_for_paste_render(Duration::from_secs(1), || {
                polls.set(polls.get() + 1);
                if polls.get() == 1 {
                    Ok(RenderProbe::ObservationPending)
                } else {
                    Err(error("not_submitted", reason))
                }
            })
            .err()
            .ok_or("inspection wait ignored refusal")?;
            assert_eq!(failure.message, reason);
            assert_eq!(polls.get(), 2);
        }
        let polls = Cell::new(0);
        let failure = wait_for_paste_render(Duration::from_millis(120), || {
            polls.set(polls.get() + 1);
            Ok(RenderProbe::ObservationPending)
        })
        .err()
        .ok_or("inspection wait accepted unavailable evidence")?;
        assert!(failure.message.contains("deadline expired"));
        assert!(polls.get() >= 2);
        Ok(())
    }
}
