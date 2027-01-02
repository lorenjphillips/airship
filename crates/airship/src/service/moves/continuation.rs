use super::*;

pub(super) async fn selected_destination(
    service: &Service,
    invocation: &Invocation,
    saved: &airship_engine::units::Unit,
) -> Result<String, ErrorRecord> {
    let destination = text(invocation, "to");
    if !matches!(destination, "auto" | "all" | "") {
        return Ok(destination.into());
    }
    let document = airship_engine::config::document::Document::load(&service.home)?;
    let hosts = document.raw["hosts"]
        .as_object()
        .ok_or_else(|| error("no_capacity", "host inventory unavailable"))?;
    let mut candidates: Vec<_> = hosts
        .iter()
        .filter(|(name, host)| {
            *name != &saved.host
                && host["enabled"] != false
                && host["evacuate_target"] != false
                && host["accepts"].as_array().is_none_or(|roles| {
                    roles
                        .iter()
                        .any(|role| role == &saved.spec.role || role == "all")
                })
        })
        .map(|(name, host)| (host["slots"].as_u64().unwrap_or(2), name.clone()))
        .collect();
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    for (_, candidate) in candidates {
        if destination_generation(service, &candidate).await.is_ok() {
            return Ok(candidate);
        }
    }
    if destination == "all" {
        return Ok(service.host.clone());
    }
    Err(error(
        "no_capacity",
        "no enrolled destination accepts this unit",
    ))
}

pub(super) async fn empty_session(
    service: &Service,
    saved: &airship_engine::units::Unit,
) -> Result<(moves::session::SessionRef, String, bool), ErrorRecord> {
    if saved.spec.runner.is_none() && !airship_engine::units::plain::is_plain(&saved.spec) {
        return Err(error(
            "preflight_failed",
            "native conversation is not established; first input must complete on the current launch before moving, and pending or uncertain input must remain inspectable",
        ));
    }
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let runtime = context
        .runtimes
        .get(&saved.spec.runtime)
        .or_else(|| context.runtimes.values().next());
    let root = move_root(service, saved).await?;
    let process = NativeProcessInspector
        .inspect(root.pid)
        .map_err(|e| error("preflight_failed", e.to_string()))?;
    if root.managed().map_err(storage_error)?.process != process.identity {
        return Err(error("preflight_failed", "move process identity changed"));
    }
    Ok((
        moves::session::SessionRef {
            id: None,
            config: runtime
                .map(|runtime| runtime.read_adapter().config_home(&saved.spec.launch.env))
                .unwrap_or_else(|| service.home.clone()),
            files: Vec::new(),
            locks: Vec::new(),
            live_records: None,
            bytes: 0,
            warnings: Vec::new(),
            runtime_version: None,
        },
        format!(
            "{}-{}-{}",
            root.boot_id,
            root.pid,
            root.native_start.replace([':', '.'], "-")
        ),
        true,
    ))
}

pub(in crate::service) async fn runner_hold(
    service: &Service,
    saved: &airship_engine::units::Unit,
) -> Result<(), ErrorRecord> {
    let mut shutdown = service.stop.subscribe();
    loop {
        let reply = moves::request(
            &service.writer,
            Request::RunnerHold {
                unit: saved.id.clone(),
                launch: saved.launch_id.clone(),
            },
        )
        .await
        .map_err(failure)?;
        if matches!(reply, Reply::Active(true)) {
            return Ok(());
        }
        tokio::select! { _=tokio::time::sleep(Duration::from_millis(100))=>{},_=shutdown.changed()=>return Err(error("service_unavailable","runner move hold remains persisted")) }
    }
}

pub(super) async fn runner_verified(
    service: &Service,
    source: &Record,
    destination: &Record,
) -> Result<moves::Evidence, ErrorRecord> {
    let saved = unit(service, &source.binding.unit).await?;
    if source.spec["command"] != true {
        if destination.report["runner_held_launch"] != saved.launch_id {
            return Err(error(
                "not_ready",
                "runner has not reached its persisted exec hold",
            ));
        }
        let context = service
            .units
            .as_ref()
            .ok_or_else(|| error("internal", "unit context unavailable"))?;
        let snapshot = units::snapshot(service).await?;
        let root = snapshot
            .launches
            .iter()
            .find(|launch| launch.id == saved.launch_id)
            .and_then(|launch| launch.root.as_ref())
            .ok_or_else(|| error("move_frozen", "runner launch root missing"))?;
        if NativeProcessInspector
            .inspect(root.pid)
            .map_err(|e| error("move_frozen", e.to_string()))?
            .identity
            != root.managed().map_err(storage_error)?.process
        {
            return Err(error("move_frozen", "runner launch identity changed"));
        }
        airship_engine::units::steps::receipt(
            &service.writer,
            &saved.id,
            &saved.launch_id,
            &source.binding.id,
        )
        .await
        .map_err(storage_error)?;
        let bundle = artifact(service, &source.binding.id, "bundle")?;
        let blob: moves::session::SessionBlob = serde_json::from_slice(
            &moves::session::read(&bundle, Path::new("session.json")).map_err(adapter_error)?,
        )
        .map_err(|e| error("internal", e.to_string()))?;
        if !blob.files.is_empty() || blob.id.is_some() {
            let runtime = context
                .runtimes
                .get(
                    source.spec["session_runtime"]
                        .as_str()
                        .unwrap_or(&saved.spec.runtime),
                )
                .ok_or_else(|| error("runtime_not_installed", "runner runtime unavailable"))?;
            runtime
                .verify_session_files(
                    &blob,
                    &runtime.read_adapter().config_home(&BTreeMap::new()),
                    Path::new(&saved.spec.cwd),
                )
                .map_err(adapter_error)?;
        }
    }
    Ok(moves::Evidence::Verified {
        launch: saved.launch_id.clone(),
        session_id: saved.session_id,
        receipt: format!("runner-{}", saved.launch_id),
    })
}

pub(in crate::service) async fn abort_local(
    service: &Service,
    destination: &Record,
) -> Result<(), ErrorRecord> {
    if matches!(
        destination.state,
        State::Verified | State::Live | State::Committed
    ) {
        return Err(error("move_frozen", "a verified destination cannot abort"));
    }
    if destination.state.terminal() {
        return Ok(());
    }
    if destination.phase == moves::Phase::Finalize
        && recovery::recover_finalization(
            service,
            destination,
            &view(service, &destination.binding.id).await?.attempts,
        )
        .await?
    {
        return Ok(());
    }
    if let Some(launch) = &destination.destination_launch {
        let record = units::launch_record(service, &destination.binding.unit, launch).await?;
        if record.other_owner {
            return Err(error(
                "move_frozen",
                "destination launch belongs to another unit",
            ));
        }
        let intended = record.launch.is_some();
        let saved = record.unit.filter(|unit| unit.launch_id == *launch);
        use airship_engine::units::move_hooks::DESTINATION_ABORTED as ABORTED;
        let away = destination.binding.source != destination.binding.destination;
        let closed = match saved {
            Some(saved)
                if saved.closed.is_some() && saved.diagnostic.as_deref() == Some(ABORTED) =>
            {
                Some(saved)
            }
            Some(saved) if saved.closed.is_none() => {
                let launcher = service
                    .units
                    .as_ref()
                    .ok_or_else(|| error("internal", "unit context unavailable"))?
                    .launcher
                    .clone();
                tokio::task::spawn_blocking(move || {
                    if away {
                        launcher.abort_destination(&saved)
                    } else {
                        launcher.stop(&saved)
                    }
                })
                .await
                .map_err(|e| error("internal", e.to_string()))?
                .map_err(storage_error)?;
                if away {
                    let current = units::by_id(service, &destination.binding.unit)
                        .await?
                        .filter(|unit| {
                            unit.launch_id == *launch
                                && unit.closed.is_some()
                                && unit.diagnostic.as_deref() == Some(ABORTED)
                        })
                        .ok_or_else(|| {
                            error("move_frozen", "destination shutdown record missing")
                        })?;
                    Some(current)
                } else {
                    None
                }
            }
            None if !intended => None,
            _ => {
                return Err(error(
                    "move_frozen",
                    "destination launch intent exists without a verifiable current unit; process death is unconfirmed",
                ));
            }
        };
        if away
            && let Some(saved) = closed
            && let Some(pane) = saved.pane
        {
            let context = service
                .units
                .as_ref()
                .ok_or_else(|| error("internal", "unit context unavailable"))?;
            let server = context.launcher.server.clone();
            tokio::task::spawn_blocking(move || {
                server.close_aborted(&pane, &saved.name, &saved.launch_id)
            })
            .await
            .map_err(|e| error("internal", e.to_string()))?
            .map_err(|e| error("move_frozen", e.to_string()))?;
        }
    }
    let view = view(service, &destination.binding.id).await?;
    if recovery::recover_finalization(service, destination, &view.attempts).await? {
        return Ok(());
    }
    for attempt in view.attempts.into_iter().filter(|attempt| {
        attempt.step.key.role == Role::Destination
            && matches!(
                attempt.outcome,
                moves::Outcome::Intended | moves::Outcome::Unknown
            )
    }) {
        moves::request(
            &service.writer,
            Request::Resolve {
                key: attempt.step.key,
                driver: destination.driver.clone(),
                outcome: moves::Outcome::Failed,
                failure: attempt
                    .failure
                    .or_else(|| Some("destination aborted with confirmed process death".into())),
                evidence: Box::new(moves::Evidence::None),
            },
        )
        .await
        .map_err(failure)?;
    }
    let current = record(service, &destination.binding.id, Role::Destination).await?;
    Box::pin(trust::cleanup(service, &current)).await?;
    let _ = conversation::withdraw(service, &current).await;
    let evidence = if current.state == State::Starting {
        let launch = current
            .destination_launch
            .clone()
            .ok_or_else(|| error("move_frozen", "abort launch missing"))?;
        moves::Evidence::Stopped {
            process_identity: format!("stopped-{launch}"),
            launch,
        }
    } else {
        moves::Evidence::None
    };
    pure_transition(
        service,
        &current,
        moves::Phase::Finalize,
        State::Aborted,
        evidence,
    )
    .await
}

pub(super) async fn deliver(
    service: &Service,
    source: &Record,
    step: &moves::Step,
    replay: bool,
) -> Result<moves::Evidence, ErrorRecord> {
    super::super::delivery::move_continuation(service, &source.binding.unit, step, replay).await
}

pub(super) fn handoff_stamp(path: &Path) -> Value {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(path)
        .ok()
        .filter(|metadata| metadata.is_file() && !metadata.file_type().is_symlink())
        .map(|metadata| {
            json!([
                metadata.dev(),
                metadata.ino(),
                metadata.len(),
                metadata.mtime(),
                metadata.mtime_nsec()
            ])
        })
        .unwrap_or(Value::Null)
}

pub(super) async fn wait_reason(
    service: &Service,
    source: &Record,
    reason: &str,
) -> Result<(), ErrorRecord> {
    moves::request(
        &service.writer,
        Request::Wait {
            id: source.binding.id.clone(),
            expected_revision: source.revision,
            driver: source.driver.clone(),
            reason: Some(reason.into()),
        },
    )
    .await
    .map_err(failure)?;
    Ok(())
}

pub(super) async fn transcript_evidence(
    service: &Service,
    saved: &airship_engine::units::Unit,
    text: String,
) -> Result<moves::Evidence, ErrorRecord> {
    use std::os::unix::fs::MetadataExt;
    let (reference, _, _) = native(service, saved, false).await?;
    let path = reference.config.join(
        reference
            .files
            .first()
            .ok_or_else(|| error("preflight_failed", "transcript missing"))?,
    );
    let metadata =
        std::fs::symlink_metadata(&path).map_err(|e| error("preflight_failed", e.to_string()))?;
    Ok(moves::Evidence::GoPrepared {
        launch: saved.launch_id.clone(),
        session: saved
            .session_id
            .clone()
            .ok_or_else(|| error("preflight_failed", "session missing"))?,
        source: airship_engine::delivery::Source {
            path: path.display().to_string(),
            device: metadata.dev(),
            inode: metadata.ino(),
            offset: metadata.len(),
        },
        text,
    })
}
