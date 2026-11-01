use super::*;

pub(super) async fn before_intent(
    service: &Service,
    step: &delivery::controls::Step,
) -> Result<(), ErrorRecord> {
    if step.move_trust.is_none()
        || std::env::var("AIRSHIP_TEST_MOVE_TRUST_RACE").as_deref() != Ok("1")
        || std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() != Ok("1")
    {
        return Ok(());
    }
    let home = std::env::var_os("HOME")
        .and_then(|path| std::fs::canonicalize(path).ok())
        .ok_or_else(|| error("internal", "trust fixture home unavailable"))?;
    let root = home
        .parent()
        .filter(|root| {
            root.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("as-safe-"))
        })
        .filter(|_| std::fs::canonicalize(&service.home).is_ok_and(|path| path.starts_with(&home)))
        .ok_or_else(|| error("operator_only", "trust race requires a disposable fixture"))?;
    let armed = root.join("move-trust-race.json");
    if !armed.exists() {
        return Ok(());
    }
    let applied = root.join("move-trust-race-applied.json");
    let mut attempts: Vec<Value> = if applied.exists() {
        serde_json::from_slice(
            &std::fs::read(&applied)
                .map_err(storage::Error::from)
                .map_err(storage_error)?,
        )
        .map_err(|failure| error("internal", failure.to_string()))?
    } else {
        Vec::new()
    };
    if attempts.len() == 2 {
        return Ok(());
    }
    let spec: Value = serde_json::from_slice(
        &std::fs::read(&armed)
            .map_err(storage::Error::from)
            .map_err(storage_error)?,
    )
    .map_err(|failure| error("internal", failure.to_string()))?;
    if spec["unit"] != step.fence.unit {
        return Ok(());
    }
    let current = find_unit(service, &step.fence.unit).await?;
    if attempts.len() == 1 {
        for diagnostic in [
            Some("synthetic revision update".into()),
            current.diagnostic.clone(),
        ] {
            airship_engine::units::request(
                &service.writer,
                airship_engine::units::Request::Transition {
                    unit: current.id.clone(),
                    operation: current.operation_id.clone(),
                    phase: current.phase.clone(),
                    diagnostic,
                },
            )
            .await
            .map_err(storage_error)?;
        }
    }
    let current = find_unit(service, &step.fence.unit).await?;
    let mut projection = observations::projection(service, &current).await?;
    projection.data["fixture_revision"] = json!(attempts.len());
    let airship_engine::observations::Reply::Committed { revision, .. } =
        airship_engine::observations::request(
            &service.writer,
            airship_engine::observations::Request::Commit {
                projection: Box::new(projection),
                events: Vec::new(),
                retain: None,
                reset: false,
            },
        )
        .await
        .map_err(storage_error)?
    else {
        return Err(error("internal", "trust fixture revision reply"));
    };
    if revision <= step.fence.revision {
        return Err(error("internal", "trust fixture did not advance revision"));
    }
    attempts.push(
        json!({"before":step.fence.revision,"after":revision,"unit":step.fence.unit,
        "unit_before":step.fence.unit_revision,"unit_after":current.revision}),
    );
    std::fs::write(
        applied,
        serde_json::to_vec(&attempts).map_err(|failure| error("internal", failure.to_string()))?,
    )
    .map_err(storage::Error::from)
    .map_err(storage_error)
}
