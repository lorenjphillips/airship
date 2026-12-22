use super::*;
use std::collections::BTreeSet;

pub fn public_decision(decision: &Decision) -> Value {
    airship_engine::delivery::decision_public(decision, now(), None)
}

pub(super) fn public_operation(operation: Operation) -> Result<Value, ErrorRecord> {
    let stored = operation
        .result
        .as_deref()
        .map(serde_json::from_str::<Value>)
        .transpose()
        .map_err(|failure| error("internal", failure.to_string()))?;
    let (command, result) = match stored {
        Some(value) if value.get("command").and_then(Value::as_str) == Some("service stop") => {
            let receipt: storage::StopReceipt = serde_json::from_value(value)
                .map_err(|failure| error("internal", failure.to_string()))?;
            ("service stop", Some(receipt.result))
        }
        Some(value)
            if value
                .get("command")
                .and_then(Value::as_str)
                .is_some_and(|command| {
                    [
                        "config set",
                        "config unset",
                        "config push",
                        "host add",
                        "host set",
                        "host rm",
                    ]
                    .contains(&command)
                }) =>
        {
            return Ok(
                json!({"id":operation.id,"command":value["command"],"phase":operation.phase,"outcome":operation.outcome,"result":value["result"],"created_at":operation.created_at,"updated_at":operation.updated_at}),
            );
        }
        Some(value)
            if value
                .get("command")
                .and_then(Value::as_str)
                .is_some_and(|command| {
                    [
                        "adopt",
                        "start",
                        "stop",
                        "restart",
                        "close",
                        "rename",
                        "auto",
                        "release",
                        "history forget",
                        "refresh",
                        "_rehydrate",
                    ]
                    .contains(&command)
                }) =>
        {
            let command = value["command"].as_str().unwrap_or("start").to_owned();
            return Ok(
                json!({"id":operation.id,"command":command,"phase":operation.phase,"outcome":operation.outcome,"result":value["result"],"error":value["error"],"created_at":operation.created_at,"updated_at":operation.updated_at}),
            );
        }
        Some(value)
            if value.get("decision").is_some()
                || value.get("unit").is_some()
                || value.get("answered").is_some() =>
        {
            return Ok(
                json!({"id":operation.id,"phase":operation.phase,"outcome":operation.outcome,"result":value,"created_at":operation.created_at,"updated_at":operation.updated_at}),
            );
        }
        Some(value) => match serde_json::from_value::<storage::CommitReceipt>(value.clone()) {
            Ok(receipt) => (
                "ask",
                Some(json!({"decision": public_decision(&receipt.result)})),
            ),
            Err(_) => {
                return Ok(
                    json!({"id":operation.id,"command":value["command"],"phase":operation.phase,"outcome":operation.outcome,"result":value.get("result").cloned().unwrap_or(Value::Null),"error":value["error"],"created_at":operation.created_at,"updated_at":operation.updated_at}),
                );
            }
        },
        None => ("ask", None),
    };
    Ok(
        json!({"id": operation.id, "command": command, "phase": operation.phase, "outcome": operation.outcome, "result": result, "created_at": operation.created_at, "updated_at": operation.updated_at}),
    )
}

pub fn empty_host(host: &str, decisions: Vec<Value>, brief: bool) -> Value {
    let mut data = json!({"id": host, "title_settings_supported":true, "reachable": true, "capacity": {"slots": 0, "used": 0, "available": 0}, "metrics": {}});
    if !brief {
        data["units"] = json!([]);
        data["decisions"] = json!(decisions);
    }
    data
}

const STATUS_BYTES: usize = 256 * 1024;
const OMIT_STEP: usize = 16;

fn encoded_len(value: &Value) -> Result<usize, ErrorRecord> {
    serde_json::to_vec(value)
        .map(|bytes| bytes.len())
        .map_err(|failure| error("internal", failure.to_string()))
}

fn stopped(unit: &Value) -> bool {
    matches!(
        unit["activity"].as_str(),
        Some("stopped" | "done" | "failed")
    ) && (matches!(unit["phase"].as_str(), Some("stopped" | "closed"))
        || !unit["finished"].is_null())
}

fn hidden(unit: &Value) -> bool {
    let moving = unit["move"]["state"].as_str();
    (unit["phase"] == "stopped" || stopped(unit))
        && unit["lane"]["held"].is_null()
        && matches!(moving, None | Some("done" | "rolled_back"))
}

pub(super) fn drop_finished_lanes(units: &mut Vec<Value>) {
    units.retain(|unit| !reapable(unit) || !hidden(unit));
}

pub(super) fn count_stopped(units: &[Value]) -> Value {
    let mut counts = std::collections::BTreeMap::new();
    for unit in units.iter().filter(|unit| hidden(unit)) {
        let field = |key: &str| unit[key].as_str().unwrap_or_default();
        let key = (field("host"), field("owner"), field("role"));
        *counts.entry(key).or_insert(0u64) += 1;
    }
    let rows = counts.into_iter();
    rows.map(|((h, o, r), n)| json!({"host":h,"owner":o,"role":r,"count":n}))
        .collect()
}

pub(super) fn hide_stopped(data: &mut Value) {
    let Some(data) = data.as_object_mut() else {
        return;
    };
    data.remove("stopped_omitted");
    if let Some(units) = data.get_mut("units").and_then(Value::as_array_mut) {
        units.retain(|unit| !hidden(unit));
    }
}

pub(super) fn shape_status(host: &mut Value, invocation: &Invocation) {
    if !flag(invocation, "all") {
        hide_stopped(host);
    }
    if flag(invocation, "no_history")
        && let Some(rows) = host.as_object_mut().and_then(|host| host.remove("history"))
    {
        host["history_count"] = json!(rows.as_array().map_or(0, Vec::len));
    }
}

fn reapable(unit: &Value) -> bool {
    unit["role"] == "lane" && unit["caps"]["restart"] != true
}

fn ended_at(unit: &Value) -> f64 {
    ["finished", "since", "started"]
        .iter()
        .find_map(|field| unit[*field].as_f64())
        .unwrap_or_default()
}

fn omit_stopped(data: &mut Value, excess: usize) -> Result<(), ErrorRecord> {
    let already = data["stopped_omitted"]
        .as_u64()
        .and_then(|count| usize::try_from(count).ok())
        .unwrap_or(0);
    let Some(units) = data["units"].as_array_mut() else {
        return Ok(());
    };
    let mut oldest: Vec<usize> = (0..units.len())
        .filter(|index| stopped(&units[*index]))
        .collect();
    oldest.sort_by(|a, b| {
        let (a, b) = (&units[*a], &units[*b]);
        let held = |unit: &Value| !unit["lane"]["held"].is_null();
        held(a)
            .cmp(&held(b))
            .then(reapable(b).cmp(&reapable(a)))
            .then(ended_at(a).total_cmp(&ended_at(b)))
    });
    let target = excess + format!(",\"stopped_omitted\":{}", u64::MAX).len();
    let mut freed = 0;
    let mut needed = 0;
    for index in &oldest {
        if freed >= target {
            break;
        }
        freed += encoded_len(&units[*index])? + 1;
        needed += 1;
    }
    let count = (already + needed).next_multiple_of(OMIT_STEP) - already;
    let omitted: BTreeSet<usize> = oldest.into_iter().take(count).collect();
    if omitted.is_empty() {
        return Ok(());
    }
    let mut index = 0;
    units.retain(|_| {
        index += 1;
        !omitted.contains(&(index - 1))
    });
    data["stopped_omitted"] = json!(already + omitted.len());
    Ok(())
}

fn trim_live(data: &mut Value, excess: usize) -> Result<(), ErrorRecord> {
    let Some(units) = data["units"].as_array_mut() else {
        return Ok(());
    };
    let mut fields = Vec::new();
    let marker = r#","fields_omitted":[]"#.len();
    for (index, unit) in units.iter().enumerate() {
        for (order, field) in ["last_message", "queue"].into_iter().enumerate() {
            if let Some(value) = unit.get(field) {
                let revision = value.get("revision").map_or(Ok(0), encoded_len)?;
                let kept = if revision > 0 {
                    marker + r#","queue_revision":"#.len() + revision
                } else {
                    marker
                };
                let saved = encoded_len(value)?.saturating_sub(kept);
                if saved > 0 {
                    fields.push((order, std::cmp::Reverse(saved), index, field));
                }
            }
        }
    }
    fields.sort_unstable();
    let mut freed = 0;
    for (_, std::cmp::Reverse(saved), index, field) in fields {
        if freed >= excess {
            break;
        }
        if let Some(unit) = units[index].as_object_mut() {
            let removed = unit.remove(field);
            if let Some(revision) = removed.as_ref().and_then(|value| value.get("revision")) {
                unit.insert("queue_revision".into(), revision.clone());
            }
            let omitted = unit.entry("fields_omitted").or_insert_with(|| json!([]));
            if let Some(omitted) = omitted.as_array_mut() {
                omitted.push(json!(field));
            }
            freed += saved;
        }
    }
    Ok(())
}

pub(crate) fn bound_status(data: &mut Value) -> Result<(), ErrorRecord> {
    for trim in [omit_stopped, trim_live] {
        let size = encoded_len(data)?;
        if size <= STATUS_BYTES {
            return Ok(());
        }
        trim(data, size - STATUS_BYTES)?;
    }
    if encoded_len(data)? > STATUS_BYTES {
        let mut failure = error("store_busy", "status host frame exceeds 256 KiB");
        failure.hint = Some("airship status --brief".into());
        return Err(failure);
    }
    Ok(())
}

pub(super) fn host_status(status: &Status, brief: bool) -> Value {
    empty_host(
        &status.host_identity,
        status
            .decisions
            .iter()
            .filter(|decision| {
                matches!(
                    decision.status.as_str(),
                    "open" | "moving" | "delivery_unknown"
                )
            })
            .map(public_decision)
            .collect(),
        brief,
    )
}

pub fn now() -> u64 {
    SystemClock.now()
}

pub(super) fn public_whoami(caller: &VerifiedCaller, host: &str) -> Result<Value, ErrorRecord> {
    let external = matches!(caller.principal(), Principal::External { .. });
    let verified = caller.verified();
    let unit = match caller.principal() {
        Principal::Unit { unit_id, .. } => Some(unit_id.clone()),
        _ => None,
    };
    let remote_helper = matches!(caller.principal(), Principal::Helper { .. })
        && matches!(
            caller.verification_evidence(),
            identity::VerificationEvidence::Delegated(_)
        );
    let may_ask = verified
        && !caller.restrictions().read_only
        && !caller.restrictions().oneshot
        && caller
            .restrictions()
            .capabilities
            .as_ref()
            .is_none_or(|caps| caps.contains("ask"));
    let mut value = serde_json::to_value(Whoami {
        caller: Caller {
            kind: if unit.is_some() { "unit" } else { "external" }.into(),
            verified,
            host: host.into(),
            unit,
            source: if verified { "ancestry" } else { "none" }.into(),
            client: "cli".into(),
        },
        may: CallerMay {
            ask: may_ask && !remote_helper,
            ask_as: external,
            answer: external,
            start: external,
            send: verified
                && !remote_helper
                && !caller.restrictions().read_only
                && caller
                    .callback_scope()
                    .is_none_or(|scope| scope.served.is_some()),
            move_unit: external,
            change_permissions: external,
        },
    })
    .map_err(|e| error("internal", e.to_string()))?;
    if let Some(reason) = caller.unverified_reason() {
        value["caller"]["reason"] = json!(reason);
    }
    if let Principal::Helper { job_id } = caller.principal() {
        value["callback"] = json!({"job_id":job_id,"scope":caller.callback_scope()});
    }
    Ok(value)
}
