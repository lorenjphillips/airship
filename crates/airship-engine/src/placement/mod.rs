use crate::host::metrics::Metrics;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Capacity {
    pub slots: u64,
    pub used: u64,
    pub reserved: u64,
    pub heavy_slots: u64,
    pub heavy_used: u64,
    pub accepts: BTreeSet<String>,
    pub tags: BTreeSet<String>,
    pub min_free_pct: f64,
    pub min_disk_gb: f64,
}

impl Capacity {
    pub fn available(&self) -> u64 {
        self.slots
            .saturating_sub(self.used.saturating_add(self.reserved))
    }
}

#[derive(Clone, Debug, Default)]
pub struct Requirements {
    pub role: String,
    pub weight: Option<String>,
    pub tags: BTreeSet<String>,
    pub excluded_tags: BTreeSet<String>,
    pub prefer: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Candidate {
    pub host: String,
    pub capacity: Option<Capacity>,
    pub metrics: Metrics,
    pub reasons: Vec<String>,
}

fn known(value: Option<f64>) -> Option<f64> {
    value.filter(|value| value.is_finite() && *value >= 0.0)
}

pub fn assess(candidate: &Candidate, request: &Requirements) -> Vec<String> {
    let mut reasons = candidate.reasons.clone();
    let Some(capacity) = &candidate.capacity else {
        if reasons.is_empty() {
            reasons.push("capacity unavailable".into());
        }
        return reasons;
    };
    if !capacity.accepts.contains(&request.role) {
        reasons.push(format!("role {} not accepted", request.role));
    }
    if capacity.available() == 0 {
        reasons.push("no free slots".into());
    }
    if request.weight.as_deref() == Some("heavy") && capacity.heavy_used >= capacity.heavy_slots {
        reasons.push("no heavy slots".into());
    }
    for tag in request.tags.difference(&capacity.tags) {
        reasons.push(format!("missing tag: {tag}"));
    }
    for tag in request.excluded_tags.intersection(&capacity.tags) {
        reasons.push(format!("excluded host tag: {tag}"));
    }
    match known(candidate.metrics.mem_free_pct).filter(|value| *value <= 100.0) {
        Some(value) if value >= capacity.min_free_pct => {}
        Some(_) => reasons.push("free memory below minimum".into()),
        None => reasons.push("free memory unknown".into()),
    }
    match known(candidate.metrics.disk_free_gb) {
        Some(value) if value >= capacity.min_disk_gb.max(5.0) => {}
        Some(_) => reasons.push("free disk below minimum".into()),
        None => reasons.push("free disk unknown".into()),
    }
    reasons
}

pub fn select(
    candidates: &[Candidate],
    request: &Requirements,
) -> Result<String, BTreeMap<String, Vec<String>>> {
    let mut reasons = BTreeMap::new();
    let mut eligible = Vec::new();
    for candidate in candidates {
        let why = assess(candidate, request);
        if why.is_empty() {
            eligible.push(candidate);
        }
        reasons.insert(candidate.host.clone(), why);
    }
    eligible.sort_by(|left, right| {
        let preference = |host: &str| {
            request
                .prefer
                .iter()
                .position(|value| value == host)
                .unwrap_or(usize::MAX)
        };
        preference(&left.host)
            .cmp(&preference(&right.host))
            .then_with(|| {
                right
                    .capacity
                    .as_ref()
                    .map(Capacity::available)
                    .cmp(&left.capacity.as_ref().map(Capacity::available))
            })
            .then_with(|| {
                right
                    .metrics
                    .mem_free_pct
                    .unwrap_or_default()
                    .total_cmp(&left.metrics.mem_free_pct.unwrap_or_default())
            })
            .then_with(|| left.host.cmp(&right.host))
    });
    eligible
        .first()
        .map(|candidate| candidate.host.clone())
        .ok_or(reasons)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(name: &str) -> Candidate {
        Candidate {
            host: name.into(),
            capacity: Some(Capacity {
                slots: 2,
                used: 0,
                reserved: 0,
                heavy_slots: 1,
                heavy_used: 0,
                accepts: BTreeSet::from(["sample".into()]),
                tags: BTreeSet::new(),
                min_free_pct: 10.0,
                min_disk_gb: 5.0,
            }),
            metrics: Metrics {
                mem_free_pct: Some(40.0),
                disk_free_gb: Some(100.0),
                ..Metrics::default()
            },
            reasons: Vec::new(),
        }
    }

    #[test]
    fn capacity_tags_thresholds_and_unknown_metrics_fail_closed() {
        let mut candidate = host("box-a");
        let request = Requirements {
            role: "sample".into(),
            weight: Some("heavy".into()),
            tags: BTreeSet::from(["compute".into()]),
            excluded_tags: BTreeSet::from(["reserved".into()]),
            ..Requirements::default()
        };
        if let Some(capacity) = &mut candidate.capacity {
            capacity.reserved = 2;
            capacity.heavy_slots = 0;
            capacity.tags.insert("reserved".into());
            capacity.min_disk_gb = 0.0;
        }
        candidate.metrics.disk_free_gb = Some(4.99);
        candidate.metrics.mem_free_pct = None;
        let reasons = assess(&candidate, &request);
        for reason in [
            "no free slots",
            "no heavy slots",
            "missing tag: compute",
            "excluded host tag: reserved",
            "free memory unknown",
            "free disk below minimum",
        ] {
            assert!(reasons.iter().any(|value| value == reason), "{reason}");
        }
    }

    #[test]
    fn deterministic_order_and_preferences() {
        let request = Requirements {
            role: "sample".into(),
            ..Requirements::default()
        };
        let a = host("box-a");
        let b = host("box-b");
        assert_eq!(
            select(&[b.clone(), a.clone()], &request),
            Ok("box-a".into())
        );
        let preferred = Requirements {
            prefer: vec!["box-b".into()],
            ..request.clone()
        };
        assert_eq!(
            select(&[a.clone(), b.clone()], &preferred),
            Ok("box-b".into())
        );
        let mut full = a;
        if let Some(capacity) = &mut full.capacity {
            capacity.used = 2;
        }
        assert_eq!(select(&[full, b], &request), Ok("box-b".into()));
    }

    #[test]
    fn boundaries_are_inclusive_and_refusals_explain_every_host() {
        let mut candidate = host("box-a");
        candidate.metrics.mem_free_pct = Some(10.0);
        candidate.metrics.disk_free_gb = Some(5.0);
        let request = Requirements {
            role: "sample".into(),
            ..Requirements::default()
        };
        assert!(assess(&candidate, &request).is_empty());
        candidate.metrics.mem_free_pct = Some(9.9);
        let offline = Candidate {
            host: "box-b".into(),
            capacity: None,
            metrics: Metrics::default(),
            reasons: vec!["unreachable".into()],
        };
        let result = select(&[candidate, offline], &request);
        assert!(
            result.is_err_and(|reasons| reasons.len() == 2 && reasons["box-b"] == ["unreachable"])
        );
    }
}
