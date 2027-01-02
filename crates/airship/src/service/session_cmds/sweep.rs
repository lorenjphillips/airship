use super::*;
use engine_units::{
    lane::Held,
    lineage::{self, Owner},
};
use std::collections::BTreeSet;

const SETTLED: u64 = 30;
const RECHECK: u64 = 300;
const GRACE: u64 = 3600;
const BATCH: usize = 32;

async fn closed_elsewhere(service: &Service, host: &str, unit: &str) -> Option<Option<u64>> {
    let mut caller = service_caller(service).ok()?;
    let show = units::lanes::targeting(CommandId::Show, unit);
    let request = super::super::config::remote(service, &mut caller, show, host, None);
    match tokio::time::timeout(Duration::from_secs(5), request).await {
        Ok(Ok(_)) => Some(None),
        Ok(Err(failure)) if failure.code == "unit_not_found" => Some(
            failure.details["closed"]
                .as_u64()
                .filter(|_| failure.details["moved_to"].is_null()),
        ),
        _ => None,
    }
}

async fn abandoned(
    service: &Service,
    owner: Owner<'_>,
    silent: &mut BTreeSet<String>,
    at: u64,
) -> bool {
    let closed = match owner {
        Owner::Kept => None,
        Owner::Gone { unit, closed } => {
            if at < closed.saturating_add(GRACE) {
                return false;
            }
            units::select(service, units::Selection::ClosedOwner(unit.into()))
                .await
                .ok()
                .and_then(|mut owners| owners.pop())
                .filter(|owner| engine_units::move_hooks::moved_to(owner).is_none())
                .and_then(|owner| owner.closed)
        }
        Owner::Elsewhere { host, .. } if silent.contains(host) => None,
        Owner::Elsewhere { host, unit } => {
            let answer = closed_elsewhere(service, host, unit).await;
            if answer.is_none() {
                silent.insert(host.into());
            }
            answer.flatten()
        }
    };
    closed.is_some_and(|closed| at >= closed.saturating_add(GRACE))
}

async fn resuming(service: &Service, lane: &engine_units::Unit) -> Result<bool, ErrorRecord> {
    if !super::super::runners::interrupted(service, lane).await? {
        return Ok(false);
    }
    let state = state(service, &lane.id).await?;
    Ok(!state.restart_giveup && !state.disabled)
}

pub(crate) async fn sweep(service: &Service, at: u64) -> Result<Vec<String>, ErrorRecord> {
    let snapshot = units::snapshot(service).await?;
    settle(service, &snapshot, at).await
}

pub(in crate::service) async fn settle(
    service: &Service,
    snapshot: &engine_units::Snapshot,
    at: u64,
) -> Result<Vec<String>, ErrorRecord> {
    let mut lanes = lineage::stopped(&snapshot.units);
    let mut unchecked = BTreeSet::new();
    if let Some(mut checked) = units::settle::checked(service)? {
        checked.retain(|launch, _| lanes.iter().any(|lane| &lane.launch_id == launch));
        lanes.retain(|lane| {
            let Some((last, held)) = checked.get(&lane.launch_id) else {
                unchecked.insert(lane.launch_id.clone());
                return true;
            };
            at >= last.saturating_add(RECHECK)
                || held
                    .as_ref()
                    .is_some_and(|held| matches!(held.reason, "question" | "interrupted"))
        });
        lanes.sort_by_key(|lane| checked.get(&lane.launch_id).map(|(last, _)| *last));
    }
    let mut due = Vec::new();
    for lane in lanes {
        if due.len() == BATCH {
            break;
        }
        if unchecked.contains(&lane.launch_id) {
            let history = units::history(service, Some(&lane.launch_id)).await?;
            let stopped = history.iter().find(|row| row.launch_id == lane.launch_id);
            let stopped = stopped.and_then(|row| row.record["closed"].as_u64());
            if stopped.is_some_and(|stopped| at < stopped.saturating_add(SETTLED)) {
                continue;
            }
        }
        due.push(lane);
    }
    let mut closed = Vec::new();
    if due.is_empty() {
        return Ok(closed);
    }
    let askers = units::settle::askers(service).await?;
    let mut silent = BTreeSet::new();
    for lane in due {
        let mut held = if units::settle::finished(service, snapshot, lane).await? {
            units::settle::question(service, lane, &askers).await?
        } else if resuming(service, lane).await? {
            if let Some(mut checked) = units::settle::checked(service)? {
                checked.remove(&lane.launch_id);
            }
            continue;
        } else {
            Some(Held::interrupted())
        };
        if held.is_none()
            && let Some(reason) = units::lanes::unsaved(service, lane, true).await?
        {
            let owner = lineage::owner(&snapshot.units, lane);
            if !abandoned(service, owner, &mut silent, at).await {
                held = Some(Held::unsaved(reason));
            }
        }
        if held.is_none() {
            let mut caller = service_caller(service)?;
            let key = RequestKey::generate(now()).map_err(failure)?;
            let key = airship_protocol::ipc::RequestKey {
                random: key.random,
                issued_at: key.issued_at,
            };
            match lifecycle::close(service, &mut caller, lane, &key, Some(&lane.launch_id)).await {
                Ok(()) => {
                    closed.push(lane.name.clone());
                    continue;
                }
                Err(failure) => held = Some(Held::close_failed(&failure.message)),
            }
        }
        if let Some(mut checked) = units::settle::checked(service)? {
            checked.insert(lane.launch_id.clone(), (at, held));
        }
    }
    Ok(closed)
}
