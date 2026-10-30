use super::*;
use airship_engine::sessions::{self, Request, Search, Transcript};

fn failure(failure: storage::Error) -> ErrorRecord {
    let mut record = if matches!(failure, storage::Error::RevisionChanged) {
        error(
            "timeout",
            "transcript changed during indexing; retry the same read",
        )
    } else {
        storage_error(failure)
    };
    if record.code == "timeout" || record.code == "store_busy" {
        record.hint =
            Some("Narrow the unit scope or retry the same cursor to continue indexing.".into());
    }
    record
}

pub(super) async fn dispatch(
    service: &Service,
    invocation: &Invocation,
) -> Result<(Value, Option<Receipt>), ErrorRecord> {
    let target = text(invocation, "target");
    let target = if let Some((host, unit)) = target.split_once(':') {
        if host != service.host {
            return Err(error(
                "host_not_found",
                "search target belongs to another host",
            ));
        }
        unit
    } else {
        target
    };
    let request = match invocation.command {
        CommandId::Search => Request::Search(Search {
            host: service.host.clone(),
            query: text(invocation, "query").into(),
            unit: target.into(),
            limit: invocation
                .arguments
                .get("limit")
                .and_then(Value::as_u64)
                .and_then(|value| usize::try_from(value).ok())
                .unwrap_or(30),
            before: text(invocation, "before").into(),
        }),
        CommandId::Usage => Request::Usage {
            host: service.host.clone(),
        },
        CommandId::Transcript => {
            if flag(invocation, "follow") {
                return Err(error("bad_args", "retained session reads cannot follow"));
            }
            let mut session = text(invocation, "session").to_owned();
            if session.is_empty() {
                session = units::snapshot(service)
                    .await?
                    .units
                    .into_iter()
                    .find(|unit| {
                        (unit.name == target || unit.id == target) && unit.closed.is_none()
                    })
                    .and_then(|unit| unit.session_id)
                    .ok_or_else(|| error("invalid_value", "current session is unknown"))?;
            }
            Request::Transcript(Transcript {
                host: service.host.clone(),
                unit: target.into(),
                session,
                tail: invocation
                    .arguments
                    .get("tail")
                    .and_then(Value::as_u64)
                    .and_then(|value| usize::try_from(value).ok())
                    .unwrap_or(200),
                before: text(invocation, "before").into(),
                full: text(invocation, "full").into(),
                around: text(invocation, "around").into(),
            })
        }
        _ => return Err(error("bad_args", "unexpected session read command")),
    };
    let value = sessions::request(&service.writer, request)
        .await
        .map_err(failure)?;
    Ok((value, None))
}

fn multi_cursor(invocation: &Invocation) -> Result<Option<Value>, ErrorRecord> {
    let before = text(invocation, "before");
    if before.is_empty() {
        return Ok(None);
    }
    let encoded = before
        .strip_prefix("hosts-")
        .ok_or_else(|| error("invalid_value", "multi-host search requires its own cursor"))?;
    if encoded.len() > 256 * 1024 || encoded.len() % 2 != 0 {
        return Err(error("invalid_value", "invalid multi-host search cursor"));
    }
    let bytes: Result<Vec<_>, _> = encoded
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| {
            let hex = std::str::from_utf8(pair)
                .map_err(|_| error("invalid_value", "invalid cursor encoding"))?;
            u8::from_str_radix(hex, 16)
                .map_err(|_| error("invalid_value", "invalid cursor encoding"))
        })
        .collect();
    let value: Value = serde_json::from_slice(&bytes?)
        .map_err(|_| error("invalid_value", "invalid cursor data"))?;
    if value["query"] != text(invocation, "query")
        || value["target"] != text(invocation, "target")
        || !value["hosts"].is_object()
    {
        return Err(error("invalid_value", "search cursor scope changed"));
    }
    Ok(Some(value))
}

pub(super) fn search_hosts(
    invocation: &Invocation,
    defaults: Vec<String>,
) -> Result<Vec<String>, ErrorRecord> {
    if invocation.command != CommandId::Search {
        return Ok(defaults);
    }
    if let Some(cursor) = multi_cursor(invocation)? {
        return cursor["hosts"]
            .as_object()
            .map(|hosts| hosts.keys().cloned().collect())
            .ok_or_else(|| error("invalid_value", "cursor hosts are invalid"));
    }
    Ok(defaults)
}

pub(super) fn search_invocation(
    invocation: &Invocation,
    host: &str,
) -> Result<Option<Invocation>, ErrorRecord> {
    if invocation.command != CommandId::Search {
        return Ok(Some(invocation.clone()));
    }
    let mut invocation = invocation.clone();
    if let Some(cursor) = multi_cursor(&invocation)? {
        let state = &cursor["hosts"][host];
        if state["done"] == true {
            return Ok(None);
        }
        let before = state["cursor"]
            .as_str()
            .ok_or_else(|| error("invalid_value", "cursor omitted a host"))?;
        invocation.arguments.insert("before".into(), json!(before));
    }
    invocation.arguments.insert("limit".into(), json!(100));
    Ok(Some(invocation))
}

fn order(left: &Value, right: &Value) -> std::cmp::Ordering {
    left["ts"]
        .as_f64()
        .unwrap_or(0.0)
        .total_cmp(&right["ts"].as_f64().unwrap_or(0.0))
        .then_with(|| left["host"].as_str().cmp(&right["host"].as_str()))
        .then_with(|| left["unit"].as_str().cmp(&right["unit"].as_str()))
        .then_with(|| {
            left["session_id"]
                .as_str()
                .cmp(&right["session_id"].as_str())
        })
        .then_with(|| left["event_id"].as_str().cmp(&right["event_id"].as_str()))
}

pub(super) fn aggregate_search(
    invocation: &Invocation,
    origin: &str,
    hosts: Vec<String>,
    mut results: std::collections::BTreeMap<String, Result<Envelope, ErrorRecord>>,
) -> Result<Envelope, ErrorRecord> {
    let previous = multi_cursor(invocation)?.unwrap_or_else(
        || json!({"query":text(invocation,"query"),"target":text(invocation,"target"),"hosts":{}}),
    );
    let limit = invocation
        .arguments
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(30);
    if !(1..=100).contains(&limit) {
        return Err(error("invalid_value", "limit must be between 1 and 100"));
    }
    let mut state = previous.clone();
    let mut pages = std::collections::BTreeMap::new();
    let mut candidates = Vec::new();
    let mut failures = std::collections::BTreeMap::new();
    let mut warnings = Vec::new();
    let mut indexed = true;
    for host in &hosts {
        let reply = results
            .remove(host)
            .ok_or_else(|| error("internal", "missing search host result"))?;
        let data = match reply {
            Ok(reply) if reply.error.is_none() => reply.data,
            Ok(reply) => {
                if let Some(failure) = reply.error {
                    failures.insert(host.clone(), failure);
                }
                continue;
            }
            Err(failure) => {
                failures.insert(host.clone(), failure);
                continue;
            }
        };
        if let Some(host_warnings) = data["warnings"].as_array() {
            for warning in host_warnings
                .iter()
                .take(20usize.saturating_sub(warnings.len()))
            {
                let mut warning = warning.clone();
                warning = json!(format!(
                    "{host}: {}",
                    warning.as_str().unwrap_or("transcript coverage warning")
                ));
                warnings.push(warning);
            }
        }
        if previous["hosts"][host]["done"] == true {
            continue;
        }
        let start = data["cursor"]
            .as_str()
            .or_else(|| data["before"].as_str())
            .unwrap_or_default();
        let skip = previous["hosts"][host]["skip"].as_u64().unwrap_or(0) as usize;
        state["hosts"][host] = json!({"cursor":start,"skip":skip,"done":false});
        if data["complete"] != true {
            indexed = false;
            state["hosts"][host]["cursor"] = data["before"].clone();
            continue;
        }
        let rows = data["results"]
            .as_array()
            .ok_or_else(|| error("delegation_invalid", "search host omitted results"))?;
        if skip > rows.len() {
            return Err(error("invalid_value", "search cursor skip is invalid"));
        }
        for row in rows.iter().skip(skip) {
            let mut row = row.clone();
            row["host"] = json!(host);
            candidates.push(row);
        }
        pages.insert(host.clone(), (rows.len(), data["before"].clone()));
    }
    candidates.sort_by(|left, right| order(right, left));
    if indexed {
        candidates.truncate(limit as usize);
    } else {
        candidates.clear();
    }
    let mut consumed = std::collections::BTreeMap::<String, usize>::new();
    for row in &candidates {
        *consumed
            .entry(row["host"].as_str().unwrap_or_default().into())
            .or_default() += 1;
    }
    for (host, (count, next)) in pages {
        let skip = state["hosts"][&host]["skip"].as_u64().unwrap_or(0) as usize
            + consumed.get(&host).copied().unwrap_or(0);
        if skip == count && indexed {
            if next.is_null() {
                state["hosts"][&host] = json!({"done":true});
            } else {
                state["hosts"][&host] = json!({"cursor":next,"skip":0,"done":false});
            }
        } else {
            state["hosts"][&host]["skip"] = json!(skip);
        }
    }
    for host in &hosts {
        if state["hosts"][host].is_null() {
            state["hosts"][host] = json!({"cursor":"","skip":0,"done":false});
        }
    }
    let more = state["hosts"]
        .as_object()
        .is_some_and(|hosts| hosts.values().any(|host| host["done"] != true));
    let encoded = format!(
        "hosts-{}",
        serde_json::to_vec(&state)
            .map_err(|_| error("internal", "search cursor encoding failed"))?
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    );
    let mut envelope = Envelope::success(
        invocation.command.wire(),
        origin,
        json!({"results":candidates,"complete":indexed && failures.is_empty(),"before":if more {Some(&encoded)} else {None},"cursor":encoded,"warnings":warnings}),
    );
    if !failures.is_empty() {
        let mut failure = error("partial", "some search hosts failed");
        failure.details = json!({"hosts":failures});
        envelope.ok = false;
        envelope.error = Some(failure);
    }
    Ok(envelope)
}
