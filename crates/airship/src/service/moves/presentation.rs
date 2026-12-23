use super::*;

pub(in crate::service) async fn dispatch(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
    input: Option<&str>,
) -> DispatchResult {
    let reply = Box::pin(commands::dispatch(service, caller, invocation, key, input)).await;
    if invocation.command != CommandId::MoveShow {
        return reply;
    }
    let (mut data, receipt) = reply?;
    data["kept"] = Box::pin(cleanup::kept(service, text(invocation, "id"))).await?;
    Ok((data, receipt))
}

pub(super) fn attention(record: &Record) -> &'static str {
    match record.state {
        State::RolledBack => "rolled_back",
        State::Cancelled if record.failed_phase.is_some() => "rolled_back",
        State::Committing
            if matches!(
                record.failed_phase,
                Some(moves::Phase::Release | moves::Phase::Finalize)
            ) =>
        {
            "release_pending"
        }
        State::Committing if record.failed_phase.is_some() => "frozen",
        State::Frozen | State::Snapshotted if record.failed_phase.is_some() => "frozen",
        State::Verified | State::Live if record.failed_phase.is_some() => "release_pending",
        state if state.terminal() => "done",
        _ => "active",
    }
}

pub(super) fn row(record: &Record) -> Value {
    let state = attention(record);
    json!({"id":record.binding.id,"unit":record.name,"unit_id":record.binding.unit,"from":record.binding.source,
        "to":record.binding.destination,"phase":record.phase,"state":state,
        "outcome":match record.state {State::Released | State::Committed => Some("moved"),
            State::RolledBack => Some("rolled_back"),State::Cancelled => Some("cancelled"),_=>None},
        "started":record.created,"updated":record.updated,"failed_phase":record.failed_phase,
        "error":record.error,"hint":record.hint,"wait_reason":record.wait_reason})
}

fn combined(source: Option<Record>, destination: Option<Record>) -> Option<Record> {
    match (source, destination) {
        (Some(source), Some(mut destination))
            if source.state == State::Released && destination.state != State::Committed =>
        {
            destination.name = source.name;
            Some(destination)
        }
        (Some(source), Some(mut destination))
            if source.state == State::Committing
                && source.failed_phase.is_some()
                && matches!(
                    destination.state,
                    State::Verified | State::Live | State::Committed
                ) =>
        {
            destination.name = source.name;
            destination.failed_phase = source.failed_phase;
            destination.error = source.error;
            destination.hint = source.hint;
            Some(destination)
        }
        (Some(source), _) => Some(source),
        (None, destination) => destination,
    }
}

pub(super) fn listing(records: Vec<Record>, invocation: &Invocation, now: u64) -> Value {
    let mut selected = BTreeMap::<String, (Option<Record>, Option<Record>)>::new();
    for record in records {
        let id = record.binding.id.clone();
        let pair = selected.entry(id).or_default();
        if record.role == Role::Source {
            pair.0 = Some(record);
        } else {
            pair.1 = Some(record);
        }
    }
    let mut rows: Vec<_> = selected
        .into_values()
        .filter_map(|(source, destination)| combined(source, destination))
        .filter(|record| {
            let state = attention(record);
            let active = state == "active";
            let attention = matches!(state, "frozen" | "release_pending")
                || (state == "rolled_back" && now.saturating_sub(record.updated) <= 600);
            if flag(invocation, "active") {
                active
            } else if flag(invocation, "attention") {
                attention
            } else if flag(invocation, "recent") {
                active || attention || now.saturating_sub(record.updated) <= 7 * 86400
            } else {
                active || attention
            }
        })
        .collect();
    rows.sort_by(|left, right| {
        right
            .updated
            .cmp(&left.updated)
            .then_with(|| left.binding.id.cmp(&right.binding.id))
    });
    json!({"moves":rows.iter().map(row).collect::<Vec<_>>()})
}

pub(super) fn show(id: &str, view: View) -> Value {
    let record = view.source.as_ref().or(view.destination.as_ref());
    let report = record
        .map(|record| record.report.clone())
        .unwrap_or(Value::Null);
    let mut starts = Vec::new();
    for event in &view.events {
        if let Some(phase) = event.phase
            && !starts.iter().any(|(existing, _)| *existing == phase)
        {
            starts.push((phase, event.ts));
        }
    }
    let end = record.map_or(0, |record| record.updated);
    let phases: Vec<_> = starts
        .iter()
        .enumerate()
        .map(|(index, (phase, ts))| {
            let until = starts.get(index + 1).map_or(end, |(_, next)| *next);
            json!({"name":phase,"ms":until.saturating_sub(*ts).saturating_mul(1000)})
        })
        .collect();
    let state = record.map(attention);
    let recovery = match state {
        Some("active" | "frozen" | "release_pending") => {
            vec![json!({"label":"Resume move","command":format!("airship move resume {id}")})]
        }
        _ => Vec::new(),
    };
    json!({"id":id,"src_record":view.source,"dst_record":view.destination,"report":report,
        "events":view.events,"phases":phases,"recovery":recovery})
}

pub(super) fn outcome(view: &View, detached: bool) -> Result<Value, ErrorRecord> {
    let source = view
        .source
        .as_ref()
        .ok_or_else(|| error("move_not_found", "move source missing"))?;
    let destination = view.destination.as_ref();
    let restored = matches!(source.state, State::RolledBack | State::Cancelled);
    let target = if restored {
        format!("{}:{}", source.binding.source, source.name)
    } else {
        format!(
            "{}:{}",
            source.binding.destination,
            destination
                .map(|record| record.name.as_str())
                .unwrap_or(&source.name)
        )
    };
    let session = if restored {
        source.spec["session_id"].as_str()
    } else {
        destination.and_then(|record| record.session_id.as_deref())
    };
    let result = match (source.state, destination.map(|record| record.state)) {
        (State::Released, Some(State::Committed)) => "moved",
        (State::RolledBack, _) => "rolled_back",
        (State::Cancelled, _) => "cancelled",
        _ if detached => "detached",
        _ => "in_progress",
    };
    Ok(
        json!({"move_id":source.binding.id,"unit":source.name,"from":source.binding.source,"to":source.binding.destination,"target":target,"outcome":result,"session_id":session,"seconds":source.updated.saturating_sub(source.created),"report":source.report,"continuation":destination.map(|record| &record.report["continuation"]),"notes":["Source workspace retained"],"left_behind":[],"phases":[]}),
    )
}

pub(in crate::service) async fn decorate(
    service: &Service,
    unit: &airship_engine::units::Unit,
    value: &mut Value,
) -> Result<(), ErrorRecord> {
    let Reply::Records(records) =
        moves::request(&service.writer, Request::List { active_only: false })
            .await
            .map_err(failure)?
    else {
        return Err(error("internal", "move unit view unavailable"));
    };
    decorate_records(unit, value, &records);
    Ok(())
}

pub(in crate::service) fn decorate_records(
    unit: &airship_engine::units::Unit,
    value: &mut Value,
    records: &[Record],
) {
    let source = records
        .iter()
        .filter(|record| record.role == Role::Source && record.binding.unit == unit.id)
        .max_by_key(|record| record.updated);
    if let Some(source) = source {
        if !source.state.terminal()
            || source.failed_phase.is_some()
                && SystemClock.now().saturating_sub(source.updated) <= 600
        {
            value["move"] = json!({"id":source.binding.id,"role":if unit.launch_id==source.binding.source_launch {"source"} else {"destination"},"phase":source.phase,"state":attention(source),"from":source.binding.source,"to":source.binding.destination,"wait_reason":source.wait_reason,"error":source.error,"hint":source.hint});
            if unit.phase == "stopped"
                && matches!(
                    source.state,
                    State::Frozen | State::Snapshotted | State::Committing
                )
            {
                value["activity"] = json!("frozen");
            }
        }
        if source.state == State::Released {
            value["moved_from"] = json!(source.binding.source);
            value["moved_at"] = json!(source.updated);
            value["move_notes"] = json!(["Source workspace retained"]);
        }
    }
    if let Some(destination) = records
        .iter()
        .filter(|record| {
            record.role == Role::Destination
                && record.binding.unit == unit.id
                && record.verified_launch.as_ref() == Some(&unit.launch_id)
                && record.state == State::Committed
        })
        .max_by_key(|record| record.updated)
        && let Some(reason) = destination.report["continuation"]["reason"].as_str()
    {
        value["move_notes"] = json!(["Source workspace retained", reason]);
        value["move_continuation"] = destination.report["continuation"].clone();
    }
}
