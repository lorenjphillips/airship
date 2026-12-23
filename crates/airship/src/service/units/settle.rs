use super::*;
use units::lane::{self, Facts, Held};

const QUESTION: &str = "Finished with an unanswered question.";

pub(in crate::service) type Checked = BTreeMap<String, (u64, Option<Held>)>;
pub(in crate::service) type Askers = BTreeMap<String, String>;

pub(in crate::service) fn checked(
    service: &Service,
) -> Result<Option<std::sync::MutexGuard<'_, Checked>>, ErrorRecord> {
    let context = service.units.as_ref();
    context
        .map(|context| context.finished.lock())
        .transpose()
        .map_err(|_| error("internal", "finished lane records unavailable"))
}

pub(in crate::service) async fn finished(
    service: &Service,
    saved: &Snapshot,
    lane: &units::Unit,
) -> Result<bool, ErrorRecord> {
    let failed = lane
        .spec
        .runner
        .as_ref()
        .is_some_and(|r| r.failure.is_some());
    if failed || units::lineage::stop_requested(saved, lane) {
        return Ok(true);
    }
    if units::plain::is_plain(&lane.spec) {
        let Some(context) = &service.units else {
            return Ok(false);
        };
        let (paths, lane) = (context.launcher.paths.clone(), lane.clone());
        let done = tokio::task::spawn_blocking(move || units::plain::result(&paths, &lane)).await;
        return Ok(matches!(done, Ok(Ok(Some(_)))));
    }
    if super::super::runners::completion(service, lane)
        .await?
        .is_some()
    {
        return Ok(true);
    }
    let recorded = super::super::runners::record_published(service, lane).await;
    Ok(recorded.unwrap_or(false))
}

pub(in crate::service) fn interrupted(
    service: &Service,
    lane: &units::Unit,
) -> Result<bool, ErrorRecord> {
    let checked = checked(service)?;
    let held = checked
        .as_ref()
        .and_then(|saved| saved.get(&lane.launch_id));
    Ok(lane.phase == "stopped"
        && held.is_some_and(|(_, held)| {
            held.as_ref()
                .is_some_and(|held| held.reason == "interrupted")
        }))
}

pub(in crate::service) async fn askers(service: &Service) -> Result<Askers, ErrorRecord> {
    let decisions = super::super::delivery::decisions(service).await?;
    let open = ["open", "moving", "delivery_unknown"];
    let open = decisions
        .into_iter()
        .filter(|decision| open.contains(&&*decision.status));
    Ok(open
        .filter_map(|decision| match decision.input.asker {
            Asker::Unit { unit } => Some((unit, decision.input.question)),
            _ => None,
        })
        .collect())
}

pub(in crate::service) async fn question(
    service: &Service,
    unit: &units::Unit,
    askers: &Askers,
) -> Result<Option<Held>, ErrorRecord> {
    if let Some(asked) = askers.get(&unit.id).or_else(|| askers.get(&unit.name)) {
        return Ok(Some(Held::question(asked)));
    }
    if unit.spec.runner.is_none() {
        return Ok(None);
    }
    let state = super::super::session_cmds::state(service, &unit.id).await?;
    if state.reported_launch.as_ref() == Some(&unit.launch_id) {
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
    askers: &Askers,
) -> Result<(), ErrorRecord> {
    let field = |key: &str| unit[key].as_str().unwrap_or_default();
    let asked = askers
        .get(field("unit_id"))
        .or_else(|| askers.get(field("name")));
    let held = if unit["phase"] != "stopped" {
        None
    } else if let Some(asked) = asked {
        Some(Held::question(asked))
    } else {
        let launch = field("launch_id");
        checked(service)?.and_then(|checked| checked.get(launch)?.1.clone())
    };
    let resuming = held.is_none()
        && unit["phase"] == "stopped"
        && super::super::runners::marked(service, field("name"), field("launch_id"));
    let facts = Facts {
        asked: asked.is_some(),
        held,
        resuming,
        now: now(),
    };
    lane::decorate(unit, &facts);
    Ok(())
}
