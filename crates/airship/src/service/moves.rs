use super::*;
use airship_engine::moves::{self, Record, Reply, Request, Role, State, View};
use std::collections::BTreeMap;

fn failure(failure: storage::Error) -> ErrorRecord {
    if matches!(failure, storage::Error::NotFound) {
        error("move_not_found", "move does not exist on this host")
    } else {
        storage_error(failure)
    }
}

fn attention(record: &Record) -> &'static str {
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

fn row(record: &Record) -> Value {
    let state = attention(record);
    json!({"id":record.binding.id,"unit":record.name,"from":record.binding.source,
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

fn listing(records: Vec<Record>, invocation: &Invocation, now: u64) -> Value {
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

fn show(id: &str, view: View) -> Value {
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

pub(super) async fn dispatch(service: &Service, invocation: &Invocation) -> DispatchResult {
    let request = if invocation.command == CommandId::MoveLs {
        Request::List { active_only: false }
    } else {
        Request::Inspect {
            id: text(invocation, "id").into(),
        }
    };
    let result = moves::request(&service.writer, request)
        .await
        .map_err(failure)?;
    let data = match result {
        Reply::Records(records) => listing(records, invocation, SystemClock.now()),
        Reply::View(view) if invocation.command == CommandId::InternalMoveShow => {
            json!({"src":view.source,"dst":view.destination,"events":view.events})
        }
        Reply::View(view) => show(text(invocation, "id"), *view),
        _ => return Err(error("internal", "unexpected move view reply")),
    };
    Ok((data, None))
}

#[cfg(test)]
mod tests {
    use super::*;
    use airship_engine::moves::{Binding, Driver, Phase};

    fn record(state: State) -> Record {
        Record {
            binding: Binding {
                id: "mv-20300101T000000-sample-abcd".into(),
                unit: "u-sample".into(),
                source: "host-source".into(),
                destination: "host-destination".into(),
                source_generation: "generation-source".into(),
                destination_generation: "generation-destination".into(),
                source_launch: "launch-source".into(),
            },
            role: state.role(),
            state,
            phase: Phase::Freeze,
            name: "sample".into(),
            revision: 1,
            driver: Driver {
                host: "host-driver".into(),
                operation: "op-sample".into(),
                service_generation: "generation-driver".into(),
                epoch: 1,
                beat: 1000,
            },
            spec: Value::Null,
            report: json!({"verdict":"ok"}),
            freeze: None,
            manifest_sha256: None,
            fence: None,
            destination_launch: None,
            verified_launch: None,
            session_id: None,
            wait_reason: None,
            created: 1000,
            updated: 1000,
            expires: None,
            failed_phase: None,
            error: None,
            hint: None,
        }
    }

    fn invocation(arguments: Value) -> Invocation {
        Invocation {
            command: CommandId::MoveLs,
            arguments: arguments.as_object().cloned().unwrap_or_default(),
            options: Default::default(),
        }
    }

    #[test]
    fn same_host_roles_are_one_row_and_cancelled_failure_retains_its_remedy() {
        let mut source = record(State::Cancelled);
        source.failed_phase = Some(Phase::Snapshot);
        source.error = Some("export did not complete".into());
        source.hint = Some("retry with a new move".into());
        let data = listing(
            vec![source, record(State::Reserved)],
            &invocation(json!({})),
            1001,
        );
        assert_eq!(data["moves"].as_array().map(Vec::len), Some(1));
        assert_eq!(data["moves"][0]["state"], "rolled_back");
        assert_eq!(data["moves"][0]["error"], "export did not complete");
        assert_eq!(data["moves"][0]["hint"], "retry with a new move");
    }

    #[test]
    fn rolled_back_attention_expires_but_unresolved_frozen_remains_visible() {
        assert_eq!(
            listing(
                vec![record(State::RolledBack)],
                &invocation(json!({})),
                1601
            ),
            json!({"moves":[]})
        );
        let mut frozen = record(State::Committing);
        frozen.failed_phase = Some(Phase::Verify);
        let data = listing(vec![frozen], &invocation(json!({"attention":true})), 100000);
        assert_eq!(data["moves"][0]["state"], "frozen");
        assert_eq!(
            listing(
                vec![record(State::Released)],
                &invocation(json!({"recent":true})),
                1601
            )["moves"][0]["state"],
            "done"
        );
    }

    #[test]
    fn show_reports_authoritative_records_without_inventing_workspace_recovery() {
        let source = record(State::Quiescing);
        let view = View {
            source: Some(source),
            destination: None,
            attempts: vec![],
            events: vec![],
        };
        let data = show("mv-sample", view);
        assert_eq!(data["src_record"]["state"], "quiescing");
        assert_eq!(data["dst_record"], Value::Null);
        assert_eq!(data["report"]["verdict"], "ok");
        assert_eq!(
            data["recovery"][0]["command"],
            "airship move resume mv-sample"
        );
    }
}
