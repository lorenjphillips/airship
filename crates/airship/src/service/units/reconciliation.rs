use super::*;

#[derive(Default)]
pub(super) struct Pace {
    last: Option<std::time::Instant>,
    cause: u64,
    since: Option<std::time::Instant>,
}

impl Pace {
    pub(super) fn due(&mut self, urgency: Urgency, now: std::time::Instant) -> (bool, bool) {
        let urgent = match urgency {
            Urgency::Calm => {
                self.since = None;
                false
            }
            Urgency::Polling => true,
            Urgency::Waiting(cause) => {
                if self.since.is_none() || self.cause != cause {
                    self.cause = cause;
                    self.since = Some(now);
                }
                self.since
                    .is_some_and(|since| now.saturating_duration_since(since) < STALL)
            }
        };
        (reconciliation_due(&mut self.last, urgent, now), urgent)
    }
}

const STALL: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Urgency {
    Calm,
    Polling,
    Waiting(u64),
}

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

pub(super) fn urgency(current: &Snapshot) -> Urgency {
    use std::hash::{Hash, Hasher};
    let mut cause = std::collections::hash_map::DefaultHasher::new();
    let mut waiting = false;
    let mut polling = false;
    for unit in current.units.iter().filter(|unit| unit.closed.is_none()) {
        if unit.spec.runner.is_some() {
            polling = true;
        } else if !matches!(unit.phase.as_str(), "live" | "stopped")
            || unit.phase == "live" && unit.diagnostic.is_some()
        {
            waiting = true;
            (&unit.id, &unit.phase, &unit.launch_id, &unit.operation_id).hash(&mut cause);
        }
    }
    for job in current
        .jobs
        .iter()
        .filter(|job| job.phase == "accepted" || runnable(job, &current.units))
    {
        waiting = true;
        (&job.operation, &job.phase).hash(&mut cause);
    }
    if polling {
        Urgency::Polling
    } else if waiting {
        Urgency::Waiting(cause.finish())
    } else {
        Urgency::Calm
    }
}

pub async fn reconcile(service: &Service) -> Result<bool, ErrorRecord> {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let guard = context.gate.lock().await;
    let mut current = shared_snapshot(service).await?;
    if current.jobs.iter().any(|job| {
        !["accepted", "finished", "cancelled"].contains(&job.phase.as_str())
            && !runnable(job, &current.units)
    }) {
        units::request(&service.writer, Request::RetireJobs)
            .await
            .map_err(unit_error)?;
        current = shared_snapshot(service).await?;
    }
    let urgent = {
        let mut pace = context
            .reconciled
            .lock()
            .map_err(|_| error("internal", "reconciliation clock unavailable"))?;
        let (due, urgent) = pace.due(urgency(&current), std::time::Instant::now());
        if !due {
            return Ok(urgent);
        }
        urgent
    };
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
    for job in jobs.jobs.iter().filter(|job| runnable(job, &jobs.units)) {
        let _ = execute_job(service, &job.operation).await;
    }
    drop(guard);
    Ok(urgent)
}
