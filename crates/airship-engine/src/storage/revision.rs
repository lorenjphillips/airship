use super::*;
use std::sync::atomic::AtomicU64;

pub(super) type SnapshotRead = std::result::Result<Arc<crate::units::Snapshot>, Arc<Error>>;

fn depends_on_snapshot(error: &Error) -> bool {
    match error {
        Error::StoreBusy | Error::InvalidRequest("native_start") => true,
        Error::Json(error) => !error.is_io(),
        Error::Sqlite(rusqlite::Error::FromSqlConversionFailure(_, _, cause)) => cause
            .downcast_ref::<serde_json::Error>()
            .is_some_and(|error| !error.is_io()),
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Revision {
    pub all: u64,
    pub work: u64,
    pub units: u64,
    pub completions: u64,
}

pub(super) const OUTSIDE_UNITS: [&str; 24] = [
    "conversation_titles",
    "cursors",
    "delivery_attempts",
    "delivery_controls",
    "delivery_input_tokens",
    "delivery_jobs",
    "delivery_links",
    "delivery_native_receipts",
    "delivery_queues",
    "delivery_receipt_owners",
    "delivery_receipts",
    "delivery_turn_tokens",
    "events",
    "meta",
    "notification_app_seen",
    "notification_dedupe",
    "notification_dispatch",
    "notification_projection",
    "notification_sequence",
    "retained_account_usage",
    "retained_sessions",
    "runtime_observations",
    "runtime_transcript_events",
    "title_backfill",
];

pub(super) struct UnitChanges {
    pub(super) titles: Arc<AtomicU64>,
    count: Arc<AtomicU64>,
    work: Arc<AtomicU64>,
    pub(super) completions: u64,
}

impl UnitChanges {
    pub(super) fn follow(connection: &mut Connection) -> Result<Self> {
        let count = Arc::new(AtomicU64::new(0));
        let changes = count.clone();
        let work = Arc::new(AtomicU64::new(0));
        let touched = work.clone();
        let titles = Arc::new(AtomicU64::new(0));
        let title_changes = titles.clone();
        connection.update_hook(Some(
            move |action: rusqlite::hooks::Action, _: &str, table: &str, _: i64| {
                if matches!(table, "title_backfill" | "title_settings") {
                    title_changes.fetch_add(1, Ordering::Relaxed);
                }
                if !OUTSIDE_UNITS.contains(&table) {
                    changes.fetch_add(1, Ordering::Relaxed);
                }
                if matches!(
                    table,
                    "units"
                        | "unit_jobs"
                        | "unit_reservations"
                        | "unit_launches"
                        | "unit_launch_specs"
                        | "launch_roots"
                        | "unit_stop_evidence"
                        | "unit_session_state"
                        | "unit_session_bindings"
                        | "unit_fresh_launches"
                        | "unit_conversation_facts"
                        | "unit_conversation_generations"
                        | "delivery_queues"
                        | "delivery_attempts"
                        | "delivery_jobs"
                        | "decisions"
                        | "move_records"
                        | "move_steps"
                        | "move_unit_leases"
                        | "move_reservations"
                        | "controller_tag_intents"
                        | "permission_notifications"
                        | "runner_steps"
                        | "runner_step_holds"
                ) || table == "runtime_observations"
                    && action != rusqlite::hooks::Action::SQLITE_UPDATE
                {
                    touched.fetch_add(1, Ordering::Relaxed);
                }
            },
        ))?;
        let completions = u64::from(crate::units::session_ops::initialize_completions(
            connection,
        )?);
        Ok(Self {
            titles,
            count,
            work,
            completions,
        })
    }
}

impl Database {
    pub(super) fn revision(&self) -> Revision {
        Revision {
            all: self.connection.total_changes(),
            work: self.unit_changes.work.load(Ordering::Relaxed)
                + self.observation_commits.session_changes,
            units: self.unit_changes.count.load(Ordering::Relaxed),
            completions: self.unit_changes.completions,
        }
    }

    pub(super) fn units_read(
        &mut self,
        request: crate::units::Request,
        now: u64,
    ) -> Result<crate::units::Reply> {
        use crate::units::{Reply, Request, store};
        let revision = self.revision().units;
        match request {
            Request::Read => self.unit_snapshot().map(Reply::Snapshot),
            Request::VerificationRoots(ref query) => {
                if let Some((_, _, roots)) = self
                    .unit_roots
                    .as_ref()
                    .filter(|(saved, key, _)| *saved == revision && key == query)
                {
                    return Ok(Reply::VerificationRoots(roots.clone()));
                }
                let query = query.clone();
                let reply = store::apply(&mut self.connection, request, now)?;
                if let Reply::VerificationRoots(roots) = &reply {
                    self.unit_roots = Some((revision, query, roots.clone()));
                }
                Ok(reply)
            }
            request => {
                let completion = request.changes_completions();
                let reply = store::apply(&mut self.connection, request, now)?;
                if completion && revision != self.revision().units {
                    self.unit_changes.completions += 1;
                }
                Ok(reply)
            }
        }
    }

    pub(super) fn unit_snapshot(&mut self) -> Result<Arc<crate::units::Snapshot>> {
        let revision = self.revision().units;
        let result = if let Some((_, result)) = self
            .unit_snapshot
            .as_ref()
            .filter(|(saved, _)| *saved == revision)
        {
            result.clone()
        } else {
            let result = match crate::units::store::snapshot(&self.connection) {
                Ok(snapshot) => Ok(Arc::new(snapshot)),
                Err(error) if depends_on_snapshot(&error) => Err(Arc::new(error)),
                Err(error) => return Err(error),
            };
            self.unit_snapshot = Some((revision, result.clone()));
            result
        };
        result.map_err(|cause| match cause.as_ref() {
            Error::StoreBusy => Error::StoreBusy,
            Error::InvalidRequest(field) => Error::InvalidRequest(field),
            _ => Error::Snapshot(cause),
        })
    }
}
