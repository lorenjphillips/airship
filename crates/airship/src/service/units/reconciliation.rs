use super::*;
use tokio::time::Instant;

struct Retry {
    due: Instant,
    refusals: retry::Delay,
}

#[derive(Default)]
pub(super) struct Pace {
    last: Option<std::time::Instant>,
    cause: u64,
    since: Option<std::time::Instant>,
    retries: BTreeMap<String, Retry>,
}

impl Context {
    pub(super) fn pace(&self) -> Result<std::sync::MutexGuard<'_, Pace>, ErrorRecord> {
        self.reconciled
            .lock()
            .map_err(|_| error("internal", "reconciliation clock unavailable"))
    }
}

impl Pace {
    pub(super) fn deferred(&self, operation: &str) -> bool {
        self.retries
            .get(operation)
            .is_some_and(|retry| Instant::now() < retry.due)
    }

    pub(super) fn record(&mut self, operation: &str, failure: Option<&ErrorRecord>) {
        let Some(failure) = failure else {
            self.retries.remove(operation);
            return;
        };
        let tick = lifecycle::tick_period();
        let retry = self
            .retries
            .entry(operation.into())
            .or_insert_with(|| Retry {
                due: Instant::now(),
                refusals: lifecycle::refusal_delay(tick),
            });
        let wait = if failure.code == "store_busy" {
            retry.refusals.next()
        } else {
            retry.refusals.reset();
            tick
        };
        retry.due = Instant::now() + wait;
    }

    pub(super) fn due(&mut self, urgency: Urgency, now: std::time::Instant) -> (bool, bool) {
        let urgent = match urgency.waiting {
            None => {
                self.since = None;
                false
            }
            Some(cause) => {
                if self.since.is_none() || self.cause != cause {
                    self.cause = cause;
                    self.since = Some(now);
                }
                self.since
                    .is_some_and(|since| now.saturating_duration_since(since) < STALL)
            }
        };
        let floor = match (urgent, urgency.runners) {
            (true, _) => Duration::ZERO,
            (false, true) => RUNNERS,
            (false, false) => CALM,
        };
        (reconciliation_due(&mut self.last, floor, now), urgent)
    }
}

const STALL: Duration = Duration::from_secs(30);
const CALM: Duration = Duration::from_secs(5);
const RUNNERS: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Urgency {
    pub(super) waiting: Option<u64>,
    pub(super) runners: bool,
}

pub(super) fn reconciliation_due(
    last: &mut Option<std::time::Instant>,
    floor: Duration,
    now: std::time::Instant,
) -> bool {
    if last.is_some_and(|last| now.saturating_duration_since(last) < floor) {
        return false;
    }
    *last = Some(now);
    true
}

pub(super) fn urgency(current: &Snapshot) -> Urgency {
    use std::hash::{Hash, Hasher};
    let mut cause = std::collections::hash_map::DefaultHasher::new();
    let mut waiting = false;
    let mut runners = false;
    for unit in current.units.iter().filter(|unit| unit.closed.is_none()) {
        runners |= unit.spec.runner.is_some();
        if !matches!(unit.phase.as_str(), "live" | "stopped")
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
    Urgency {
        waiting: waiting.then(|| cause.finish()),
        runners,
    }
}

pub async fn reconcile(service: &Service) -> Result<bool, ErrorRecord> {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let guard = context.gate.lock().await;
    let mut current = snapshot(service).await?;
    if current.jobs.iter().any(|job| {
        !["accepted", "finished", "cancelled"].contains(&job.phase.as_str())
            && !runnable(job, &current.units)
    }) {
        units::request(&service.writer, Request::RetireJobs)
            .await
            .map_err(unit_error)?;
        current = snapshot(service).await?;
    }
    let urgent = {
        let mut pace = context.pace()?;
        if !pace.retries.is_empty() {
            let active: BTreeSet<_> = current
                .jobs
                .iter()
                .filter(|job| runnable(job, &current.units))
                .map(|job| &job.operation)
                .collect();
            pace.retries.retain(|id, _| active.contains(id));
        }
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
    let jobs = snapshot(service).await?;
    let mut attempted = BTreeSet::new();
    let mut refused = None;
    for job in jobs.jobs.iter().filter(|job| runnable(job, &jobs.units)) {
        if let Err(failure) = jobs::attempt(service, &job.operation, &mut attempted).await
            && failure.code == "store_busy"
        {
            refused = Some(failure);
        }
    }
    drop(guard);
    refused.map_or(Ok(urgent), Err)
}
