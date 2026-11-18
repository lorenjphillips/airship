use super::*;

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

pub(crate) fn bound_status(data: &Value) -> Result<(), ErrorRecord> {
    if serde_json::to_vec(data)
        .map_err(|failure| error("internal", failure.to_string()))?
        .len()
        > 256 * 1024
    {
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
