use super::*;
use airship_framework_default::native;
use engine_units::{Unit, lineage};
use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
};
use tokio::time::Instant;

const FLOOR: u64 = 60;

#[derive(Default)]
pub(in crate::service) struct Schedule {
    seen: Option<u64>,
    due: Option<Instant>,
}

impl Schedule {
    pub(in crate::service) fn due(&mut self, revision: u64) -> bool {
        if self.due.is_none() && self.seen != Some(revision) {
            self.retry(Some(FLOOR));
        }
        if self.due.is_none_or(|due| Instant::now() < due) {
            return false;
        }
        self.due = None;
        self.seen = Some(revision);
        true
    }

    pub(in crate::service) fn retry(&mut self, seconds: Option<u64>) {
        self.due = seconds.map(|wait| Instant::now() + Duration::from_secs(wait.clamp(1, FLOOR)));
    }
}

pub(super) fn sooner(first: Option<u64>, second: Option<u64>) -> Option<u64> {
    first.into_iter().chain(second).min()
}

pub(super) fn held(last: u64, gap: u64) -> u64 {
    if last == 0 {
        return 0;
    }
    last.saturating_add(gap).saturating_sub(now())
}

pub(in crate::service) async fn pass(service: &Service) -> Option<u64> {
    let mut cursor = service.tick_gate.lock().await;
    if service
        .maintenance
        .load(std::sync::atomic::Ordering::Acquire)
    {
        return Some(FLOOR);
    }
    let scope = super::framework_jobs::Scope::Completions;
    let mut actions = Vec::new();
    boxed(|| framework_pass(service, scope, &mut actions, &mut cursor))
        .await
        .unwrap_or(Some(FLOOR))
}

fn settling(
    service: &Service,
    units: &[Unit],
    owners: &BTreeSet<&str>,
) -> Result<bool, ErrorRecord> {
    let Some(checked) = units::settle::checked(service)? else {
        return Ok(false);
    };
    Ok(lineage::reportable(units, owners)
        .iter()
        .any(|lane| lane.phase == "stopped" && !checked.contains_key(&lane.launch_id)))
}

pub(super) async fn local(
    service: &Service,
    units: &[Unit],
    eligible: &[&Unit],
    held: impl Fn(&Unit) -> u64,
) -> Result<(Value, Option<u64>), ErrorRecord> {
    let owners = eligible.iter().map(|unit| unit.id.as_str()).collect();
    let mut retry = settling(service, units, &owners)?.then_some(FLOOR);
    let rows = completion_rows(service, units, &owners, false).await?;
    let mut recipients = Vec::new();
    for unit in eligible {
        if !rows.iter().any(|lane| lane["parent"] == unit.id) {
            continue;
        }
        let wait = held(unit);
        if wait == 0 {
            recipients.push(json!({"unit_id":unit.id,"name":unit.name,"role":unit.spec.role}));
        }
        retry = sooner(retry, Some(if wait == 0 { FLOOR } else { wait }));
    }
    let input = json!({"units":recipients,"all":{"hosts":[{"id":service.host,"units":rows}]}});
    Ok((input, retry))
}

#[cfg(test)]
pub(in crate::service) async fn completion_input(
    service: &Service,
    units: &[Unit],
    owners: &[&Unit],
) -> Result<Value, ErrorRecord> {
    Ok(local(service, units, owners, |_| 0).await?.0)
}

async fn completion_rows(
    service: &Service,
    units: &[Unit],
    owners: &BTreeSet<&str>,
    forwarded: bool,
) -> Result<Vec<Value>, ErrorRecord> {
    let mut rows = vec![];
    let mut found = BTreeMap::<_, usize>::new();
    let mut lanes = lineage::reportable(units, owners).into_iter();
    loop {
        let chunk = lanes
            .by_ref()
            .filter(|lane| {
                found
                    .get(&lane.spec.parent)
                    .is_none_or(|count| *count <= native::COMPLETION_BATCH)
            })
            .take(8)
            .collect::<Vec<_>>();
        if chunk.is_empty() {
            return Ok(rows);
        }
        let request = Request::Completions {
            units: chunk.iter().map(|lane| lane.id.clone()).collect(),
            forwarded,
        };
        let Reply::Completions(results) = session_ops::request(&service.writer, request)
            .await
            .map_err(failure)?
        else {
            return Err(error("internal", "missing completion batch"));
        };
        for lane in chunk {
            let Some(saved) = results.get(&lane.launch_id) else {
                continue;
            };
            let plain;
            let result = if engine_units::plain::is_plain(&lane.spec) {
                let Some(context) = &service.units else {
                    continue;
                };
                let paths = context.launcher.paths.clone();
                let unit = lane.clone();
                let Ok(Ok(Some(done))) =
                    tokio::task::spawn_blocking(move || engine_units::plain::result(&paths, &unit))
                        .await
                else {
                    continue;
                };
                plain = engine_units::plain::outcome(&done);
                &plain
            } else {
                saved
            };
            let result = if units::settle::interrupted(service, lane)? {
                json!({"status":"interrupted","summary":engine_units::lane::INTERRUPTED})
            } else if let Some(result) = native::completion_result(result) {
                result
            } else {
                continue;
            };
            let task = lane
                .spec
                .runner
                .as_ref()
                .map(|runner| {
                    ["role", "ref"]
                        .map(|key| runner.specification[key].as_str().unwrap_or_default())
                        .into_iter()
                        .filter(|part| !part.is_empty())
                        .collect::<Vec<_>>()
                        .join(" ")
                        .chars()
                        .take(256)
                        .collect::<String>()
                })
                .unwrap_or_default();
            *found.entry(&lane.spec.parent).or_default() += 1;
            rows.push(json!({
                "task":task,"unit_id":lane.id,"launch_id":lane.launch_id,"name":lane.name,
                "parent":lane.spec.parent,"role":lane.spec.role,"result":result
            }));
        }
    }
}

pub(in crate::service) async fn forward(
    service: &Service,
    units: &[Unit],
    cursor: &mut usize,
    actions: &mut Vec<Value>,
) -> Result<Option<u64>, ErrorRecord> {
    let mut routes = BTreeMap::new();
    for lane in units {
        if let Some(parent) = lane.spec.parent.as_deref()
            && let lineage::Owner::Elsewhere { host, unit } = lineage::owner(units, lane)
        {
            routes.insert(parent, (host, unit));
        }
    }
    let owners = routes.keys().copied().collect();
    let mut retry = settling(service, units, &owners)?.then_some(FLOOR);
    let rows = completion_rows(service, units, &owners, true).await?;
    let mut batches = BTreeMap::<_, Vec<Value>>::new();
    for row in rows {
        if let Some(route) = row["parent"].as_str().and_then(|parent| routes.get(parent)) {
            let batch = batches.entry(*route).or_default();
            if batch.len() < native::COMPLETION_BATCH {
                batch.push(row);
            } else {
                retry = Some(FLOOR);
            }
        }
    }
    let mut batches = batches.into_iter().collect::<Vec<_>>();
    if batches.is_empty() {
        return Ok(retry);
    }
    let offset = *cursor % batches.len();
    batches.rotate_left(offset);
    *cursor = (offset + 8) % batches.len();
    let attempt = Duration::from_secs(5) / batches.len().div_ceil(8) as u32;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    for chunk in batches.chunks(8) {
        let mut pending = Vec::new();
        for ((host, owner), rows) in chunk {
            pending.push(Box::pin(async move {
                let request = async {
                    let mut caller = service_caller(service)?;
                    let invocation = units::lanes::targeting(CommandId::InternalLaneDone, owner);
                    super::super::config::remote(
                        service,
                        &mut caller,
                        invocation,
                        host,
                        Some(json!(rows).to_string()),
                    )
                    .await
                };
                let until = deadline.min(tokio::time::Instant::now() + attempt);
                let response = tokio::time::timeout_at(until, request).await;
                (host, rows, response)
            }));
        }
        while !pending.is_empty() {
            let (index, (host, rows, response)) = std::future::poll_fn(|context| {
                for (index, request) in pending.iter_mut().enumerate() {
                    if let std::task::Poll::Ready(result) = request.as_mut().poll(context) {
                        return std::task::Poll::Ready((index, result));
                    }
                }
                std::task::Poll::Pending
            })
            .await;
            drop(pending.swap_remove(index));
            let accepted = match response {
                Ok(Ok(value)) => value,
                response => {
                    let failure = response.ok().and_then(Result::err);
                    if failure
                        .as_ref()
                        .is_none_or(|failure| failure.code != "unit_not_found")
                    {
                        retry = sooner(retry, Some(FLOOR));
                    }
                    actions.push(json!({"step":"framework","check":"lane-done","host":host,
                    "result":"deferred","error":failure}));
                    continue;
                }
            };
            retry = sooner(retry, accepted["retry_after_s"].as_u64());
            let receipts: Vec<(String, String)> =
                serde_json::from_value(accepted["completions"].clone()).unwrap_or_default();
            let receipts = receipts
                .into_iter()
                .filter(|(id, launch)| {
                    rows.iter()
                        .any(|row| row["unit_id"] == *id && row["launch_id"] == *launch)
                })
                .collect();
            session_ops::request(&service.writer, Request::Reported(receipts))
                .await
                .map_err(failure)?;
        }
    }
    Ok(retry)
}

pub(in crate::service) async fn receive(
    service: &Service,
    caller: &VerifiedCaller,
    invocation: &Invocation,
    input: Option<&str>,
) -> DispatchResult {
    let Principal::External { origin_host, .. } = caller.principal() else {
        return Err(error(
            "operator_only",
            "lane completion requires a host service",
        ));
    };
    if !matches!(
        caller.verification_evidence(),
        identity::VerificationEvidence::Delegated(_)
    ) {
        return Err(error(
            "delegation_invalid",
            "lane completion requires an authenticated peer",
        ));
    }
    let input = input
        .filter(|input| input.len() <= 256 * 1024)
        .ok_or_else(|| error("bad_args", "bounded completion input required"))?;
    let rows: Vec<Value> =
        serde_json::from_str(input).map_err(|_| error("bad_args", "invalid completion input"))?;
    if rows.len() > 128 {
        return Err(error("bad_args", "completion batch exceeds 128 lanes"));
    }
    let saved = units::snapshot(service).await?;
    let target = text(invocation, "target");
    let owner = saved
        .units
        .iter()
        .find(|unit| unit.id == target && unit.closed.is_none())
        .ok_or_else(|| error("unit_not_found", "completion owner is not open here"))?;
    let state = state(service, &owner.id).await?;
    let mut acknowledged = Vec::<(String, String)>::new();
    let mut pending = Vec::new();
    for row in rows {
        let id = row["unit_id"].as_str().unwrap_or_default();
        let launch = row["launch_id"].as_str().unwrap_or_default();
        if id.is_empty()
            || id.len() > 128
            || id.contains(':')
            || launch.len() != 32
            || !launch.bytes().all(|c| c.is_ascii_hexdigit())
            || row["parent"].as_str().map(lineage::unit_id) != Some(&owner.id)
        {
            return Err(error("bad_args", "invalid completion identity"));
        }
        if state.remote_reported.contains(&format!("{id}:{launch}")) {
            acknowledged.push((id.into(), launch.into()));
            continue;
        }
        let result = if row["result"]["status"] == "interrupted" {
            json!({"status":"interrupted","summary":engine_units::lane::INTERRUPTED})
        } else {
            native::completion_result(&row["result"])
                .ok_or_else(|| error("bad_args", "invalid completion result"))?
        };
        let name = row["name"].as_str().unwrap_or_default();
        let name: String = name.chars().filter(|c| !c.is_control()).take(128).collect();
        pending.push(
            json!({"unit_id":format!("{origin_host}:{id}"),"launch_id":launch,
            "parent":owner.id,"role":"lane","task":row["task"],"name":name,"result":result}),
        );
    }
    if pending.is_empty() {
        return Ok((json!({"completions":acknowledged}), None));
    }
    let framework = load_framework(service, None)?;
    let check = framework.document["ticks"]["checks"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|check| check["enabled"] != false && native::completion_check(check));
    let Some(check) = check else {
        return Ok((json!({"completions":acknowledged}), None));
    };
    let role = owner
        .spec
        .runner
        .as_ref()
        .and_then(|r| r.specification["role"].as_str())
        .unwrap_or(&owner.spec.role);
    if owner.spec.role != "orchestrator"
        || state.disabled
        || !airship_engine::tick::framework::applies(&check["applies_to"], role, &owner.spec.role)
    {
        return Ok((json!({"completions":acknowledged}), None));
    }
    let gap = native::completion_gap(&framework.document);
    let wait = held(state.framework_sent_at, gap);
    if state.refresh.is_some() || wait > 0 {
        let wait = if wait > 0 { wait } else { FLOOR };
        return Ok((
            json!({"completions":acknowledged,"retry_after_s":wait}),
            None,
        ));
    }
    let (body, receipts) = native::completion_message(&pending.iter().collect::<Vec<_>>());
    let time = super::framework_jobs::message_time(service).await;
    let Some(message) = airship_engine::tick::framework::message(&body, &time, "lane-done") else {
        return Ok((json!({"completions":acknowledged}), None));
    };
    let send = airship_engine::delivery::FrameworkMessage {
        check: "lane-done".into(),
        min_gap: gap,
        completions: receipts.clone(),
        nudge: None,
        finding: None,
    };
    let admitted = super::framework_jobs::send_framework(service, owner, &message, send)
        .await
        .ok()
        .and_then(|(_, receipt)| receipt);
    if admitted.is_none() {
        return Ok((
            json!({"completions":acknowledged,"retry_after_s":FLOOR}),
            None,
        ));
    }
    acknowledged.extend(
        receipts
            .into_iter()
            .map(|(id, launch)| (lineage::unit_id(&id).into(), launch)),
    );
    Ok((json!({"completions":acknowledged}), admitted))
}
