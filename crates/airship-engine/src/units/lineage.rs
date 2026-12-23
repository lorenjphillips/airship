use super::{Snapshot, Unit};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const REPORTABLE: usize = 128;

pub fn reportable<'a>(units: &'a [Unit], owners: &BTreeSet<&str>) -> Vec<&'a Unit> {
    let mut lanes: Vec<_> = units.iter().collect();
    lanes.retain(|unit| {
        let owner = unit.spec.parent.as_deref();
        unit.spec.role == "lane"
            && unit.spec.runner.is_some()
            && unit.phase != "stop_intent"
            && super::move_hooks::moved_to(unit).is_none()
            && owner.is_some_and(|owner| owners.contains(owner))
    });
    lanes.sort_by_key(|unit| std::cmp::Reverse(unit.closed.unwrap_or(u64::MAX)));
    let mut closed = BTreeMap::new();
    lanes.retain(|unit| {
        let count = closed.entry(&unit.spec.parent).or_insert(0);
        *count += usize::from(unit.closed.is_some());
        unit.closed.is_none() || *count <= REPORTABLE
    });
    lanes
}

pub enum Owner<'a> {
    Kept,
    Elsewhere { host: &'a str, unit: &'a str },
    Gone(u64),
}

pub fn unit_id(owner: &str) -> &str {
    owner.split_once(':').map_or(owner, |(_, id)| id)
}

pub fn owner<'a>(units: &'a [Unit], lane: &'a Unit) -> Owner<'a> {
    let Some(parent) = lane.spec.parent.as_deref() else {
        return Owner::Kept;
    };
    let (host, id) = parent.split_once(':').unwrap_or((&lane.host, parent));
    let Some(owner) = units.iter().find(|unit| unit.id == id) else {
        if host != lane.host {
            return Owner::Elsewhere { host, unit: id };
        }
        return Owner::Kept;
    };
    match (owner.closed, super::move_hooks::moved_to(owner)) {
        (Some(_), Some(host)) => Owner::Elsewhere { host, unit: id },
        (Some(closed), None) => Owner::Gone(closed),
        (None, _) => Owner::Kept,
    }
}

pub fn closed_record(units: &[Unit], id: &str) -> Value {
    let moved = super::move_hooks::moved_to;
    let unit = units
        .iter()
        .find(|unit| unit.id == id && unit.closed.is_some());
    unit.map_or(
        Value::Null,
        |unit| json!({"closed":unit.closed,"moved_to":moved(unit)}),
    )
}

pub fn lanes<'a>(units: &'a [Unit], owner: &str) -> Vec<&'a Unit> {
    let mut found: Vec<&Unit> = Vec::new();
    let mut next = vec![owner];
    while let Some(id) = next.pop() {
        for lane in units.iter().filter(|unit| {
            unit.closed.is_none()
                && unit.spec.role == "lane"
                && unit.spec.parent.as_deref().map(unit_id) == Some(id)
        }) {
            if lane.id != owner && !found.iter().any(|saved| saved.id == lane.id) {
                next.push(&lane.id);
                found.push(lane);
            }
        }
    }
    found
}

pub fn running<'a>(units: &'a [Unit], owner: &str) -> Vec<&'a Unit> {
    let mut lanes = lanes(units, owner);
    lanes.retain(|lane| lane.phase != "stopped");
    lanes
}

pub fn stopped(units: &[Unit]) -> Vec<&Unit> {
    let mut lanes: Vec<_> = units.iter().collect();
    lanes.retain(|unit| {
        unit.closed.is_none() && unit.phase == "stopped" && unit.spec.role == "lane"
    });
    lanes
}

pub fn stop_requested(saved: &Snapshot, unit: &Unit) -> bool {
    let mut jobs = saved.jobs.iter();
    jobs.any(|job| job.operation == unit.operation_id && job.command == "stop")
}

pub fn lane_depth(units: &[Unit], parent: Option<&str>) -> u64 {
    let find = |id: &str| units.iter().find(|unit| unit.id == id);
    std::iter::successors(parent.map(unit_id).and_then(find), |unit| {
        unit.spec.parent.as_deref().map(unit_id).and_then(find)
    })
    .take(64)
    .filter(|unit| unit.spec.role == "lane")
    .count() as u64
}
