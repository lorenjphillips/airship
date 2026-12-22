use super::*;
use units::lane::{self, Facts, Held};

const QUESTION: &str = "Finished with an unanswered question.";

pub(in crate::service) type Checked = BTreeMap<String, (u64, Option<Held>)>;

pub(in crate::service) fn checked(
    service: &Service,
) -> Result<Option<std::sync::MutexGuard<'_, Checked>>, ErrorRecord> {
    let context = service.units.as_ref();
    context
        .map(|context| context.finished.lock())
        .transpose()
        .map_err(|_| error("internal", "finished lane records unavailable"))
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

pub(in crate::service) async fn question(
    service: &Service,
    unit: &units::Unit,
    askers: &BTreeSet<String>,
) -> Result<Option<Held>, ErrorRecord> {
    if askers.contains(&unit.id) || askers.contains(&unit.name) {
        return Ok(Some(Held::question(QUESTION)));
    }
    if unit.spec.parent.is_some() || unit.spec.runner.is_none() {
        return Ok(None);
    }
    let result = super::super::runners::completion(service, unit).await?;
    Ok(result
        .and_then(|result| airship_framework_default::native::completion_result(&result))
        .filter(|result| result["status"] == "blocked")
        .map(|result| {
            let asked = result["blocked"][0]["question"].as_str();
            Held {
                result: Some(result.clone()),
                ..Held::question(asked.filter(|asked| !asked.is_empty()).unwrap_or(QUESTION))
            }
        }))
}

pub(in crate::service) fn decorate(
    service: &Service,
    unit: &mut Value,
    askers: &BTreeSet<String>,
) -> Result<(), ErrorRecord> {
    let id = unit["unit_id"].as_str().unwrap_or_default();
    let name = unit["name"].as_str().unwrap_or_default();
    let asked = askers.contains(id) || askers.contains(name);
    let held = if unit["phase"] != "stopped" {
        None
    } else if asked {
        Some(Held::question(QUESTION))
    } else {
        checked(service)?.and_then(|checked| checked.get(id)?.1.clone())
    };
    let facts = Facts {
        asked,
        held,
        now: now(),
    };
    lane::decorate(unit, &facts);
    Ok(())
}
