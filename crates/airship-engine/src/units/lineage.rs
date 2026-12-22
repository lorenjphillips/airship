use super::Unit;
use serde_json::{Value, json};

pub enum Owner<'a> {
    Kept,
    Elsewhere { host: &'a str, unit: &'a str },
    Gone(u64),
}

pub fn owner<'a>(units: &'a [Unit], lane: &'a Unit) -> Owner<'a> {
    let Some(parent) = lane.spec.parent.as_deref() else {
        return Owner::Kept;
    };
    let (host, id) = parent.split_once(':').unwrap_or((&lane.host, parent));
    if host != lane.host {
        return Owner::Elsewhere { host, unit: id };
    }
    let Some(owner) = units.iter().find(|unit| unit.id == id) else {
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
            let parent = unit.spec.parent.as_deref();
            unit.closed.is_none()
                && unit.spec.role == "lane"
                && parent.is_some_and(|parent| {
                    parent == id || parent.split_once(':') == Some((&unit.host, id))
                })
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

pub fn lane_depth(units: &[Unit], parent: Option<&str>) -> u64 {
    let find = |id: &str| units.iter().find(|unit| unit.id == id);
    std::iter::successors(parent.and_then(find), |unit| {
        unit.spec.parent.as_deref().and_then(find)
    })
    .take(64)
    .filter(|unit| unit.spec.role == "lane")
    .count() as u64
}
