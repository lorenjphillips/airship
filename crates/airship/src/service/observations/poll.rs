use super::*;

pub async fn poll(service: &Service) -> Result<(), ErrorRecord> {
    let Some(context) = &service.units else {
        return Ok(());
    };
    let _guard = context.gate.lock().await;
    let snapshot = units::snapshot(service).await?;
    let live: Vec<_> = snapshot
        .units
        .iter()
        .filter(|unit| {
            unit.closed.is_none()
                && matches!(unit.phase.as_str(), "live" | "stopped" | "restart_intent")
        })
        .collect();
    let active: BTreeSet<_> = live.iter().map(|unit| unit.launch_id.as_str()).collect();
    let mut readers = context.observers.readers.lock().await;
    readers.retain(|launch, _| active.contains(launch.as_str()));
    context
        .observers
        .retrying
        .lock()
        .map_err(|_| error("internal", "inspection retry state unavailable"))?
        .retain(|launch| active.contains(launch.as_str()));
    if live.is_empty() {
        return Ok(());
    }
    let pending = context
        .observers
        .discovery
        .lock()
        .map_err(|_| error("internal", "discovery state unavailable"))?
        .as_ref()
        .map(|pending| pending.launch.clone());
    let pending = pending.filter(|launch| {
        context
            .observers
            .retrying
            .lock()
            .is_ok_and(|retrying| !retrying.contains(launch))
    });
    let start = context
        .observers
        .next
        .load(std::sync::atomic::Ordering::Relaxed)
        % live.len();
    let (selected, fresh, idle) = {
        let mut files = context
            .observers
            .files
            .lock()
            .map_err(|_| error("internal", "file watcher state unavailable"))?;
        let selected = files.select(&live, start, pending.as_ref());
        (
            selected,
            files.fresh,
            selected.is_none() && !files.retry_soon(),
        )
    };
    context
        .observers
        .idle
        .store(idle, std::sync::atomic::Ordering::Relaxed);
    let Some(index) = selected else {
        return Ok(());
    };
    context
        .observers
        .next
        .store(index + 1, std::sync::atomic::Ordering::Relaxed);
    let mut unit = live[index].clone();
    if fault::hold(&service.home, &unit.id)? {
        return Ok(());
    }
    let mut conversation =
        airship_engine::units::conversation::state(&service.writer, &unit.id, &unit.launch_id)
            .await
            .map_err(storage_error)?;
    let transcript_bound = conversation.transcript_bound;
    let mut projection = projection(service, &unit).await?;
    let Some(adapter) = context.read_adapters.get(&unit.spec.runtime) else {
        return Ok(());
    };
    let adapter = *adapter;
    let replay = !readers.contains_key(&unit.launch_id);
    let mut reader = readers
        .remove(&unit.launch_id)
        .unwrap_or_else(|| adapter.reader(unit.session_id.as_deref()));
    if readers.len() >= 1024 {
        return Err(error("store_busy", "runtime observation bound reached"));
    }
    let root = snapshot
        .launches
        .iter()
        .find(|launch| launch.id == unit.launch_id)
        .and_then(|launch| launch.root.as_ref())
        .map(|root| root.managed())
        .transpose()
        .map_err(storage_error)?;
    let binding_root = snapshot
        .launches
        .iter()
        .find(|launch| launch.id == unit.launch_id)
        .and_then(|launch| launch.root.clone());
    let default_binding = context
        .observers
        .terminal
        .lock()
        .map_err(|_| error("internal", "terminal evidence unavailable"))?
        .panes
        .as_ref()
        .is_some_and(|panes| {
            panes.default_binding(
                context.launcher.server.socket(),
                service.writer.completed_revision(),
            )
        });
    let managed_server = if default_binding {
        context.launcher.server.clone()
    } else {
        super::super::session_cmds::server(service, &unit).await?
    };
    let server = managed_server.read();
    let socket = managed_server.socket().clone();
    let saved = unit.clone();
    let discovery = context.observers.discovery.clone();
    let terminal = context.observers.terminal.clone();
    {
        let mut terminal = terminal
            .lock()
            .map_err(|_| error("internal", "terminal evidence unavailable"))?;
        terminal
            .screens
            .retain(|launch, _| active.contains(launch.as_str()));
    }
    let mut previous = projection.data.clone();
    if let Some(identity) = saved
        .spec
        .launch
        .env
        .get("AIRSHIP_CONTEXT_OBSERVATION_RESET")
        .and_then(|value| serde_json::from_str::<Value>(value).ok())
    {
        previous["context_identity"] = identity;
    }
    for (key, value) in serde_json::to_value(&unit.spec.inputs)
        .map_err(|_| error("internal", "launch inputs serialization failed"))?
        .as_object()
        .into_iter()
        .flatten()
    {
        if !projection
            .data
            .get(key)
            .is_some_and(|value| !value.is_null())
        {
            projection.data[key] = value.clone();
        }
        previous[key] = projection.data[key].clone();
    }
    previous["started"] = json!(unit.started);
    previous["session_id"] = json!(unit.session_id);
    let fault_home = service.home.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<_, ErrorRecord> {
        let mut terminal = terminal
            .lock()
            .map_err(|_| error("internal", "terminal evidence unavailable"))?;
        let panes = match terminal.panes.as_ref().filter(|panes| {
            !fresh && panes.socket == socket && panes.checked.elapsed() < Duration::from_secs(5)
        }) {
            Some(panes) => panes.rows.clone(),
            None => {
                let checked = std::time::Instant::now();
                let panes = Arc::new(
                    server
                        .panes()
                        .map_err(|_| error("not_running", "runtime pane unavailable"))?,
                );
                terminal.panes = Some(PaneEvidence {
                    checked,
                    socket,
                    rows: panes.clone(),
                    default_revision: None,
                });
                panes
            }
        };
        let pane = panes
            .iter()
            .find(|pane| {
                Some(&pane.id) == saved.pane.as_ref()
                    && pane.launch == saved.launch_id
                    && pane.unit == saved.name
            })
            .ok_or_else(|| error("not_running", "runtime pane unavailable"))?;
        let running = !pane.dead
            && root
                .as_ref()
                .is_some_and(|root| managed_server.process_matches(pane, &root.process));
        let frame = match terminal.screens.get(&saved.launch_id).filter(|screen| {
            !fresh
                && running
                && root
                    .as_ref()
                    .is_some_and(|root| screen.unchanged(pane, &root.process, now()))
        }) {
            Some(screen) => screen.frame.clone(),
            None => {
                let frame = server
                    .capture_screen(&pane.id, true)
                    .map_err(|_| error("not_running", "runtime screen unavailable"))?;
                if let Some(root) = &root {
                    terminal.screens.insert(
                        saved.launch_id.clone(),
                        ScreenEvidence {
                            pane: pane.clone(),
                            process: root.process.clone(),
                            frame: frame.clone(),
                            captured: now(),
                        },
                    );
                }
                frame
            }
        };
        drop(terminal);
        let activity_at = pane.activity_at.unwrap_or(0);
        let mut budget = airship_engine::runtimes::ReadBudget::default();
        let config = adapter.config_home(&saved.spec.launch.env);
        let mut pending = discovery
            .lock()
            .map_err(|_| error("internal", "discovery state unavailable"))?
            .take()
            .filter(|pending| {
                pending.launch == saved.launch_id
                    && pending.pane == pane.id
                    && pending.session == saved.session_id
                    && pending.revision == saved.revision
            })
            .unwrap_or_else(|| Discovery {
                launch: saved.launch_id.clone(),
                pane: pane.id.clone(),
                session: saved.session_id.clone(),
                revision: saved.revision,
                processes: vec![],
                tree: observations::process::DescendantDiscovery::default(),
                tree_ready: false,
                opened: vec![],
                next: 0,
                verification: None,
            });
        if running && !pending.tree_ready {
            let process = &root
                .as_ref()
                .ok_or_else(|| error("not_running", "launch root unavailable"))?
                .process;
            match pending.tree.poll(process, &mut budget) {
                Ok(Some(processes)) => {
                    pending.reconcile_processes(processes);
                    pending.tree_ready = true;
                }
                Ok(None) => {
                    *discovery
                        .lock()
                        .map_err(|_| error("internal", "discovery state unavailable"))? =
                        Some(pending);
                    return Ok(Sample::Current((
                        reader,
                        deferred(&saved, &previous, adapter, &frame),
                        pane.exit_status,
                        pane.dead,
                        None,
                        activity_at,
                    )));
                }
                Err(_) => {
                    return Ok(Sample::Current((
                        reader,
                        deferred(&saved, &previous, adapter, &frame),
                        pane.exit_status,
                        pane.dead,
                        None,
                        activity_at,
                    )));
                }
            }
        }
        if !running {
            pending.reconcile_processes(Vec::new());
        }
        if running && fault::sample(&fault_home, &saved.id)? {
            if fault::publish(&fault_home, &saved.id)? {
                return Err(error(
                    "runtime_observation_unavailable",
                    "runtime inspection unavailable",
                ));
            }
            return Ok(Sample::retry(
                Some(reader),
                pending,
                "runtime file observation unavailable",
            ));
        }
        if adapter.requires_open_files() {
            while pending.next < pending.processes.len() {
                if !budget.available() {
                    *discovery
                        .lock()
                        .map_err(|_| error("internal", "discovery state unavailable"))? =
                        Some(pending);
                    return Ok(Sample::Current((
                        reader,
                        deferred(&saved, &previous, adapter, &frame),
                        pane.exit_status,
                        pane.dead,
                        None,
                        activity_at,
                    )));
                }
                let process = &pending.processes[pending.next];
                let paths =
                    match observations::process::open_files_with_budget(process, &mut budget) {
                        Ok(paths) => paths,
                        Err(_)
                            if !NativeProcessInspector
                                .inspect_metadata(process.pid)
                                .is_ok_and(|current| current.identity == *process) =>
                        {
                            if root.as_ref().is_some_and(|root| root.process == *process) {
                                return Err(error("not_running", "runtime launch root changed"));
                            }
                            let mut processes = pending.processes.clone();
                            processes.remove(pending.next);
                            pending.reconcile_processes(processes);
                            continue;
                        }
                        Err(_) => {
                            return Ok(Sample::retry(
                                Some(reader),
                                pending,
                                "runtime file observation unavailable",
                            ));
                        }
                    };
                pending.opened.extend(
                    paths
                        .into_iter()
                        .filter(|opened| opened.path.starts_with(&config)),
                );
                pending.next += 1;
                if pending.opened.len() > 1024 {
                    return Err(error(
                        "store_busy",
                        "runtime file observation bound reached",
                    ));
                }
            }
            if !budget.available() && pending.verification.is_none() {
                *discovery
                    .lock()
                    .map_err(|_| error("internal", "discovery state unavailable"))? = Some(pending);
                return Ok(Sample::Current((
                    reader,
                    deferred(&saved, &previous, adapter, &frame),
                    pane.exit_status,
                    pane.dead,
                    None,
                    activity_at,
                )));
            }
        }
        let processes = pending.processes.clone();
        let opened = std::mem::take(&mut pending.opened);
        let verified_turn = pending
            .verification
            .take()
            .filter(|verification| {
                file_stamp(Path::new(&verification.path)) == Some(verification.stamp)
                    && verification.frame == frame
                    && verification.activity_at == activity_at
                    && !verification.opened.is_empty()
                    && verification.opened.iter().all(|file| opened.contains(file))
            })
            .map(|verification| verification.turn);
        let already_verified = verified_turn.is_some();
        if !already_verified && !budget.available() {
            return Ok(Sample::Current((
                reader,
                defer_discovery(
                    &discovery, pending, opened, &saved, &previous, adapter, &frame,
                )?,
                pane.exit_status,
                pane.dead,
                None,
                activity_at,
            )));
        }
        let turn = if let Some(turn) = verified_turn {
            turn
        } else {
            reader.poll_with_budget(
                &ReadInput {
                    config: &config,
                    cwd: Path::new(&saved.spec.cwd),
                    launch: &saved.launch_id,
                    pane: &pane.id,
                    pane_pid: pane.pid,
                    processes: &processes,
                    opened: &opened,
                    expected_session: saved.session_id.as_deref(),
                    frame: &frame,
                    running,
                    recent: now().saturating_sub(activity_at) < 20,
                    now: now() as i64,
                    state: &previous,
                },
                &mut budget,
            )
        };
        if adapter.requires_open_files() && turn.complete && !already_verified {
            let path = turn.observation.transcript.clone().ok_or_else(|| {
                error(
                    "runtime_observation_unavailable",
                    "runtime transcript unavailable",
                )
            })?;
            let stamp = file_stamp(Path::new(&path)).ok_or_else(|| {
                error(
                    "runtime_observation_unavailable",
                    "runtime transcript changed",
                )
            })?;
            let files = opened
                .iter()
                .filter(|opened| opened.path == Path::new(&path))
                .cloned()
                .collect();
            let settled = settled(&previous, &turn);
            pending.next = 0;
            pending.tree_ready = false;
            pending.verification = Some(Verification {
                turn,
                path,
                stamp,
                opened: files,
                frame: frame.clone(),
                activity_at,
            });
            *discovery
                .lock()
                .map_err(|_| error("internal", "discovery state unavailable"))? = Some(pending);
            if settled {
                return Ok(Sample::Verifying(reader));
            }
            return Ok(Sample::Current((
                reader,
                deferred(&saved, &previous, adapter, &frame),
                pane.exit_status,
                pane.dead,
                None,
                activity_at,
            )));
        }
        if adapter.requires_open_files()
            && let Some(path) = turn.observation.transcript.as_deref()
        {
            verify_open_rollout(Path::new(path), &opened)?;
        }
        if running
            && !root
                .as_ref()
                .is_some_and(|root| managed_server.process_matches(pane, &root.process))
        {
            return Err(error("not_running", "runtime launch root changed"));
        }
        if running
            && !processes.iter().all(|process| {
                NativeProcessInspector
                    .inspect_metadata(process.pid)
                    .is_ok_and(|current| current.identity == *process)
            })
        {
            pending.next = 0;
            pending.tree_ready = false;
            pending.verification = None;
            return Ok(Sample::retry(None, pending, "runtime observation changed"));
        }
        let binding = if !transcript_bound && running && turn.complete {
            turn.observation
                .transcript
                .as_deref()
                .zip(turn.observation.session_id.as_deref())
                .and_then(|(path, _)| {
                    use std::os::unix::fs::MetadataExt;
                    let metadata = std::fs::metadata(path).ok()?;
                    Some(airship_engine::units::SessionEvidence::StartingTranscript {
                        path: path.into(),
                        device: metadata.dev(),
                        inode: metadata.ino(),
                    })
                })
        } else {
            None
        };
        Ok(Sample::Current((
            reader,
            turn,
            pane.exit_status,
            pane.dead,
            binding,
            activity_at,
        )))
    })
    .await
    .map_err(|_| error("internal", "runtime observer failed"))
    .and_then(|result| result);
    let (reader, mut turn, exit, dead, binding, activity_at) = match result {
        Ok(Sample::Current(result)) => result,
        Ok(Sample::Verifying(reader)) => {
            readers.insert(unit.launch_id.clone(), reader);
            drop(readers);
            if let Ok(mut files) = context.observers.files.lock() {
                files.followup(&unit.launch_id, true, true);
            }
            context.observers.changed.notify_one();
            return Ok(());
        }
        Ok(Sample::Retry(retry)) => {
            let (reader, pending, failure) = *retry;
            if let Some(reader) = reader {
                readers.insert(unit.launch_id.clone(), reader);
            }
            *context
                .observers
                .discovery
                .lock()
                .map_err(|_| error("internal", "discovery state unavailable"))? = Some(pending);
            context
                .observers
                .retrying
                .lock()
                .map_err(|_| error("internal", "inspection retry state unavailable"))?
                .insert(unit.launch_id.clone());
            {
                let mut files = context
                    .observers
                    .files
                    .lock()
                    .map_err(|_| error("internal", "file watcher state unavailable"))?;
                files
                    .checked
                    .insert(unit.launch_id.clone(), tokio::time::Instant::now());
                files.attention.insert(unit.launch_id.clone());
            }
            fault::sampled(&service.home, &unit.id, &failure)?;
            return Err(failure);
        }
        Err(failure) => {
            projection.data["first_input_ready"] = json!(false);
            projection.data["complete"] = json!(false);
            projection.data["diagnostic"] = json!("runtime observation unavailable");
            projection.data["input_unavailable"] = json!(true);
            if projection.data["observation"].is_object() {
                projection.data["observation"]["activity"] = json!("unknown");
                projection.data["observation"]["reason"] = json!("runtime observation unavailable");
            }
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
            fault::sampled(&service.home, &unit.id, &failure)?;
            return Err(failure);
        }
    };
    let (settling, terminal_checked) = {
        let terminal = context
            .observers
            .terminal
            .lock()
            .map_err(|_| error("internal", "terminal evidence unavailable"))?;
        let settling = terminal.screens.get(&unit.launch_id).is_some_and(|screen| {
            screen
                .pane
                .activity_at
                .is_some_and(|activity| activity >= screen.captured)
        });
        (
            settling,
            terminal
                .panes
                .as_ref()
                .map(|panes| tokio::time::Instant::from_std(panes.checked)),
        )
    };
    {
        let mut files = context
            .observers
            .files
            .lock()
            .map_err(|_| error("internal", "file watcher state unavailable"))?;
        if let Some(checked) = terminal_checked {
            files.observed_terminal(&unit.launch_id, checked);
        }
        if !dead
            && (turn.observation.blocked.is_some()
                || turn.observation.turn_active == Some(true)
                || (conversation.first_input() && !turn.complete)
                || settling)
        {
            files.attention.insert(unit.launch_id.clone());
        } else {
            files.attention.remove(&unit.launch_id);
        }
        if let Some(path) = turn.observation.transcript.as_ref() {
            let path = PathBuf::from(path);
            if files.set_transcript(unit.launch_id.clone(), path) {
                files.checked.remove(&unit.launch_id);
                context.observers.changed.notify_one();
            }
        }
        if files
            .changes
            .lock()
            .is_ok_and(|changes| !changes.paths.is_empty())
        {
            context.observers.changed.notify_one();
        }
    }
    let mut message_end = turn.observation.last_message.len().min(16384);
    while !turn.observation.last_message.is_char_boundary(message_end) {
        message_end = message_end.saturating_sub(1);
    }
    turn.observation.last_message.truncate(message_end);
    if let Some(evidence) = binding
        && let Some(session) = turn.observation.session_id.as_deref()
        && let Some(root) = binding_root
    {
        bind_session(service, &unit, session, root, evidence).await?;
        unit = units::snapshot(service)
            .await?
            .units
            .iter()
            .find(|saved| saved.id == unit.id)
            .cloned()
            .ok_or_else(|| error("unit_not_found", "unit missing after session binding"))?;
        projection = self::projection(service, &unit).await?;
        conversation =
            airship_engine::units::conversation::state(&service.writer, &unit.id, &unit.launch_id)
                .await
                .map_err(storage_error)?;
        turn.reset = true;
    }
    if turn.reset {
        projection.data["degraded"] = Value::Null;
    }
    if let Some(diagnostic) = turn.diagnostic.as_ref().filter(|diagnostic| {
        diagnostic.contains("oversized") || diagnostic.contains("bound reached")
    }) {
        projection.data["degraded"] = json!(diagnostic);
    }
    if let Some(diagnostic) = projection.data["degraded"].as_str() {
        turn.complete = false;
        turn.reconciliation = true;
        turn.diagnostic = Some(diagnostic.into());
    }
    turn.complete &= !turn.continuation && !turn.reconciliation;
    if !turn.complete {
        turn.observation.ctx_tokens = None;
    }
    if dead {
        turn.observation.activity = "stopped".into();
        turn.observation.turn_active = Some(false);
    }
    if conversation.transcript_bound && !turn.source_present && turn.input_error.is_none() {
        turn.input_error = Some("Established native source is unavailable".into());
    }
    if turn.input_error.is_none() && turn.source_present && !turn.complete && !turn.reset {
        turn.input_error = projection.data["input_error"].as_str().map(str::to_owned);
    }
    let first_input_ready = turn.first_input_ready
        && !dead
        && conversation.first_input()
        && (!conversation.transcript_bound
            || turn.complete && turn.observation.transcript.is_some())
        && unit.spec.runner.is_none()
        && projection.data["degraded"].is_null()
        && !turn.continuation
        && turn.input_error.is_none()
        && (conversation.transcript_bound
            || super::super::session_cmds::state(service, &unit.id)
                .await?
                .adoption
                .is_none());
    if turn.first_input_ready && !first_input_ready && !dead {
        let reason = if conversation.input_seen {
            "Input was already attempted; inspect the queue and operation before further input"
        } else if conversation.transcript_bound {
            "Established conversation transcript is unavailable; restore the same native conversation"
        } else {
            "Unused launch proof is unavailable; pending input is preserved and cannot be submitted safely"
        };
        turn.observation.activity = "unknown".into();
        turn.observation.reason = reason.into();
        turn.diagnostic = Some(reason.into());
    }
    let observation = serde_json::to_value(&turn.observation)
        .map_err(|_| error("internal", "observation serialization failed"))?;
    projection.data["pane_activity_at"] = json!(activity_at);
    projection.data["observation"] = observation;
    projection.data["complete"] = json!(turn.complete);
    projection.data["first_input_ready"] = json!(first_input_ready);
    projection.data["source_present"] = json!(turn.source_present);
    projection.data["input_error"] = json!(turn.input_error);
    projection.data["input_unavailable"] = json!(false);
    projection.data["history_seen"] = json!(turn.history_seen);
    projection.data["runtime_title"] = json!(turn.title);
    projection.data["continuation"] = json!(turn.continuation);
    projection.data["reconciliation"] = json!(turn.reconciliation);
    projection.data["diagnostic"] = json!(turn.diagnostic);
    projection.data["offset"] = json!(turn.offset);
    projection.data["tokens"] = json!(turn.tokens);
    if let Some(usage) = turn.usage.take() {
        projection.data["usage"] = usage;
    }
    projection.data["exit"] = json!(exit);
    if dead && projection.data["finished"].is_null() {
        projection.data["finished"] = json!(now());
    }
    if let Some(window) = turn.window {
        projection.data["ctx_window"] = json!(window);
        projection.data["window_source"] = json!("observed");
    }
    let fallback = projection.clone();
    let committed = observations::request(
        &service.writer,
        Request::Commit {
            projection: Box::new(projection),
            events: turn.events,
            retain: turn.retained,
            reset: replay || turn.reset,
        },
    )
    .await;
    let progressed = matches!(&committed, Ok(Reply::Committed { changed: true, .. }));
    let followup = reader.needs_followup();
    readers.insert(unit.launch_id.clone(), reader);
    if let Err(failure) = committed {
        if let Ok(mut files) = context.observers.files.lock() {
            files.attention.insert(unit.launch_id.clone());
        }
        let mut projection = fallback;
        projection.data["first_input_ready"] = json!(false);
        projection.data["complete"] = json!(false);
        projection.data["reconciliation"] = json!(true);
        projection.data["diagnostic"] = json!("runtime observation commit unavailable");
        projection.data["input_unavailable"] = json!(true);
        observations::request(
            &service.writer,
            Request::Commit {
                projection: Box::new(projection),
                events: vec![],
                retain: None,
                reset: true,
            },
        )
        .await
        .map_err(storage_error)?;
        return Err(storage_error(failure));
    }
    drop(readers);
    if progressed {
        let _ = context.observers.transcripts.send(unit.id.clone());
    }
    if !turn.continuation && (!turn.source_present || !turn.reconciliation) {
        context
            .observers
            .retrying
            .lock()
            .map_err(|_| error("internal", "inspection retry state unavailable"))?
            .remove(&unit.launch_id);
    }
    if let Ok(mut files) = context.observers.files.lock() {
        files.followup(
            &unit.launch_id,
            followup || turn.continuation || turn.reconciliation,
            progressed,
        );
    }
    context.observers.changed.notify_one();
    policy::apply(service, &unit).await?;
    Ok(())
}
