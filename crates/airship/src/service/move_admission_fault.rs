use super::*;

pub(super) async fn before_reserve(
    service: &Service,
    unit: &airship_engine::units::Unit,
) -> Result<(), ErrorRecord> {
    if std::env::var("AIRSHIP_TEST_MOVE_ADMISSION_RACE").as_deref() != Ok("1")
        || std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() != Ok("1")
    {
        return Ok(());
    }
    let home = std::env::var_os("HOME")
        .and_then(|path| std::fs::canonicalize(path).ok())
        .ok_or_else(|| error("internal", "admission fixture home unavailable"))?;
    let root = home
        .parent()
        .filter(|root| {
            root.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("as-safe-"))
                && std::fs::canonicalize(&service.home).is_ok_and(|path| path.starts_with(&home))
        })
        .ok_or_else(|| {
            error(
                "operator_only",
                "admission race requires a disposable fixture",
            )
        })?;
    let armed = root.join("move-admission-race.json");
    let applied = root.join("move-admission-race-applied.json");
    if !armed.exists() || applied.exists() {
        return Ok(());
    }
    let spec: Value = serde_json::from_slice(
        &std::fs::read(&armed)
            .map_err(storage::Error::from)
            .map_err(storage_error)?,
    )
    .map_err(|failure| error("internal", failure.to_string()))?;
    if spec["unit"] != unit.id {
        return Ok(());
    }
    for diagnostic in [
        Some("synthetic admission update".into()),
        unit.diagnostic.clone(),
    ] {
        airship_engine::units::request(
            &service.writer,
            airship_engine::units::Request::Transition {
                unit: unit.id.clone(),
                operation: unit.operation_id.clone(),
                phase: unit.phase.clone(),
                diagnostic,
            },
        )
        .await
        .map_err(storage_error)?;
    }
    let current = super::unit(service, &unit.id).await?;
    std::fs::write(
        applied,
        json!({"unit":unit.id,"before":unit.revision,"after":current.revision}).to_string(),
    )
    .map_err(storage::Error::from)
    .map_err(storage_error)
}
