use super::*;
use engine_units::lineage::{self, Owner};
use std::collections::BTreeSet;

const GRACE: u64 = 3600;
const TURN: u64 = 600;
const BATCH: usize = 64;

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

pub(crate) async fn sweep(service: &Service, at: u64) -> Result<Vec<String>, ErrorRecord> {
    let snapshot = units::snapshot(service).await?;
    let settled = units::settle::settled(service).await?;
    let mut lanes = Vec::new();
    for lane in snapshot.units.iter().filter(|unit| {
        unit.closed.is_none()
            && unit.phase == "stopped"
            && unit.spec.role == "lane"
            && !unit.spec.capabilities.contains("restart")
    }) {
        match lineage::owner(&snapshot.units, lane) {
            Owner::Gone(closed) => lanes.push((lane, Ok(closed))),
            _ if let Some(at) = settled.get(&lane.id) => lanes.push((lane, Ok(*at))),
            Owner::Elsewhere { host, unit } => lanes.push((lane, Err((host, unit)))),
            _ => {}
        }
    }
    let turn = usize::try_from(at / TURN).unwrap_or_default() * BATCH;
    let start = turn % lanes.len().max(1);
    lanes.rotate_left(start);
    let mut silent = BTreeSet::new();
    let mut reaped = Vec::new();
    for (lane, owner) in lanes.into_iter().take(BATCH) {
        let closed = match owner {
            Ok(closed) => Some(closed),
            Err((host, _)) if silent.contains(host) => None,
            Err((host, unit)) => {
                let answer = closed_elsewhere(service, host, unit).await;
                if answer.is_none() {
                    silent.insert(host);
                }
                answer.flatten()
            }
        };
        if closed.is_none_or(|closed| at < closed.saturating_add(GRACE))
            || units::lanes::unsaved(service, lane, true).await?.is_some()
        {
            continue;
        }
        let mut caller = service_caller(service)?;
        let key = RequestKey::generate(now()).map_err(failure)?;
        let key = airship_protocol::ipc::RequestKey {
            random: key.random,
            issued_at: key.issued_at,
        };
        let closed = lifecycle::close(service, &mut caller, lane, &key).await;
        if closed.is_ok() {
            reaped.push(lane.name.clone());
        }
    }
    Ok(reaped)
}
