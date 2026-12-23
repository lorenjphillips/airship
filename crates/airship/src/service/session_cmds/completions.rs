use super::*;
use airship_framework_default::native;
use engine_units::{Unit, lineage};
use std::{collections::BTreeMap, future::Future};

pub(in crate::service) async fn forward(
    service: &Service,
    units: &[Unit],
    cursor: &mut (usize, usize),
    actions: &mut Vec<Value>,
) -> Result<(), ErrorRecord> {
    let mut routes = BTreeMap::new();
    for lane in units {
        if let Some(parent) = lane.spec.parent.as_deref()
            && let lineage::Owner::Elsewhere { host, unit } = lineage::owner(units, lane)
        {
            routes.insert(parent, (host, unit));
        }
    }
    let owners = routes.keys().copied().collect();
    let rows = super::framework_jobs::completion_rows(service, units, &owners, &mut cursor.0, true)
        .await?;
    let mut batches = BTreeMap::<_, Vec<Value>>::new();
    for row in rows {
        if let Some(route) = row["parent"].as_str().and_then(|parent| routes.get(parent)) {
            let batch = batches.entry(*route).or_default();
            if batch.len() < native::COMPLETION_BATCH {
                batch.push(row);
            }
        }
    }
    let mut batches = batches.into_iter().collect::<Vec<_>>();
    if batches.is_empty() {
        return Ok(());
    }
    let offset = cursor.1 % batches.len();
    batches.rotate_left(offset);
    cursor.1 = (offset + 8) % batches.len();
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
                    actions.push(json!({"step":"framework","check":"lane-done","host":host,
                    "result":"deferred","error":response.ok().and_then(Result::err)}));
                    continue;
                }
            };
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
    Ok(())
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
    let min_gap = framework.document["ticks"]["min_gap_minutes"]
        .as_u64()
        .unwrap_or(20)
        .saturating_mul(60);
    if owner.spec.role != "orchestrator"
        || state.disabled
        || state.refresh.is_some()
        || !airship_engine::tick::framework::applies(&check["applies_to"], role, &owner.spec.role)
        || state.framework_sent_at != 0 && now() < state.framework_sent_at.saturating_add(min_gap)
        || !delivery::gate(service, owner)
            .await
            .is_ok_and(|(reason, _)| reason.is_empty())
    {
        return Ok((json!({"completions":acknowledged}), None));
    }
    let (body, receipts) = native::completion_message(&pending.iter().collect::<Vec<_>>());
    let time = super::framework_jobs::message_time(service).await;
    let Some(message) = airship_engine::tick::framework::message(&body, &time, "lane-done") else {
        return Ok((json!({"completions":acknowledged}), None));
    };
    let mut admitted = None;
    let mut caller = service_caller(service)?;
    let mut send = send_invocation(owner, &message, false);
    send.arguments
        .insert("launch_id".into(), json!(owner.launch_id));
    send.arguments.insert(
        "conversation_revision".into(),
        json!(owner.conversation_revision.to_string()),
    );
    let key = RequestKey::generate(now()).map_err(storage_error)?;
    let result = delivery::dispatch_with_framework(
        service,
        &mut caller,
        &send,
        Some(airship_protocol::ipc::RequestKey {
            random: key.random,
            issued_at: key.issued_at,
        }),
        Some(airship_engine::delivery::FrameworkMessage {
            check: "lane-done".into(),
            min_gap,
            completions: receipts.clone(),
            nudge: None,
            finding: None,
        }),
    )
    .await;
    if let Ok((_, Some(mut receipt))) = result {
        receipt.delivery_async = true;
        admitted = Some(receipt);
        acknowledged.extend(
            receipts
                .into_iter()
                .map(|(id, launch)| (lineage::unit_id(&id).into(), launch)),
        );
    }
    Ok((json!({"completions":acknowledged}), admitted))
}
