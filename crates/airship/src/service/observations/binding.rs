use super::*;

pub(in crate::service) async fn bind_session(
    service: &Service,
    unit: &Unit,
    session: &str,
    root: airship_engine::storage::LaunchRoot,
    evidence: airship_engine::units::SessionEvidence,
) -> Result<(), ErrorRecord> {
    let managed = root.managed().map_err(storage_error)?;
    if !NativeProcessInspector
        .inspect(managed.process.pid)
        .is_ok_and(|current| current.identity == managed.process)
    {
        return Err(error("caller_unverified", "session root changed"));
    }
    if let Some(context) = &service.units {
        context
            .observers
            .files
            .lock()
            .map_err(|_| error("internal", "file watcher state unavailable"))?
            .session_bound(
                &unit.launch_id,
                matches!(
                    evidence,
                    airship_engine::units::SessionEvidence::ClearingHook
                ),
            );
        context.observers.changed.notify_one();
    }
    airship_engine::units::request(
        &service.writer,
        airship_engine::units::Request::BindSession {
            unit: unit.id.clone(),
            launch: unit.launch_id.clone(),
            revision: unit.revision,
            expected: unit.session_id.clone(),
            session: session.into(),
            runtime: unit.spec.runtime.clone(),
            pane: unit
                .pane
                .clone()
                .ok_or_else(|| error("caller_unverified", "session pane unavailable"))?,
            root,
            evidence,
        },
    )
    .await
    .map_err(storage_error)?;
    Ok(())
}
