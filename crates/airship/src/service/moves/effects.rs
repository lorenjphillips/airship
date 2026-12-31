use super::*;

pub(super) async fn native(
    service: &Service,
    unit: &airship_engine::units::Unit,
    verify: bool,
) -> Result<(moves::session::SessionRef, String, bool), ErrorRecord> {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let mut carried = unit.clone();
    let mut step_root = None;
    if unit.spec.runner.is_some() {
        let step = airship_engine::units::steps::request(
            &service.writer,
            airship_engine::units::steps::Request::Current {
                unit: unit.id.clone(),
            },
        )
        .await
        .map_err(storage_error)?;
        if let Some(step) = step.filter(|step| !step.session_id.is_empty()) {
            carried.spec.runtime = step.runtime;
            carried.session_id = Some(step.session_id);
            if let Some(execution) = step.execution {
                carried.pane = execution.pane;
                step_root = execution.root;
            }
        } else {
            return empty_session(service, unit).await;
        }
    }
    let unit = &carried;
    let runtime = context
        .runtimes
        .get(&unit.spec.runtime)
        .or_else(|| {
            unit.spec
                .runner
                .as_ref()
                .and_then(|_| context.runtimes.values().next())
        })
        .ok_or_else(|| error("runtime_not_installed", "runtime adapter unavailable"))?
        .clone();
    let root = match step_root {
        Some(root) => root,
        None => units::snapshot(service)
            .await?
            .launches
            .iter()
            .find(|launch| launch.id == unit.launch_id)
            .cloned()
            .and_then(|launch| launch.root)
            .ok_or_else(|| error("preflight_failed", "move requires a verified launch root"))?,
    };
    let server = super::super::session_cmds::server(service, unit).await?;
    let mut state = super::super::observations::projection(service, unit)
        .await?
        .data;
    state["session_id"] = json!(unit.session_id);
    let unit = unit.clone();
    tokio::task::spawn_blocking(move || {
        let managed = root.managed().map_err(storage_error)?;
        let process = NativeProcessInspector
            .inspect(managed.process.pid)
            .map_err(|failure| error("preflight_failed", failure.to_string()))?;
        if process.identity != managed.process {
            return Err(error("preflight_failed", "move process identity changed"));
        }
        let panes = server
            .read()
            .panes()
            .map_err(|failure| error("preflight_failed", failure.to_string()))?;
        let pane = panes
            .iter()
            .find(|pane| {
                Some(&pane.id) == unit.pane.as_ref()
                    && pane.launch == unit.launch_id
                    && pane.unit == unit.name
                    && !pane.dead
            })
            .ok_or_else(|| error("preflight_failed", "move pane is unavailable"))?;
        if !server.process_matches(pane, &managed.process) {
            return Err(error("preflight_failed", "move pane ownership changed"));
        }
        let processes = airship_engine::observations::process::descendants(&managed.process)
            .map_err(|failure| error("preflight_failed", failure.to_string()))?;
        for member in &processes {
            let current = NativeProcessInspector
                .inspect(member.pid)
                .map_err(|failure| error("preflight_failed", failure.to_string()))?;
            if current.identity != *member {
                return Err(error("preflight_failed", "runtime ancestry changed"));
            }
            let executable = current
                .executable
                .as_deref()
                .ok_or_else(|| {
                    error(
                        "preflight_failed",
                        "runtime executable evidence unavailable",
                    )
                })?
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or_default();
            if matches!(
                executable,
                "git" | "docker" | "terraform" | "pulumi" | "kubectl" | "helm" | "gh" | "glab"
            ) {
                return Err(error(
                    "not_ready",
                    "move waits for a workspace operation or external effect",
                ));
            }
        }
        let frame = server
            .read()
            .capture_screen(&pane.id, true)
            .map_err(|failure| error("preflight_failed", failure.to_string()))?;
        let adapter = runtime.read_adapter();
        let config = adapter.config_home(&unit.spec.launch.env);
        let mut opened = Vec::new();
        if adapter.requires_open_files() {
            for process in &processes {
                opened.extend(
                    airship_engine::observations::process::open_files(process)
                        .map_err(|failure| error("preflight_failed", failure.to_string()))?,
                );
                if opened.len() > 1024 {
                    return Err(error(
                        "preflight_failed",
                        "session descriptor bound reached",
                    ));
                }
            }
        }
        let input = airship_engine::runtimes::ReadInput {
            config: &config,
            cwd: Path::new(&unit.spec.cwd),
            launch: &unit.launch_id,
            pane: &pane.id,
            pane_pid: pane.pid,
            processes: &processes,
            opened: &opened,
            expected_session: unit.session_id.as_deref(),
            frame: &frame,
            running: true,
            recent: true,
            now: SystemClock.now() as i64,
            state: &state,
        };
        if verify {
            runtime
                .verify_resumed(&input, unit.session_id.as_deref().unwrap_or_default())
                .map_err(|problem| {
                    let mut failure = adapter_error(problem);
                    if let Some(blocked) = adapter.move_blocked(&frame, input.now) {
                        failure.details["native_blocked"] = json!(blocked.kind);
                    }
                    failure
                })?;
        }
        let reference = runtime.session_ref(&input).map_err(adapter_error)?;
        let ready = if unit.spec.runner.is_some() {
            false
        } else {
            adapter.move_ready(&input).map_err(adapter_error)?
        };
        let identity = format!(
            "{}-{}-{}",
            root.boot_id,
            root.pid,
            root.native_start.replace([':', '.'], "-")
        );
        Ok((reference, identity, ready))
    })
    .await
    .map_err(|failure| error("internal", failure.to_string()))?
}

pub(super) async fn verify_destination(
    service: &Service,
    source: &Record,
    destination: &Record,
    step: &moves::Step,
) -> Result<moves::Evidence, ErrorRecord> {
    if source.spec["runner"] == true || source.spec["command"] == true {
        return runner_verified(service, source, destination).await;
    }
    let saved = unit(service, &source.binding.unit).await?;
    let made = destination.report["created"]
        .as_array()
        .is_some_and(|made| {
            let here = |entry: &Value| entry["path"] == saved.spec.cwd && entry["created"] == true;
            made.iter()
                .any(|entry| entry["kind"] == "workspace" && here(entry))
        });
    if made && destination.report["trust_dialog"] == true {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let checked =
                match Box::pin(super::super::delivery::move_trust(service, &saved, step)).await {
                    Ok(()) => native(service, &saved, true).await.map(|_| ()),
                    Err(problem) => Err(problem),
                };
            match checked {
                Ok(()) => break,
                Err(problem)
                    if problem.code == "busy" || problem.details["native_blocked"] == "trust" =>
                {
                    if tokio::time::Instant::now() >= deadline {
                        return Err(error(
                            "preflight_failed",
                            format!("resumed session is blocked by trust; {}", problem.message),
                        ));
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Err(problem) => return Err(problem),
            }
        }
    } else {
        native(service, &saved, true).await?;
    }
    Ok(moves::Evidence::Verified {
        launch: saved.launch_id.clone(),
        session_id: saved.session_id,
        receipt: format!("native-{}", saved.launch_id),
    })
}

pub(super) async fn effect(
    service: &Service,
    source: &Record,
    destination: &Record,
    step: &moves::Step,
    replay: bool,
) -> Result<moves::Evidence, ErrorRecord> {
    use moves::{Evidence, Phase, State};
    let id = &source.binding.id;
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    match step.key.phase {
        Phase::Quiesce if matches!(step.evidence, Evidence::GoPrepared { .. }) => {
            Box::pin(precopy(service, source)).await?;
            let evidence = deliver(service, source, step, replay).await?;
            let Evidence::Continuation {
                receipt: Some(receipt),
                ..
            } = evidence
            else {
                return Err(error(
                    "move_frozen",
                    "handoff input receipt is unknown; input will not be replayed",
                ));
            };
            Ok(Evidence::Delivered {
                attempt: format!("handoff-{id}"),
                receipt,
            })
        }
        Phase::Quiesce => {
            let saved = unit(service, &source.binding.unit).await?;
            Box::pin(precopy(service, source)).await?;
            if saved.spec.runner.is_some() {
                airship_engine::units::steps::hold(
                    &service.writer,
                    &saved.id,
                    &saved.launch_id,
                    id,
                )
                .await
                .map_err(storage_error)?;
            }
            Ok(step.evidence.clone())
        }
        Phase::Fence | Phase::Finalize => Ok(step.evidence.clone()),
        Phase::Freeze => {
            let saved = unit(service, &source.binding.unit).await?;
            let root = units::snapshot(service)
                .await?
                .launches
                .iter()
                .find(|launch| launch.id == saved.launch_id)
                .cloned()
                .and_then(|launch| launch.root)
                .ok_or_else(|| error("preflight_failed", "freeze launch proof missing"))?;
            let stopped_processes = tokio::task::spawn_blocking(move || {
                let root = root.managed().map_err(storage_error)?.process;
                let children = airship_engine::observations::process::descendants(&root)
                    .map_err(|failure| error("preflight_failed", failure.to_string()))?;
                let mut stopped = Vec::new();
                for child in children.iter().filter(|child| **child != root) {
                    let current = NativeProcessInspector
                        .inspect(child.pid)
                        .map_err(|failure| error("preflight_failed", failure.to_string()))?;
                    if current.identity != *child {
                        return Err(error("preflight_failed", "freeze child identity changed"));
                    }
                    stopped.push(format!(
                        "{} (pid {})",
                        current
                            .executable
                            .as_deref()
                            .and_then(Path::file_name)
                            .and_then(|name| name.to_str())
                            .unwrap_or("child"),
                        child.pid
                    ));
                }
                Ok::<_, ErrorRecord>(stopped)
            })
            .await
            .map_err(|failure| error("internal", failure.to_string()))??;
            if !replay
                && !source.spec["session_ref"]["id"].is_null()
                && saved.spec.runner.is_none()
                && source.spec["request"]["arguments"]["when"] == "now"
            {
                let (_, _, ready) = native(service, &saved, false).await?;
                if !ready {
                    let runtime = context
                        .runtimes
                        .get(
                            source.spec["session_runtime"]
                                .as_str()
                                .unwrap_or(&saved.spec.runtime),
                        )
                        .ok_or_else(|| {
                            error("runtime_not_installed", "runtime adapter unavailable")
                        })?
                        .clone();
                    let root = units::snapshot(service)
                        .await?
                        .launches
                        .iter()
                        .find(|launch| launch.id == saved.launch_id)
                        .cloned()
                        .and_then(|launch| launch.root)
                        .ok_or_else(|| {
                            error("preflight_failed", "interrupt launch proof missing")
                        })?;
                    let server = super::super::session_cmds::server(service, &saved).await?;
                    let saved = saved.clone();
                    tokio::task::spawn_blocking(move || {
                        let pane = server
                            .own(
                                saved.pane.as_deref().ok_or_else(|| {
                                    error("preflight_failed", "interrupt pane missing")
                                })?,
                                &saved.name,
                                &saved.launch_id,
                                root.managed().map_err(storage_error)?.process,
                            )
                            .map_err(|failure| error("preflight_failed", failure.to_string()))?;
                        runtime.interrupt(&server, &pane).map_err(adapter_error)
                    })
                    .await
                    .map_err(|failure| error("internal", failure.to_string()))??;
                }
            }
            let reference: moves::session::SessionRef =
                serde_json::from_value(source.spec["session_ref"].clone())
                    .map_err(|failure| error("internal", failure.to_string()))?;
            let launcher = context.launcher.clone();
            let identity = source.spec["process_identity"]
                .as_str()
                .ok_or_else(|| error("preflight_failed", "freeze identity is missing"))?
                .to_owned();
            let proof = tokio::task::spawn_blocking(move || {
                launcher.stop(&saved).map_err(storage_error)?;
                let stopped = SystemClock.now();
                moves::session::quiescent(&reference).map_err(adapter_error)?;
                Ok::<_, ErrorRecord>(moves::FreezeProof {
                    launch: saved.launch_id,
                    process_identity: identity,
                    source_stopped_at: stopped,
                    session_quiescent_at: SystemClock.now(),
                    stopped_processes,
                })
            })
            .await
            .map_err(|failure| error("internal", failure.to_string()))??;
            moves::request(
                &service.writer,
                Request::Decisions {
                    id: id.clone(),
                    driver: source.driver.clone(),
                    restore: false,
                },
            )
            .await
            .map_err(failure)?;
            Ok(Evidence::Frozen(proof))
        }
        Phase::Snapshot => {
            let saved = unit(service, &source.binding.unit).await?;
            let runtime = context
                .runtimes
                .get(
                    source.spec["session_runtime"]
                        .as_str()
                        .unwrap_or(&saved.spec.runtime),
                )
                .cloned();
            let bundle = artifact(service, id, "bundle")?;
            let home = service.home.clone();
            let source_path = PathBuf::from(&saved.spec.cwd);
            let launcher = context.launcher.clone();
            let reference: moves::session::SessionRef =
                serde_json::from_value(source.spec["session_ref"].clone())
                    .map_err(|failure| error("internal", failure.to_string()))?;
            let freeze = source
                .freeze
                .clone()
                .ok_or_else(|| error("preflight_failed", "freeze proof missing"))?;
            let Reply::Carry {
                mut steps,
                decisions,
            } = moves::request(&service.writer, Request::Carry { id: id.clone() })
                .await
                .map_err(failure)?
            else {
                return Err(error("internal", "move carry data missing"));
            };
            let handoff = if source.spec["strategy"] == "handoff" {
                let path = Path::new(
                    source.spec["handoff_path"]
                        .as_str()
                        .ok_or_else(|| error("internal", "handoff path missing"))?,
                );
                Some(
                    moves::session::read(
                        path.parent()
                            .ok_or_else(|| error("internal", "handoff parent missing"))?,
                        Path::new("handoff.md"),
                    )
                    .map_err(adapter_error)?,
                )
            } else {
                None
            };
            let leave = moves::options::leaves(&source.spec["request"]["arguments"]["leave"]);
            let moved = move_directory(service, id, "")?;
            let digest = tokio::task::spawn_blocking(move || {
                let relative = bundle
                    .strip_prefix(&home)
                    .map_err(|failure| error("internal", failure.to_string()))?;
                moves::session::directory(&home, relative).map_err(adapter_error)?;
                launcher.stop(&saved).map_err(storage_error)?;
                for step in &mut steps {
                    step.prepare_move();
                }
                let carry = json!({"steps":steps,"decisions":decisions});
                moves::session::quiescent(&reference).map_err(adapter_error)?;
                let manifest = if bundle.join("workspace.json").exists() {
                    moves::workspace::load(&bundle).map_err(adapter_error)?
                } else {
                    let settled = moves::workspace::history::settled(&moved);
                    let base = settled.ok().flatten().unwrap_or_default().base;
                    moves::workspace::snapshot_without(&source_path, &bundle, &leave, &base)
                        .map_err(adapter_error)?
                };
                moves::workspace::verify(&source_path, &manifest).map_err(adapter_error)?;
                let blob = if let Some(runtime) = runtime {
                    runtime
                        .export_session(&reference, &bundle)
                        .map_err(adapter_error)?
                } else if reference.id.is_none() && reference.files.is_empty() {
                    moves::session::export(&reference, &saved.spec.runtime, &bundle)
                        .map_err(adapter_error)?
                } else {
                    return Err(error(
                        "runtime_not_installed",
                        "session runtime unavailable",
                    ));
                };
                moves::carry::export(&home.join("units").join(&saved.name), &bundle)
                    .map_err(adapter_error)?;
                moves::session::put(
                    &bundle,
                    Path::new("session.json"),
                    &serde_json::to_vec(&blob)
                        .map_err(|failure| error("internal", failure.to_string()))?,
                )
                .map_err(adapter_error)?;
                if let Some(handoff) = &handoff {
                    moves::session::put(&bundle, Path::new("handoff.md"), handoff)
                        .map_err(adapter_error)?;
                }
                moves::session::put(
                    &bundle,
                    Path::new("carry.json"),
                    &serde_json::to_vec(&carry).map_err(|e| error("internal", e.to_string()))?,
                )
                .map_err(adapter_error)?;
                moves::workspace::bundle_digest(&bundle).map_err(adapter_error)
            })
            .await
            .map_err(|failure| error("internal", failure.to_string()))??;
            Ok(Evidence::Manifest {
                sha256: digest,
                freeze,
            })
        }
        Phase::Transfer => {
            let bundle = artifact(service, id, "bundle")?;
            if source.binding.source == source.binding.destination {
                let cache = move_directory(service, id, "precopy-destination")?;
                let inventory = moves::transfer::inventory(&bundle).map_err(adapter_error)?;
                if !moves::transfer::reconcile(&bundle, &cache, &inventory)
                    .map_err(adapter_error)?
                    .is_empty()
                {
                    return Err(error(
                        "preflight_failed",
                        "same-host bundle content is incomplete",
                    ));
                }
            }
            let digest = moves::workspace::bundle_digest(&bundle).map_err(adapter_error)?;
            if source.manifest_sha256.as_deref() != Some(&digest) {
                return Err(error(
                    "preflight_failed",
                    "staged manifest differs from the source",
                ));
            }
            Ok(Evidence::Manifest {
                sha256: digest,
                freeze: source
                    .freeze
                    .clone()
                    .ok_or_else(|| error("preflight_failed", "freeze proof missing"))?,
            })
        }
        Phase::Prepare => Box::pin(prepare_destination(service, source, destination)).await,
        Phase::Start => {
            launch_unit(
                service,
                source,
                step.launch_id
                    .as_deref()
                    .ok_or_else(|| error("internal", "immutable move launch missing"))?,
                false,
            )
            .await?;
            Ok(step.evidence.clone())
        }
        Phase::Go if matches!(step.evidence, Evidence::RunnerGoPrepared { .. }) => {
            if source.spec["command"] == true {
                if !source.spec["unit"]["spec"]["runner"].is_null() {
                    airship_engine::units::steps::release(
                        &service.writer,
                        &source.binding.unit,
                        id,
                    )
                    .await
                    .map_err(storage_error)?;
                }
                launch_unit(
                    service,
                    source,
                    step.launch_id
                        .as_deref()
                        .or(destination.destination_launch.as_deref())
                        .ok_or_else(|| error("internal", "command launch missing"))?,
                    false,
                )
                .await?;
            } else {
                airship_engine::units::steps::release(&service.writer, &source.binding.unit, id)
                    .await
                    .map_err(storage_error)?;
            }
            moves::request(
                &service.writer,
                Request::Decisions {
                    id: id.clone(),
                    driver: source.driver.clone(),
                    restore: true,
                },
            )
            .await
            .map_err(failure)?;
            Ok(Evidence::Delivered {
                attempt: format!("go-{id}"),
                receipt: format!("runner-go-{id}"),
            })
        }
        Phase::Go => {
            let evidence = deliver(service, source, step, replay).await?;
            moves::request(
                &service.writer,
                Request::Decisions {
                    id: id.clone(),
                    driver: source.driver.clone(),
                    restore: true,
                },
            )
            .await
            .map_err(failure)?;
            Ok(evidence)
        }
        Phase::Release => {
            if !matches!(destination.state, State::Live | State::Committed) {
                return Err(error("move_frozen", "destination has no live receipt"));
            }
            let source = source.clone();
            let home = service.home.clone();
            tokio::task::spawn_blocking(move || {
                moves::retention::retain(&home, &source, SystemClock.now())
            })
            .await
            .map_err(|e| error("internal", e.to_string()))?
            .map_err(adapter_error)?;
            Ok(step.evidence.clone())
        }
        _ => Err(error("invalid_value", "invalid move phase effect")),
    }
}
