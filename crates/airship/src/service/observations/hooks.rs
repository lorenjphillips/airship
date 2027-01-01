use super::*;

pub(super) fn hook_activity(data: &Value) -> &'static str {
    match data["state"].as_str().unwrap_or_default() {
        "working" | "compacting" => "working",
        "waiting" if data["notify_type"] != "idle_prompt" => "needs_you",
        "ended" => "stopped",
        _ if data["complete"] == true
            && data["continuation"] != true
            && data["reconciliation"] != true =>
        {
            "idle"
        }
        _ => "unknown",
    }
}

pub(super) fn hook_observation(event: &str, data: &Value, session: &str, at: u64) -> Value {
    let activity = hook_activity(data);
    if activity == "unknown"
        && data["state"] == "idle"
        && data["first_input_ready"] == true
        && data["continuation"] != true
        && !data["degraded"].is_string()
        && data["observation"]["activity"] == "idle"
        && data["observation"]["session_id"] == session
        && data["observation"]["transcript"].is_null()
    {
        return data["observation"].clone();
    }
    let draft = data["observation"]["draft"]
        .as_str()
        .filter(|_| event != "UserPromptSubmit")
        .unwrap_or_default();
    json!({"activity":activity,"reason":"","session_id":session,"since":at,"turn_active":activity=="working","transcript":data["transcript"],"ctx_tokens":observations::context_tokens(data),"last_message":data["last_message"].as_str().unwrap_or_default(),"blocked":null,"draft":draft})
}

pub(super) async fn observe_hook(
    adapter: airship_engine::runtimes::ReadAdapter,
    event: &str,
    payload: &Value,
    data: &mut Value,
    session: &str,
    screen: impl Future<Output = Result<Option<String>, ErrorRecord>>,
) -> Result<(), ErrorRecord> {
    let previous = &data["observation"];
    let submitted = event == "UserPromptSubmit"
        && data["complete"] == true
        && data["first_input_ready"] != true
        && previous["session_id"] == session
        && previous["blocked"].is_null()
        && matches!(
            previous["activity"].as_str(),
            Some("idle" | "asked" | "working")
        )
        && payload["prompt"].as_str().is_some_and(|prompt| {
            !prompt.is_empty() && (previous["draft"] == "" || previous["draft"] == prompt)
        });
    data["observation"] = hook_observation(event, data, session, now());
    if submitted || data["state"] == "ended" {
        return Ok(());
    }
    if let Some(frame) = screen.await?
        && let Ok(mut observed) = serde_json::from_value::<airship_engine::runtimes::Observation>(
            data["observation"].clone(),
        )
    {
        adapter.observe_screen(&frame, &mut observed, now() as i64);
        if data["first_input_ready"] == true && !adapter.first_input_ready(&frame, &observed) {
            data["first_input_ready"] = json!(false);
            if observed.activity == "idle" {
                observed.activity = "unknown".into();
                observed.reason = "Waiting for verified input readiness".into();
                observed.turn_active = None;
            }
        }
        data["observation"] =
            serde_json::to_value(observed).map_err(|e| error("internal", e.to_string()))?;
    } else if data["first_input_ready"] == true {
        data["first_input_ready"] = json!(false);
        data["observation"]["activity"] = json!("unknown");
        data["observation"]["reason"] = json!("Input screen unavailable");
    }
    Ok(())
}

pub(super) fn open_unit<'a>(
    snapshot: &'a airship_engine::units::Snapshot,
    unit_id: &str,
    launch_id: &str,
) -> Option<&'a Unit> {
    snapshot.units.iter().find(|unit| {
        unit.id == unit_id
            && unit.launch_id == launch_id
            && unit.closed.is_none()
            && matches!(
                unit.phase.as_str(),
                "live" | "stop_intent" | "restart_intent"
            )
    })
}

pub async fn hook(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
) -> DispatchResult {
    let Principal::Unit {
        unit_id, launch_id, ..
    } = caller.principal()
    else {
        return Ok((Value::Null, None));
    };
    let Some(context) = &service.units else {
        return Ok((Value::Null, None));
    };
    let _guard = context.gate.lock().await;
    let snapshot = units::snapshot(service).await?;
    let Some(unit) = open_unit(&snapshot, unit_id, launch_id) else {
        return Ok((Value::Null, None));
    };
    let mut unit = unit.clone();
    let aliases = super::super::session_cmds::state(service, &unit.id)
        .await?
        .aliases;
    if invocation
        .options
        .get("unit_hint")
        .and_then(Value::as_str)
        .is_some_and(|hint| {
            hint != unit.name
                && hint != unit.id
                && hint != format!("{}:{}", unit.host, unit.name)
                && !aliases
                    .iter()
                    .any(|alias| hint == alias || hint == format!("{}:{alias}", unit.host))
        })
        || invocation
            .options
            .get("launch_hint")
            .and_then(Value::as_str)
            .is_some_and(|hint| hint != unit.launch_id)
    {
        return Ok((Value::Null, None));
    }
    if unit.spec.runtime != text(invocation, "runtime") {
        return Ok((Value::Null, None));
    }
    let Some(adapter) = context.read_adapters.get(&unit.spec.runtime) else {
        return Ok((Value::Null, None));
    };
    let payload = invocation.options.get("stdin").unwrap_or(&Value::Null);
    let event = text(invocation, "event");
    if airship_engine::runtimes::claude::live::ends(event) && !dry_run(invocation) {
        context.observers.live.end(launch_id);
    }
    let mut session_changed = false;
    if event == "SessionStart"
        && payload["source"] == "clear"
        && let Some(session) = payload["session_id"]
            .as_str()
            .filter(|session| Some(*session) != unit.session_id.as_deref())
        && adapter
            .hook(event, payload, session, now() as i64)
            .is_some()
        && invocation.options.get("dry_run") != Some(&Value::Bool(true))
    {
        caller
            .revalidate(
                &NativeProcessInspector,
                &scope(&service.host, service.uid, &service.current_roots().await?),
            )
            .map_err(|failure| error(failure.code(), failure.to_string()))?;
        let root = snapshot
            .launches
            .iter()
            .find(|launch| launch.id == unit.launch_id)
            .and_then(|launch| launch.root.as_ref())
            .ok_or_else(|| error("caller_unverified", "session root unavailable"))?;
        let adapter = *adapter;
        let config = adapter.config_home(&unit.spec.launch.env);
        let pane = unit
            .pane
            .clone()
            .ok_or_else(|| error("caller_unverified", "session pane unavailable"))?;
        let process = root.managed().map_err(storage_error)?.process;
        let session_owned = session.to_owned();
        let verified = tokio::task::spawn_blocking(move || {
            let processes = observations::process::descendants(&process).ok()?;
            adapter
                .clearing_session(
                    &config,
                    &processes,
                    &pane,
                    &session_owned,
                    &mut airship_engine::runtimes::ReadBudget::default(),
                )
                .then_some(())
        })
        .await
        .map_err(|_| error("internal", "session evidence failed"))?;
        if verified.is_none() {
            return Ok((Value::Null, None));
        }
        super::super::delivery::seal_clear(service, &unit, session).await?;
        bind_session(
            service,
            &unit,
            session,
            root.clone(),
            airship_engine::units::SessionEvidence::ClearingHook,
        )
        .await?;
        session_changed = true;
        context
            .observers
            .readers
            .lock()
            .await
            .remove(&unit.launch_id);
        unit = units::snapshot(service)
            .await?
            .units
            .iter()
            .find(|saved| saved.id == unit.id)
            .cloned()
            .ok_or_else(|| error("unit_not_found", "unit missing after session binding"))?;
        fault::cleared(&service.home, &unit.id)?;
    }
    let Some(session) = unit.session_id.as_deref() else {
        return Ok((Value::Null, None));
    };
    let Some(patch) = adapter.hook(event, payload, session, now() as i64) else {
        return Ok((Value::Null, None));
    };
    if invocation.options.get("dry_run") == Some(&Value::Bool(true)) {
        return Ok((Value::Null, None));
    }
    let mut projection = projection(service, &unit).await?;
    if let Some(patch) = patch.as_object() {
        for (key, value) in patch {
            projection.data[key] = value.clone();
        }
    }
    if event != "StatusLine" {
        if projection.data["first_input_ready"] == true
            && !airship_engine::units::conversation::state(
                &service.writer,
                &unit.id,
                &unit.launch_id,
            )
            .await
            .map_err(storage_error)?
            .first_input()
        {
            projection.data["first_input_ready"] = json!(false);
        }
        let screen = async {
            if unit.spec.framework_runner() {
                return Ok(None);
            }
            let Some(pane) = unit.pane.clone() else {
                return Ok(None);
            };
            let server = super::super::session_cmds::server(service, &unit).await?;
            Ok(server
                .read()
                .on_blocking_pool(move |server| server.capture_screen(&pane, true))
                .await
                .ok())
        };
        observe_hook(
            *adapter,
            event,
            payload,
            &mut projection.data,
            session,
            screen,
        )
        .await?;
    }
    if event == "StopFailure" {
        projection.data["notification_event"] =
            serde_json::to_value(airship_engine::notifications::Event {
                kind: airship_engine::notifications::Kind::StopFailure,
                unit: Some(unit.name.clone()),
                title: "{unit}: a turn ended with an error".into(),
                body: payload["message"]
                    .as_str()
                    .or_else(|| payload["error"].as_str())
                    .unwrap_or_default()
                    .chars()
                    .take(16384)
                    .collect(),
                key: format!("stopfail:{}:{}", unit.name, now()),
                data: json!({"launch":unit.launch_id}),
            })
            .map_err(|e| error("internal", e.to_string()))?;
    }
    caller
        .revalidate(
            &NativeProcessInspector,
            &scope(&service.host, service.uid, &service.current_roots().await?),
        )
        .map_err(|failure| error(failure.code(), failure.to_string()))?;
    let screen_attention = projection.data["observation"]["blocked"].is_object()
        || projection.data["observation"]["turn_active"] == true
        || (event == "SessionStart" && projection.data["complete"] != true)
        || context
            .observers
            .retrying
            .lock()
            .is_ok_and(|retrying| retrying.contains(&unit.launch_id));
    observations::request(
        &service.writer,
        Request::Commit {
            projection: Box::new(projection),
            events: vec![],
            retain: None,
            reset: session_changed,
        },
    )
    .await
    .map_err(storage_error)?;
    let _ = context.observers.transcripts.send(unit.id.clone());
    if let Ok(mut files) = context.observers.files.lock() {
        if screen_attention {
            if files.attention.insert(unit.launch_id.clone()) {
                files.checked.remove(&unit.launch_id);
                context.observers.changed.notify_one();
            }
        } else {
            files.attention.remove(&unit.launch_id);
            files.working.remove(&unit.launch_id);
        }
    }
    let response = delivery::hook(service, &unit, event, payload).await?;
    if !response.is_null() {
        let mut projection = self::projection(service, &unit).await?;
        projection.data["state"] = json!("working");
        projection.data["complete"] = json!(false);
        projection.data["observation"]["activity"] = json!("working");
        projection.data["observation"]["turn_active"] = json!(true);
        observations::request(
            &service.writer,
            Request::Commit {
                projection: Box::new(projection),
                events: vec![],
                retain: None,
                reset: false,
            },
        )
        .await
        .map_err(storage_error)?;
    }
    Ok((response, None))
}
