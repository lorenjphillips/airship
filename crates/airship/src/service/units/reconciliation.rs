use super::*;

pub(super) fn reconciliation_due(
    last: &mut Option<std::time::Instant>,
    urgent: bool,
    now: std::time::Instant,
) -> bool {
    if !urgent
        && last.is_some_and(|last| now.saturating_duration_since(last) < Duration::from_secs(5))
    {
        return false;
    }
    *last = Some(now);
    true
}

pub async fn reconcile(service: &Service) -> Result<(), ErrorRecord> {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let guard = context.gate.lock().await;
    let current = shared_snapshot(service).await?;
    let urgent = current.units.iter().any(|unit| {
        unit.closed.is_none()
            && (!matches!(unit.phase.as_str(), "live" | "stopped")
                || unit.spec.runner.is_some()
                || unit.phase == "live" && unit.diagnostic.is_some())
    }) || current
        .jobs
        .iter()
        .any(|job| !["finished", "cancelled"].contains(&job.phase.as_str()));
    {
        let mut last = context
            .reconciled
            .lock()
            .map_err(|_| error("internal", "reconciliation clock unavailable"))?;
        if !reconciliation_due(&mut last, urgent, std::time::Instant::now()) {
            return Ok(());
        }
    }
    if current.jobs.iter().any(|job| job.phase == "accepted") {
        units::request(&service.writer, Request::ExpireAccepted)
            .await
            .map_err(unit_error)?;
    }
    let launcher = context.launcher.clone();
    let audit = context.audit.clone();
    let panes = tokio::task::spawn_blocking(move || {
        let mut audit = audit.lock().map_err(|_| storage::Error::Closed)?;
        let verified = !urgent && audit.verify(&launcher).unwrap_or(false);
        if verified {
            Ok(audit.panes.take())
        } else {
            drop(audit);
            launcher.reconcile()?;
            Ok(None)
        }
    })
    .await
    .map_err(|failure| error("internal", failure.to_string()))?
    .map_err(unit_error)?;
    if let Some((checked, panes, revision)) = panes {
        context.observers.audited_panes(
            context.launcher.server.socket().clone(),
            checked,
            panes,
            revision,
        );
    }
    let jobs = shared_snapshot(service).await?;
    for job in jobs
        .jobs
        .iter()
        .filter(|job| !["accepted", "finished", "cancelled"].contains(&job.phase.as_str()))
    {
        let _ = execute_job(service, &job.operation).await;
    }
    drop(guard);
    Ok(())
}
