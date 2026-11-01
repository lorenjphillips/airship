use super::*;

pub(super) async fn prepare(service: &Service, source: &Record) -> Result<(), ErrorRecord> {
    let destination = record(service, &source.binding.id, Role::Destination).await?;
    if destination.state != State::Reserved {
        return Err(error(
            "preflight_failed",
            "Destination trust reservation is no longer open",
        ));
    }
    let saved: airship_engine::units::Unit = serde_json::from_value(source.spec["unit"].clone())
        .map_err(|_| {
            error(
                "preflight_failed",
                "Destination trust launch specification is unavailable",
            )
        })?;
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "Runtime context unavailable"))?;
    let runtime = context
        .runtimes
        .get(
            source.spec["session_runtime"]
                .as_str()
                .unwrap_or(&saved.spec.runtime),
        )
        .cloned();
    let mut environment: BTreeMap<_, _> = std::env::vars().collect();
    if source.binding.source == source.binding.destination {
        environment.extend(saved.spec.launch.env.clone());
    }
    if let Some(runtime) = &runtime {
        runtime.configure_environment(
            &service.home.join("units").join(&destination.name),
            &mut environment,
        );
    }
    let workspace = destination_workspace(
        service,
        &source.binding.id,
        source.spec["request"]["arguments"]["workspace"].as_str(),
    )?;
    let journal = move_directory(service, &source.binding.id, "")?;
    let eligible = if journal.join("workspace-owner.json").exists() {
        moves::landing::created(&workspace, &journal).map_err(adapter_error)?
    } else {
        !workspace.exists()
    };
    let launch_override = if let Some(runtime) = &runtime {
        launch_override(service, runtime.as_ref(), &workspace, eligible).await?
    } else {
        false
    };
    let plain = source.spec["command"] == true;
    let prepared = destination.report["trust_prepared"] == true;
    let (created, entries) = tokio::task::spawn_blocking(move || {
        moves::landing::prepare_path(&workspace, &journal).map_err(adapter_error)?;
        let created = moves::landing::created(&workspace, &journal).map_err(adapter_error)?;
        let entries = if plain {
            Vec::new()
        } else {
            let runtime = runtime.ok_or_else(|| {
                error(
                    "runtime_not_installed",
                    "Destination trust adapter unavailable",
                )
            })?;
            runtime
                .move_trust_prepare(&environment, &workspace, created, launch_override, &journal)
                .map_err(adapter_error)?
        };
        Ok::<_, ErrorRecord>((created, entries))
    })
    .await
    .map_err(|_| {
        error(
            "preflight_failed",
            "Destination trust preparation worker stopped",
        )
    })??;
    if !prepared {
        moves::request(
            &service.writer,
            Request::DestinationTrust {
                id: source.binding.id.clone(),
                driver: source.driver.clone(),
                revision: destination.revision,
                created: entries,
                workspace_created: created,
                launch_override: created && launch_override,
            },
        )
        .await
        .map_err(failure)?;
    }
    Ok(())
}

pub(super) async fn ensure(
    service: &Service,
    source: &Record,
    destination: &Record,
) -> Result<(), ErrorRecord> {
    if destination.binding.destination == service.host {
        Box::pin(prepare(service, source)).await
    } else {
        remote(
            service,
            source,
            CommandId::InternalMoveReserve,
            json!({"trust":true}),
            None,
        )
        .await
        .map(|_| ())
    }
}

pub(super) async fn cleanup(service: &Service, destination: &Record) -> Result<(), ErrorRecord> {
    let journal = artifact(service, &destination.binding.id, "")?;
    tokio::task::spawn_blocking(move || {
        airship_engine::runtimes::move_trust::cleanup(&journal).map_err(adapter_error)
    })
    .await
    .map_err(|_| {
        error(
            "preflight_failed",
            "Destination trust cleanup worker stopped",
        )
    })?
}

pub(super) async fn launch_override(
    service: &Service,
    runtime: &(dyn airship_engine::runtimes::Runtime + Send + Sync),
    workspace: &Path,
    created: bool,
) -> Result<bool, ErrorRecord> {
    if !created {
        return Ok(false);
    }
    let Some(argv) = runtime.move_trust_command(workspace) else {
        return Ok(false);
    };
    let result = super::super::runtime_cmds::probe_argv(service, argv, "version", None).await?;
    Ok(result.exit == Some(0))
}
