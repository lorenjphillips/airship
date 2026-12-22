use super::*;
use units::lane::{self, Facts};

const FLOOR: Duration = Duration::from_secs(120);
const BATCH: usize = 32;

#[derive(Default)]
pub struct Workspaces {
    checked: Option<std::time::Instant>,
    lanes: BTreeMap<String, (u64, bool)>,
}

fn workspaces(
    service: &Service,
) -> Result<Option<std::sync::MutexGuard<'_, Workspaces>>, ErrorRecord> {
    let context = service.units.as_ref();
    context
        .map(|context| context.workspaces.lock())
        .transpose()
        .map_err(|_| error("internal", "lane workspace records unavailable"))
}

pub(in crate::service) async fn askers(service: &Service) -> Result<BTreeSet<String>, ErrorRecord> {
    let decisions = super::super::delivery::decisions(service).await?;
    let open = ["open", "moving", "delivery_unknown"];
    let open = decisions
        .into_iter()
        .filter(|decision| open.contains(&&*decision.status));
    Ok(open
        .filter_map(|decision| match decision.input.asker {
            Asker::Unit { unit } => Some(unit),
            _ => None,
        })
        .collect())
}

fn facts(service: &Service, unit: &Value, askers: &BTreeSet<String>) -> Result<Facts, ErrorRecord> {
    let id = unit["unit_id"].as_str().unwrap_or_default();
    let name = unit["name"].as_str().unwrap_or_default();
    Ok(Facts {
        asked: askers.contains(id) || askers.contains(name),
        saved: workspaces(service)?
            .is_some_and(|saved| saved.lanes.get(id).is_some_and(|(_, clean)| *clean)),
        now: now(),
        elapsed: airship_engine::awake::elapsed,
    })
}

pub(in crate::service) fn decorate(
    service: &Service,
    unit: &mut Value,
    askers: &BTreeSet<String>,
) -> Result<(), ErrorRecord> {
    lane::decorate(unit, &facts(service, unit, askers)?);
    Ok(())
}

fn due(service: &Service) -> Result<bool, ErrorRecord> {
    Ok(workspaces(service)?.is_some_and(|mut saved| {
        let due = saved.checked.is_none_or(|at| at.elapsed() >= FLOOR);
        if due {
            saved.checked = Some(std::time::Instant::now());
        }
        due
    }))
}

pub(in crate::service) async fn check(service: &Service) -> Result<(), ErrorRecord> {
    if !due(service)? {
        return Ok(());
    }
    let (rows, _) = public_view(service, view(service).await?).await?;
    let askers = askers(service).await?;
    let mut lanes = Vec::new();
    for unit in rows.iter().filter(|unit| unit["role"] == "lane") {
        if lane::settling(unit, &facts(service, unit, &askers)?).is_some()
            && let Some(id) = unit["unit_id"].as_str()
        {
            lanes.push(id.to_owned());
        }
    }
    if let Some(mut saved) = workspaces(service)? {
        saved.lanes.retain(|id, _| lanes.contains(id));
        lanes.sort_by_key(|id| saved.lanes.get(id).map(|(at, _)| *at));
    }
    let snapshot = snapshot(service).await?;
    for id in lanes.into_iter().take(BATCH) {
        let Some(unit) = snapshot.units.iter().find(|unit| unit.id == id) else {
            continue;
        };
        let clean = super::lanes::unsaved(service, unit, true).await?.is_none();
        if let Some(mut saved) = workspaces(service)? {
            saved.lanes.insert(id, (now(), clean));
        }
    }
    Ok(())
}

pub(in crate::service) async fn settled(
    service: &Service,
) -> Result<BTreeMap<String, u64>, ErrorRecord> {
    let (rows, _) = public_view(service, view(service).await?).await?;
    Ok(rows
        .iter()
        .filter_map(|unit| {
            let id = unit["unit_id"].as_str()?;
            Some((id.to_owned(), unit["lane"]["settled"]["at"].as_u64()?))
        })
        .collect())
}
