use super::{Snapshot, session_ops, steps};
use crate::storage::{Error, Result};
use rusqlite::Connection;

pub(crate) fn eligible(connection: &mut Connection, snapshot: &Snapshot, now: u64) -> Result<bool> {
    if snapshot
        .jobs
        .iter()
        .any(|job| !["finished", "cancelled"].contains(&job.phase.as_str()))
    {
        return Ok(false);
    }
    for unit in snapshot.units.iter().filter(|unit| unit.closed.is_none()) {
        if !matches!(unit.phase.as_str(), "live" | "stopped")
            || unit.spec.runner.is_some()
            || unit.phase == "live" && unit.diagnostic.is_some()
        {
            return Ok(false);
        }
        let session_ops::Reply::State(state) =
            session_ops::apply(connection, session_ops::Request::Read(unit.id.clone()), now)?
        else {
            return Err(Error::Closed);
        };
        if state.adoption.is_some() {
            return Ok(false);
        }
        if steps::apply(
            connection,
            steps::Request::Current {
                unit: unit.id.clone(),
            },
            now,
        )?
        .is_some_and(|step| {
            step.execution
                .as_ref()
                .is_some_and(|execution| execution.dispatching && !execution.stopped)
        }) {
            return Ok(false);
        }
        if unit.phase == "live"
            && !snapshot.launches.iter().any(|launch| {
                launch.id == unit.launch_id && launch.phase == "released" && launch.root.is_some()
            })
        {
            return Ok(false);
        }
    }
    Ok(true)
}
