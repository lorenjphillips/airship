use super::*;

pub(super) async fn chat_work<T: Send + 'static>(
    limit: Option<&Arc<Semaphore>>,
    work: impl FnOnce() -> T + Send + 'static,
) -> storage::Result<T> {
    let permit = match limit {
        Some(limit) => Some(
            limit
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| storage::Error::Closed)?,
        ),
        None => None,
    };
    let mut task = JoinSet::new();
    task.spawn_blocking(move || {
        let _permit = permit;
        work()
    });
    task.join_next()
        .await
        .ok_or(storage::Error::Closed)?
        .map_err(|_| storage::Error::Io(io::Error::other("transcript reader failed")))
}

async fn chat_snapshot(
    service: &Service,
    adapter: ReadAdapter,
    unit: String,
    session: String,
    limit: Option<&Arc<Semaphore>>,
    read: impl FnOnce(&str, &str) -> storage::Result<Option<delivery::transcript::Snapshot>>
    + Send
    + 'static,
) -> storage::Result<Option<delivery::transcript::Snapshot>> {
    let (unit, session, snapshot) = chat_work(limit, move || {
        let snapshot = read(&unit, &session);
        (unit, session, snapshot)
    })
    .await?;
    let Some(snapshot) = snapshot? else {
        return Ok(None);
    };
    let native_ids = snapshot.receipt_ids();
    if native_ids.is_empty() {
        return Ok(Some(snapshot));
    }
    let request = Request::Receipts {
        native_ids,
        unit,
        session: session.clone(),
    };
    let Reply::Receipts(receipts) = delivery::request(&service.writer, request).await? else {
        return Err(storage::Error::Closed);
    };
    chat_work(limit, move || {
        snapshot.project_receipts(adapter, &session, &receipts)
    })
    .await?
    .map(Some)
}

pub(super) async fn transcript(
    service: &Service,
    invocation: &Invocation,
    unit: &Unit,
    limit: Option<&Arc<Semaphore>>,
) -> DispatchResult {
    let full = text(invocation, "full");
    let before = text(invocation, "before");
    let after = text(invocation, "after");
    if [full, before, after]
        .iter()
        .filter(|value| !value.is_empty())
        .count()
        > 1
        || !full.is_empty() && flag(invocation, "follow")
    {
        return Err(error(
            "bad_args",
            "full, before, after and follow select different reads",
        ));
    }
    let tail = if invocation.arguments.get("tail").is_none_or(Value::is_null) {
        Some(200)
    } else {
        number(invocation, "tail")
    }
    .filter(|tail| *tail > 0)
    .and_then(|tail| usize::try_from(tail).ok())
    .ok_or_else(|| error("invalid_value", "tail must be positive"))?;
    let requested = text(invocation, "session");
    let selected_session = if requested.is_empty() {
        unit.session_id.clone()
    } else {
        Some(requested.to_owned())
    };
    let projection = observations::projection(service, unit).await?;
    let base = json!({"unit":unit.name,"unit_id":unit.id,"launch_id":unit.launch_id,"conversation_revision":unit.conversation_revision,"host":service.host,"runtime":unit.spec.runtime,"session_id":selected_session,"events":[],"before":null,"cursor":null});
    let Some(session) = selected_session.as_ref() else {
        let mut value = base;
        value["reason"] = json!("session_unknown");
        return Ok((value, None));
    };
    let Ok(adapter) = adapter(service, unit) else {
        let mut value = base;
        value["reason"] = json!("runtime_unsupported");
        return Ok((value, None));
    };
    let observed = (selected_session == unit.session_id)
        .then(|| source(&projection))
        .flatten()
        .and_then(|source| adapter.chat_path(source.path.into()));
    let config = adapter.config_home(&unit.spec.launch.env);
    let cwd = std::path::PathBuf::from(&unit.spec.cwd);
    let paths = service
        .units
        .as_ref()
        .map(|context| context.launcher.paths.clone());
    let selection = [full, before, after].map(str::to_owned);
    let following = flag(invocation, "follow");
    let read = || {
        let (observed, config, cwd) = (observed.clone(), config.clone(), cwd.clone());
        let (paths, selection) = (paths.clone(), selection.clone());
        let (unit_id, session) = (unit.id.clone(), session.clone());
        async move {
            chat_snapshot(
                service,
                adapter,
                unit_id,
                session,
                limit,
                move |unit_id, session| {
                    use delivery::transcript::Window;
                    let path = match observed {
                        Some(path) => Some(path),
                        None => adapter.retained_transcript(&config, &cwd, session)?,
                    };
                    let [full, before, after] = &selection;
                    let window = if !full.is_empty() {
                        Window::Full(full)
                    } else if !before.is_empty() {
                        Window::Before(before, tail)
                    } else if following && !after.is_empty() {
                        Window::Follow(after, tail)
                    } else if !after.is_empty() {
                        Window::After(after, tail)
                    } else {
                        Window::Tail(tail)
                    };
                    path.map(|path| {
                        let authority = paths.as_ref().map(|paths| (paths, unit_id));
                        adapter.read_chat(&path, session, window, authority)
                    })
                    .transpose()
                },
            )
            .await
        }
    };
    let Some(snapshot) = super::super::retry::settled(read)
        .await
        .map_err(super::super::retry::conflict)?
    else {
        let mut value = base;
        value["reason"] = json!("transcript_missing");
        if following && !after.is_empty() {
            value["cursor"] = json!(after);
        }
        return Ok((value, None));
    };
    if adapter.live_detail()
        && full.is_empty()
        && before.is_empty()
        && selected_session == unit.session_id
        && let Some(context) = &service.units
    {
        let live = &context.observers.live;
        live.commit(&unit.launch_id, session, &snapshot.events);
    }
    let mut result = base;
    if let Some(fields) = snapshot.page().as_object() {
        for (key, value) in fields {
            result[key] = value.clone();
        }
    }
    Ok((result, None))
}

pub async fn dispatch(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
    framework: Option<delivery::FrameworkMessage>,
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
        let unit = unit.ok_or_else(|| error("internal", "queue target"))?;
        if unit.closed.is_some() {
            return Ok((public_queue(service, &unit).await?, None));
        }
        let mut shown = observations::unit_with_queue(service, &unit).await?;
        return Ok((shown["queue"].take(), None));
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
    if invocation.command == CommandId::Dialog {
        let unit = unit
            .as_ref()
            .ok_or_else(|| error("unit_not_found", "target unavailable"))?;
        if !text(invocation, "review").is_empty() {
            review::target(invocation, &service.host, &unit.id)?;
        }
        if number(invocation, "choose").is_none() {
            let (_, frame, observed, _) = control_frame(service, unit).await?;
            let data = review::inspect(
                invocation,
                &unit.id,
                &unit.name,
                observed.blocked.as_ref(),
                &frame,
            )?;
            return Ok((data, None));
        }
    }
    if invocation.command == CommandId::QueueEdit {
        let unit = unit
            .as_ref()
            .ok_or_else(|| error("unit_not_found", "target unavailable"))?;
        adapter(service, unit)?
            .input_control(text(invocation, "text"))
            .map_err(|failure| error(&failure.code, failure.message))?;
    }
    let mut control = None;
    let action = match invocation.command {
        CommandId::Send => {
            if let Principal::Unit { unit_id, .. } = caller.principal() {
                let saved = super::super::units::snapshot(service).await?;
                let mut units = saved.units.iter().filter(|unit| &unit.id == unit_id);
                if units.any(|unit| unit.phase == "stop_intent") {
                    return Err(error("busy", "a stopping unit cannot send"));
                }
            }
            if matches!(
                caller.verification_evidence(),
                airship_engine::identity::VerificationEvidence::Delegated(_)
            ) {
                require_staged_remote_attachments(invocation)?;
            }
            let unit = unit
                .as_ref()
                .ok_or_else(|| error("unit_not_found", "target unavailable"))?;
            require_reader(service, unit).await?;
            if flag(invocation, "stdin") || !text(invocation, "file").is_empty() {
                return Err(error(
                    "bad_args",
                    "message file/stdin must be retained by the invoking CLI",
                ));
            }
            let text = text(invocation, "text").to_owned();
            delivery::forbid_forgery(&text).map_err(storage_error)?;
            control = adapter(service, unit)?
                .input_control(&text)
                .map_err(|failure| error(&failure.code, failure.message))?;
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
            let turn = invocation.arguments.get("turn_id");
            let guarded = invocation.command == CommandId::Interrupt
                && (turn.is_some()
                    || airship_engine::units::change_is_guarded(&invocation.arguments));
            if guarded && !unit.accepts_change(&invocation.arguments) {
                return Err(units::live_conversation_changed());
            }
            let (_, frame, observed, projection) = control_frame(service, unit).await?;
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
                if !text(invocation, "review").is_empty() {
                    review::inspect(
                        invocation,
                        &unit.id,
                        &unit.name,
                        observed.blocked.as_ref(),
                        &frame,
                    )?;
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
                        conversation_revision: None,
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
            } else if guarded && observed.turn_active != Some(true) {
                if observed.turn_active == Some(false) || observed.activity == "idle" {
                    return Ok((json!({"unit":unit.name,"result":"not_working"}), None));
                }
                if observed.activity != "working" {
                    return Err(error("busy", "No working turn could be verified."));
                }
            }
            if turn.is_some_and(|id| *id != projection.data["turn_id"]) {
                return Err(error("busy", "The turn changed. Review again."));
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
                conversation_revision: number(invocation, "conversation_revision"),
                unit: unit.id.clone(),
                launch: unit.launch_id.clone(),
                session: unit.session_id.clone(),
                kind: kind.into(),
                choice: number(invocation, "choose").map(|value| value as usize),
                fingerprint: Some(if kind == "interrupt" {
                    interrupt_fingerprint(service, unit, &projection).await?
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
    if let Action::Answer { id, accept, .. } = &action
        && *accept
        && !dry_run
        && let Some(proposal) = decisions(service)
            .await?
            .into_iter()
            .find(|saved| saved.id == *id && settings::approvable(saved))
    {
        return settings::approve(service, caller, &proposal, key, invocation).await;
    }
    let mutation = jobs::prepare(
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
    if let Action::Send { text, draft, .. } = &mutation.action {
        let unit = unit
            .as_ref()
            .ok_or_else(|| error("unit_not_found", "target unavailable"))?;
        if !dry_run && framework.is_none() && !flag(invocation, "queue") {
            let previous = request(service, Request::LookupSend(mutation.clone())).await?;
            if !matches!(previous, Reply::Missing) {
                return jobs::admission(service, previous);
            }
        }
        if control.is_some() && source(&observations::projection(service, unit).await?).is_none() {
            return Err(error(
                "busy",
                "Clear cannot yet be verified without a native transcript; no control input was accepted",
            ));
        }
        if !flag(invocation, "queue") {
            let during_turn = !*draft && adapter(service, unit)?.takes_during_turn(text);
            let reason = match live_gate(service, unit).await {
                Ok(gate) if during_turn && gate.open_during_turn() => String::new(),
                Ok(gate) => gate.reason,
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
    }
    let admission = match framework {
        Some(message) => Request::FrameworkSend(mutation, message),
        None => Request::Mutate(mutation),
    };
    let (result, mut receipt) = jobs::admission(service, request(service, admission).await?)?;
    if invocation.command == CommandId::Send
        && flag(invocation, "queue")
        && result["result"] == "queued"
        && let Some(receipt) = &mut receipt
    {
        receipt.delivery_async = true;
    }
    Ok((result, receipt))
}
