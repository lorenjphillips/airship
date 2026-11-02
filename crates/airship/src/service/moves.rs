use super::*;
use airship_engine::moves::{self, Record, Reply, Request, Role, State, View};
use std::collections::BTreeMap;

#[path = "move_trust.rs"]
mod trust;

#[cfg(debug_assertions)]
#[path = "move_admission_fault.rs"]
mod admission_fault;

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

pub(super) async fn dispatch(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
    input: Option<&str>,
) -> DispatchResult {
    if matches!(
        invocation.command,
        CommandId::MoveResume | CommandId::MoveCancel | CommandId::MoveRollback
    ) {
        return Box::pin(mutate(service, caller, invocation, key)).await;
    }
    Box::pin(dispatch_request(service, caller, invocation, key, input)).await
}

async fn dispatch_request(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
    input: Option<&str>,
) -> DispatchResult {
    if invocation.command == CommandId::Evacuate {
        return Box::pin(evacuate(service, caller, invocation, key, input)).await;
    }
    if invocation.command == CommandId::InternalMoveUnits {
        caller
            .require_verified()
            .map_err(|e| error(e.code(), e.to_string()))?;
        let result = movable_units(service).await?;
        return Ok((json!({"units":result}), None));
    }
    if invocation.command == CommandId::InternalMoveCheckSource {
        caller
            .require_verified()
            .map_err(|failure| error(failure.code(), failure.to_string()))?;
        if !matches!(
            caller.verification_evidence(),
            identity::VerificationEvidence::Delegated(_)
        ) {
            return Err(error(
                "delegation_invalid",
                "source inspection requires authenticated delegation",
            ));
        }
        let request: Invocation = serde_json::from_str(
            input.ok_or_else(|| error("bad_args", "source inspection request missing"))?,
        )
        .map_err(|_| error("bad_args", "invalid source inspection request"))?;
        let target = text(&request, "target");
        if !matches!(request.command, CommandId::Move | CommandId::MoveCheck)
            || target
                .split_once(':')
                .is_some_and(|(host, _)| host != service.host)
        {
            return Err(error(
                "delegation_invalid",
                "source inspection cannot forward onward",
            ));
        }
        return Ok((
            Box::pin(inspect_preflight(service, caller, &request))
                .await?
                .value(),
            None,
        ));
    }
    if invocation.command == CommandId::Move {
        if let Some(input) = input {
            if !matches!(
                caller.verification_evidence(),
                identity::VerificationEvidence::Delegated(_)
            ) {
                return Err(error(
                    "delegation_invalid",
                    "move plan requires authenticated delegation",
                ));
            }
            let plan: Value =
                serde_json::from_str(input).map_err(|_| error("bad_args", "invalid move plan"))?;
            return Box::pin(mutate_planned(
                service,
                caller,
                invocation,
                key,
                Some(&plan),
            ))
            .await;
        }
        if text(invocation, "target")
            .split_once(':')
            .is_some_and(|(host, _)| host != service.host)
        {
            let mut resolved = invocation.clone();
            if text(&resolved, "to") == "local" {
                resolved.arguments.insert("to".into(), json!(service.host));
            }
            if text(&resolved, "to") == "auto" {
                let (destination, _) =
                    super::placement::move_target(service, caller, &resolved).await?;
                resolved.arguments.insert("to".into(), json!(destination));
            }
            let (saved, _, _, report) = Box::pin(preflight(service, caller, &resolved)).await?;
            let plan = json!({"schema":"airship/move-plan/v1","unit":saved.id,"launch":saved.launch_id,"revision":saved.revision,"request":resolved,"report":report});
            let data = Box::pin(forward_live(
                service,
                caller,
                resolved.clone(),
                &saved.host,
                Some(plan.to_string()),
                key,
            ))
            .await?;
            return Ok((data, None));
        }
    }
    if invocation.command == CommandId::Move && text(invocation, "to") == "auto" {
        let (destination, considered) =
            super::placement::move_target(service, caller, invocation).await?;
        let mut resolved = invocation.clone();
        resolved.arguments.insert("to".into(), json!(destination));
        return Box::pin(mutate(service, caller, &resolved, key))
            .await
            .map_err(|mut failure| {
                if !failure.details.is_object() {
                    failure.details = json!({});
                }
                failure.details["destination"] = json!(destination);
                failure.details["considered"] = considered;
                failure
            });
    }
    if invocation.command == CommandId::MoveCheck {
        if let Some(input) = input {
            let request: Value = serde_json::from_str(input)
                .map_err(|_| error("invalid_value", "Invalid move probe request"))?;
            if request["schema"] == "airship/move-probe/v1" {
                caller
                    .require_verified()
                    .map_err(|failure| error(failure.code(), failure.to_string()))?;
                return preflight_probe(service, &request)
                    .await
                    .map(|facts| (facts, None));
            }
        }
        if text(invocation, "to") == "auto" {
            let (destination, considered) =
                match super::placement::move_target(service, caller, invocation).await {
                    Ok(selected) => selected,
                    Err(failure) if failure.code == "no_capacity" => {
                        let mut local = invocation.clone();
                        local.arguments.insert("to".into(), json!(service.host));
                        let (_, _, _, mut report) =
                            Box::pin(preflight(service, caller, &local)).await?;
                        let mut checks: Vec<_> = report["checks"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter(|check| check["area"] != "dest")
                            .cloned()
                            .collect();
                        checks.push(moves::options::check(
                            "dest.capacity",
                            "fail",
                            failure.message,
                            "Free a destination slot or choose another configured host",
                        ));
                        moves::options::complete_checks(&mut checks, &json!(invocation.arguments));
                        report["checks"] = json!(checks);
                        report["verdict"] = json!("fail");
                        report["to"] = Value::Null;
                        report["considered"] = failure.details;
                        return Ok((report, None));
                    }
                    Err(failure) => return Err(failure),
                };
            let mut resolved = invocation.clone();
            resolved.arguments.insert("to".into(), json!(destination));
            let (_, _, _, mut report) = Box::pin(preflight(service, caller, &resolved)).await?;
            report["considered"] = considered;
            return Ok((report, None));
        }
        if text(invocation, "to") == "all" {
            let source = Box::pin(inspect_preflight(service, caller, invocation)).await?;
            let peer = caller
                .evidence()
                .map_err(|failure| error(failure.code(), failure.to_string()))?
                .peer;
            let principal = caller.principal().clone();
            let restrictions = caller.restrictions().clone();
            let mut destinations = Config::load(&service.home)?.hosts;
            destinations.retain(|host| host != &source.saved.host);
            let permits = tokio::sync::Semaphore::new(8);
            let futures = destinations.into_iter().map(|destination| {
                let permits = &permits;
                let principal = &principal;
                let restrictions = &restrictions;
                let source = &source;
                async move {
                    let _permit = permits.acquire().await.map_err(|failure|error("internal",failure.to_string()))?;
                    let mut caller = identity::verify_local_with_helpers(peer,&NativeProcessInspector,&scope(&service.host,service.uid,&service.current_roots().await?),&framework::roots(service).await?).map_err(|failure|error(failure.code(),failure.to_string()))?;
                    if caller.principal()!=principal {return Err(error("caller_unverified","Move preflight caller changed"));}
                    caller.narrow(&identity::CallerHints { restrictions:restrictions.clone(),..Default::default() });
                    let mut resolved = invocation.clone();
                    resolved.arguments.insert("to".into(),json!(destination));
                    let report = match preflight_destination(service,&mut caller,&resolved,source).await {
                        Ok((_,_,_,report))=>report,
                        Err(failure)=>json!({"verdict":"fail","checks":[moves::options::check("dest.reachable","fail",failure.message,"Restore the destination service")]}),
                    };
                    Ok((destination,report))
                }
            }).collect();
            let mut hosts = serde_json::Map::new();
            let mut first_report = None;
            for result in super::runtime_cmds::gather(futures).await {
                let (destination, report) = result?;
                if first_report.is_none() {
                    first_report = Some(report.clone());
                }
                hosts.insert(destination,json!({"verdict":report["verdict"],"headline":report["checks"].as_array().into_iter().flatten().find(|check|check["level"]==report["verdict"]).map(|check|check["title"].clone()).unwrap_or_else(||json!("Move preflight complete")),"lands_at":report["plan"]["workspace"]["lands_at"],"checks":report["checks"]}));
            }
            let report = if let Some(report) = first_report {
                report
            } else {
                let mut local = invocation.clone();
                local.arguments.insert("to".into(), json!(service.host));
                preflight_destination(service, caller, &local, &source)
                    .await?
                    .3
            };
            let source_checks = report["checks"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|check| {
                    matches!(
                        check["area"].as_str(),
                        Some("unit" | "git" | "ws" | "shared")
                    )
                })
                .cloned()
                .collect::<Vec<_>>();
            return Ok((
                json!({"unit":text(invocation,"target"),"from":source.saved.host,"source":{"checks":source_checks},"hosts":hosts}),
                None,
            ));
        }
        let (_, _, _, report) = Box::pin(preflight(service, caller, invocation)).await?;
        return Ok((report, None));
    }
    if invocation.command == CommandId::MoveWait {
        let timeout = airship_engine::delivery::wait_duration(invocation.arguments.get("timeout"))
            .map_err(storage_error)?;
        return wait_move(
            service,
            text(invocation, "id"),
            if timeout.is_zero() {
                Duration::from_secs(120)
            } else {
                timeout
            },
        )
        .await;
    }
    if !matches!(
        invocation.command,
        CommandId::MoveLs | CommandId::MoveShow | CommandId::InternalMoveShow
    ) {
        return Box::pin(mutate(service, caller, invocation, key)).await;
    }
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

fn permission_mode(value: &Value) -> &str {
    value["mode"]
        .as_str()
        .or_else(|| value.as_str())
        .unwrap_or("ask")
}

async fn record(service: &Service, id: &str, role: Role) -> Result<Record, ErrorRecord> {
    match moves::request(
        &service.writer,
        Request::Read {
            id: id.into(),
            role,
        },
    )
    .await
    .map_err(failure)?
    {
        Reply::Record(record) => Ok(*record),
        _ => Err(error("internal", "unexpected move record")),
    }
}

async fn view(service: &Service, id: &str) -> Result<View, ErrorRecord> {
    match moves::request(&service.writer, Request::Inspect { id: id.into() })
        .await
        .map_err(failure)?
    {
        Reply::View(view) => Ok(*view),
        _ => Err(error("internal", "unexpected move inspection")),
    }
}

fn artifact(service: &Service, id: &str, name: &str) -> Result<PathBuf, ErrorRecord> {
    if !id.starts_with("mv-")
        || id.len() > 128
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return Err(error("invalid_value", "invalid move identity"));
    }
    Ok(service.home.join("moves").join(id).join(name))
}

fn destination_home() -> Result<PathBuf, ErrorRecord> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| error("preflight_failed", "Destination home is unavailable"))
}

fn destination_workspace(
    service: &Service,
    id: &str,
    requested: Option<&str>,
) -> Result<PathBuf, ErrorRecord> {
    match requested {
        Some(path) => moves::landing::resolve(&service.home, &destination_home()?, path)
            .map_err(adapter_error),
        None => artifact(service, id, "workspace"),
    }
}

fn adapter_error(failure: airship_engine::runtimes::AdapterError) -> ErrorRecord {
    error(&failure.code, failure.message)
}

async fn unit(service: &Service, id: &str) -> Result<airship_engine::units::Unit, ErrorRecord> {
    units::snapshot(service)
        .await?
        .units
        .into_iter()
        .find(|unit| unit.id == id && unit.closed.is_none())
        .ok_or_else(|| error("unit_not_found", "move unit is unavailable"))
}

async fn native(
    service: &Service,
    unit: &airship_engine::units::Unit,
    verify: bool,
) -> Result<(moves::session::SessionRef, String, bool), ErrorRecord> {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let mut carried = unit.clone();
    let mut step_root = None;
    if unit.spec.runner.is_some() {
        let step = airship_engine::units::steps::request(
            &service.writer,
            airship_engine::units::steps::Request::Current {
                unit: unit.id.clone(),
            },
        )
        .await
        .map_err(storage_error)?;
        if let Some(step) = step.filter(|step| !step.session_id.is_empty()) {
            carried.spec.runtime = step.runtime;
            carried.session_id = Some(step.session_id);
            if let Some(execution) = step.execution {
                carried.pane = execution.pane;
                step_root = execution.root;
            }
        } else {
            return empty_session(service, unit).await;
        }
    }
    let unit = &carried;
    let runtime = context
        .runtimes
        .get(&unit.spec.runtime)
        .or_else(|| {
            unit.spec
                .runner
                .as_ref()
                .and_then(|_| context.runtimes.values().next())
        })
        .ok_or_else(|| error("runtime_not_installed", "runtime adapter unavailable"))?
        .clone();
    let root = match step_root {
        Some(root) => root,
        None => units::snapshot(service)
            .await?
            .launches
            .into_iter()
            .find(|launch| launch.id == unit.launch_id)
            .and_then(|launch| launch.root)
            .ok_or_else(|| error("preflight_failed", "move requires a verified launch root"))?,
    };
    let server = super::session_cmds::server(service, unit).await?;
    let mut state = super::observations::projection(service, unit).await?.data;
    state["session_id"] = json!(unit.session_id);
    let unit = unit.clone();
    tokio::task::spawn_blocking(move || {
        let managed = root.managed().map_err(storage_error)?;
        let process = NativeProcessInspector
            .inspect(managed.process.pid)
            .map_err(|failure| error("preflight_failed", failure.to_string()))?;
        if process.identity != managed.process {
            return Err(error("preflight_failed", "move process identity changed"));
        }
        let panes = server
            .read()
            .panes()
            .map_err(|failure| error("preflight_failed", failure.to_string()))?;
        let pane = panes
            .iter()
            .find(|pane| {
                Some(&pane.id) == unit.pane.as_ref()
                    && pane.launch == unit.launch_id
                    && pane.unit == unit.name
                    && !pane.dead
            })
            .ok_or_else(|| error("preflight_failed", "move pane is unavailable"))?;
        if !server.process_matches(pane, &managed.process) {
            return Err(error("preflight_failed", "move pane ownership changed"));
        }
        let processes = airship_engine::observations::process::descendants(&managed.process)
            .map_err(|failure| error("preflight_failed", failure.to_string()))?;
        for member in &processes {
            let current = NativeProcessInspector
                .inspect(member.pid)
                .map_err(|failure| error("preflight_failed", failure.to_string()))?;
            if current.identity != *member {
                return Err(error("preflight_failed", "runtime ancestry changed"));
            }
            let executable = current
                .executable
                .as_deref()
                .ok_or_else(|| {
                    error(
                        "preflight_failed",
                        "runtime executable evidence unavailable",
                    )
                })?
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or_default();
            if matches!(
                executable,
                "git" | "docker" | "terraform" | "pulumi" | "kubectl" | "helm" | "gh" | "glab"
            ) {
                return Err(error(
                    "not_ready",
                    "move waits for a workspace operation or external effect",
                ));
            }
        }
        let frame = server
            .read()
            .capture_screen(&pane.id, true)
            .map_err(|failure| error("preflight_failed", failure.to_string()))?;
        let adapter = runtime.read_adapter();
        let config = adapter.config_home(&unit.spec.launch.env);
        let mut opened = Vec::new();
        if adapter.requires_open_files() {
            for process in &processes {
                opened.extend(
                    airship_engine::observations::process::open_files(process)
                        .map_err(|failure| error("preflight_failed", failure.to_string()))?,
                );
                if opened.len() > 1024 {
                    return Err(error(
                        "preflight_failed",
                        "session descriptor bound reached",
                    ));
                }
            }
        }
        let input = airship_engine::runtimes::ReadInput {
            config: &config,
            cwd: Path::new(&unit.spec.cwd),
            launch: &unit.launch_id,
            pane: &pane.id,
            pane_pid: pane.pid,
            processes: &processes,
            opened: &opened,
            expected_session: unit.session_id.as_deref(),
            frame: &frame,
            running: true,
            recent: true,
            now: SystemClock.now() as i64,
            state: &state,
        };
        if verify {
            runtime
                .verify_resumed(&input, unit.session_id.as_deref().unwrap_or_default())
                .map_err(|problem| {
                    let mut failure = adapter_error(problem);
                    if let Some(blocked) = adapter.move_blocked(&frame, input.now) {
                        failure.details["native_blocked"] = json!(blocked.kind);
                    }
                    failure
                })?;
        }
        let reference = runtime.session_ref(&input).map_err(adapter_error)?;
        let ready = if unit.spec.runner.is_some() {
            false
        } else {
            adapter.move_ready(&input).map_err(adapter_error)?
        };
        let identity = format!(
            "{}-{}-{}",
            root.boot_id,
            root.pid,
            root.native_start.replace([':', '.'], "-")
        );
        Ok((reference, identity, ready))
    })
    .await
    .map_err(|failure| error("internal", failure.to_string()))?
}

async fn verify_destination(
    service: &Service,
    source: &Record,
    destination: &Record,
    step: &moves::Step,
) -> Result<moves::Evidence, ErrorRecord> {
    if source.spec["runner"] == true || source.spec["command"] == true {
        return runner_verified(service, source, destination).await;
    }
    let saved = unit(service, &source.binding.unit).await?;
    if destination.report["trust_dialog"] == true {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let checked = match Box::pin(super::delivery::move_trust(service, &saved, step)).await {
                Ok(()) => native(service, &saved, true).await.map(|_| ()),
                Err(problem) => Err(problem),
            };
            match checked {
                Ok(()) => break,
                Err(problem)
                    if problem.code == "busy" || problem.details["native_blocked"] == "trust" =>
                {
                    if tokio::time::Instant::now() >= deadline {
                        return Err(error(
                            "preflight_failed",
                            format!("resumed session is blocked by trust; {}", problem.message),
                        ));
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Err(problem) => return Err(problem),
            }
        }
    } else {
        native(service, &saved, true).await?;
    }
    Ok(moves::Evidence::Verified {
        launch: saved.launch_id.clone(),
        session_id: saved.session_id,
        receipt: format!("native-{}", saved.launch_id),
    })
}

async fn effect(
    service: &Service,
    source: &Record,
    destination: &Record,
    step: &moves::Step,
    replay: bool,
) -> Result<moves::Evidence, ErrorRecord> {
    use moves::{Evidence, Phase, State};
    let id = &source.binding.id;
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    match step.key.phase {
        Phase::Quiesce if matches!(step.evidence, Evidence::GoPrepared { .. }) => {
            Box::pin(precopy(service, source)).await?;
            let evidence = deliver(service, source, step, replay).await?;
            let Evidence::Continuation {
                receipt: Some(receipt),
                ..
            } = evidence
            else {
                return Err(error(
                    "move_frozen",
                    "handoff input receipt is unknown; input will not be replayed",
                ));
            };
            Ok(Evidence::Delivered {
                attempt: format!("handoff-{id}"),
                receipt,
            })
        }
        Phase::Quiesce => {
            let saved = unit(service, &source.binding.unit).await?;
            Box::pin(precopy(service, source)).await?;
            if saved.spec.runner.is_some() {
                airship_engine::units::steps::hold(
                    &service.writer,
                    &saved.id,
                    &saved.launch_id,
                    id,
                )
                .await
                .map_err(storage_error)?;
            }
            Ok(step.evidence.clone())
        }
        Phase::Fence | Phase::Finalize => Ok(step.evidence.clone()),
        Phase::Freeze => {
            let saved = unit(service, &source.binding.unit).await?;
            let root = units::snapshot(service)
                .await?
                .launches
                .into_iter()
                .find(|launch| launch.id == saved.launch_id)
                .and_then(|launch| launch.root)
                .ok_or_else(|| error("preflight_failed", "freeze launch proof missing"))?;
            let stopped_processes = tokio::task::spawn_blocking(move || {
                let root = root.managed().map_err(storage_error)?.process;
                let children = airship_engine::observations::process::descendants(&root)
                    .map_err(|failure| error("preflight_failed", failure.to_string()))?;
                let mut stopped = Vec::new();
                for child in children.iter().filter(|child| **child != root) {
                    let current = NativeProcessInspector
                        .inspect(child.pid)
                        .map_err(|failure| error("preflight_failed", failure.to_string()))?;
                    if current.identity != *child {
                        return Err(error("preflight_failed", "freeze child identity changed"));
                    }
                    stopped.push(format!(
                        "{} (pid {})",
                        current
                            .executable
                            .as_deref()
                            .and_then(Path::file_name)
                            .and_then(|name| name.to_str())
                            .unwrap_or("child"),
                        child.pid
                    ));
                }
                Ok::<_, ErrorRecord>(stopped)
            })
            .await
            .map_err(|failure| error("internal", failure.to_string()))??;
            if !replay
                && !source.spec["session_ref"]["id"].is_null()
                && saved.spec.runner.is_none()
                && source.spec["request"]["arguments"]["when"] == "now"
            {
                let (_, _, ready) = native(service, &saved, false).await?;
                if !ready {
                    let runtime = context
                        .runtimes
                        .get(
                            source.spec["session_runtime"]
                                .as_str()
                                .unwrap_or(&saved.spec.runtime),
                        )
                        .ok_or_else(|| {
                            error("runtime_not_installed", "runtime adapter unavailable")
                        })?
                        .clone();
                    let root = units::snapshot(service)
                        .await?
                        .launches
                        .into_iter()
                        .find(|launch| launch.id == saved.launch_id)
                        .and_then(|launch| launch.root)
                        .ok_or_else(|| {
                            error("preflight_failed", "interrupt launch proof missing")
                        })?;
                    let server = super::session_cmds::server(service, &saved).await?;
                    let saved = saved.clone();
                    tokio::task::spawn_blocking(move || {
                        let pane = server
                            .own(
                                saved.pane.as_deref().ok_or_else(|| {
                                    error("preflight_failed", "interrupt pane missing")
                                })?,
                                &saved.name,
                                &saved.launch_id,
                                root.managed().map_err(storage_error)?.process,
                            )
                            .map_err(|failure| error("preflight_failed", failure.to_string()))?;
                        runtime.interrupt(&server, &pane).map_err(adapter_error)
                    })
                    .await
                    .map_err(|failure| error("internal", failure.to_string()))??;
                }
            }
            let reference: moves::session::SessionRef =
                serde_json::from_value(source.spec["session_ref"].clone())
                    .map_err(|failure| error("internal", failure.to_string()))?;
            let launcher = context.launcher.clone();
            let identity = source.spec["process_identity"]
                .as_str()
                .ok_or_else(|| error("preflight_failed", "freeze identity is missing"))?
                .to_owned();
            let proof = tokio::task::spawn_blocking(move || {
                launcher.stop(&saved).map_err(storage_error)?;
                let stopped = SystemClock.now();
                moves::session::quiescent(&reference).map_err(adapter_error)?;
                Ok::<_, ErrorRecord>(moves::FreezeProof {
                    launch: saved.launch_id,
                    process_identity: identity,
                    source_stopped_at: stopped,
                    session_quiescent_at: SystemClock.now(),
                    stopped_processes,
                })
            })
            .await
            .map_err(|failure| error("internal", failure.to_string()))??;
            moves::request(
                &service.writer,
                Request::Decisions {
                    id: id.clone(),
                    driver: source.driver.clone(),
                    restore: false,
                },
            )
            .await
            .map_err(failure)?;
            Ok(Evidence::Frozen(proof))
        }
        Phase::Snapshot => {
            let saved = unit(service, &source.binding.unit).await?;
            let runtime = context
                .runtimes
                .get(
                    source.spec["session_runtime"]
                        .as_str()
                        .unwrap_or(&saved.spec.runtime),
                )
                .cloned();
            let bundle = artifact(service, id, "bundle")?;
            let home = service.home.clone();
            let source_path = PathBuf::from(&saved.spec.cwd);
            let launcher = context.launcher.clone();
            let reference: moves::session::SessionRef =
                serde_json::from_value(source.spec["session_ref"].clone())
                    .map_err(|failure| error("internal", failure.to_string()))?;
            let freeze = source
                .freeze
                .clone()
                .ok_or_else(|| error("preflight_failed", "freeze proof missing"))?;
            let Reply::Carry { steps, decisions } =
                moves::request(&service.writer, Request::Carry { id: id.clone() })
                    .await
                    .map_err(failure)?
            else {
                return Err(error("internal", "move carry data missing"));
            };
            let carry = json!({"steps":steps,"decisions":decisions});
            let handoff = if source.spec["strategy"] == "handoff" {
                let path = Path::new(
                    source.spec["handoff_path"]
                        .as_str()
                        .ok_or_else(|| error("internal", "handoff path missing"))?,
                );
                Some(
                    moves::session::read(
                        path.parent()
                            .ok_or_else(|| error("internal", "handoff parent missing"))?,
                        Path::new("handoff.md"),
                    )
                    .map_err(adapter_error)?,
                )
            } else {
                None
            };
            let leave = moves::options::leaves(&source.spec["request"]["arguments"]["leave"]);
            let digest = tokio::task::spawn_blocking(move || {
                let relative = bundle
                    .strip_prefix(&home)
                    .map_err(|failure| error("internal", failure.to_string()))?;
                moves::session::directory(&home, relative).map_err(adapter_error)?;
                launcher.stop(&saved).map_err(storage_error)?;
                moves::session::quiescent(&reference).map_err(adapter_error)?;
                let manifest = if bundle.join("workspace.json").exists() {
                    moves::workspace::load(&bundle).map_err(adapter_error)?
                } else {
                    moves::workspace::snapshot_with_leaves(&source_path, &bundle, &leave)
                        .map_err(adapter_error)?
                };
                moves::workspace::verify(&source_path, &manifest).map_err(adapter_error)?;
                let blob = if let Some(runtime) = runtime {
                    runtime
                        .export_session(&reference, &bundle)
                        .map_err(adapter_error)?
                } else if reference.id.is_none() && reference.files.is_empty() {
                    moves::session::export(&reference, &saved.spec.runtime, &bundle)
                        .map_err(adapter_error)?
                } else {
                    return Err(error(
                        "runtime_not_installed",
                        "session runtime unavailable",
                    ));
                };
                moves::carry::export(&home.join("units").join(&saved.name), &bundle)
                    .map_err(adapter_error)?;
                moves::session::put(
                    &bundle,
                    Path::new("session.json"),
                    &serde_json::to_vec(&blob)
                        .map_err(|failure| error("internal", failure.to_string()))?,
                )
                .map_err(adapter_error)?;
                if let Some(handoff) = &handoff {
                    moves::session::put(&bundle, Path::new("handoff.md"), handoff)
                        .map_err(adapter_error)?;
                }
                moves::session::put(
                    &bundle,
                    Path::new("carry.json"),
                    &serde_json::to_vec(&carry).map_err(|e| error("internal", e.to_string()))?,
                )
                .map_err(adapter_error)?;
                let dependencies = moves::deps::plan(&source_path).map_err(adapter_error)?;
                moves::session::put(
                    &bundle,
                    Path::new("deps.json"),
                    &serde_json::to_vec(&dependencies)
                        .map_err(|e| error("internal", e.to_string()))?,
                )
                .map_err(adapter_error)?;
                moves::workspace::bundle_digest(&bundle).map_err(adapter_error)
            })
            .await
            .map_err(|failure| error("internal", failure.to_string()))??;
            Ok(Evidence::Manifest {
                sha256: digest,
                freeze,
            })
        }
        Phase::Transfer => {
            let bundle = artifact(service, id, "bundle")?;
            if source.binding.source == source.binding.destination {
                let cache = move_directory(service, id, "precopy-destination")?;
                let inventory = moves::transfer::inventory(&bundle).map_err(adapter_error)?;
                if !moves::transfer::reconcile(&bundle, &cache, &inventory)
                    .map_err(adapter_error)?
                    .is_empty()
                {
                    return Err(error(
                        "preflight_failed",
                        "same-host bundle content is incomplete",
                    ));
                }
            }
            let digest = moves::workspace::bundle_digest(&bundle).map_err(adapter_error)?;
            if source.manifest_sha256.as_deref() != Some(&digest) {
                return Err(error(
                    "preflight_failed",
                    "staged manifest differs from the source",
                ));
            }
            Ok(Evidence::Manifest {
                sha256: digest,
                freeze: source
                    .freeze
                    .clone()
                    .ok_or_else(|| error("preflight_failed", "freeze proof missing"))?,
            })
        }
        Phase::Prepare => Box::pin(prepare_destination(service, source, destination)).await,
        Phase::Start => {
            launch_unit(
                service,
                source,
                step.launch_id
                    .as_deref()
                    .ok_or_else(|| error("internal", "immutable move launch missing"))?,
                false,
            )
            .await?;
            Ok(step.evidence.clone())
        }
        Phase::Go if matches!(step.evidence, Evidence::RunnerGoPrepared { .. }) => {
            if source.spec["command"] == true {
                if !source.spec["unit"]["spec"]["runner"].is_null() {
                    airship_engine::units::steps::release(
                        &service.writer,
                        &source.binding.unit,
                        id,
                    )
                    .await
                    .map_err(storage_error)?;
                }
                launch_unit(
                    service,
                    source,
                    step.launch_id
                        .as_deref()
                        .or(destination.destination_launch.as_deref())
                        .ok_or_else(|| error("internal", "command launch missing"))?,
                    false,
                )
                .await?;
            } else {
                airship_engine::units::steps::release(&service.writer, &source.binding.unit, id)
                    .await
                    .map_err(storage_error)?;
            }
            moves::request(
                &service.writer,
                Request::Decisions {
                    id: id.clone(),
                    driver: source.driver.clone(),
                    restore: true,
                },
            )
            .await
            .map_err(failure)?;
            Ok(Evidence::Delivered {
                attempt: format!("go-{id}"),
                receipt: format!("runner-go-{id}"),
            })
        }
        Phase::Go => {
            let evidence = deliver(service, source, step, replay).await?;
            moves::request(
                &service.writer,
                Request::Decisions {
                    id: id.clone(),
                    driver: source.driver.clone(),
                    restore: true,
                },
            )
            .await
            .map_err(failure)?;
            Ok(evidence)
        }
        Phase::Release => {
            if !matches!(destination.state, State::Live | State::Committed) {
                return Err(error("move_frozen", "destination has no live receipt"));
            }
            let source = source.clone();
            let home = service.home.clone();
            tokio::task::spawn_blocking(move || {
                moves::retention::retain(&home, &source, SystemClock.now())
            })
            .await
            .map_err(|e| error("internal", e.to_string()))?
            .map_err(adapter_error)?;
            Ok(step.evidence.clone())
        }
        _ => Err(error("invalid_value", "invalid move phase effect")),
    }
}

fn observed_context(saved: &mut airship_engine::units::Unit, projection: &Value) {
    if projection["window_source"] == "observed"
        && let Some(window) = projection["ctx_window"]
            .as_u64()
            .filter(|window| *window > 0)
    {
        saved.spec.inputs.ctx_window = Some(window);
        saved.spec.inputs.window_source = Some("observed".into());
        saved
            .spec
            .launch
            .env
            .insert("AIRSHIP_OBSERVED_CONTEXT_WINDOW".into(), window.to_string());
    }
}

fn framework_preflight_checks(checks: &[Value]) -> Vec<Value> {
    checks
        .iter()
        .cloned()
        .map(|mut extra| {
            let id = extra["id"].as_str().unwrap_or("preflight");
            let id = if id.starts_with("framework.") {
                id.to_owned()
            } else {
                format!("framework.{id}")
            };
            extra["id"] = json!(id);
            extra["area"] = json!("framework");
            extra["leavable"] = json!(true);
            if !matches!(
                extra["level"].as_str(),
                Some("pass" | "info" | "warn" | "wait" | "fail")
            ) {
                extra["level"] = json!("fail");
                extra["title"] = json!("Framework returned an invalid preflight level");
            }
            if !extra["remedy"].is_string() {
                extra["remedy"] = json!(format!("Resolve the framework check or use --leave {id}"));
            }
            extra
        })
        .collect()
}

fn destination_environment(
    environment: &mut BTreeMap<String, String>,
    destination: &BTreeMap<String, String>,
) {
    for key in [
        "HOME",
        "USER",
        "LOGNAME",
        "PATH",
        "TMPDIR",
        "CLAUDE_CONFIG_DIR",
        "CODEX_HOME",
        "XDG_CONFIG_HOME",
        "XDG_CACHE_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_RUNTIME_DIR",
        "XDG_CONFIG_DIRS",
        "XDG_DATA_DIRS",
    ] {
        environment.remove(key);
        if let Some(value) = destination.get(key) {
            environment.insert(key.into(), value.clone());
        }
    }
}

fn destination_session(spec: &Value, original: Option<&str>, exact_resume: bool) -> Option<String> {
    if exact_resume {
        original.map(String::from)
    } else {
        spec.get("destination_session_id")
            .and_then(Value::as_str)
            .map(String::from)
    }
}

async fn prepare_destination(
    service: &Service,
    source: &Record,
    destination: &Record,
) -> Result<moves::Evidence, ErrorRecord> {
    use moves::Evidence;
    let id = &source.binding.id;
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;

    let bundle = artifact(service, id, "bundle")?;
    let requested = source.spec["request"]["arguments"]["workspace"]
        .as_str()
        .map(str::to_owned);
    let workspace = destination_workspace(service, id, requested.as_deref())?;
    let move_dir = move_directory(service, id, "")?;
    let digest = destination
        .manifest_sha256
        .clone()
        .ok_or_else(|| error("preflight_failed", "manifest missing"))?;
    let home = service.home.clone();
    let saved: airship_engine::units::Unit = serde_json::from_value(source.spec["unit"].clone())
        .map_err(|failure| error("internal", failure.to_string()))?;
    let runtime = context
        .runtimes
        .get(
            source.spec["session_runtime"]
                .as_str()
                .unwrap_or(&saved.spec.runtime),
        )
        .cloned();
    let config = runtime
        .as_ref()
        .map(|runtime| {
            let mut environment: BTreeMap<_, _> = std::env::vars().collect();
            if source.binding.source == source.binding.destination {
                environment.extend(saved.spec.launch.env.clone());
            }
            runtime.configure_environment(
                &service.home.join("units").join(&destination.name),
                &mut environment,
            );
            runtime.read_adapter().config_home(&environment)
        })
        .unwrap_or_else(|| service.home.clone());
    let workspace_copy = workspace.clone();
    tokio::task::spawn_blocking(move || {
        if let Some(requested) = requested {
            let prepared =
                moves::landing::prepare(&home, &destination_home()?, &requested, &move_dir)
                    .map_err(adapter_error)?;
            if prepared != workspace_copy {
                return Err(error(
                    "preflight_failed",
                    "Destination folder changed during prepare",
                ));
            }
        } else {
            moves::landing::created(&workspace_copy, &move_dir).map_err(adapter_error)?;
        }
        if moves::workspace::bundle_digest(&bundle).map_err(adapter_error)? != digest {
            return Err(error("preflight_failed", "prepare bundle digest mismatch"));
        }
        let manifest = moves::workspace::load(&bundle).map_err(adapter_error)?;
        if std::fs::read_dir(&workspace_copy)
            .map_err(|failure| error("internal", failure.to_string()))?
            .next()
            .is_none()
        {
            moves::workspace::prepare(
                &bundle,
                &workspace_copy,
                &moves::workspace::digest(&manifest).map_err(adapter_error)?,
            )
            .map_err(adapter_error)?;
        } else {
            moves::workspace::verify(&workspace_copy, &manifest).map_err(adapter_error)?;
        }
        let blob: moves::session::SessionBlob = serde_json::from_slice(
            &moves::session::read(&bundle, Path::new("session.json")).map_err(adapter_error)?,
        )
        .map_err(|failure| error("preflight_failed", failure.to_string()))?;
        if !blob.files.is_empty() || blob.id.is_some() {
            let runtime = runtime
                .ok_or_else(|| error("runtime_not_installed", "session runtime unavailable"))?;
            runtime
                .import_session(&blob, &bundle, &config, &workspace_copy)
                .map_err(adapter_error)?;
            runtime
                .verify_session_files(&blob, &config, &workspace_copy)
                .map_err(adapter_error)?;
        }
        Ok::<_, ErrorRecord>(())
    })
    .await
    .map_err(|failure| error("internal", failure.to_string()))??;
    let bundle = artifact(service, id, "bundle")?;
    if bundle.join("carry.json").exists() {
        let carry: Value = serde_json::from_slice(
            &moves::session::read(&bundle, Path::new("carry.json")).map_err(adapter_error)?,
        )
        .map_err(|e| error("internal", e.to_string()))?;
        moves::request(
            &service.writer,
            Request::ImportCarry {
                id: id.clone(),
                driver: source.driver.clone(),
                steps: serde_json::from_value(carry["steps"].clone())
                    .map_err(|e| error("internal", e.to_string()))?,
                decisions: serde_json::from_value(carry["decisions"].clone())
                    .map_err(|e| error("internal", e.to_string()))?,
            },
        )
        .await
        .map_err(failure)?;
    }
    let saved: airship_engine::units::Unit = serde_json::from_value(source.spec["unit"].clone())
        .map_err(|e| error("internal", e.to_string()))?;
    if saved.spec.runner.is_some() && source.binding.source != source.binding.destination {
        airship_engine::units::steps::hold(&service.writer, &saved.id, &saved.launch_id, id)
            .await
            .map_err(storage_error)?;
    }
    if source.binding.source != source.binding.destination || source.name != destination.name {
        let unit_dir = service.home.join("units").join(&destination.name);
        moves::session::directory(
            &service.home,
            unit_dir
                .strip_prefix(&service.home)
                .map_err(|e| error("internal", e.to_string()))?,
        )
        .map_err(adapter_error)?;
        let workspace_text = workspace.display().to_string();
        let home_text = service.home.display().to_string();
        let user_home = std::env::var("HOME").unwrap_or_default();
        moves::carry::import(
            &bundle,
            &unit_dir,
            &[
                (saved.spec.cwd.as_str(), workspace_text.as_str()),
                (
                    source.spec["home"].as_str().unwrap_or_default(),
                    home_text.as_str(),
                ),
                (
                    source.spec["user_home"].as_str().unwrap_or_default(),
                    user_home.as_str(),
                ),
            ],
        )
        .map_err(adapter_error)?;
    }
    if source.spec["strategy"] == "handoff" {
        let history = service
            .home
            .join("units")
            .join(&destination.name)
            .join("moves")
            .join(id)
            .join("session");
        moves::session::directory(
            &service.home,
            history
                .strip_prefix(&service.home)
                .map_err(|e| error("internal", e.to_string()))?,
        )
        .map_err(adapter_error)?;
        let blob: moves::session::SessionBlob = serde_json::from_slice(
            &moves::session::read(&bundle, Path::new("session.json")).map_err(adapter_error)?,
        )
        .map_err(|e| error("internal", e.to_string()))?;
        for file in blob.files {
            let bytes = moves::session::read(&bundle, &Path::new("session").join(&file.path))
                .map_err(adapter_error)?;
            moves::session::put(&history, &file.path, &bytes).map_err(adapter_error)?;
        }
    }
    rehydrate(service, source, &workspace).await?;
    Ok(Evidence::Prepared {
        workspace_digest: destination
            .manifest_sha256
            .clone()
            .ok_or_else(|| error("preflight_failed", "manifest missing"))?,
        created: destination.report["created"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|entry| entry["kind"] != "workspace")
            .cloned()
            .chain([json!({"kind":"workspace","path":workspace,"source_kept":true,"created":destination.report["workspace_created"]})])
            .collect(),
    })
}

fn allocate_destination_session(
    saved: &airship_engine::units::Unit,
    strategy: &str,
    allocate: impl FnOnce() -> Result<Option<String>, ErrorRecord>,
) -> Result<Option<String>, ErrorRecord> {
    if saved.spec.runner.is_some() || saved.spec.oneshot || strategy == "resume" {
        Ok(saved.session_id.clone())
    } else {
        allocate()
    }
}

async fn launch_unit(
    service: &Service,
    source: &Record,
    id: &str,
    rollback: bool,
) -> Result<(), ErrorRecord> {
    let saved: airship_engine::units::Unit = serde_json::from_value(source.spec["unit"].clone())
        .map_err(|failure| error("internal", failure.to_string()))?;
    let mut spec = saved.spec.clone();
    if !rollback {
        spec.worktree = None;
        spec.cwd = destination_workspace(
            service,
            &source.binding.id,
            source.spec["request"]["arguments"]["workspace"].as_str(),
        )?
        .display()
        .to_string();
        if let Some(requested) = source.spec["request"]["arguments"]["workspace"].as_str() {
            moves::landing::owned(
                &service.home,
                &destination_home()?,
                requested,
                &artifact(service, &source.binding.id, "")?,
            )
            .map_err(adapter_error)?;
        }
        spec.launch.cwd = spec.cwd.clone();
        spec.launch.move_trust = Some(false);
    } else {
        spec.launch.move_trust = None;
    }
    if source.binding.source != source.binding.destination && !rollback {
        let raw = airship_engine::config::document::Document::load(&service.home)?.resolved(
            Some(&service.host),
            &std::env::var("USER").unwrap_or_default(),
            &service.home,
        )?;
        let mode = permission_mode(&raw["hosts"][&service.host]["permissions"]);
        spec.permissions = mode.into();
        spec.permission_override = None;
        spec.launch.permission = mode.into();
        spec.socket = context_socket(service)?;
        let mut destination: BTreeMap<String, String> = std::env::vars().collect();
        let path = airship_engine::config::command_path(
            &service.home,
            std::ffi::OsStr::new(
                destination
                    .get("PATH")
                    .map(String::as_str)
                    .unwrap_or_default(),
            ),
        )?;
        destination.insert(
            "PATH".into(),
            path.to_str()
                .ok_or_else(|| error("config_invalid", "destination PATH is not UTF-8"))?
                .into(),
        );
        destination_environment(&mut spec.launch.env, &destination);
        spec.launch.env.remove("AIRSHIP_HOME");
    }
    if rollback {
        let raw = airship_engine::config::document::Document::load(&service.home)?.resolved(
            Some(&service.host),
            "",
            &service.home,
        )?;
        let host = &raw["hosts"][&service.host]["permissions"];
        let host_mode = permission_mode(host);
        let requested = spec.permission_override.as_deref().unwrap_or(host_mode);
        let mode = if units::rank(requested)
            .zip(units::rank(host_mode))
            .is_some_and(|(unit, host)| unit <= host)
        {
            requested
        } else {
            host_mode
        };
        spec.permissions = mode.into();
        spec.launch.permission = mode.into();
    }
    if !rollback {
        let raw = airship_engine::config::document::Document::load(&service.home)?.resolved(
            Some(&service.host),
            "",
            &service.home,
        )?;
        Box::pin(apply_landing_options(
            service,
            &raw,
            &mut spec,
            &source.spec["request"]["arguments"],
        ))
        .await?;
        let old_cwd = saved.spec.cwd.as_str();
        let new_cwd = spec.cwd.clone();
        let config: moves::session::SessionRef =
            serde_json::from_value(source.spec["session_ref"].clone())
                .map_err(|e| error("internal", e.to_string()))?;
        spec.launch
            .env
            .retain(|_, value| value != &config.config.display().to_string());
        for value in spec.launch.env.values_mut() {
            if value == old_cwd
                || value
                    .strip_prefix(old_cwd)
                    .is_some_and(|suffix| suffix.starts_with('/'))
            {
                *value = format!("{new_cwd}{}", &value[old_cwd.len()..]);
            }
        }
    }
    if !rollback && let Some(runner) = &mut spec.runner {
        let mut value =
            serde_json::to_value(&*runner).map_err(|e| error("internal", e.to_string()))?;
        moves::options::remap(&mut value, &saved.spec.cwd, &spec.cwd);
        if let Some(home) = source.spec["home"].as_str() {
            moves::options::remap(&mut value, home, &service.home.display().to_string());
        }
        *runner = serde_json::from_value(value).map_err(|e| error("internal", e.to_string()))?;
    }
    if spec.runner.is_some() && !rollback {
        spec.launch.env.insert(
            "AIRSHIP_MOVE_EXEC_KEY".into(),
            source.spec["held_step"]["key"]
                .as_str()
                .unwrap_or_default()
                .into(),
        );
        spec.launch.env.insert(
            "AIRSHIP_MOVE_CONTINUATION".into(),
            moves::options::continuation(
                source,
                &spec.cwd,
                spec.model.as_deref(),
                &dependency_notes(service, &source.binding.id)?,
            ),
        );
    }
    spec.launch.prompt = None;
    let exact_resume = rollback
        || source.spec["strategy"].as_str().unwrap_or("resume") == "resume"
        || spec.runner.is_some();
    let session = destination_session(&source.spec, saved.session_id.as_deref(), exact_resume);
    spec.launch.resume_id = exact_resume.then(|| session.clone()).flatten();
    spec.launch.session_id = session;
    let name = if rollback {
        source.name.clone()
    } else {
        record(service, &source.binding.id, Role::Destination)
            .await?
            .name
    };
    let name = &name;
    spec.launch.unit = name.clone();
    spec.socket = context_socket(service)?;
    for (key, value) in [
        ("AIRSHIP_HOME", service.home.display().to_string()),
        ("AIRSHIP_HOST", service.host.clone()),
        ("AIRSHIP_UNIT", name.clone()),
        (
            "AIRSHIP_BIN",
            std::env::current_exe()
                .map_err(|e| error("internal", e.to_string()))?
                .display()
                .to_string(),
        ),
    ] {
        spec.launch.env.insert(key.into(), value);
    }
    if !rollback {
        let user_home = std::env::var("HOME").unwrap_or_default();
        let mut value =
            serde_json::to_value(&spec.launch).map_err(|e| error("internal", e.to_string()))?;
        moves::options::remap(&mut value, &saved.spec.cwd, &spec.cwd);
        if let Some(home) = source.spec["user_home"].as_str() {
            moves::options::remap(&mut value, home, &user_home);
        }
        spec.launch =
            serde_json::from_value(value).map_err(|e| error("internal", e.to_string()))?;
    }
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let runtime = context.runtimes.get(&spec.runtime).or_else(|| {
        spec.runner
            .as_ref()
            .and_then(|_| context.runtimes.values().next())
    });
    if !airship_engine::units::plain::is_plain(&spec) {
        let runtime =
            runtime.ok_or_else(|| error("runtime_not_installed", "runtime adapter unavailable"))?;
        runtime.configure_environment(&service.home.join("units").join(name), &mut spec.launch.env);
        spec.launch.brief = Some(move_brief(service, &saved, &spec, name)?);
    }
    let Reply::Launch { unit, launch } = moves::request(
        &service.writer,
        Request::UnitLaunch {
            id: source.binding.id.clone(),
            driver: source.driver.clone(),
            launch: id.into(),
            rollback,
            spec: Box::new(spec),
        },
    )
    .await
    .map_err(failure)?
    else {
        return Err(error("internal", "move launch response missing"));
    };
    if source.spec["command"] == true
        && !rollback
        && record(service, &source.binding.id, Role::Destination)
            .await?
            .state
            != State::Verified
    {
        return Ok(());
    }
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let runtime = context
        .runtimes
        .get(&unit.spec.runtime)
        .or_else(|| {
            unit.spec
                .runner
                .as_ref()
                .and_then(|_| context.runtimes.values().next())
        })
        .cloned()
        .map(|runtime| units::ConfiguredRuntime {
            runtime,
            limits: json!(unit.spec.inputs),
        });
    let launcher = context.launcher.clone();
    tokio::task::spawn_blocking(move || {
        if matches!(launch.phase.as_str(), "receipt" | "released" | "client") {
            return launcher
                .receipt(&unit, &launch, launch.phase != "released")
                .map_err(storage_error);
        }
        if launch.phase != "intent" {
            return Err(error(
                "move_frozen",
                "move launch outcome requires native reconciliation",
            ));
        }
        let prepared = if airship_engine::units::plain::is_plain(&unit.spec) {
            airship_engine::units::Prepared::build_plain(
                &launcher.paths,
                &unit.name,
                &unit.launch_id,
                &unit.spec,
            )
            .map_err(storage_error)?
        } else {
            let runtime = runtime
                .ok_or_else(|| error("runtime_not_installed", "runtime adapter unavailable"))?;
            airship_engine::units::Prepared::build(
                &launcher.paths,
                &unit.name,
                &unit.launch_id,
                &unit.spec,
                &runtime,
                exact_resume,
            )
            .map_err(storage_error)?
        };
        launcher
            .spawn(&unit, &launch, prepared)
            .map_err(storage_error)
    })
    .await
    .map_err(|failure| error("internal", failure.to_string()))?
}

async fn transition(
    service: &Service,
    current: &Record,
    phase: moves::Phase,
    to: State,
    evidence: moves::Evidence,
    launch: Option<String>,
) -> Result<(), ErrorRecord> {
    let step = moves::Step {
        key: moves::StepKey {
            move_id: current.binding.id.clone(),
            role: current.role,
            phase,
            phase_epoch: 1,
        },
        driver: current.driver.clone(),
        expected_revision: current.revision,
        to,
        launch_id: launch,
        evidence,
    };
    if current.role == Role::Destination && current.binding.destination != service.host {
        let source = record(service, &current.binding.id, Role::Source).await?;
        if phase == moves::Phase::Transfer {
            transfer(service, &source).await?;
        }
        remote(
            service,
            &source,
            phase_command(phase, current.role),
            json!({"step":step}),
            None,
        )
        .await?;
        return Ok(());
    }
    test_fault(service, &current.binding.id, phase, "before")?;
    let Reply::Attempt { attempt, replay } =
        moves::request(&service.writer, Request::Intent(Box::new(step)))
            .await
            .map_err(failure)?
    else {
        return Err(error("internal", "move intent reply missing"));
    };
    Box::pin(resolve_effect(service, *attempt, replay)).await
}

async fn resolve_effect(
    service: &Service,
    attempt: moves::Attempt,
    replay: bool,
) -> Result<(), ErrorRecord> {
    let _input = if matches!(attempt.step.evidence, moves::Evidence::GoPrepared { .. })
        || attempt.step.key.phase == moves::Phase::Verify
    {
        Some(
            service
                .units
                .as_ref()
                .ok_or_else(|| error("internal", "unit context unavailable"))?
                .move_input_gate
                .lock()
                .await,
        )
    } else {
        None
    };
    let attempt = if _input.is_some() {
        Box::pin(view(service, &attempt.step.key.move_id))
            .await?
            .attempts
            .into_iter()
            .find(|current| current.step.key == attempt.step.key)
            .ok_or_else(|| error("internal", "move input step unavailable"))?
    } else {
        attempt
    };
    if attempt.outcome == moves::Outcome::Completed {
        return Ok(());
    }
    if attempt.outcome == moves::Outcome::Failed {
        return Err(error(
            "preflight_failed",
            attempt.failure.as_deref().unwrap_or("move step failed"),
        ));
    }
    let source = record(service, &attempt.step.key.move_id, Role::Source).await?;
    let destination = record(service, &attempt.step.key.move_id, Role::Destination).await?;
    let result = if attempt.step.key.phase == moves::Phase::Verify {
        Box::pin(verify_destination(
            service,
            &source,
            &destination,
            &attempt.step,
        ))
        .await
    } else {
        Box::pin(effect(
            service,
            &source,
            &destination,
            &attempt.step,
            replay,
        ))
        .await
    };
    let (outcome, evidence, message) = match &result {
        Ok(evidence) => (moves::Outcome::Completed, evidence.clone(), None),
        Err(failure) => (
            if matches!(
                attempt.step.key.phase,
                moves::Phase::Quiesce
                    | moves::Phase::Snapshot
                    | moves::Phase::Transfer
                    | moves::Phase::Prepare
            ) || attempt.step.key.phase == moves::Phase::Verify
                && (failure.message.starts_with("resumed session is blocked")
                    || SystemClock.now().saturating_sub(destination.updated) > 60)
            {
                moves::Outcome::Failed
            } else {
                moves::Outcome::Unknown
            },
            moves::Evidence::None,
            Some(failure.message.chars().take(4096).collect::<String>()),
        ),
    };
    let fault_id = attempt.step.key.move_id.clone();
    let fault_phase = attempt.step.key.phase;
    moves::request(
        &service.writer,
        Request::Resolve {
            key: attempt.step.key,
            driver: source.driver.clone(),
            outcome: outcome.clone(),
            failure: message,
            evidence: Box::new(evidence),
        },
    )
    .await
    .map_err(failure)?;
    if outcome == moves::Outcome::Failed
        && fault_phase == moves::Phase::Quiesce
        && matches!(source.state, State::Leased | State::Quiescing)
    {
        cancel_source(service, &record(service, &fault_id, Role::Source).await?).await?;
        cancel_destination(service, &destination).await?;
    }
    test_fault(service, &fault_id, fault_phase, "after")?;
    result.map(|_| ())
}

async fn advance(service: &Service, id: &str) -> Result<(), ErrorRecord> {
    use moves::{Evidence, Phase};
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let _guard = context.gate.lock().await;
    let view = view(service, id).await?;
    let source = view
        .source
        .ok_or_else(|| error("move_not_found", "source move record missing"))?;
    let source = if source.binding.source == service.host {
        recover_rollback_transition(service, source, &view.attempts).await?
    } else {
        source
    };
    if moves::rollback::forced(&source) {
        if source.binding.source == service.host {
            if source.state == State::RollingBack {
                return rollback_launch(service, &source).await;
            }
            if source.state == State::RolledBack {
                return reconcile_rollback(service, &source).await;
            }
        } else {
            return Ok(());
        }
    }
    if source.binding.source == service.host
        && source.failed_phase == Some(Phase::Quiesce)
        && matches!(
            source.state,
            State::Leased | State::Quiescing | State::Cancelled
        )
        && view
            .attempts
            .iter()
            .any(|attempt| attempt.outcome == moves::Outcome::Failed)
    {
        if source.state != State::Cancelled {
            cancel_source(service, &source).await?;
        }
        if let Some(destination) = view.destination.as_ref() {
            cancel_destination(service, destination).await?;
        }
        return Ok(());
    }
    if source.binding.source == service.host && source.report["transport"]["since"].is_number() {
        let since = source.report["transport"]["since"]
            .as_u64()
            .unwrap_or(SystemClock.now());
        let window = source.report["transport"]["window"].as_u64().unwrap_or(600);
        if SystemClock.now().saturating_sub(since) >= window
            && matches!(source.state, State::Frozen | State::Snapshotted)
        {
            let Reply::Record(restoring) = moves::request(
                &service.writer,
                Request::SelfHeal {
                    id: id.into(),
                    revision: source.revision,
                    stale_before: source.driver.beat,
                },
            )
            .await
            .map_err(failure)?
            else {
                return Err(error("internal", "transport rollback missing"));
            };
            return rollback_launch(service, &restoring).await;
        }
        if SystemClock.now().saturating_sub(since) >= window
            && matches!(source.state, State::Leased | State::Quiescing)
        {
            return cancel_source(service, &source).await;
        }
        if source.report["transport"]["next"]
            .as_u64()
            .is_some_and(|next| next > SystemClock.now())
        {
            return Ok(());
        }
    }
    let destination = match view.destination {
        Some(destination) => destination,
        None if !source.state.terminal() => {
            let saved: airship_engine::units::Unit =
                serde_json::from_value(source.spec["unit"].clone())
                    .map_err(|failure| error("internal", failure.to_string()))?;
            let raw = airship_engine::config::document::Document::load(&service.home)?.resolved(
                Some(&service.host),
                &std::env::var("USER").unwrap_or_default(),
                &service.home,
            )?;
            let host = &raw["hosts"][&service.host];
            let create = moves::Create {
                binding: source.binding.clone(),
                role: Role::Destination,
                driver: source.driver.clone(),
                spec: source.spec.clone(),
                report: source.report.clone(),
                expected_unit_revision: Some(saved.revision),
                destination_name: source.spec["request"]["arguments"]["rename"]
                    .as_str()
                    .filter(|name| !name.is_empty())
                    .unwrap_or(&source.name)
                    .into(),
                weight: saved.spec.weight,
                slots: host["slots"].as_u64().unwrap_or(2),
                heavy_slots: host["heavy_slots"].as_u64().unwrap_or(1),
            };
            if source.binding.destination != service.host {
                remote(
                    service,
                    &source,
                    CommandId::InternalMoveReserve,
                    json!({"create":create}),
                    None,
                )
                .await?
            } else {
                match moves::request(&service.writer, Request::Create(Box::new(create)))
                    .await
                    .map_err(failure)?
                {
                    Reply::Record(record) => *record,
                    _ => return Err(error("internal", "destination recovery response missing")),
                }
            }
        }
        None => return Ok(()),
    };
    let destination =
        if source.binding.source == service.host && source.binding.destination != service.host {
            remote(
                service,
                &source,
                CommandId::InternalMoveReserve,
                if same_move_driver(&source.driver, &destination.driver) {
                    json!({})
                } else {
                    json!({"claim":{"revision":destination.revision,"driver":source.driver}})
                },
                None,
            )
            .await?
        } else {
            destination
        };
    if source.binding.source == service.host
        && source.binding.destination == service.host
        && !destination.state.terminal()
        && !same_move_driver(&source.driver, &destination.driver)
    {
        moves::request(
            &service.writer,
            Request::Claim {
                id: id.into(),
                role: Role::Destination,
                expected_revision: destination.revision,
                driver: source.driver.clone(),
                take_over: true,
            },
        )
        .await
        .map_err(failure)?;
        return Ok(());
    }
    if source.binding.source == service.host && !source.state.terminal() {
        if source.state == State::RollingBack {
            return rollback(service, &source).await;
        }
        if destination.failed_phase == Some(Phase::Start)
            || destination.report["effect_outcome"] == "failed"
            || view
                .attempts
                .iter()
                .any(|attempt| attempt.outcome == moves::Outcome::Failed)
        {
            if matches!(source.state, State::Leased | State::Quiescing) {
                cancel_source(service, &source).await?;
                cancel_destination(service, &destination).await?;
                return Ok(());
            }
            if !matches!(
                destination.state,
                State::Verified | State::Live | State::Committed
            ) {
                return rollback(service, &source).await;
            }
        }
    }
    if destination.binding.destination == service.host
        && (destination.failed_phase == Some(Phase::Start)
            || destination.report["effect_outcome"] == "failed")
    {
        return Ok(());
    }
    if let Some(attempt) = view.attempts.into_iter().find(|attempt| {
        matches!(
            attempt.outcome,
            moves::Outcome::Intended | moves::Outcome::Unknown
        )
    }) {
        if matches!(attempt.step.evidence, Evidence::GoPrepared { .. })
            || attempt.step.key.phase == Phase::Verify
        {
            drop(_guard);
        }
        return Box::pin(resolve_effect(service, attempt, true)).await;
    }
    if destination.binding.destination == service.host
        && SystemClock.now().saturating_sub(source.driver.beat) < 120
        && !source.state.terminal()
        && destination
            .expires
            .is_some_and(|expires| expires < SystemClock.now().saturating_add(3600))
        && !destination.state.terminal()
    {
        moves::request(
            &service.writer,
            Request::Claim {
                id: id.into(),
                role: Role::Destination,
                expected_revision: destination.revision,
                driver: destination.driver.clone(),
                take_over: false,
            },
        )
        .await
        .map_err(failure)?;
        return Ok(());
    }
    if source.binding.source != service.host
        && source.state != State::Committing
        && source.state != State::Released
    {
        return Ok(());
    }
    match source.state {
        State::Leased => {
            let evidence = if source.spec["strategy"] == "handoff" {
                let saved = unit(service, &source.binding.unit).await?;
                let (_, _, ready) = native(service, &saved, false).await?;
                if !ready {
                    return wait_reason(service, &source, "waiting for idle before handoff").await;
                }
                transcript_evidence(service,&saved,format!("Prepare to move hosts. Write a concise handoff to {} with in-flight work, blockers, open decisions and exact next steps, then end your turn. Your transcript will travel with the handoff.",source.spec["handoff_path"].as_str().unwrap_or_default())).await?
            } else {
                Evidence::None
            };
            if matches!(evidence, Evidence::GoPrepared { .. }) {
                drop(_guard);
            }
            return transition(
                service,
                &source,
                Phase::Quiesce,
                State::Quiescing,
                evidence,
                None,
            )
            .await;
        }
        State::Quiescing => {
            if let Err(problem) = Box::pin(trust::ensure(service, &source, &destination)).await {
                wait_reason(service, &source, &problem.message).await?;
                return Err(problem);
            }
            if source.spec["strategy"] == "handoff" {
                let path = Path::new(
                    source.spec["handoff_path"]
                        .as_str()
                        .ok_or_else(|| error("internal", "handoff path missing"))?,
                );
                if handoff_stamp(path) == source.spec["handoff_before"] || !path.is_file() {
                    if SystemClock.now().saturating_sub(source.created) > 300 {
                        cancel_source(service, &source).await?;
                        cancel_destination(service, &destination).await?;
                        return Ok(());
                    }
                    return wait_reason(service, &source, "waiting for the handoff file").await;
                }
            }
            let saved = unit(service, &source.binding.unit).await?;
            let readiness = if source.spec["session_ref"]["id"].is_null() {
                empty_session(service, &saved).await
            } else {
                native(service, &saved, false).await
            };
            let (_, _, ready) = match readiness {
                Ok(ready) => ready,
                Err(failure) if failure.kind == airship_protocol::errors::ExitKind::NotReady => {
                    return wait_reason(service, &source, &failure.message).await;
                }
                Err(failure) => return Err(failure),
            };
            if !ready && source.spec["request"]["arguments"]["when"] != "now" {
                return wait_reason(service, &source, "waiting for turn end").await;
            }
            return transition(
                service,
                &source,
                Phase::Freeze,
                State::Frozen,
                Evidence::None,
                None,
            )
            .await;
        }
        State::Frozen => {
            return transition(
                service,
                &source,
                Phase::Snapshot,
                State::Snapshotted,
                Evidence::None,
                None,
            )
            .await;
        }
        State::Cancelled | State::RolledBack => return Ok(()),
        State::RollingBack => return rollback_launch(service, &source).await,
        _ => {}
    }
    if matches!(destination.state, State::Starting | State::Verified)
        && source.spec["runner"] != true
        && source.spec["command"] != true
    {
        drop(_guard);
    }
    Box::pin(advance_destination(service, id, source, destination)).await
}

async fn advance_destination(
    service: &Service,
    id: &str,
    source: Record,
    destination: Record,
) -> Result<(), ErrorRecord> {
    use moves::{Evidence, Phase};
    match destination.state {
        State::Reserved if source.state == State::Snapshotted => {
            transition(
                service,
                &destination,
                Phase::Transfer,
                State::Staged,
                Evidence::None,
                None,
            )
            .await
        }
        State::Staged => {
            transition(
                service,
                &destination,
                Phase::Prepare,
                State::Prepared,
                Evidence::None,
                None,
            )
            .await
        }
        State::Prepared if source.state == State::Snapshotted => {
            transition(
                service,
                &source,
                Phase::Fence,
                State::Committing,
                Evidence::None,
                None,
            )
            .await
        }
        State::Prepared if source.state == State::Committing => {
            let fence = source
                .fence
                .ok_or_else(|| error("move_frozen", "source fence missing"))?;
            let launch = source.spec["launch_id"]
                .as_str()
                .ok_or_else(|| error("internal", "move launch identity missing"))?
                .to_owned();
            transition(
                service,
                &destination,
                Phase::Start,
                State::Starting,
                Evidence::Fence(fence),
                Some(launch),
            )
            .await
        }
        State::Starting if destination.binding.destination != service.host => Ok(()),
        State::Starting => {
            transition(
                service,
                &destination,
                Phase::Verify,
                State::Verified,
                Evidence::None,
                None,
            )
            .await
        }
        State::Verified if destination.binding.destination != service.host => Ok(()),
        State::Verified if source.spec["runner"] == true || source.spec["command"] == true => {
            let saved = unit(service, &source.binding.unit).await?;
            transition(
                service,
                &destination,
                Phase::Go,
                State::Live,
                Evidence::RunnerGoPrepared {
                    launch: saved.launch_id.clone(),
                    text: moves::options::continuation(
                        &source,
                        &saved.spec.cwd,
                        saved.spec.model.as_deref(),
                        &dependency_notes(service, id)?,
                    ),
                },
                Some(saved.launch_id),
            )
            .await
        }
        State::Verified => {
            use std::os::unix::fs::MetadataExt;
            let saved = unit(service, &source.binding.unit).await?;
            let (reference, _, _) = native(service, &saved, true).await?;
            let path = reference
                .files
                .first()
                .ok_or_else(|| error("preflight_failed", "move transcript missing"))?;
            let path = reference.config.join(path);
            let metadata = std::fs::symlink_metadata(&path)
                .map_err(|failure| error("preflight_failed", failure.to_string()))?;
            let notes = dependency_notes(service, &source.binding.id)?;
            let mut text = moves::options::continuation(
                &source,
                &saved.spec.cwd,
                saved.spec.model.as_deref(),
                &notes,
            );
            if source.spec["strategy"] == "handoff" {
                let bundle = artifact(service, id, "bundle")?;
                let handoff = moves::session::read(&bundle, Path::new("handoff.md"))
                    .map_err(adapter_error)?;
                text.push_str(&format!(
                    "\nContinue from this handoff:\n{}\nThe old transcript is retained at {}.",
                    String::from_utf8_lossy(&handoff),
                    service
                        .home
                        .join("units")
                        .join(&destination.name)
                        .join("moves")
                        .join(id)
                        .join("session")
                        .display()
                ));
            } else if source.spec["strategy"] == "fresh"
                && let Some(prompt) = source.spec["unit"]["spec"]["launch"]["prompt"].as_str()
            {
                text.push_str(&format!("\n{prompt}"));
            }
            let evidence = Evidence::GoPrepared {
                launch: saved.launch_id,
                session: saved
                    .session_id
                    .ok_or_else(|| error("preflight_failed", "move session missing"))?,
                source: airship_engine::delivery::Source {
                    path: path.display().to_string(),
                    device: metadata.dev(),
                    inode: metadata.ino(),
                    offset: metadata.len(),
                },
                text,
            };
            transition(
                service,
                &destination,
                Phase::Go,
                State::Live,
                evidence,
                None,
            )
            .await
        }
        State::Live
            if source.state == State::Committing && source.binding.source != service.host =>
        {
            Ok(())
        }
        State::Live if source.state == State::Committing => {
            let proof = moves::DestinationProof {
                binding: destination.binding.clone(),
                manifest_sha256: destination
                    .manifest_sha256
                    .clone()
                    .ok_or_else(|| error("move_frozen", "manifest missing"))?,
                destination_revision: destination.revision,
                state: destination.state,
                process_stopped: false,
            };
            transition(
                service,
                &source,
                Phase::Release,
                State::Released,
                Evidence::Destination(proof),
                None,
            )
            .await
        }
        State::Live if source.state == State::Released => {
            transition(
                service,
                &destination,
                Phase::Finalize,
                State::Committed,
                Evidence::None,
                None,
            )
            .await
        }
        State::Committed | State::Aborted | State::Expired => Ok(()),
        _ => Err(error(
            "move_frozen",
            "move records require explicit recovery",
        )),
    }
}

pub(super) async fn poll(service: &Service) -> Result<(), ErrorRecord> {
    let Reply::Records(records) =
        moves::request(&service.writer, Request::List { active_only: false })
            .await
            .map_err(failure)?
    else {
        return Err(error("internal", "unexpected move job list"));
    };
    let raw = airship_engine::config::document::Document::load(&service.home)?.resolved(
        Some(&service.host),
        "",
        &service.home,
    )?;
    let days = raw["moves"]["retain_days"].as_u64().unwrap_or(7).max(1);
    let mut ids = std::collections::BTreeSet::new();
    for record in records {
        if record.role == Role::Destination
            && matches!(
                record.state,
                State::Reserved | State::Staged | State::Prepared
            )
            && record
                .expires
                .is_some_and(|expires| expires <= SystemClock.now())
        {
            if let Some(context) = &service.units {
                let _guard = context.gate.lock().await;
                let view = view(service, &record.binding.id).await?;
                if view.attempts.iter().any(|attempt| {
                    attempt.step.key.role == Role::Destination
                        && matches!(
                            attempt.outcome,
                            moves::Outcome::Intended | moves::Outcome::Unknown
                        )
                }) {
                    let _ = abort_local(service, &record).await;
                } else if Box::pin(trust::cleanup(service, &record)).await.is_ok() {
                    let _ = pure_transition(
                        service,
                        &record,
                        moves::Phase::Finalize,
                        State::Expired,
                        moves::Evidence::None,
                    )
                    .await;
                }
            }
            continue;
        }
        if record.role == Role::Source && record.state == State::Released {
            let retained = record.clone();
            let home = service.home.clone();
            let _ = tokio::task::spawn_blocking(move || {
                moves::retention::gc(&home, &retained, SystemClock.now(), days)
            })
            .await;
        }
        if !record.state.terminal()
            || moves::rollback::pending(&record)
            || record.role == Role::Source
                && record.state == State::Cancelled
                && record.failed_phase == Some(moves::Phase::Quiesce)
                && view(service, &record.binding.id)
                    .await?
                    .destination
                    .is_some_and(|peer| !peer.state.terminal())
            || record.state == State::Released
                && view(service, &record.binding.id)
                    .await?
                    .destination
                    .is_some_and(|peer| peer.state != State::Committed)
        {
            ids.insert(record.binding.id);
        }
    }
    for id in ids.into_iter().take(16) {
        if let Ok(source) = record(service, &id, Role::Source).await {
            let stale_before = SystemClock.now().saturating_sub(
                raw["moves"]["self_heal_min"]
                    .as_u64()
                    .unwrap_or(30)
                    .saturating_mul(60),
            );
            if source.binding.source == service.host
                && matches!(source.state, State::Frozen | State::Snapshotted)
                && source.driver.beat <= stale_before
            {
                if let Some(context) = &service.units {
                    let _guard = context.gate.lock().await;
                    if let Ok(Reply::Record(restoring)) = moves::request(
                        &service.writer,
                        Request::SelfHeal {
                            id: id.clone(),
                            revision: source.revision,
                            stale_before,
                        },
                    )
                    .await
                    {
                        let _ = rollback_launch(service, &restoring).await;
                    }
                }
                continue;
            }
        }
        if let Err(failure) = Box::pin(advance(service, &id)).await
            && failure.kind == airship_protocol::errors::ExitKind::NotReady
        {
            let source = record(service, &id, Role::Source).await?;
            if source.binding.source == service.host
                && matches!(source.state, State::Leased | State::Quiescing)
            {
                wait_reason(service, &source, &failure.message).await?;
            }
        }
    }
    Ok(())
}

fn outcome(view: &View, detached: bool) -> Result<Value, ErrorRecord> {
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

async fn wait_move(service: &Service, id: &str, timeout: Duration) -> DispatchResult {
    let until = tokio::time::Instant::now() + timeout;
    loop {
        let view = view(service, id).await?;
        let data = outcome(&view, false)?;
        if let Some(source) = &view.source
            && source.failed_phase.is_some()
            && source.state == State::Committing
        {
            let committed = view.destination.as_ref().is_some_and(|destination| {
                matches!(
                    destination.state,
                    State::Verified | State::Live | State::Committed
                )
            });
            let mut failure = error(
                if committed {
                    "move_release_pending"
                } else {
                    "move_frozen"
                },
                "move requires destination recovery; resume it when the service is reachable",
            );
            failure.details = data;
            return Err(failure);
        }
        match data["outcome"].as_str() {
            Some("moved") => return Ok((data, None)),
            Some("cancelled") => {
                let source = view.source.as_ref();
                let mut failure = error(
                    "move_cancelled",
                    source
                        .and_then(|source| source.error.as_deref())
                        .unwrap_or("move cancelled before freeze"),
                );
                failure.hint = source.and_then(|source| source.hint.clone());
                failure.details = data;
                return Err(failure);
            }
            Some("rolled_back") => {
                let mut failure = error(
                    "move_rolled_back",
                    "move rolled back; the source session was restored",
                );
                failure.details = data;
                return Err(failure);
            }
            _ => {}
        }
        if tokio::time::Instant::now() >= until {
            let mut failure = error(
                "move_in_progress",
                "move continues as a durable service job",
            );
            failure.details = data;
            return Err(failure);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn move_id(timestamp: u64, name: &str, key: &str) -> String {
    let days = timestamp / 86400;
    let z = days as i64 + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    let seconds = timestamp % 86400;
    format!(
        "mv-{year:04}{month:02}{day:02}T{:02}{:02}{:02}-{}-{}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60,
        name.chars().take(32).collect::<String>(),
        key.get(..4).unwrap_or_default()
    )
}

async fn apply_landing_options(
    service: &Service,
    config: &Value,
    spec: &mut airship_engine::units::Spec,
    arguments: &Value,
) -> Result<Vec<airship_protocol::public::Warning>, ErrorRecord> {
    let roster = super::runtime_cmds::cached_roster(service, &spec.runtime).await?;
    let models: Vec<_> = roster
        .models
        .into_iter()
        .map(|model| airship_engine::config::models::RosterModel {
            id: model.id,
            window: model.window,
            efforts: model.efforts,
        })
        .collect();
    moves::options::apply_with_roster(config, &service.host, spec, arguments, &models)
}

async fn destination_facts(
    service: &Service,
    caller: &mut VerifiedCaller,
    host: &str,
    command: CommandId,
    arguments: Value,
) -> Result<Value, ErrorRecord> {
    let invocation = Invocation {
        command,
        arguments: arguments.as_object().cloned().unwrap_or_default(),
        options: Default::default(),
    };
    if host == service.host {
        return match command {
            CommandId::Status => {
                let mut facts = json!({"id":service.host});
                super::placement::publish(service, &mut facts).await?;
                Ok(json!({"hosts":[facts]}))
            }
            CommandId::ModelsLs => super::runtime_cmds::runtime_reads(service, &invocation)
                .await
                .map(|(facts, _)| facts),
            _ => Err(error("internal", "unsupported local move facts request")),
        };
    }
    destination_generation(service, host).await?;
    tokio::time::timeout(
        Duration::from_secs(10),
        super::config::remote(service, caller, invocation, host, None),
    )
    .await
    .map_err(|_| error("unreachable", "destination move facts timed out"))?
}

async fn preflight_probe(service: &Service, request: &Value) -> Result<Value, ErrorRecord> {
    let saved: airship_engine::units::Unit = serde_json::from_value(request["unit"].clone())
        .map_err(|_| error("invalid_value", "Invalid probe unit"))?;
    let source: moves::preflight::Source = serde_json::from_value(request["source"].clone())
        .map_err(|_| error("invalid_value", "Invalid source preflight facts"))?;
    if source.tools.len() > 64
        || source.ports.len() > 128
        || source
            .tools
            .iter()
            .any(|tool| !moves::preflight::probe_tool(tool))
    {
        return Err(error(
            "invalid_value",
            "Preflight probe exceeds supported tool or port bounds",
        ));
    }
    let id = request["move_id"]
        .as_str()
        .ok_or_else(|| error("invalid_value", "Probe move identity missing"))?;
    let requested = request["workspace"].as_str();
    let workspace = match requested {
        Some(path) => moves::landing::inspect(&service.home, &destination_home()?, path)
            .map_err(adapter_error),
        None => artifact(service, id, "workspace").map(|path| moves::landing::Landing {
            missing: !path.exists(),
            path,
        }),
    };
    let landing = workspace
        .as_ref()
        .ok()
        .map(|workspace| workspace.path.clone());
    let raw = units::raw_config(&service.home)?;
    let mut loader = airship_engine::framework::Loader::new(&service.home);
    loader.native_modes = airship_framework_default::NATIVE_MODES
        .iter()
        .copied()
        .collect();
    loader.bundled = airship_framework_default::RESOURCES
        .iter()
        .map(|resource| (resource.path, resource.bytes))
        .collect();
    loader.setting_overrides = raw["framework_settings"].clone();
    let framework = loader.active(
        saved.spec.framework.split('@').next().unwrap_or("none"),
        &raw["framework_overrides"],
    );
    let workspace_mode = source.workspace_mode.clone();
    let required = moves::preflight::requirements(&framework.document, &saved.spec.role);
    if required.len() > 64 {
        return Err(error(
            "invalid_value",
            "Destination framework exceeds command probe bound",
        ));
    }
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "Runtime context unavailable"))?;
    let mut environment: BTreeMap<_, _> = std::env::vars().collect();
    if saved.host == service.host {
        environment.extend(saved.spec.launch.env.clone());
    }
    let config = context
        .runtimes
        .get(&saved.spec.runtime)
        .map(|runtime| {
            runtime.configure_environment(
                &service.home.join("units").join(&saved.name),
                &mut environment,
            );
            runtime.read_adapter().config_home(&environment)
        })
        .unwrap_or_else(|| service.home.clone());
    let trust_check = match (&workspace, context.runtimes.get(&saved.spec.runtime)) {
        (Ok(workspace), Some(runtime)) if !airship_engine::units::plain::is_plain(&saved.spec) => {
            let inspected = runtime
                .move_trust_probe(&environment, &workspace.path, workspace.missing)
                .map_err(adapter_error);
            match inspected {
                Ok(()) => moves::options::check(
                    "session.trust",
                    "pass",
                    "Destination trust can be prepared before freeze",
                    "",
                ),
                Err(failure) => moves::options::check(
                    "session.trust",
                    "fail",
                    failure.message,
                    "Repair destination runtime trust before moving",
                ),
            }
        }
        _ if airship_engine::units::plain::is_plain(&saved.spec) => moves::options::check(
            "session.trust",
            "pass",
            "Command launch requires no native folder trust",
            "",
        ),
        _ => moves::options::check(
            "session.trust",
            "fail",
            "Destination runtime trust could not be inspected",
            "Restore destination runtime and path inspection",
        ),
    };
    let mcp_files = context
        .runtimes
        .get(&saved.spec.runtime)
        .map(|runtime| runtime.read_adapter().mcp_config_files(&config))
        .unwrap_or_default();
    let home = service.home.clone();
    let requirements = framework.document["requires"]["commands"].clone();
    let mut facts = tokio::task::spawn_blocking(move || {
        moves::preflight::probe(&home, &mcp_files, &source, &required, &requirements)
    })
    .await
    .map_err(|failure| error("internal", failure.to_string()))?;
    facts["trust_check"] = trust_check;
    facts["lands_at"] = json!(landing);
    facts["workspace_missing"] = json!(workspace.as_ref().ok().map(|workspace| workspace.missing));
    facts["workspace_explicit"] = json!(requested.is_some());
    facts["workspace_check"] = match workspace {
        Ok(workspace) => moves::options::check(
            "dest.path",
            "info",
            format!(
                "Destination checkout: {}{}",
                workspace.path.display(),
                if workspace.missing {
                    " (created during prepare)"
                } else {
                    " (empty folder)"
                }
            ),
            moves::landing::REMEDY,
        ),
        Err(failure) => {
            moves::options::check("dest.path", "fail", failure.message, moves::landing::REMEDY)
        }
    };
    let mut checks = Vec::new();
    if landing.is_some()
        && (framework.document["move"]["preflight"]["exec"].is_object()
            || framework.document["move"]["preflight"]["exec"].is_string())
    {
        let result = super::session_cmds::framework_hook(service,&framework,"/move/preflight/exec","move.preflight","move-check",json!({"side":"dst","unit":airship_engine::units::public_unit(&saved),"spec":saved.spec,"process_tree":[],"cwd":landing,"repo":{},"mode":workspace_mode}),framework.document["move"]["preflight"]["timeout_s"].as_u64().unwrap_or(10).clamp(1,10)).await;
        match result {
            Ok(result)=>checks.extend(result["checks"].as_array().into_iter().flatten().cloned()),
            Err(failure)=>checks.push(moves::options::check("framework.preflight","fail",failure.message,"Repair the destination framework preflight hook or use --leave framework.preflight")),
        }
    }
    for check in &mut checks {
        let id = check["id"].as_str().unwrap_or("preflight");
        check["id"] = json!(if id.starts_with("framework.") {
            id.to_owned()
        } else {
            format!("framework.{id}")
        });
        check["area"] = json!("framework");
        check["leavable"] = json!(true);
        if !matches!(
            check["level"].as_str(),
            Some("pass" | "info" | "warn" | "wait" | "fail")
        ) {
            check["level"] = json!("fail");
        }
    }
    checks.push(moves::options::check(
        "framework.destination",
        if framework.failure.is_some() {
            "fail"
        } else {
            "pass"
        },
        format!(
            "Destination framework {}: {}",
            saved.spec.framework,
            framework
                .failure
                .as_ref()
                .map(|failure| failure.message.as_str())
                .unwrap_or("requirements inspected")
        ),
        "Restore the configured destination framework",
    ));
    facts["framework_checks"] = json!(checks);
    Ok(facts)
}

pub(super) struct PreflightInspection {
    on_move: String,
    framework: Value,
    carry: moves::session::Carry,
    pub(super) saved: airship_engine::units::Unit,
    reference: moves::session::SessionRef,
    identity: String,
    ready: bool,
    moving: bool,
    native_failure: Option<ErrorRecord>,
    projection: Value,
    workspace: Vec<Value>,
    auxiliary: moves::preflight::Source,
    framework_checks: Vec<Value>,
    move_id: String,
}

impl PreflightInspection {
    fn value(&self) -> Value {
        json!({"on_move":self.on_move,"framework":self.framework,"carry":self.carry,
            "saved":self.saved,"reference":self.reference,"identity":self.identity,
            "ready":self.ready,"moving":self.moving,"native_failure":self.native_failure,"projection":self.projection,
            "workspace":self.workspace,"auxiliary":self.auxiliary,
            "framework_checks":self.framework_checks,"move_id":self.move_id})
    }
    fn decode(value: &Value) -> Result<Self, ErrorRecord> {
        macro_rules! field {
            ($name:literal) => {
                serde_json::from_value(value[$name].clone()).map_err(|_| {
                    error(
                        "delegation_invalid",
                        concat!("invalid source inspection: ", $name),
                    )
                })?
            };
        }
        Ok(Self {
            on_move: field!("on_move"),
            framework: field!("framework"),
            carry: field!("carry"),
            saved: field!("saved"),
            reference: field!("reference"),
            identity: field!("identity"),
            ready: field!("ready"),
            moving: field!("moving"),
            native_failure: field!("native_failure"),
            projection: field!("projection"),
            workspace: field!("workspace"),
            auxiliary: field!("auxiliary"),
            framework_checks: field!("framework_checks"),
            move_id: field!("move_id"),
        })
    }
}

pub(super) async fn inspect_preflight(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
) -> Result<PreflightInspection, ErrorRecord> {
    let target = text(invocation, "target");
    if let Some((host, name)) = target.split_once(':')
        && host != service.host
    {
        let probe = Invocation {
            command: CommandId::InternalMoveCheckSource,
            arguments: json!({"id":name}).as_object().cloned().unwrap_or_default(),
            options: Default::default(),
        };
        let data = Box::pin(forward_live(
            service,
            caller,
            probe,
            host,
            Some(json!(invocation).to_string()),
            None,
        ))
        .await?;
        let source = PreflightInspection::decode(&data)?;
        if source.saved.host != host || (source.saved.name != name && source.saved.id != name) {
            return Err(error(
                "delegation_invalid",
                "source inspection target differs",
            ));
        }
        return Ok(source);
    }
    let name = target
        .strip_prefix(&format!("{}:", service.host))
        .unwrap_or(target);
    let mut saved =
        airship_engine::units::resolve_target(&units::snapshot(service).await?.units, name)
            .filter(|unit| unit.closed.is_none())
            .cloned()
            .ok_or_else(|| error("unit_not_found", "move target is unavailable"))?;
    if service.home.starts_with(Path::new(&saved.spec.cwd)) {
        return Err(error(
            "preflight_failed",
            "source workspace contains managed state; choose a separate workspace",
        ));
    }
    if saved.phase != "live" && invocation.command != CommandId::MoveCheck {
        return Err(error("not_running", "move requires a live unit"));
    }
    let (on_move, _) = move_policy(service, &saved)?;
    if on_move == "refuse" && invocation.command != CommandId::MoveCheck {
        return Err(error("preflight_failed", "the unit role refuses moves"));
    }

    if let Some(name) = invocation
        .arguments
        .get("rename")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        && !airship_engine::units::valid_name(name)
    {
        return Err(error("invalid_value", "invalid destination name"));
    }
    for leave in moves::options::leaves(invocation.arguments.get("leave").unwrap_or(&Value::Null)) {
        if !matches!(leave.as_str(), "ws.nested_repo" | "git.submodule_dirty")
            && !leave.starts_with("framework.")
        {
            return Err(error(
                "preflight_failed",
                "only declared leavable checks may be left behind",
            ));
        }
    }
    let native_result = if saved.session_id.is_none() && saved.spec.runner.is_none() {
        empty_session(service, &saved).await
    } else {
        native(service, &saved, false).await
    };
    let (reference, identity, ready, native_failure) = match native_result {
        Ok((reference, identity, ready)) => (reference, identity, ready, None),
        Err(failure) if invocation.command == CommandId::MoveCheck => (
            moves::session::SessionRef {
                id: None,
                config: service.home.clone(),
                files: Vec::new(),
                locks: Vec::new(),
                live_records: None,
                bytes: 0,
                warnings: Vec::new(),
                runtime_version: None,
            },
            String::new(),
            false,
            Some(failure),
        ),
        Err(failure) => return Err(failure),
    };
    let projection = super::observations::projection(service, &saved).await?.data;
    observed_context(&mut saved, &projection);
    let workspace = PathBuf::from(&saved.spec.cwd);
    let home = service.home.clone();
    let workspace_checks =
        tokio::task::spawn_blocking(move || moves::options::workspace_checks(&workspace, &home))
            .await
            .map_err(|failure| error("internal", failure.to_string()))?;
    let framework = move_framework(service, &saved)?;
    let root = units::snapshot(service)
        .await?
        .launches
        .into_iter()
        .find(|launch| launch.id == saved.launch_id)
        .and_then(|launch| launch.root);
    let tree = if let Some(root) =
        root.filter(|_| native_failure.is_none() && saved.phase == "live")
    {
        tokio::task::spawn_blocking(move || {
            let managed = root.managed().map_err(storage_error)?;
            let members = airship_engine::observations::process::descendants(&managed.process).map_err(|failure|error("preflight_failed",failure.to_string()))?;
            members.into_iter().map(|identity| {
                let process = NativeProcessInspector.inspect(identity.pid).map_err(|failure|error("preflight_failed",failure.to_string()))?;
                if process.identity != identity { return Err(error("preflight_failed","Source process identity changed during preflight")); }
                let (argv,cwd) = airship_engine::observations::process::launch_details(&identity).map_err(|failure|error("preflight_failed",failure.to_string()))?;
                Ok(json!({"pid":identity.pid,"argv":argv,"cwd":cwd,"executable":process.executable}))
            }).collect::<Result<Vec<_>,ErrorRecord>>()
        }).await.map_err(|failure|error("internal",failure.to_string()))??
    } else {
        Vec::new()
    };
    let trust = service
        .writer
        .submit(DbRequest::Repos(airship_engine::repos::Request::List))
        .await
        .map_err(storage_error)?;
    let repo_identity =
        airship_engine::repos::inspect(&units::executable("git"), Path::new(&saved.spec.cwd))
            .await
            .ok();
    let trusted = match (trust, repo_identity) {
        (airship_engine::storage::DbReply::Repos(value), Some((path, identity))) => {
            value["repos"].as_array().into_iter().flatten().any(|repo| {
                repo["path"].as_str() == path.to_str()
                    && repo["identity"] == identity
                    && repo["trusted"] == true
            })
        }
        _ => false,
    };
    let root = PathBuf::from(&saved.spec.cwd);
    let config = reference.config.clone();
    let mcp_files = service
        .units
        .as_ref()
        .and_then(|context| context.runtimes.get(&saved.spec.runtime))
        .map(|runtime| runtime.read_adapter().mcp_config_files(&config))
        .unwrap_or_default();
    let document = framework.document.clone();
    let processes = tree.clone();
    let after = flag(invocation, "after_blockers");
    let auxiliary = tokio::task::spawn_blocking(move || {
        moves::preflight::inspect(&root, &mcp_files, &document, &processes, trusted, after)
    })
    .await
    .map_err(|failure| error("internal", failure.to_string()))?
    .map_err(adapter_error)?;
    let framework_checks = if framework.document["move"]["preflight"]["exec"].is_object()
        || framework.document["move"]["preflight"]["exec"].is_string()
    {
        let result = if tree.is_empty() || native_failure.is_some() {
            Err(error(
                "preflight_failed",
                "Source process ownership unavailable for framework preflight",
            ))
        } else {
            super::session_cmds::framework_hook(service,&framework,"/move/preflight/exec","move.preflight","move-check",json!({"side":"src","unit":airship_engine::units::public_unit(&saved),"spec":saved.spec,"process_tree":tree,"cwd":saved.spec.cwd,"repo":{},"mode":if Path::new(&saved.spec.cwd).join(".git").exists(){"git"}else{"directory"}}),framework.document["move"]["preflight"]["timeout_s"].as_u64().unwrap_or(10).clamp(1,10)).await
        };
        match result {
            Ok(result) => result["checks"].as_array().cloned().unwrap_or_default(),
            Err(failure) => vec![moves::options::check(
                "framework.preflight",
                "fail",
                failure.message,
                "Repair the framework preflight hook or use --leave framework.preflight",
            )],
        }
    } else {
        Vec::new()
    };
    let move_id = if let Some(id) = invocation.options.get("move_id").and_then(Value::as_str) {
        id.to_owned()
    } else {
        format!(
            "mv-check-{}",
            airship_engine::units::new_launch_id().map_err(storage_error)?
        )
    };
    let carry = if reference.id.is_none() {
        moves::session::strategy(&reference, true).map_err(adapter_error)?
    } else {
        let context = service
            .units
            .as_ref()
            .ok_or_else(|| error("internal", "unit context unavailable"))?;
        let runtime = context
            .runtimes
            .get(&saved.spec.runtime)
            .or_else(|| {
                saved
                    .spec
                    .runner
                    .as_ref()
                    .and_then(|_| context.runtimes.values().next())
            })
            .ok_or_else(|| error("runtime_not_installed", "session runtime unavailable"))?;
        runtime
            .carry_strategy(&reference, runtime.idle_resume())
            .map_err(adapter_error)?
    };
    let moving = airship_engine::units::move_hooks::moving(&service.writer, &saved.id)
        .await
        .map_err(storage_error)?;
    Ok(PreflightInspection {
        moving,
        on_move,
        framework: framework.document,
        carry,
        saved,
        reference,
        identity,
        ready,
        native_failure,
        projection,
        workspace: workspace_checks,
        auxiliary,
        framework_checks,
        move_id,
    })
}

async fn preflight(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
) -> Result<
    (
        airship_engine::units::Unit,
        moves::session::SessionRef,
        String,
        Value,
    ),
    ErrorRecord,
> {
    let source = Box::pin(inspect_preflight(service, caller, invocation)).await?;
    preflight_destination(service, caller, invocation, &source).await
}

async fn preflight_destination(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    source: &PreflightInspection,
) -> Result<
    (
        airship_engine::units::Unit,
        moves::session::SessionRef,
        String,
        Value,
    ),
    ErrorRecord,
> {
    let saved = source.saved.clone();
    let reference = source.reference.clone();
    let identity = source.identity.clone();
    let ready = source.ready;
    let native_failure = source.native_failure.clone();
    let on_move = source.on_move.as_str();
    let mut strategy = source.carry.clone();
    if text(invocation, "carry") == "handoff" {
        strategy.strategy = moves::session::CarryStrategy::Handoff;
        strategy.reason = "explicit handoff request".into();
    }
    if text(invocation, "carry") == "resume"
        && strategy.strategy != moves::session::CarryStrategy::Resume
        && saved.spec.runner.is_none()
        && invocation.command != CommandId::MoveCheck
    {
        return Err(error(
            "preflight_failed",
            "exact resume requires an established session",
        ));
    }
    let selected = selected_destination(service, invocation, &saved).await?;
    let raw = airship_engine::config::document::Document::load(&service.home)?.resolved(
        Some(&selected),
        "",
        &service.home,
    )?;
    use moves::options::{check, complete_checks, context_check, runtime_check, version_check};
    let runtime_facts = Box::pin(destination_facts(
        service,
        caller,
        &selected,
        CommandId::ModelsLs,
        json!({"runtime":saved.spec.runtime,"all":true,"refresh":flag(invocation,"fresh")}),
    ))
    .await;
    let projection = &source.projection;
    let observed_tokens = projection["ctx_tokens"]
        .as_u64()
        .or_else(|| projection["observation"]["ctx_tokens"].as_u64());
    let mut target_spec = saved.spec.clone();
    let roster: Vec<_> = runtime_facts
        .as_ref()
        .ok()
        .and_then(|facts| facts["hosts"][0]["runtimes"][&saved.spec.runtime]["models"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|model| {
            Some(airship_engine::config::models::RosterModel {
                id: model["id"].as_str()?.into(),
                window: model["window"].as_u64(),
                efforts: model["efforts"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect(),
            })
        })
        .collect();
    let resolution = moves::options::apply_with_roster(
        &raw,
        &selected,
        &mut target_spec,
        &json!(invocation.arguments),
        &roster,
    );
    let mut checks = vec![
        check("unit.exists", "pass", "Managed source unit exists", ""),
        check(
            "unit.alive",
            if saved.phase == "live" {
                "pass"
            } else {
                "fail"
            },
            if saved.phase == "live" {
                "Source unit is live"
            } else {
                "Source unit is finished; nothing to move"
            },
            "Restart the source unit before moving",
        ),
        check(
            "unit.not_moving",
            if source.moving { "fail" } else { "pass" },
            "Source move lease",
            "Inspect the active move with airship move ls before starting another",
        ),
        check(
            "unit.on_move",
            if on_move == "refuse" { "fail" } else { "pass" },
            format!("Role move policy is {on_move}"),
            "",
        ),
        check(
            "unit.runtime_movable",
            "pass",
            "Runtime provided a native carry strategy",
            "",
        ),
        check(
            "unit.adopted",
            "pass",
            "Runtime process and pane ownership are verified",
            "",
        ),
        check(
            "unit.self",
            "info",
            "Moving callers must detach from the source",
            "Use --detach when moving your own unit",
        ),
        check(
            "session.id",
            if reference.id.is_some() {
                "pass"
            } else {
                "info"
            },
            if reference.id.is_some() {
                "Exact native session is available"
            } else {
                "No established session; destination starts fresh"
            },
            "",
        ),
        check(
            "session.strategy",
            if strategy.strategy == moves::session::CarryStrategy::Handoff {
                "warn"
            } else {
                "info"
            },
            &strategy.reason,
            if strategy.strategy == moves::session::CarryStrategy::Handoff {
                "Use --carry resume only when the runtime supports exact resume"
            } else {
                ""
            },
        ),
        check(
            "session.exclusive",
            "pass",
            "Native session ownership is verified; freeze will recheck quiescence",
            "",
        ),
        check(
            "shared.idle",
            if ready {
                "pass"
            } else if text(invocation, "when") == "now" {
                "info"
            } else {
                "wait"
            },
            if ready {
                "Ready for freeze"
            } else {
                "Source is not idle"
            },
            if ready {
                ""
            } else {
                "Wait for turn end or use --when now to interrupt the current turn"
            },
        ),
        check(
            "shared.hard_wait",
            "pass",
            "Verified process tree has no detected irreversible workspace operation",
            "",
        ),
        check(
            "shared.children",
            "info",
            "Source runtime descendants stop at freeze; managed child units remain on their hosts",
            "",
        ),
    ];
    if let Some(failure) = &native_failure {
        let waiting = failure.kind == airship_protocol::errors::ExitKind::NotReady;
        for check in checks.iter_mut().filter(|check| {
            matches!(
                check["id"].as_str(),
                Some("session.id" | "session.exclusive" | "unit.adopted" | "shared.hard_wait")
            )
        }) {
            check["level"] = json!(if waiting { "wait" } else { "fail" });
            check["title"] = json!(failure.message);
            check["remedy"] = json!(if waiting {
                "Wait for the active source operation or dialog to finish"
            } else {
                "Restore verified source session and runtime process ownership before moving"
            });
        }
    }
    if !reference.warnings.is_empty()
        && let Some(check) = checks.iter_mut().find(|check| check["id"] == "session.id")
    {
        check["level"] = json!("warn");
        check["detail"] = json!(reference.warnings);
        check["remedy"] = json!("Remove unsupported session sidecars before using --strict");
    }
    match resolution {
        Ok(warnings) => {
            checks.push(context_check(&saved.spec, &target_spec, observed_tokens));
            let changed = target_spec.model != saved.spec.model
                || target_spec.launch.provider != saved.spec.launch.provider;
            checks.push(check(
                "session.model",
                if changed { "warn" } else { "pass" },
                format!(
                    "Landing model: {}; provider: {}",
                    target_spec.model.as_deref().unwrap_or("runtime default"),
                    target_spec
                        .launch
                        .provider
                        .as_ref()
                        .and_then(|provider| provider["id"].as_str())
                        .unwrap_or("native")
                ),
                if changed {
                    "Use --model MODEL to select the landing model explicitly"
                } else {
                    ""
                },
            ));
            for warning in warnings
                .into_iter()
                .filter(|warning| warning.message == "the context ceiling could not be checked")
            {
                if let Some(check) = checks
                    .iter_mut()
                    .find(|check| check["id"] == "session.ctx_limit")
                {
                    check["level"] = json!("warn");
                    check["detail"] = json!(warning.message);
                }
            }
        }
        Err(failure) => {
            let id = if failure.code == "invalid_ctx_limit" {
                "session.ctx_limit"
            } else {
                "session.model"
            };
            let mut failed = check(
                id,
                "fail",
                failure.message,
                if id == "session.ctx_limit" {
                    format!(
                        "Choose --ctx-limit N in the valid range: {}",
                        failure.details
                    )
                } else {
                    "Choose a model, provider and effort supported on the destination".into()
                },
            );
            failed["details"] = failure.details;
            checks.push(failed);
        }
    }
    checks.extend(source.workspace.clone());
    let leaves = moves::options::leaves(invocation.arguments.get("leave").unwrap_or(&Value::Null));
    checks.push(check(
        "ws.left_behind",
        "info",
        if leaves.is_empty() {
            "No explicit exclusions".into()
        } else {
            format!(
                "Explicit exclusions: {}",
                leaves.into_iter().collect::<Vec<_>>().join(", ")
            )
        },
        "",
    ));
    let facts = Box::pin(destination_facts(
        service,
        caller,
        &selected,
        CommandId::Status,
        json!({"brief":true}),
    ))
    .await;
    let host = &raw["hosts"][&selected];
    match facts {
        Ok(facts) => {
            let facts = facts["hosts"]
                .as_array()
                .and_then(|hosts| hosts.iter().find(|host| host["id"] == selected))
                .cloned()
                .unwrap_or(facts);
            checks.push(check(
                "dest.reachable",
                "pass",
                "Destination service replied over its verified channel",
                "",
            ));
            checks.push(version_check(&selected, &facts));
            let capacity = &facts["capacity"];
            let accepts = capacity["accepts"]
                .as_array()
                .or_else(|| host["accepts"].as_array());
            checks.push(check(
                "dest.accepts",
                if accepts.is_some_and(|roles| {
                    !roles
                        .iter()
                        .any(|role| role == &saved.spec.role || role == "all")
                }) || host["enabled"] == false
                {
                    "fail"
                } else {
                    "pass"
                },
                "Destination role admission",
                "Choose a host that accepts this role",
            ));
            let own = u64::from(selected == saved.host && saved.phase == "live");
            let heavy = saved.spec.weight.as_deref() == Some("heavy");
            let available = capacity["slots"].as_u64().map(|slots| {
                slots.saturating_sub(
                    capacity["used"]
                        .as_u64()
                        .unwrap_or(0)
                        .saturating_sub(own)
                        .saturating_add(capacity["reserved"].as_u64().unwrap_or(0)),
                )
            });
            let heavy_available = capacity["heavy_slots"].as_u64().map(|slots| {
                slots.saturating_sub(
                    capacity["heavy_used"]
                        .as_u64()
                        .unwrap_or(0)
                        .saturating_sub(if heavy { own } else { 0 }),
                )
            });
            checks.push(check(
                "dest.capacity",
                if available == Some(0) || heavy && heavy_available == Some(0) {
                    "fail"
                } else if available.is_none() || heavy && heavy_available.is_none() {
                    "warn"
                } else {
                    "pass"
                },
                format!(
                    "Destination slots available: {}; heavy: {}; reservations: {}",
                    available.map_or("unknown".into(), |n| n.to_string()),
                    heavy_available.map_or("unknown".into(), |n| n.to_string()),
                    capacity["reserved"]
                ),
                "Free a destination slot or choose --to auto",
            ));
            for (id, field, minimum) in [
                (
                    "dest.memory",
                    "mem_free_pct",
                    host["min_free_pct"].as_f64().unwrap_or(10.0),
                ),
                (
                    "dest.disk",
                    "disk_free_gb",
                    host["min_disk_gb"].as_f64().unwrap_or(5.0).max(5.0),
                ),
            ] {
                let value = facts["metrics"][field]
                    .as_f64()
                    .filter(|value| value.is_finite() && *value >= 0.0);
                checks.push(check(
                    id,
                    match value {
                        Some(value) if value >= minimum => "pass",
                        Some(_) => "fail",
                        None => "warn",
                    },
                    format!(
                        "Destination {field}: {}; minimum {minimum}",
                        value.map_or("unknown".into(), |value| value.to_string())
                    ),
                    "Free destination resources or choose another host",
                ));
            }
        }
        Err(failure) => {
            checks.push(check(
                "dest.reachable",
                "fail",
                failure.message,
                "Restore the enrolled destination service channel or choose another host",
            ));
            checks.push(version_check(&selected, &Value::Null));
        }
    }
    checks.push(check(
        "dest.same_host",
        "info",
        if selected == saved.host {
            "Both move roles use this service"
        } else {
            "Move uses separate enrolled host services"
        },
        "",
    ));
    let permissions = permission_mode(&host["permissions"]);
    let framework = &source.framework;
    let role = &framework["roles"][&saved.spec.role];
    let required = role["permissions"]["requires_unattended"]
        .as_str()
        .or_else(|| role["requires_unattended"].as_str());
    let stricter = |mode| match mode {
        "unattended" => 2,
        "auto" => 1,
        _ => 0,
    };
    let mut permission_check = check(
        "dest.permissions",
        if required == Some("required") && permissions != "unattended" {
            "fail"
        } else if stricter(permissions) < stricter(saved.spec.permissions.as_str())
            || required == Some("recommended") && permissions != "unattended"
        {
            "warn"
        } else {
            "pass"
        },
        format!(
            "Destination permissions: {permissions}; source: {}",
            saved.spec.permissions
        ),
        format!(
            "Choose another host or run airship host set {selected} --permissions unattended --confirm 'unattended {selected}'"
        ),
    );
    permission_check["command"] = json!([
        "airship",
        "host",
        "set",
        selected,
        "--permissions",
        "unattended",
        "--confirm",
        format!("unattended {selected}")
    ]);
    permission_check["operator_only"] = json!(true);
    checks.push(permission_check);
    match runtime_facts {
        Ok(facts) => {
            let runtime = &facts["hosts"][0]["runtimes"][&saved.spec.runtime];
            checks.push(runtime_check(
                &selected,
                &saved.spec.runtime,
                reference.runtime_version.as_deref(),
                runtime,
                target_spec.launch.provider.is_some(),
            ));
            if target_spec.launch.provider.is_none()
                && let Some(model) = target_spec.model.as_deref()
                && runtime["models"].as_array().is_some_and(|models| {
                    !models.is_empty() && !models.iter().any(|entry| entry["id"] == model)
                })
                && let Some(check) = checks
                    .iter_mut()
                    .find(|check| check["id"] == "session.model")
            {
                check["level"] = json!("warn");
                check["detail"] = json!(format!(
                    "{model} is absent from the destination roster; explicit models are still attempted"
                ));
                check["remedy"] = json!("Choose --model MODEL from the destination roster");
            }
        }
        Err(failure) => checks.push(check(
            "session.dest_cli",
            "warn",
            failure.message,
            "Check destination runtime installation and login with airship runtimes ls",
        )),
    }
    let names = if selected == service.host {
        Ok(json!({"units":units::snapshot(service).await?.units}))
    } else {
        destination_facts(service, caller, &selected, CommandId::Ls, json!({})).await
    };
    let name = if text(invocation, "rename").is_empty() {
        saved.name.as_str()
    } else {
        text(invocation, "rename")
    };
    checks.push(check(
        "dest.name",
        match names {
            Ok(ref names)
                if names["units"].as_array().is_some_and(|units| {
                    units.iter().any(|unit| {
                        unit["name"] == name
                            && unit["closed"].is_null()
                            && !(selected == service.host && unit["id"] == saved.id)
                    })
                }) =>
            {
                "fail"
            }
            Ok(_) => "pass",
            Err(_) => "warn",
        },
        format!("Destination unit name: {name}"),
        "Choose --rename NEW for an unused destination name",
    ));
    let probe_request = json!({"schema":"airship/move-probe/v1","source":source.auxiliary,"unit":saved,"move_id":source.move_id,"workspace":invocation.arguments.get("workspace")});
    let auxiliary_facts = if selected == service.host {
        preflight_probe(service, &probe_request).await
    } else {
        let probe = Invocation {
            command: CommandId::MoveCheck,
            arguments: json!({"target":saved.name,"to":selected})
                .as_object()
                .cloned()
                .unwrap_or_default(),
            options: Default::default(),
        };
        match tokio::time::timeout(
            Duration::from_secs(10),
            super::config::remote(
                service,
                caller,
                probe,
                &selected,
                Some(probe_request.to_string()),
            ),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => Err(error(
                "unreachable",
                "Destination preflight probe timed out",
            )),
        }
    };
    let auxiliary_facts = match auxiliary_facts {
        Ok(facts) => facts,
        Err(failure) => {
            checks.push(check(
                "dest.probe",
                "warn",
                failure.message,
                "Upgrade the peer service and restore preflight probe capability",
            ));
            Value::Null
        }
    };
    let required = moves::preflight::requirements(framework, &saved.spec.role);
    checks.extend(moves::preflight::checks(
        &source.auxiliary,
        &auxiliary_facts,
        &required,
    ));
    checks.push(if auxiliary_facts["trust_check"].is_object() {
        auxiliary_facts["trust_check"].clone()
    } else {
        check(
            "session.trust",
            "fail",
            "Destination trust inspection is unavailable",
            "Restore destination trust inspection before moving",
        )
    });
    let landing = auxiliary_facts["lands_at"].clone();
    if auxiliary_facts["workspace_check"].is_object() {
        checks.push(auxiliary_facts["workspace_check"].clone());
    } else {
        checks.push(check(
            "dest.path",
            if invocation.arguments.contains_key("workspace") {
                "fail"
            } else if landing.is_string() {
                "info"
            } else {
                "warn"
            },
            landing
                .as_str()
                .map(|path| format!("Planned destination workspace: {path}"))
                .unwrap_or_else(|| "Destination workspace could not be inspected".into()),
            "Restore destination path inspection or choose the managed checkout before moving",
        ));
    }
    moves::preflight::apply_case(&mut checks, &auxiliary_facts);
    for extra in auxiliary_facts["framework_checks"]
        .as_array()
        .into_iter()
        .flatten()
    {
        checks.push(extra.clone());
    }
    checks.push(check(
        "dest.branch",
        "info",
        "Destination reconstructs carried HEAD without checking out a user's working tree",
        "",
    ));
    checks.push(check(
        "dest.repo",
        "info",
        "Destination reconstructs the repository from the verified bundle",
        "",
    ));
    if text(invocation, "carry") == "resume"
        && strategy.strategy != moves::session::CarryStrategy::Resume
        && saved.spec.runner.is_none()
        && let Some(check) = checks
            .iter_mut()
            .find(|check| check["id"] == "session.strategy")
    {
        check["level"] = json!("fail");
        check["title"] = json!("Exact resume requires an established session");
        check["remedy"] = json!("Wait for an exact native session or use --carry handoff");
    }
    checks.extend(framework_preflight_checks(&source.framework_checks));

    for check in checks
        .iter_mut()
        .filter(|check| check["id"] == "session.ctx_limit")
    {
        if let Some(command) = check["command"].as_array_mut()
            && command.len() > 4
        {
            command[2] = json!(format!("{}:{}", saved.host, saved.name));
            command[4] = json!(selected);
        }
    }
    let verdict = complete_checks(&mut checks, &json!(invocation.arguments));
    if invocation.command != CommandId::MoveCheck && verdict == "fail" {
        let mut failure = error("preflight_failed", "Move preflight has failing checks");
        failure.details = json!({"checks":checks});
        failure.hint = checks
            .iter()
            .find(|check| check["level"] == "fail")
            .and_then(|check| check["remedy"].as_str())
            .map(String::from);
        return Err(failure);
    }
    let report = json!({"schema":"airship/move-check/v1","unit":format!("{}:{}",saved.host,saved.name),"from":saved.host,"to":selected,"when":if text(invocation,"when").is_empty(){"idle"}else{text(invocation,"when")},"verdict":verdict,"checks":checks,"plan":{"session":{"runtime":saved.spec.runtime,"id":reference.id,"strategy":strategy.strategy,"bytes":reference.bytes},"workspace":{"lands_at":landing,"provisional":invocation.command==CommandId::MoveCheck,"missing":auxiliary_facts["workspace_missing"],"explicit":auxiliary_facts["workspace_explicit"]},"model":{"value":target_spec.model,"provider":target_spec.launch.provider.as_ref().and_then(|provider| provider["id"].as_str()),"source":target_spec.inputs.model_source,"changed":target_spec.model!=saved.spec.model},"ctx_limit":target_spec.inputs.ctx_limit,"permissions":{"source":saved.spec.permissions,"dest":permissions}},"session":{"id":reference.id,"strategy":strategy.strategy},"warnings":reference.warnings});
    Ok((saved, reference, identity, report))
}

async fn mutate(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> DispatchResult {
    Box::pin(mutate_planned(service, caller, invocation, key, None)).await
}

async fn admit_move(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
    plan: Option<&Value>,
) -> DispatchResult {
    let key = key.ok_or_else(|| error("bad_args", "move requires a request key"))?;
    if key.random.len() != 32
        || !key.random.bytes().all(|byte| byte.is_ascii_hexdigit())
        || key.issued_at.saturating_add(86400) < SystemClock.now()
        || key.issued_at > SystemClock.now().saturating_add(300)
    {
        return Err(error(
            "idempotency_conflict",
            "invalid or expired move request key",
        ));
    }
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let target = text(invocation, "target");
    let name = target.rsplit(':').next().unwrap_or(target);
    let id = move_id(key.issued_at, name, &key.random);
    let request = serde_json::to_value(invocation)
        .map_err(|failure| error("internal", failure.to_string()))?;
    let principal = match caller.principal() {
        Principal::Unit { unit_id, .. } => format!("unit:{unit_id}"),
        Principal::External { origin_host, .. } => format!("external:{origin_host}"),
        _ => return Err(error("operator_only", "this caller cannot drive moves")),
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        match view(service, &id).await {
            Ok(existing) => {
                let source = existing
                    .source
                    .as_ref()
                    .ok_or_else(|| error("move_frozen", "source record missing"))?;
                if source.spec["request"] != request
                    || source.spec["principal"] != principal
                    || source.spec["launch_id"] != key.random
                {
                    return Err(error("idempotency_conflict", "move request key was reused"));
                }
            }
            Err(missing) if missing.code == "move_not_found" => {
                test_fault(service, &id, moves::Phase::Preflight, "before")?;
                let mut planned = invocation.clone();
                planned.options.insert("move_id".into(), json!(id));
                let (saved, reference, identity, report) = if let Some(plan) = plan {
                    let source = Box::pin(inspect_preflight(service, caller, &planned)).await?;
                    if plan["schema"] != "airship/move-plan/v1"
                        || plan["request"] != json!(invocation)
                        || plan["unit"] != source.saved.id
                        || plan["launch"] != source.saved.launch_id
                        || plan["revision"] != source.saved.revision
                        || plan["report"]["from"] != service.host
                        || plan["report"]["to"] != text(invocation, "to")
                        || plan["report"]["verdict"] == "fail"
                    {
                        return Err(error(
                            "preflight_failed",
                            "source changed since controller preflight; check the move again",
                        ));
                    }
                    if let Some(failure) = source.native_failure {
                        return Err(failure);
                    }
                    let mut local_checks = source.workspace.clone();
                    local_checks.extend(source.auxiliary.checks.clone());
                    local_checks.extend(framework_preflight_checks(&source.framework_checks));
                    if moves::options::finish_checks(
                        &mut local_checks,
                        &json!(invocation.arguments),
                    ) == "fail"
                    {
                        let mut failure = error(
                            "preflight_failed",
                            "source checks changed since controller preflight",
                        );
                        failure.details = json!({"checks":local_checks});
                        return Err(failure);
                    }
                    (
                        source.saved,
                        source.reference,
                        source.identity,
                        plan["report"].clone(),
                    )
                } else {
                    Box::pin(preflight(service, caller, &planned)).await?
                };
                test_fault(service, &id, moves::Phase::Preflight, "after")?;
                if invocation.options.get("dry_run") == Some(&Value::Bool(true)) {
                    return Ok((report, None));
                }
                let raw = airship_engine::config::document::Document::load(&service.home)?
                    .resolved(
                        Some(&service.host),
                        &std::env::var("USER").unwrap_or_default(),
                        &service.home,
                    )?;
                let host = &raw["hosts"][&service.host];
                let driver = moves::Driver {
                    host: service.host.clone(),
                    operation: format!("op-{}", key.random),
                    service_generation: service.generation.clone(),
                    epoch: 1,
                    beat: SystemClock.now(),
                };
                let destination = selected_destination(service, invocation, &saved).await?;
                let generation = destination_generation(service, &destination).await?;
                let binding = moves::Binding {
                    id: id.clone(),
                    unit: saved.id.clone(),
                    source: service.host.clone(),
                    destination,
                    source_generation: service.generation.clone(),
                    destination_generation: generation,
                    source_launch: saved.launch_id.clone(),
                };
                let held_step = if saved.spec.runner.is_some() {
                    airship_engine::units::steps::request(
                        &service.writer,
                        airship_engine::units::steps::Request::Current {
                            unit: saved.id.clone(),
                        },
                    )
                    .await
                    .map_err(storage_error)?
                } else {
                    None
                };
                let strategy = report["session"]["strategy"].as_str().unwrap_or("resume");
                let destination_session = allocate_destination_session(&saved, strategy, || {
                    context
                        .runtimes
                        .get(&saved.spec.runtime)
                        .ok_or_else(|| {
                            error("runtime_not_installed", "runtime adapter unavailable")
                        })?
                        .allocate_session()
                        .map_err(adapter_error)
                })?;
                let handoff_path = service
                    .home
                    .join("units")
                    .join(&saved.name)
                    .join("handoff.md");
                let (on_move, resume_note) = move_policy(service, &saved)?;
                let spec = json!({"on_move":on_move,"resume_note":resume_note,"destination_session_id":destination_session,"strategy":strategy,"handoff_path":handoff_path,"handoff_before":handoff_stamp(&handoff_path),"unit":saved,"session_ref":reference,"process_identity":identity,"session_id":saved.session_id,"request":request,"principal":principal,"launch_id":key.random,"session_runtime":held_step.as_ref().map(|step|step.runtime.as_str()).unwrap_or_else(|| if context.runtimes.contains_key(&saved.spec.runtime) { &saved.spec.runtime } else { context.runtimes.keys().next().map(String::as_str).unwrap_or(&saved.spec.runtime) }),"held_step":held_step,"home":service.home,"user_home":std::env::var("HOME").unwrap_or_default(),"orchestrator":saved.spec.role=="orchestrator","runner":saved.spec.runner.is_some() && !airship_engine::units::plain::is_plain(&saved.spec),"command":airship_engine::units::plain::is_plain(&saved.spec) || saved.spec.runner.is_none() && saved.spec.oneshot});
                let create = moves::Create {
                    binding,
                    role: Role::Source,
                    driver,
                    spec,
                    report,
                    expected_unit_revision: Some(saved.revision),
                    destination_name: invocation
                        .arguments
                        .get("rename")
                        .and_then(Value::as_str)
                        .filter(|name| !name.is_empty())
                        .unwrap_or(&saved.name)
                        .into(),
                    weight: saved.spec.weight.clone(),
                    slots: host["slots"].as_u64().unwrap_or(2),
                    heavy_slots: host["heavy_slots"].as_u64().unwrap_or(1),
                };
                let _guard = context.gate.lock().await;
                test_fault(service, &id, moves::Phase::Reserve, "before")?;
                #[cfg(debug_assertions)]
                admission_fault::before_reserve(service, &saved).await?;
                caller
                    .revalidate_with_helpers(
                        &NativeProcessInspector,
                        &scope(&service.host, service.uid, &service.current_roots().await?),
                        &framework::roots(service).await?,
                    )
                    .map_err(|failure| error(failure.code(), failure.to_string()))?;
                if !reserve(service, create).await? {
                    drop(_guard);
                    if tokio::time::Instant::now() >= deadline {
                        return Err(error(
                            "busy",
                            "Move admission kept changing before reservation; no Move was admitted. Retry the Move.",
                        ));
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            }
            Err(failure) => return Err(failure),
        }
        break;
    }
    test_fault(service, &id, moves::Phase::Reserve, "after")?;
    if flag(invocation, "detach")
        || matches!(caller.principal(),Principal::Unit { unit_id,.. } if view(service,&id).await?.source.as_ref().is_some_and(|source|&source.binding.unit==unit_id))
    {
        return Ok((outcome(&view(service, &id).await?, true)?, None));
    }
    wait_move(service, &id, Duration::from_secs(120)).await
}

async fn reserve(service: &Service, mut create: moves::Create) -> Result<bool, ErrorRecord> {
    match moves::request(&service.writer, Request::Create(Box::new(create.clone()))).await {
        Err(storage::Error::RevisionChanged) => return Ok(false),
        Err(problem) => return Err(failure(problem)),
        Ok(_) => (),
    }
    create.role = Role::Destination;
    let source = record(service, &create.binding.id, Role::Source).await?;
    create.driver = source.driver.clone();
    create.spec = source.spec.clone();
    if source.binding.destination == service.host {
        if let Err(failed) =
            moves::request(&service.writer, Request::Create(Box::new(create))).await
        {
            cancel_source(service, &source).await?;
            return Err(failure(failed));
        }
        if let Err(problem) = Box::pin(trust::prepare(service, &source)).await {
            cancel_source(service, &source).await?;
            abort_local(
                service,
                &record(service, &source.binding.id, Role::Destination).await?,
            )
            .await?;
            return Err(problem);
        }
    } else {
        if let Err(problem) = remote(
            service,
            &source,
            CommandId::InternalMoveReserve,
            json!({"create":create}),
            None,
        )
        .await
        {
            if !matches!(
                problem.code.as_str(),
                "unreachable" | "service_unavailable" | "operation_outcome_unknown"
            ) {
                cancel_source(
                    service,
                    &record(service, &source.binding.id, Role::Source).await?,
                )
                .await?;
            }
            return Err(problem);
        }
    }
    Ok(true)
}

async fn mutate_planned(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
    plan: Option<&Value>,
) -> DispatchResult {
    caller
        .require_verified()
        .map_err(|failure| error(failure.code(), failure.to_string()))?;
    if caller.restrictions().read_only {
        return Err(error(
            "operator_only",
            "read-only callers cannot mutate moves",
        ));
    }
    if invocation.command == CommandId::Move {
        return Box::pin(admit_move(service, caller, invocation, key, plan)).await;
    }
    let id = text(invocation, "id");
    if invocation.command == CommandId::MoveResume {
        if invocation.options.get("dry_run") == Some(&Value::Bool(true)) {
            return Ok((outcome(&view(service, id).await?, false)?, None));
        }
        if flag(invocation, "take_over") {
            let context = service
                .units
                .as_ref()
                .ok_or_else(|| error("internal", "unit context unavailable"))?;
            let _guard = context.gate.lock().await;
            let source = record(service, id, Role::Source).await?;
            if !source.state.terminal() {
                let destination = record(service, id, Role::Destination).await?;
                let mut driver = source.driver.clone();
                if same_move_driver(&source.driver, &destination.driver) {
                    driver.host = service.host.clone();
                    driver.service_generation = service.generation.clone();
                    driver.operation = format!(
                        "op-{}",
                        airship_engine::operations::random_hex(16).map_err(storage_error)?
                    );
                    driver.epoch = driver
                        .epoch
                        .checked_add(1)
                        .ok_or_else(|| error("move_frozen", "move driver epoch exhausted"))?;
                    moves::request(
                        &service.writer,
                        Request::Claim {
                            id: id.into(),
                            role: Role::Source,
                            expected_revision: source.revision,
                            driver: driver.clone(),
                            take_over: true,
                        },
                    )
                    .await
                    .map_err(failure)?;
                }
                if source.binding.destination == service.host
                    && !destination.state.terminal()
                    && !same_move_driver(&destination.driver, &driver)
                {
                    moves::request(
                        &service.writer,
                        Request::Claim {
                            id: id.into(),
                            role: Role::Destination,
                            expected_revision: destination.revision,
                            driver,
                            take_over: true,
                        },
                    )
                    .await
                    .map_err(failure)?;
                }
            }
        }
        Box::pin(advance(service, id)).await?;
        return wait_move(service, id, Duration::from_secs(120)).await;
    }
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let _guard = context.gate.lock().await;
    let source = record(service, id, Role::Source).await?;
    if invocation.options.get("dry_run") == Some(&Value::Bool(true)) {
        return Ok((outcome(&view(service, id).await?, false)?, None));
    }
    match invocation.command {
        CommandId::MoveCancel => {
            if !matches!(
                source.state,
                State::Leased | State::Quiescing | State::Cancelled
            ) {
                return Err(error(
                    "preflight_failed",
                    "move has frozen; use move rollback",
                ));
            }
            if source.state != State::Cancelled {
                let view = view(service, id).await?;
                if view.attempts.iter().any(|attempt| {
                    matches!(
                        attempt.outcome,
                        moves::Outcome::Intended | moves::Outcome::Unknown
                    )
                }) {
                    return Err(error(
                        "move_frozen",
                        "freeze effects must be reconciled before cancellation",
                    ));
                }
                cancel_source(service, &source).await?;
                let destination = record(service, id, Role::Destination).await?;
                cancel_destination(service, &destination).await?;
            }
        }
        CommandId::MoveRollback
            if invocation
                .arguments
                .get("dest_down")
                .and_then(Value::as_str)
                .is_some_and(|host| !host.is_empty()) =>
        {
            let host = text(invocation, "dest_down");
            rollback_destination_down(service, &source, host).await?;
        }
        CommandId::MoveRollback => rollback(service, &source).await?,
        _ => return Err(error("not_implemented", "move command is unavailable")),
    }
    Ok((outcome(&view(service, id).await?, false)?, None))
}

async fn pure_transition(
    service: &Service,
    record: &Record,
    phase: moves::Phase,
    to: State,
    evidence: moves::Evidence,
) -> Result<(), ErrorRecord> {
    let step = moves::Step {
        key: moves::StepKey {
            move_id: record.binding.id.clone(),
            role: record.role,
            phase,
            phase_epoch: 2,
        },
        driver: record.driver.clone(),
        expected_revision: record.revision,
        to,
        launch_id: None,
        evidence: evidence.clone(),
    };
    if record.role == Role::Destination && record.binding.destination != service.host {
        let source = self::record(service, &record.binding.id, Role::Source).await?;
        remote(
            service,
            &source,
            phase_command(phase, record.role),
            json!({"step":step}),
            None,
        )
        .await?;
        return Ok(());
    }
    moves::request(&service.writer, Request::Intent(Box::new(step.clone())))
        .await
        .map_err(failure)?;
    moves::request(
        &service.writer,
        Request::Resolve {
            key: step.key,
            driver: step.driver,
            outcome: moves::Outcome::Completed,
            failure: None,
            evidence: Box::new(evidence),
        },
    )
    .await
    .map_err(failure)?;
    Ok(())
}

async fn cancel_source(service: &Service, source: &Record) -> Result<(), ErrorRecord> {
    pure_transition(
        service,
        source,
        moves::Phase::Finalize,
        State::Cancelled,
        moves::Evidence::None,
    )
    .await
}

async fn cancel_destination(service: &Service, destination: &Record) -> Result<(), ErrorRecord> {
    if destination.state.terminal() {
        return Ok(());
    }
    if destination.binding.destination != service.host {
        let source = record(service, &destination.binding.id, Role::Source).await?;
        remote(
            service,
            &source,
            CommandId::InternalMoveAbort,
            json!({"abort":true}),
            None,
        )
        .await?;
        Ok(())
    } else {
        abort_local(service, destination).await
    }
}

async fn recover_rollback_transition(
    service: &Service,
    mut source: Record,
    attempts: &[moves::Attempt],
) -> Result<Record, ErrorRecord> {
    for attempt in attempts.iter().filter(|attempt| {
        attempt.step.key.role == Role::Source
            && matches!(
                attempt.outcome,
                moves::Outcome::Intended | moves::Outcome::Unknown
            )
            && matches!(
                (&attempt.step.to, &attempt.step.evidence),
                (
                    State::RollingBack,
                    moves::Evidence::ForcedDestinationDown { .. }
                ) | (State::RolledBack, moves::Evidence::Restored { .. })
            )
    }) {
        moves::request(
            &service.writer,
            Request::Resolve {
                key: attempt.step.key.clone(),
                driver: source.driver.clone(),
                outcome: moves::Outcome::Completed,
                failure: None,
                evidence: Box::new(attempt.step.evidence.clone()),
            },
        )
        .await
        .map_err(failure)?;
        source = record(service, &source.binding.id, Role::Source).await?;
    }
    Ok(source)
}

async fn rollback_destination_down(
    service: &Service,
    source: &Record,
    host: &str,
) -> Result<(), ErrorRecord> {
    if host != source.binding.destination || host == source.binding.source {
        return Err(error(
            "preflight_failed",
            "destination-down host must match the remote move destination",
        ));
    }
    if source.binding.source != service.host {
        return Err(error(
            "preflight_failed",
            "forced rollback must run on the source service",
        ));
    }
    let recovered = recover_rollback_transition(
        service,
        source.clone(),
        &view(service, &source.binding.id).await?.attempts,
    )
    .await?;
    let source = &recovered;
    if source.state == State::RolledBack {
        return if moves::rollback::forced(source) {
            Ok(())
        } else {
            Err(error(
                "preflight_failed",
                "move already rolled back without a destination-down fence",
            ))
        };
    }
    if source.state == State::RollingBack && moves::rollback::forced(source) {
        return rollback_launch(service, source).await;
    }
    if !matches!(
        source.state,
        State::Frozen | State::Snapshotted | State::Committing
    ) {
        return Err(error(
            "preflight_failed",
            "source retained state is unavailable for forced rollback",
        ));
    }
    if view(service, &source.binding.id)
        .await?
        .attempts
        .iter()
        .any(|attempt| {
            attempt.step.key.role == Role::Source
                && matches!(
                    attempt.outcome,
                    moves::Outcome::Intended | moves::Outcome::Unknown
                )
        })
    {
        return Err(error(
            "move_frozen",
            "unknown source effects require reconciliation before forced rollback",
        ));
    }
    pure_transition(
        service,
        source,
        moves::Phase::Freeze,
        State::RollingBack,
        moves::Evidence::ForcedDestinationDown { host: host.into() },
    )
    .await?;
    rollback_launch(
        service,
        &record(service, &source.binding.id, Role::Source).await?,
    )
    .await
}

async fn reconcile_rollback(service: &Service, source: &Record) -> Result<(), ErrorRecord> {
    if !moves::rollback::pending(source) {
        return Ok(());
    }
    let Reply::Record(source) = moves::request(
        &service.writer,
        Request::Reconcile {
            id: source.binding.id.clone(),
        },
    )
    .await
    .map_err(failure)?
    else {
        return Err(error("internal", "rollback reconciliation record missing"));
    };
    if source.report["reconciliation"]["winner"] == source.binding.destination {
        reconcile_copy(service, &source).await?;
    }
    let source = record(service, &source.binding.id, Role::Source).await?;
    remote(
        service,
        &source,
        CommandId::InternalMoveReserve,
        json!({"reconcile":true}),
        None,
    )
    .await?;
    if source.report["reconciliation"]["winner"].is_string() {
        let salvage = source.report["reconciliation"]["salvage"]
            .as_str()
            .map(String::from);
        moves::request(
            &service.writer,
            Request::Reconciled {
                id: source.binding.id.clone(),
                role: Role::Source,
                salvage,
                stopped: source.report["reconciliation"]["stopped"] == true,
            },
        )
        .await
        .map_err(failure)?;
    }
    Ok(())
}

async fn reconcile_copy(service: &Service, copy: &Record) -> Result<(), ErrorRecord> {
    if copy.report["reconciliation"]["status"] == "complete"
        || copy.report["reconciliation"]["stopped"] == true
    {
        return Ok(());
    }
    let source = record(service, &copy.binding.id, Role::Source).await?;
    let Some(winner) = source.report["reconciliation"]["winner"].as_str() else {
        return Ok(());
    };
    let losing = winner != service.host;
    let salvage = if losing {
        if !moves::rollback::quarantined(copy) {
            return Err(error("move_frozen", "losing copy is not fenced"));
        }
        let saved = unit(service, &copy.binding.unit).await?;
        let path = move_directory(
            service,
            &copy.binding.id,
            &format!(
                "salvage-{}",
                airship_engine::operations::random_hex(8).map_err(storage_error)?
            ),
        )?;
        let workspace = PathBuf::from(&saved.spec.cwd);
        let target = path.clone();
        tokio::task::spawn_blocking(move || {
            moves::workspace::snapshot(&workspace, &target).map_err(adapter_error)?;
            moves::workspace::load(&target).map_err(adapter_error)?;
            Ok::<_, ErrorRecord>(())
        })
        .await
        .map_err(|e| error("internal", e.to_string()))??;
        let launcher = service
            .units
            .as_ref()
            .ok_or_else(|| error("internal", "unit context unavailable"))?
            .launcher
            .clone();
        tokio::task::spawn_blocking(move || launcher.stop(&saved))
            .await
            .map_err(|e| error("internal", e.to_string()))?
            .map_err(storage_error)?;
        Some(path.display().to_string())
    } else {
        None
    };
    moves::request(
        &service.writer,
        Request::Reconciled {
            id: copy.binding.id.clone(),
            role: copy.role,
            salvage,
            stopped: losing,
        },
    )
    .await
    .map_err(failure)?;
    Ok(())
}

async fn rollback(service: &Service, source: &Record) -> Result<(), ErrorRecord> {
    use moves::{Evidence, Phase};
    if source.state == State::RolledBack {
        return Ok(());
    }
    if matches!(source.state, State::Leased | State::Quiescing) {
        return Err(error(
            "preflight_failed",
            "move has not frozen; use move cancel",
        ));
    }
    let view = view(service, &source.binding.id).await?;
    if view.attempts.iter().any(|attempt| {
        attempt.step.key.role == Role::Source
            && matches!(
                attempt.outcome,
                moves::Outcome::Intended | moves::Outcome::Unknown
            )
    }) {
        return Err(error(
            "move_frozen",
            "unknown effects require reconciliation before rollback",
        ));
    }
    let destination = view
        .destination
        .ok_or_else(|| error("move_frozen", "destination record unavailable"))?;
    if matches!(
        destination.state,
        State::Verified | State::Live | State::Committed
    ) {
        return Err(error(
            "preflight_failed",
            "destination verified; finish the move instead of rolling back",
        ));
    }
    if destination.binding.destination != service.host {
        remote(
            service,
            source,
            CommandId::InternalMoveAbort,
            json!({"abort":true}),
            None,
        )
        .await?;
    } else {
        abort_local(service, &destination).await?;
    }
    let destination = record(service, &source.binding.id, Role::Destination).await?;
    let evidence = if source.state == State::Committing {
        Evidence::Destination(moves::DestinationProof {
            binding: destination.binding.clone(),
            manifest_sha256: destination
                .manifest_sha256
                .clone()
                .ok_or_else(|| error("move_frozen", "manifest missing"))?,
            destination_revision: destination.revision,
            state: destination.state,
            process_stopped: true,
        })
    } else {
        Evidence::None
    };
    if source.state != State::RollingBack {
        pure_transition(service, source, Phase::Freeze, State::RollingBack, evidence).await?;
    }
    rollback_launch(
        service,
        &record(service, &source.binding.id, Role::Source).await?,
    )
    .await
}

async fn rollback_launch(service: &Service, source: &Record) -> Result<(), ErrorRecord> {
    let launch = source.spec["launch_id"]
        .as_str()
        .ok_or_else(|| error("internal", "rollback launch identity missing"))?;
    let value = u128::from_str_radix(launch, 16)
        .map_err(|_| error("internal", "rollback launch identity invalid"))?
        ^ (1u128 << 127);
    let launch = format!("{value:032x}");
    launch_unit(service, source, &launch, true).await?;
    if source.spec["runner"] != true && source.spec["command"] != true {
        native(service, &unit(service, &source.binding.unit).await?, true).await?;
    }
    if source.spec["runner"] == true {
        airship_engine::units::steps::release(
            &service.writer,
            &source.binding.unit,
            &source.binding.id,
        )
        .await
        .map_err(storage_error)?;
    }
    moves::request(
        &service.writer,
        Request::Decisions {
            id: source.binding.id.clone(),
            driver: source.driver.clone(),
            restore: true,
        },
    )
    .await
    .map_err(failure)?;
    pure_transition(
        service,
        source,
        moves::Phase::Finalize,
        State::RolledBack,
        moves::Evidence::Restored {
            launch: launch.clone(),
            receipt: format!("native-{launch}"),
        },
    )
    .await
}

pub(super) async fn movable_units(
    service: &Service,
) -> Result<Vec<airship_engine::units::Unit>, ErrorRecord> {
    let snapshot = units::snapshot(service).await?;
    let mut result = Vec::new();
    for unit in snapshot
        .units
        .into_iter()
        .filter(|unit| unit.closed.is_none() && unit.phase == "live")
    {
        if !airship_engine::units::move_hooks::moving(&service.writer, &unit.id)
            .await
            .map_err(storage_error)?
            && move_policy(service, &unit)?.0 != "refuse"
        {
            result.push(unit);
        }
    }
    Ok(result)
}

async fn evacuate(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
    input: Option<&str>,
) -> DispatchResult {
    caller
        .require_verified()
        .map_err(|failure| error(failure.code(), failure.to_string()))?;
    if caller.restrictions().read_only {
        return Err(error(
            "operator_only",
            "read-only callers cannot evacuate units",
        ));
    }
    let source = text(invocation, "source");
    if source != service.host {
        if input.is_some() {
            return Err(error(
                "delegation_invalid",
                "evacuation plan cannot be forwarded onward",
            ));
        }
        let plan = super::placement::evacuation(service, caller, invocation).await?;
        let data = Box::pin(forward_live(
            service,
            caller,
            invocation.clone(),
            source,
            Some(json!({"plan":plan}).to_string()),
            key,
        ))
        .await?;
        return Ok((data, None));
    }
    let plan = if let Some(input) = input {
        if !matches!(
            caller.verification_evidence(),
            identity::VerificationEvidence::Delegated(_)
        ) {
            return Err(error(
                "delegation_invalid",
                "evacuation plan requires an authenticated controller",
            ));
        }
        let data: Value = serde_json::from_str(input)
            .map_err(|_| error("delegation_invalid", "invalid evacuation plan"))?;
        let plan: Vec<Value> = serde_json::from_value(data["plan"].clone())
            .map_err(|_| error("delegation_invalid", "evacuation plan missing"))?;
        if plan.len() > 1000 {
            return Err(error(
                "content_too_large",
                "evacuation plan exceeds unit bound",
            ));
        }
        let snapshot = units::snapshot(service).await?;
        let config = Config::load(&service.home)?;
        let mut names = std::collections::BTreeSet::new();
        for assignment in &plan {
            let name = assignment["unit"]
                .as_str()
                .ok_or_else(|| error("delegation_invalid", "evacuation unit missing"))?;
            let unit = snapshot
                .units
                .iter()
                .find(|unit| unit.name == name && unit.closed.is_none() && unit.phase == "live")
                .ok_or_else(|| error("unit_not_found", "evacuation unit changed"))?;
            if !names.insert(name)
                || move_policy(service, unit)?.0 == "refuse"
                || airship_engine::units::move_hooks::moving(&service.writer, &unit.id)
                    .await
                    .map_err(storage_error)?
            {
                return Err(error("preflight_failed", "evacuation unit is unavailable"));
            }
            if let Some(destination) = assignment["to"].as_str()
                && (destination == service.host
                    || !config.hosts.iter().any(|host| host == destination))
            {
                return Err(error(
                    "host_not_found",
                    "evacuation destination is not a peer",
                ));
            }
        }
        plan
    } else {
        super::placement::evacuation(service, caller, invocation).await?
    };
    if invocation.options.get("dry_run") == Some(&Value::Bool(true)) || plan.is_empty() {
        return Ok((json!({"plan":plan,"units":[]}), None));
    }
    let key = key.ok_or_else(|| error("bad_args", "evacuation requires a request key"))?;
    let parallel = invocation
        .arguments
        .get("parallel")
        .and_then(|value| {
            value
                .as_u64()
                .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
        })
        .unwrap_or(2)
        .clamp(1, 16) as usize;
    let mut results = Vec::new();
    let mut active: Vec<(String, String, String, tokio::time::Instant)> = Vec::new();
    for assignment in &plan {
        let name = assignment["unit"].as_str().unwrap_or_default();
        let Some(destination) = assignment["to"].as_str() else {
            results.push(json!({"unit":name,"exit":8,"error":assignment["reason"]}));
            continue;
        };
        while active
            .iter()
            .filter(|(_, host, _, _)| host == destination)
            .count()
            >= parallel
        {
            collect_evacuation(service, &mut active, &mut results, true).await?;
        }
        let mut arguments = invocation.arguments.clone();
        for key in ["source", "only", "parallel", "include_orchestrators"] {
            arguments.remove(key);
        }
        arguments.insert("target".into(), json!(name));
        arguments.insert("to".into(), json!(destination));
        arguments.insert("detach".into(), json!(true));
        arguments.entry("when").or_insert(json!("idle"));
        let move_invocation = Invocation {
            command: CommandId::Move,
            arguments,
            options: Default::default(),
        };
        let random = airship_engine::operations::hash(
            format!("{}:{name}:{destination}", key.random).as_bytes(),
        )[..32]
            .to_owned();
        match mutate(
            service,
            caller,
            &move_invocation,
            Some(airship_protocol::ipc::RequestKey {
                random,
                issued_at: key.issued_at,
            }),
        )
        .await
        {
            Ok((data, _)) => {
                let id = data["move_id"]
                    .as_str()
                    .ok_or_else(|| error("internal", "evacuation move receipt missing"))?;
                active.push((
                    name.into(),
                    destination.into(),
                    id.into(),
                    tokio::time::Instant::now() + Duration::from_secs(120),
                ));
            }
            Err(failure) => {
                results.push(json!({"unit":name,"to":destination,"exit":8,"error":failure}))
            }
        }
        collect_evacuation(service, &mut active, &mut results, false).await?;
    }
    while !active.is_empty() {
        collect_evacuation(service, &mut active, &mut results, true).await?;
    }
    let exit = if results.iter().any(|result| result["exit"] == 11) {
        11
    } else if results.iter().any(|result| result["exit"] == 12) {
        12
    } else if results.iter().any(|result| result["exit"] != 0) {
        8
    } else {
        0
    };
    let data = json!({"plan":plan,"units":results,"exit":exit});
    if exit == 0 {
        return Ok((data, None));
    }
    let mut failure = error(
        if exit == 11 {
            "move_frozen"
        } else if exit == 12 {
            "move_release_pending"
        } else {
            "partial"
        },
        "evacuation completed with units requiring attention",
    );
    failure.details = data;
    Err(failure)
}

pub(super) async fn decorate(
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

pub(super) fn decorate_records(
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

pub(super) async fn host_operation(
    service: &Service,
    caller: &VerifiedCaller,
    invocation: &Invocation,
    input: Option<&str>,
) -> DispatchResult {
    use airship_engine::{identity::VerificationEvidence, transport::move_scope};
    let Principal::MoveJob { scope } = caller.principal() else {
        return Err(error("delegation_invalid", "move job authority required"));
    };
    let VerificationEvidence::Delegated(evidence) = caller.verification_evidence() else {
        return Err(error(
            "delegation_invalid",
            "move jobs require an authenticated peer channel",
        ));
    };
    let body: move_scope::Body = serde_json::from_str(
        input.ok_or_else(|| error("delegation_invalid", "move body missing"))?,
    )
    .map_err(|_| error("delegation_invalid", "invalid move body"))?;
    if !move_scope::is_host_operation(invocation.command)
        || &body.scope != scope
        || scope.move_id != text(invocation, "id")
        || scope.role != "destination"
        || scope.destination != service.host
        || scope.destination_generation != service.generation
        || evidence.binding().origin.identity.host != scope.source
        || evidence.binding().origin.generation != scope.source_generation
    {
        return Err(error("delegation_invalid", "move job scope mismatch"));
    }
    caller
        .require_verified()
        .map_err(|e| error(e.code(), e.to_string()))?;
    let source: Record = serde_json::from_value(body.payload["controller"].clone())
        .map_err(|_| error("delegation_invalid", "controller record missing"))?;
    if source.role != Role::Source
        || source.driver.host != scope.source
        || source.driver.service_generation != scope.source_generation
        || source.binding.id != scope.move_id
        || source.binding.unit != scope.unit
        || source.binding.source != scope.source
        || source.binding.destination != scope.destination
        || source.binding.source_generation != scope.source_generation
        || source.binding.destination_generation != scope.destination_generation
        || source.revision != scope.phase_epoch
        || source.driver.epoch != scope.driver_epoch
        || source.manifest_sha256 != scope.manifest_sha256
    {
        return Err(error(
            "delegation_invalid",
            "controller receipt differs from job authority",
        ));
    }
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let _guard = context.gate.lock().await;
    if invocation.command == CommandId::InternalMoveReserve && !body.payload["create"].is_null() {
        let mut create: moves::Create = serde_json::from_value(body.payload["create"].clone())
            .map_err(|_| error("delegation_invalid", "reservation missing"))?;
        if create.role != Role::Destination
            || create.binding != source.binding
            || !same_move_driver(&create.driver, &source.driver)
            || create.spec != source.spec
        {
            return Err(error(
                "delegation_invalid",
                "reservation differs from controller",
            ));
        }
        create.driver = source.driver.clone();
        let raw = airship_engine::config::document::Document::load(&service.home)?.resolved(
            Some(&service.host),
            &std::env::var("USER").unwrap_or_default(),
            &service.home,
        )?;
        let saved: airship_engine::units::Unit =
            serde_json::from_value(source.spec["unit"].clone())
                .map_err(|_| error("delegation_invalid", "move unit specification missing"))?;
        if !airship_engine::units::plain::is_plain(&saved.spec)
            && !context.runtimes.contains_key(
                source.spec["session_runtime"]
                    .as_str()
                    .unwrap_or(&saved.spec.runtime),
            )
        {
            return Err(error(
                "runtime_not_installed",
                "destination runtime adapter unavailable",
            ));
        }
        let mut specification = saved.spec.clone();
        apply_landing_options(
            service,
            &raw,
            &mut specification,
            &source.spec["request"]["arguments"],
        )
        .await?;
        let framework = move_framework(service, &saved)?;
        let required = framework
            .roles
            .get(&saved.spec.role)
            .and_then(|role| role.fields.get("permissions"))
            .and_then(|permissions| permissions["requires_unattended"].as_str())
            == Some("required");
        if required && permission_mode(&raw["hosts"][&service.host]["permissions"]) != "unattended"
        {
            return Err(error(
                "preflight_failed",
                "destination permission mode does not satisfy the role",
            ));
        }
        create.slots = raw["hosts"][&service.host]["slots"].as_u64().unwrap_or(2);
        create.heavy_slots = raw["hosts"][&service.host]["heavy_slots"]
            .as_u64()
            .unwrap_or(1);
        match record(service, &scope.move_id, Role::Destination).await {
            Ok(existing) => {
                if existing.binding != create.binding
                    || existing.spec != create.spec
                    || existing.name != create.destination_name
                {
                    return Err(error(
                        "idempotency_conflict",
                        "move reservation binding changed",
                    ));
                }
            }
            Err(missing) if missing.code == "move_not_found" => {
                moves::request(&service.writer, Request::Create(Box::new(create)))
                    .await
                    .map_err(failure)?;
            }
            Err(problem) => return Err(problem),
        }
    }
    if let Some(claim) = body.payload.get("claim") {
        let destination = record(service, &scope.move_id, Role::Destination).await?;
        let driver: moves::Driver = serde_json::from_value(claim["driver"].clone())
            .map_err(|_| error("delegation_invalid", "invalid move takeover"))?;
        if !same_move_driver(&driver, &source.driver) {
            return Err(error(
                "delegation_invalid",
                "takeover exceeds controller authority",
            ));
        }
        if !same_move_driver(&destination.driver, &driver) {
            moves::request(
                &service.writer,
                Request::Claim {
                    id: scope.move_id.clone(),
                    role: Role::Destination,
                    expected_revision: claim["revision"]
                        .as_u64()
                        .ok_or_else(|| error("delegation_invalid", "takeover revision missing"))?,
                    driver,
                    take_over: true,
                },
            )
            .await
            .map_err(failure)?;
        }
    }
    let forced_rollback = moves::rollback::forced(&source);
    moves::request(&service.writer, Request::Peer(Box::new(source)))
        .await
        .map_err(failure)?;
    if forced_rollback {
        if invocation.command != CommandId::InternalMoveReserve || body.chunk.is_some() {
            return Err(error(
                "move_frozen",
                "forced rollback fenced the destination copy",
            ));
        }
        let destination = record(service, &scope.move_id, Role::Destination).await?;
        if body.payload["reconcile"] == true {
            reconcile_copy(service, &destination).await?;
        }
        let destination = record(service, &scope.move_id, Role::Destination).await?;
        return Ok((json!({"record":destination}), None));
    }
    if invocation.command == CommandId::InternalMoveReserve
        && (!body.payload["create"].is_null() || body.payload["trust"] == true)
    {
        let source = record(service, &scope.move_id, Role::Source).await?;
        if let Err(problem) = Box::pin(trust::prepare(service, &source)).await {
            let destination = record(service, &scope.move_id, Role::Destination).await?;
            abort_local(service, &destination).await?;
            return Err(problem);
        }
    }
    let mut missing = None;
    if invocation.command == CommandId::InternalMoveReserve && body.payload["precopy"] == true {
        let source = record(service, &scope.move_id, Role::Source).await?;
        let destination = record(service, &scope.move_id, Role::Destination).await?;
        if !matches!(source.state, State::Leased | State::Quiescing)
            || source.freeze.is_some()
            || source.failed_phase.is_some()
            || destination.state != State::Reserved
            || scope.manifest_sha256.is_some()
        {
            return Err(error(
                "delegation_invalid",
                "pre-copy requires an unfrozen reserved move",
            ));
        }
        let chunks: Vec<airship_engine::transport::move_scope::Chunk> =
            serde_json::from_value(body.payload["chunks"].clone())
                .map_err(|_| error("delegation_invalid", "invalid pre-copy chunks"))?;
        if chunks.is_empty() || chunks.len() > 3 {
            return Err(error("delegation_invalid", "pre-copy batch exceeds bound"));
        }
        let cache = move_directory(service, &scope.move_id, "precopy-destination")?;
        for chunk in chunks {
            moves::transfer::cache_chunk(&cache, &chunk.sha256, &chunk).map_err(adapter_error)?;
        }
    } else if invocation.command == CommandId::InternalMoveRecv
        && let Some(inventory) = body.payload.get("inventory")
    {
        let source = record(service, &scope.move_id, Role::Source).await?;
        let destination = record(service, &scope.move_id, Role::Destination).await?;
        if source.state != State::Snapshotted
            || source
                .freeze
                .as_ref()
                .is_none_or(|proof| proof.source_stopped_at == 0)
            || source.manifest_sha256.is_none()
            || destination.state != State::Reserved
        {
            return Err(error(
                "delegation_invalid",
                "final transfer requires a stopped source",
            ));
        }
        let inventory: Vec<moves::transfer::File> = serde_json::from_value(inventory.clone())
            .map_err(|_| error("delegation_invalid", "invalid final inventory"))?;
        let bundle = move_directory(service, &scope.move_id, "bundle")?;
        let cache = move_directory(service, &scope.move_id, "precopy-destination")?;
        missing =
            Some(moves::transfer::reconcile(&bundle, &cache, &inventory).map_err(adapter_error)?);
    } else if invocation.command == CommandId::InternalMoveAbort && body.payload["abort"] == true {
        let destination = record(service, &scope.move_id, Role::Destination).await?;
        abort_local(service, &destination).await?;
    } else if invocation.command == CommandId::InternalMoveRecv
        && let Some(chunk) = &body.chunk
    {
        let destination = record(service, &scope.move_id, Role::Destination).await?;
        let source = record(service, &scope.move_id, Role::Source).await?;
        if destination.state != State::Reserved
            || source.state != State::Snapshotted
            || source
                .freeze
                .as_ref()
                .is_none_or(|proof| proof.source_stopped_at == 0)
        {
            return Err(error(
                "delegation_invalid",
                "transfer requires a reserved destination and stopped source",
            ));
        }
        let bundle = artifact(service, &scope.move_id, "bundle")?;
        moves::session::directory(
            &service.home,
            bundle
                .strip_prefix(&service.home)
                .map_err(|_| error("internal", "bundle path mismatch"))?,
        )
        .map_err(adapter_error)?;
        if let Some(digest) = body.payload["digest"].as_str() {
            let cache = move_directory(service, &scope.move_id, "precopy-destination")?;
            moves::transfer::cache_chunk(&cache, digest, chunk).map_err(adapter_error)?;
        } else {
            let path = body.payload["path"]
                .as_str()
                .ok_or_else(|| error("delegation_invalid", "chunk path missing"))?;
            moves::transfer::receive(&bundle, Path::new(path), chunk).map_err(adapter_error)?;
        }
    } else if let Some(value) = body.payload.get("step") {
        let step: moves::Step = serde_json::from_value(value.clone())
            .map_err(|_| error("delegation_invalid", "invalid move step"))?;
        let command = phase_command(step.key.phase, step.key.role);
        if step.key.move_id != scope.move_id
            || step.key.role != Role::Destination
            || command != invocation.command
            || step.driver.epoch != scope.driver_epoch
            || step.driver.host != scope.source
            || step.key.phase_epoch == 0
        {
            return Err(error("delegation_invalid", "step exceeds move authority"));
        }
        let Reply::Attempt { attempt, replay } =
            moves::request(&service.writer, Request::Intent(Box::new(step)))
                .await
                .map_err(failure)?
        else {
            return Err(error("internal", "move intent missing"));
        };
        if matches!(attempt.step.evidence, moves::Evidence::GoPrepared { .. })
            || attempt.step.key.phase == moves::Phase::Verify
        {
            drop(_guard);
        }
        Box::pin(resolve_effect(service, *attempt, replay)).await?;
    } else if invocation.command != CommandId::InternalMoveReserve && body.chunk.is_none() {
        return Err(error(
            "delegation_invalid",
            "unsupported move host operation",
        ));
    }
    let destination = record(service, &scope.move_id, Role::Destination).await?;
    Ok((json!({"record":destination,"missing":missing}), None))
}

fn phase_command(phase: moves::Phase, role: Role) -> CommandId {
    use moves::Phase;
    match phase {
        Phase::Preflight | Phase::Reserve => CommandId::InternalMoveReserve,
        Phase::Quiesce | Phase::Freeze | Phase::Snapshot => CommandId::InternalMoveExport,
        Phase::Transfer => CommandId::InternalMoveRecv,
        Phase::Prepare => CommandId::InternalMovePrepare,
        Phase::Fence => CommandId::InternalMoveFence,
        Phase::Start | Phase::Verify | Phase::Go => CommandId::InternalMoveCommit,
        Phase::Release => CommandId::InternalMoveRelease,
        Phase::Finalize if role == Role::Source => CommandId::InternalMoveCancel,
        Phase::Finalize => CommandId::InternalMoveFinalize,
    }
}

async fn remote(
    service: &Service,
    source: &Record,
    command: CommandId,
    payload: Value,
    chunk: Option<airship_engine::transport::move_scope::Chunk>,
) -> Result<Record, ErrorRecord> {
    Box::pin(remote_data(service, source, command, payload, chunk))
        .await
        .map(|(record, _)| record)
}

async fn remote_data(
    service: &Service,
    source: &Record,
    command: CommandId,
    mut payload: Value,
    chunk: Option<airship_engine::transport::move_scope::Chunk>,
) -> Result<(Record, Value), ErrorRecord> {
    use airship_engine::transport::move_scope::Body;
    let mut caller = identity::move_job(&service.writer, &source.binding.id, Role::Destination)
        .await
        .map_err(|e| error(e.code(), e.to_string()))?;
    let Principal::MoveJob { scope } = caller.principal() else {
        return Err(error("delegation_invalid", "move principal missing"));
    };
    payload["controller"] = json!(source);
    let body = serde_json::to_string(&Body {
        scope: scope.clone(),
        payload,
        chunk,
    })
    .map_err(|e| error("internal", e.to_string()))?;
    let hash = airship_engine::operations::hash(format!("{}:{body}", command.wire()).as_bytes());
    let invocation = Invocation {
        command,
        arguments: json!({"id":source.binding.id})
            .as_object()
            .cloned()
            .unwrap_or_default(),
        options: Default::default(),
    };
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let mut forward = Box::pin(super::bridge::forward(
        service,
        &mut caller,
        invocation,
        airship_protocol::ipc::RequestKey {
            random: hash[..32].into(),
            issued_at: source.created,
        },
        &source.binding.destination,
        Some(body),
        tx,
    ));
    let reply = loop {
        tokio::select! {
            result = &mut forward => break result,
            message = rx.recv() => if let Some((_,ack)) = message { let _ = ack.send(()); },
        }
    };
    let reply = match reply {
        Ok(reply) => reply,
        Err(problem) => {
            transport_failure(service, source, &problem).await?;
            return Err(problem);
        }
    };
    let Message::Reply { envelope, .. } = reply else {
        return Err(error("delegation_invalid", "move host receipt missing"));
    };
    if let Some(failure) = envelope.error {
        return Err(failure);
    }
    let peer: Record = serde_json::from_value(envelope.data["record"].clone())
        .map_err(|_| error("delegation_invalid", "invalid move host receipt"))?;
    if peer.role != Role::Destination || peer.binding != source.binding {
        return Err(error(
            "delegation_invalid",
            "move host receipt binding differs",
        ));
    }
    moves::request(&service.writer, Request::Peer(Box::new(peer.clone())))
        .await
        .map_err(failure)?;
    Ok((peer, envelope.data))
}

fn move_directory(service: &Service, id: &str, name: &str) -> Result<PathBuf, ErrorRecord> {
    let path = artifact(service, id, name)?;
    moves::session::directory(
        &service.home,
        path.strip_prefix(&service.home)
            .map_err(|_| error("internal", "move artifact path mismatch"))?,
    )
    .map_err(adapter_error)
}

async fn precopy(service: &Service, source: &Record) -> Result<(), ErrorRecord> {
    let saved = unit(service, &source.binding.unit).await?;
    let cache = move_directory(service, &source.binding.id, "precopy")?;
    let cwd = PathBuf::from(&saved.spec.cwd);
    let reference: moves::session::SessionRef =
        serde_json::from_value(source.spec["session_ref"].clone())
            .map_err(|failure| error("internal", failure.to_string()))?;
    let cache_copy = cache.clone();
    tokio::task::spawn_blocking(move || {
        moves::workspace::precopy(&cwd, &cache_copy).map_err(adapter_error)?;
        for path in &reference.files {
            let bytes = moves::session::read(&reference.config, path).map_err(adapter_error)?;
            let digest = airship_engine::operations::hash(&bytes);
            moves::session::put(&cache_copy, Path::new(&digest), &bytes).map_err(adapter_error)?;
        }
        moves::transfer::files(&cache_copy).map_err(adapter_error)?;
        Ok::<_, ErrorRecord>(())
    })
    .await
    .map_err(|e| error("internal", e.to_string()))??;
    Box::pin(stage_precopy(service, source, &cache)).await?;
    Ok(())
}

async fn stage_precopy(
    service: &Service,
    source: &Record,
    cache: &Path,
) -> Result<(), ErrorRecord> {
    use airship_engine::transport::move_scope::Chunk;
    let local = if source.binding.destination == service.host {
        Some(move_directory(
            service,
            &source.binding.id,
            "precopy-destination",
        )?)
    } else {
        None
    };
    for path in moves::transfer::files(cache).map_err(adapter_error)? {
        let digest = path
            .to_str()
            .ok_or_else(|| error("internal", "invalid pre-copy cache path"))?;
        let bytes = moves::session::read(cache, &path).map_err(adapter_error)?;
        if airship_engine::operations::hash(&bytes) != digest {
            return Err(error(
                "preflight_failed",
                "source pre-copy cache digest mismatch",
            ));
        }
        let mut chunks: Vec<_> = bytes
            .chunks(128 * 1024)
            .map(|part| Chunk {
                offset: 0,
                total: part.len() as u64,
                sha256: airship_engine::operations::hash(part),
                bytes: part.to_vec(),
            })
            .collect();
        if chunks.is_empty() {
            chunks.push(Chunk {
                offset: 0,
                total: 0,
                sha256: digest.into(),
                bytes: Vec::new(),
            });
        }
        for batch in chunks.chunks(3) {
            if let Some(local) = &local {
                for chunk in batch {
                    moves::transfer::cache_chunk(local, &chunk.sha256, chunk)
                        .map_err(adapter_error)?;
                }
            } else {
                remote(
                    service,
                    source,
                    CommandId::InternalMoveReserve,
                    json!({"precopy":true,"chunks":batch}),
                    None,
                )
                .await?;
            }
        }
    }
    Ok(())
}

async fn transfer(service: &Service, source: &Record) -> Result<(), ErrorRecord> {
    use airship_engine::transport::move_scope::Chunk;
    let bundle = artifact(service, &source.binding.id, "bundle")?;
    let inventory = moves::transfer::inventory(&bundle).map_err(adapter_error)?;
    let (_, reply) = Box::pin(remote_data(
        service,
        source,
        CommandId::InternalMoveRecv,
        json!({"inventory":inventory}),
        None,
    ))
    .await?;
    let missing: Vec<moves::transfer::Missing> =
        serde_json::from_value(reply["missing"].clone())
            .map_err(|_| error("delegation_invalid", "missing transfer inventory receipt"))?;
    for needed in &missing {
        let entry = inventory
            .iter()
            .find(|entry| entry.path == needed.path)
            .ok_or_else(|| {
                error(
                    "delegation_invalid",
                    "destination requested an unlisted file",
                )
            })?;
        if needed.offset % (128 * 1024) != 0
            || needed.offset > entry.bytes
            || needed.bytes != (entry.bytes - needed.offset).min(128 * 1024)
            || entry.blocks.get((needed.offset / (128 * 1024)) as usize) != Some(&needed.sha256)
        {
            return Err(error(
                "delegation_invalid",
                "destination requested an unlisted block",
            ));
        }
        let bytes = moves::session::read(&bundle, &needed.path).map_err(adapter_error)?;
        let bytes = bytes
            .get(needed.offset as usize..(needed.offset + needed.bytes) as usize)
            .ok_or_else(|| error("preflight_failed", "source bundle changed during transfer"))?
            .to_vec();
        remote(
            service,
            source,
            CommandId::InternalMoveRecv,
            json!({"digest":needed.sha256}),
            Some(Chunk {
                offset: 0,
                total: needed.bytes,
                sha256: airship_engine::operations::hash(&bytes),
                bytes,
            }),
        )
        .await?;
    }
    if !missing.is_empty() {
        let (_, reply) = Box::pin(remote_data(
            service,
            source,
            CommandId::InternalMoveRecv,
            json!({"inventory":inventory}),
            None,
        ))
        .await?;
        let remaining: Vec<moves::transfer::Missing> =
            serde_json::from_value(reply["missing"].clone())
                .map_err(|_| error("delegation_invalid", "missing final assembly receipt"))?;
        if !remaining.is_empty() {
            return Err(error(
                "preflight_failed",
                "final transfer content is incomplete",
            ));
        }
    }
    Ok(())
}

async fn destination_generation(
    service: &Service,
    destination: &str,
) -> Result<String, ErrorRecord> {
    use airship_engine::transport::inventory::{self, Reply, Request};
    if destination == service.host {
        return Ok(service.generation.clone());
    }
    let Reply::Context(Some(context)) = inventory::request(&service.writer, Request::Open)
        .await
        .map_err(storage_error)?
    else {
        return Err(error("delegation_invalid", "peer service is not enrolled"));
    };
    Ok(context
        .trust
        .enrollment(destination)
        .map_err(|e| error(e.code(), e.to_string()))?
        .endpoint
        .generation)
}

fn context_socket(service: &Service) -> Result<String, ErrorRecord> {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    Ok(match context.launcher.server.socket() {
        airship_engine::host::tmux::Socket::Name(name) => name.clone(),
        airship_engine::host::tmux::Socket::Path(path) => path.display().to_string(),
    })
}

async fn selected_destination(
    service: &Service,
    invocation: &Invocation,
    saved: &airship_engine::units::Unit,
) -> Result<String, ErrorRecord> {
    let destination = text(invocation, "to");
    if !matches!(destination, "auto" | "all" | "") {
        return Ok(destination.into());
    }
    let document = airship_engine::config::document::Document::load(&service.home)?;
    let hosts = document.raw["hosts"]
        .as_object()
        .ok_or_else(|| error("no_capacity", "host inventory unavailable"))?;
    let mut candidates: Vec<_> = hosts
        .iter()
        .filter(|(name, host)| {
            *name != &saved.host
                && host["enabled"] != false
                && host["evacuate_target"] != false
                && host["accepts"].as_array().is_none_or(|roles| {
                    roles
                        .iter()
                        .any(|role| role == &saved.spec.role || role == "all")
                })
        })
        .map(|(name, host)| (host["slots"].as_u64().unwrap_or(2), name.clone()))
        .collect();
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    for (_, candidate) in candidates {
        if destination_generation(service, &candidate).await.is_ok() {
            return Ok(candidate);
        }
    }
    if destination == "all" {
        return Ok(service.host.clone());
    }
    Err(error(
        "no_capacity",
        "no enrolled destination accepts this unit",
    ))
}

fn dependency_notes(service: &Service, id: &str) -> Result<Vec<String>, ErrorRecord> {
    let path = artifact(service, id, "deps-result.json")?;
    if !path.exists() {
        return Ok(Vec::new());
    }
    let parent = path
        .parent()
        .ok_or_else(|| error("internal", "dependency receipt path"))?;
    serde_json::from_slice(
        &moves::session::read(parent, Path::new("deps-result.json")).map_err(adapter_error)?,
    )
    .map_err(|e| error("internal", e.to_string()))
}

async fn rehydrate(
    service: &Service,
    source: &Record,
    workspace: &Path,
) -> Result<(), ErrorRecord> {
    let bundle = artifact(service, &source.binding.id, "bundle")?;
    if !bundle.join("deps.json").exists() {
        return Ok(());
    }
    let jobs: Vec<moves::deps::Job> = serde_json::from_slice(
        &moves::session::read(&bundle, Path::new("deps.json")).map_err(adapter_error)?,
    )
    .map_err(|e| error("internal", e.to_string()))?;
    if jobs.is_empty() {
        return Ok(());
    }
    let root = artifact(service, &source.binding.id, "deps-intent.json")?
        .parent()
        .ok_or_else(|| error("internal", "dependency intent path"))?
        .to_path_buf();
    if root.join("deps-result.json").exists() {
        return Ok(());
    }
    let notes = if root.join("deps-intent.json").exists() {
        vec!["Dependency installation was interrupted; its outcome is unknown. Verify dependencies before tests.".into()]
    } else {
        moves::session::put(
            &root,
            Path::new("deps-intent.json"),
            &serde_json::to_vec(&jobs).map_err(|e| error("internal", e.to_string()))?,
        )
        .map_err(adapter_error)?;
        let workspace = workspace.to_path_buf();
        let environment = BTreeMap::from([
            ("AIRSHIP_MOVE_ID".into(), source.binding.id.clone()),
            ("AIRSHIP_MOVE_FROM".into(), source.binding.source.clone()),
            ("AIRSHIP_MOVE_TO".into(), source.binding.destination.clone()),
            ("AIRSHIP_UNIT".into(), source.name.clone()),
            ("PATH".into(), std::env::var("PATH").unwrap_or_default()),
        ]);
        tokio::task::spawn_blocking(move || {
            moves::deps::run(&workspace, &jobs, &environment, Duration::from_secs(900))
        })
        .await
        .map_err(|e| error("internal", e.to_string()))?
    };
    moves::session::put(
        &root,
        Path::new("deps-result.json"),
        &serde_json::to_vec(&notes).map_err(|e| error("internal", e.to_string()))?,
    )
    .map_err(adapter_error)?;
    Ok(())
}

async fn empty_session(
    service: &Service,
    saved: &airship_engine::units::Unit,
) -> Result<(moves::session::SessionRef, String, bool), ErrorRecord> {
    if saved.spec.runner.is_none() && !airship_engine::units::plain::is_plain(&saved.spec) {
        return Err(error(
            "preflight_failed",
            "native conversation is not established; first input must complete on the current launch before moving, and pending or uncertain input must remain inspectable",
        ));
    }
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let runtime = context
        .runtimes
        .get(&saved.spec.runtime)
        .or_else(|| context.runtimes.values().next());
    let root = units::snapshot(service)
        .await?
        .launches
        .into_iter()
        .find(|launch| launch.id == saved.launch_id)
        .and_then(|launch| launch.root)
        .ok_or_else(|| error("preflight_failed", "move process root missing"))?;
    let process = NativeProcessInspector
        .inspect(root.pid)
        .map_err(|e| error("preflight_failed", e.to_string()))?;
    if root.managed().map_err(storage_error)?.process != process.identity {
        return Err(error("preflight_failed", "move process identity changed"));
    }
    Ok((
        moves::session::SessionRef {
            id: None,
            config: runtime
                .map(|runtime| runtime.read_adapter().config_home(&saved.spec.launch.env))
                .unwrap_or_else(|| service.home.clone()),
            files: Vec::new(),
            locks: Vec::new(),
            live_records: None,
            bytes: 0,
            warnings: Vec::new(),
            runtime_version: None,
        },
        format!(
            "{}-{}-{}",
            root.boot_id,
            root.pid,
            root.native_start.replace([':', '.'], "-")
        ),
        true,
    ))
}

pub(super) async fn runner_hold(
    service: &Service,
    saved: &airship_engine::units::Unit,
) -> Result<(), ErrorRecord> {
    let mut shutdown = service.stop.subscribe();
    loop {
        let reply = moves::request(
            &service.writer,
            Request::RunnerHold {
                unit: saved.id.clone(),
                launch: saved.launch_id.clone(),
            },
        )
        .await
        .map_err(failure)?;
        if matches!(reply, Reply::Active(true)) {
            return Ok(());
        }
        tokio::select! { _=tokio::time::sleep(Duration::from_millis(100))=>{},_=shutdown.changed()=>return Err(error("service_unavailable","runner move hold remains persisted")) }
    }
}

async fn runner_verified(
    service: &Service,
    source: &Record,
    destination: &Record,
) -> Result<moves::Evidence, ErrorRecord> {
    let saved = unit(service, &source.binding.unit).await?;
    if source.spec["command"] != true {
        if destination.report["runner_held_launch"] != saved.launch_id {
            return Err(error(
                "not_ready",
                "runner has not reached its persisted exec hold",
            ));
        }
        let context = service
            .units
            .as_ref()
            .ok_or_else(|| error("internal", "unit context unavailable"))?;
        let snapshot = units::snapshot(service).await?;
        let root = snapshot
            .launches
            .iter()
            .find(|launch| launch.id == saved.launch_id)
            .and_then(|launch| launch.root.as_ref())
            .ok_or_else(|| error("move_frozen", "runner launch root missing"))?;
        if NativeProcessInspector
            .inspect(root.pid)
            .map_err(|e| error("move_frozen", e.to_string()))?
            .identity
            != root.managed().map_err(storage_error)?.process
        {
            return Err(error("move_frozen", "runner launch identity changed"));
        }
        airship_engine::units::steps::receipt(
            &service.writer,
            &saved.id,
            &saved.launch_id,
            &source.binding.id,
        )
        .await
        .map_err(storage_error)?;
        let bundle = artifact(service, &source.binding.id, "bundle")?;
        let blob: moves::session::SessionBlob = serde_json::from_slice(
            &moves::session::read(&bundle, Path::new("session.json")).map_err(adapter_error)?,
        )
        .map_err(|e| error("internal", e.to_string()))?;
        if !blob.files.is_empty() || blob.id.is_some() {
            let runtime = context
                .runtimes
                .get(
                    source.spec["session_runtime"]
                        .as_str()
                        .unwrap_or(&saved.spec.runtime),
                )
                .ok_or_else(|| error("runtime_not_installed", "runner runtime unavailable"))?;
            runtime
                .verify_session_files(
                    &blob,
                    &runtime.read_adapter().config_home(&BTreeMap::new()),
                    Path::new(&saved.spec.cwd),
                )
                .map_err(adapter_error)?;
        }
    }
    Ok(moves::Evidence::Verified {
        launch: saved.launch_id.clone(),
        session_id: saved.session_id,
        receipt: format!("runner-{}", saved.launch_id),
    })
}

async fn abort_local(service: &Service, destination: &Record) -> Result<(), ErrorRecord> {
    if matches!(
        destination.state,
        State::Verified | State::Live | State::Committed
    ) {
        return Err(error("move_frozen", "a verified destination cannot abort"));
    }
    if destination.state.terminal() {
        return Ok(());
    }
    if let Some(launch) = &destination.destination_launch {
        let snapshot = units::snapshot(service).await?;
        let intended = snapshot.launches.iter().any(|record| record.id == *launch);
        let saved = snapshot
            .units
            .into_iter()
            .find(|unit| unit.id == destination.binding.unit && unit.launch_id == *launch);
        match saved {
            Some(saved)
                if saved.closed.is_some()
                    && saved.diagnostic.as_deref()
                        == Some("Move destination aborted; source recovery owns the unit") => {}
            Some(saved) if saved.closed.is_none() => {
                let launcher = service
                    .units
                    .as_ref()
                    .ok_or_else(|| error("internal", "unit context unavailable"))?
                    .launcher
                    .clone();
                tokio::task::spawn_blocking(move || launcher.stop(&saved))
                    .await
                    .map_err(|e| error("internal", e.to_string()))?
                    .map_err(storage_error)?;
                if destination.binding.source != destination.binding.destination {
                    let current = unit(service, &destination.binding.unit).await?;
                    airship_engine::units::request(
                        &service.writer,
                        airship_engine::units::Request::Transition {
                            unit: current.id,
                            operation: current.operation_id,
                            phase: "closed".into(),
                            diagnostic: Some(
                                "Move destination aborted; source recovery owns the unit".into(),
                            ),
                        },
                    )
                    .await
                    .map_err(storage_error)?;
                }
            }
            None if !intended => {}
            _ => {
                return Err(error(
                    "move_frozen",
                    "destination launch intent exists without a verifiable current unit; process death is unconfirmed",
                ));
            }
        }
    }
    let view = view(service, &destination.binding.id).await?;
    for attempt in view.attempts.into_iter().filter(|attempt| {
        attempt.step.key.role == Role::Destination
            && matches!(
                attempt.outcome,
                moves::Outcome::Intended | moves::Outcome::Unknown
            )
    }) {
        moves::request(
            &service.writer,
            Request::Resolve {
                key: attempt.step.key,
                driver: destination.driver.clone(),
                outcome: moves::Outcome::Failed,
                failure: attempt
                    .failure
                    .or_else(|| Some("destination aborted with confirmed process death".into())),
                evidence: Box::new(moves::Evidence::None),
            },
        )
        .await
        .map_err(failure)?;
    }
    let current = record(service, &destination.binding.id, Role::Destination).await?;
    Box::pin(trust::cleanup(service, &current)).await?;
    let evidence = if current.state == State::Starting {
        let launch = current
            .destination_launch
            .clone()
            .ok_or_else(|| error("move_frozen", "abort launch missing"))?;
        moves::Evidence::Stopped {
            process_identity: format!("stopped-{launch}"),
            launch,
        }
    } else {
        moves::Evidence::None
    };
    pure_transition(
        service,
        &current,
        moves::Phase::Finalize,
        State::Aborted,
        evidence,
    )
    .await
}

async fn deliver(
    service: &Service,
    source: &Record,
    step: &moves::Step,
    replay: bool,
) -> Result<moves::Evidence, ErrorRecord> {
    super::delivery::move_continuation(service, &source.binding.unit, step, replay).await
}

fn handoff_stamp(path: &Path) -> Value {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(path)
        .ok()
        .filter(|metadata| metadata.is_file() && !metadata.file_type().is_symlink())
        .map(|metadata| {
            json!([
                metadata.dev(),
                metadata.ino(),
                metadata.len(),
                metadata.mtime(),
                metadata.mtime_nsec()
            ])
        })
        .unwrap_or(Value::Null)
}

async fn wait_reason(service: &Service, source: &Record, reason: &str) -> Result<(), ErrorRecord> {
    moves::request(
        &service.writer,
        Request::Wait {
            id: source.binding.id.clone(),
            expected_revision: source.revision,
            driver: source.driver.clone(),
            reason: Some(reason.into()),
        },
    )
    .await
    .map_err(failure)?;
    Ok(())
}

async fn transcript_evidence(
    service: &Service,
    saved: &airship_engine::units::Unit,
    text: String,
) -> Result<moves::Evidence, ErrorRecord> {
    use std::os::unix::fs::MetadataExt;
    let (reference, _, _) = native(service, saved, false).await?;
    let path = reference.config.join(
        reference
            .files
            .first()
            .ok_or_else(|| error("preflight_failed", "transcript missing"))?,
    );
    let metadata =
        std::fs::symlink_metadata(&path).map_err(|e| error("preflight_failed", e.to_string()))?;
    Ok(moves::Evidence::GoPrepared {
        launch: saved.launch_id.clone(),
        session: saved
            .session_id
            .clone()
            .ok_or_else(|| error("preflight_failed", "session missing"))?,
        source: airship_engine::delivery::Source {
            path: path.display().to_string(),
            device: metadata.dev(),
            inode: metadata.ino(),
            offset: metadata.len(),
        },
        text,
    })
}

async fn collect_evacuation(
    service: &Service,
    active: &mut Vec<(String, String, String, tokio::time::Instant)>,
    results: &mut Vec<Value>,
    wait: bool,
) -> Result<(), ErrorRecord> {
    let before = active.len();
    loop {
        let mut index = 0;
        while index < active.len() {
            let (name, to, id, deadline) = &active[index];
            let view = view(service, id).await?;
            let data = outcome(&view, false)?;
            let state = view.source.as_ref().map(attention);
            let exit = match data["outcome"].as_str() {
                Some("moved" | "finished") => Some(0),
                Some("rolled_back" | "cancelled") => Some(8),
                _ if state == Some("frozen") => Some(11),
                _ if state == Some("release_pending") => Some(12),
                _ if tokio::time::Instant::now() >= *deadline => Some(8),
                _ => None,
            };
            if let Some(exit) = exit {
                results.push(json!({"unit":name,"to":to,"move_id":id,"exit":exit,"result":data}));
                active.remove(index);
            } else {
                index += 1;
            }
        }
        if !wait || active.len() < before {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn test_fault(
    service: &Service,
    id: &str,
    phase: moves::Phase,
    seam: &str,
) -> Result<(), ErrorRecord> {
    use std::{fs::OpenOptions, io::Write, os::unix::fs::OpenOptionsExt};
    if std::env::var("AIRSHIP_TEST").as_deref() != Ok("1")
        || std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() != Ok("1")
    {
        return Ok(());
    }
    let phase = serde_json::to_value(phase).map_err(|e| error("internal", e.to_string()))?;
    let phase = phase
        .as_str()
        .ok_or_else(|| error("internal", "fault phase encoding"))?;
    let Ok(spec) = std::env::var("AIRSHIP_MOVE_FAULT") else {
        return Ok(());
    };
    let Some((selected, kind)) = spec.split_once(':') else {
        return Ok(());
    };
    if selected != phase || !kind.ends_with(seam) {
        return Ok(());
    }
    let user_home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| error("internal", "fault fixture home missing"))?;
    let parent = user_home
        .parent()
        .ok_or_else(|| error("internal", "fault fixture root missing"))?;
    if !parent
        .file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with("as-safe-"))
        || !service.home.starts_with(&user_home)
    {
        return Err(error(
            "operator_only",
            "move fault injection requires the contained disposable fixture",
        ));
    }
    let path = artifact(service, id, &format!("fault-{phase}-{kind}"))?;
    moves::session::directory(
        &service.home,
        path.parent()
            .ok_or_else(|| error("internal", "fault marker parent"))?
            .strip_prefix(&service.home)
            .map_err(|e| error("internal", e.to_string()))?,
    )
    .map_err(adapter_error)?;
    let mut file = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(&path)
    {
        Ok(file) => file,
        Err(failure) if failure.kind() == std::io::ErrorKind::AlreadyExists => return Ok(()),
        Err(failure) => return Err(error("internal", failure.to_string())),
    };
    file.write_all(spec.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|e| error("internal", e.to_string()))?;
    if kind.starts_with("service_")
        || kind.starts_with("source_reboot_")
        || kind.starts_with("destination_reboot_")
    {
        nix::sys::signal::kill(nix::unistd::Pid::this(), nix::sys::signal::Signal::SIGKILL)
            .map_err(|e| error("internal", e.to_string()))?;
    }
    Err(error(
        if kind.starts_with("refuse_") {
            "preflight_failed"
        } else if kind.starts_with("fail_") {
            "partial"
        } else {
            "operation_outcome_unknown"
        },
        "injected disposable move fault",
    ))
}

fn move_framework(
    service: &Service,
    saved: &airship_engine::units::Unit,
) -> Result<airship_engine::framework::Framework, ErrorRecord> {
    let raw = units::raw_config(&service.home)?;
    let mut loader = airship_engine::framework::Loader::new(&service.home);
    loader.native_modes = airship_framework_default::NATIVE_MODES
        .iter()
        .copied()
        .collect();
    loader.bundled = airship_framework_default::RESOURCES
        .iter()
        .map(|resource| (resource.path, resource.bytes))
        .collect();
    loader.setting_overrides = raw["framework_settings"].clone();
    let framework = loader.active(
        saved.spec.framework.split('@').next().unwrap_or("none"),
        &raw["framework_overrides"],
    );
    if framework.failure.is_some() {
        return Ok(loader.active("none", &Value::Null));
    }
    Ok(framework)
}

fn move_policy(
    service: &Service,
    saved: &airship_engine::units::Unit,
) -> Result<(String, String), ErrorRecord> {
    let framework = move_framework(service, saved)?;
    let role = framework.roles.get(&saved.spec.role);
    let policy = role
        .and_then(|role| role.fields.get("on_move"))
        .and_then(Value::as_str)
        .unwrap_or(if saved.spec.runner.is_some() || saved.spec.oneshot {
            "restart"
        } else {
            "resume"
        });
    if !matches!(policy, "resume" | "restart" | "refuse") {
        return Err(error("preflight_failed", "invalid role move policy"));
    }
    let note = framework
        .read_text("/move/resume_note")
        .map_err(|e| error(&e.code, e.message))?
        .unwrap_or_default();
    let variables = json!({"unit":{"name":saved.name,"role":saved.spec.role},"host":{"id":service.host},"from":service.host});
    let note = airship_engine::framework::render(&note, &variables)
        .map_err(|e| error(&e.code, e.message))?;
    Ok((policy.into(), note))
}

fn move_brief(
    service: &Service,
    saved: &airship_engine::units::Unit,
    spec: &airship_engine::units::Spec,
    name: &str,
) -> Result<String, ErrorRecord> {
    let framework = move_framework(service, saved)?;
    let raw = airship_engine::config::document::Document::load(&service.home)?.resolved(
        Some(&service.host),
        "",
        &service.home,
    )?;
    let mut context =
        airship_engine::units::brief::context(&framework, &raw, &service.host, &service.home);
    let kind = framework
        .roles
        .get(&spec.role)
        .map(|role| role.kind.as_str())
        .unwrap_or(&spec.role);
    let unit_dir = service.home.join("units").join(name);
    context["unit"] = json!({"name":name,"role":spec.role,"kind":kind,"runtime":spec.runtime,"dir":spec.cwd,"unit_dir":unit_dir,"handoff_path":unit_dir.join("handoff.md"),"parent":spec.parent,"caps":{"refresh":spec.capabilities.contains("refresh"),"inbox":spec.capabilities.contains("inbox"),"restart":spec.capabilities.contains("restart")}});
    context["ctx_limit"] = json!(spec.inputs.ctx_limit);
    context["runtime"][&spec.runtime] = json!(true);
    context["permission"] = json!({"mode":spec.permissions,"ask":spec.permissions=="ask","auto":spec.permissions=="auto","unattended":spec.permissions=="unattended"});
    context["vars"] = spec
        .runner
        .as_ref()
        .map(|runner| runner.specification["vars"].clone())
        .unwrap_or_else(|| json!({}));
    airship_engine::units::brief::compose(&framework, &spec.role, kind, &context)
        .map_err(|e| error(&e.code, e.message))
}

async fn transport_failure(
    service: &Service,
    source: &Record,
    problem: &ErrorRecord,
) -> Result<(), ErrorRecord> {
    if source.state == State::Cancelled && source.failed_phase == Some(moves::Phase::Quiesce) {
        return Ok(());
    }
    if !matches!(
        problem.code.as_str(),
        "unreachable" | "service_unavailable" | "operation_outcome_unknown"
    ) {
        return Ok(());
    }
    let raw = airship_engine::config::document::Document::load(&service.home)?.resolved(
        Some(&service.host),
        "",
        &service.home,
    )?;
    moves::request(
        &service.writer,
        Request::TransportFailure {
            id: source.binding.id.clone(),
            driver: source.driver.clone(),
            message: problem.message.clone(),
            window: raw["moves"]["transport_window_s"].as_u64().unwrap_or(600),
        },
    )
    .await
    .map_err(failure)?;
    Ok(())
}

fn same_move_driver(left: &moves::Driver, right: &moves::Driver) -> bool {
    left.host == right.host
        && left.operation == right.operation
        && left.service_generation == right.service_generation
        && left.epoch == right.epoch
}

pub(super) async fn forward_live(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: Invocation,
    host: &str,
    body: Option<String>,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> Result<Value, ErrorRecord> {
    let key = match key {
        Some(key) => key,
        None => {
            let key = airship_engine::operations::RequestKey::generate(SystemClock.now())
                .map_err(storage_error)?;
            airship_protocol::ipc::RequestKey {
                random: key.random,
                issued_at: key.issued_at,
            }
        }
    };
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let forward = Box::pin(super::bridge::forward(
        service, caller, invocation, key, host, body, tx,
    ));
    tokio::pin!(forward);
    let reply = loop {
        tokio::select! {reply=&mut forward=>break reply?,message=rx.recv()=>if let Some((_,ack))=message {let _=ack.send(());}}
    };
    let Message::Reply { envelope, .. } = reply else {
        return Err(error("delegation_invalid", "controller response missing"));
    };
    if let Some(failure) = envelope.error {
        return Err(failure);
    }
    Ok(envelope.data)
}

#[cfg(test)]
#[path = "move_reservation_tests.rs"]
mod reservation_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use airship_engine::moves::{Binding, Driver, Phase};

    fn session_unit(runtime: &str) -> Result<airship_engine::units::Unit, serde_json::Error> {
        serde_json::from_value(json!({
            "id":"u-session", "name":"session", "host":"local",
            "launch_id":"source-launch", "session_id":"source-session", "pane":"%1",
            "phase":"live", "revision":1, "started":1000, "operation_id":"op-source",
            "spec":{
                "role":"agent", "runtime":runtime, "cwd":"/fixture/work",
                "permissions":"unattended", "framework":"none", "tags":{},
                "capabilities":[], "oneshot":false,
                "launch":{
                    "unit":"session", "cwd":"/fixture/work", "unit_dir":"/fixture/unit",
                    "mode":"tui", "permission":"unattended", "allow":[],
                    "extra_dirs":[], "env":{}
                }
            }
        }))
    }

    #[test]
    fn move_allocation_uses_each_native_adapter_for_fresh_and_handoff() -> Result<(), ErrorRecord> {
        use airship_engine::runtimes::{Runtime, claude, codex};
        let adapters: [(&str, Box<dyn Runtime>); 2] = [
            (
                "claude",
                Box::new(claude::Claude {
                    capabilities: Default::default(),
                    efforts: vec![],
                    effort_source: claude::EffortSource::Explicit,
                    hook_command: vec![],
                    statusline_settings: Value::Null,
                }),
            ),
            ("codex", Box::new(codex::Codex::default())),
        ];
        let mut failures = vec![];
        for (name, adapter) in adapters {
            let saved =
                session_unit(name).map_err(|failure| error("internal", failure.to_string()))?;
            for strategy in ["fresh", "handoff"] {
                let allocated = std::cell::RefCell::new(None);
                let calls = std::cell::Cell::new(0);
                let selected = allocate_destination_session(&saved, strategy, || {
                    calls.set(calls.get() + 1);
                    let session = adapter.allocate_session().map_err(adapter_error)?;
                    allocated.replace(Some(session.clone()));
                    Ok(session)
                })?;
                if calls.get() != 1 || allocated.into_inner() != Some(selected.clone()) {
                    failures.push(format!(
                        "{name} {strategy} did not use its adapter allocation"
                    ));
                }
                assert_ne!(selected, saved.session_id);
                if selected.is_some() != (name == "claude") {
                    failures.push(format!(
                        "{name} {strategy} changed its optional ID semantics"
                    ));
                }
                let persisted = json!({"destination_session_id":selected,"strategy":strategy});
                assert_eq!(
                    destination_session(&persisted, saved.session_id.as_deref(), false),
                    selected,
                    "{name} {strategy} must retain its allocated optional ID",
                );
            }
            let exact = allocate_destination_session(&saved, "resume", || {
                Err(error("internal", "exact resume must not allocate"))
            })?;
            assert_eq!(exact, saved.session_id);
        }
        assert!(failures.is_empty(), "{}", failures.join("; "));
        Ok(())
    }

    #[test]
    fn move_destination_preserves_explicit_absence_and_exact_source_identity() {
        for strategy in ["fresh", "handoff"] {
            for allocated in [None, Some("destination-session")] {
                let persisted = json!({"strategy":strategy,"destination_session_id":allocated});
                assert_eq!(
                    destination_session(&persisted, Some("source-session"), false).as_deref(),
                    allocated,
                );
                assert_eq!(
                    destination_session(&persisted, Some("source-session"), true).as_deref(),
                    Some("source-session"),
                );
            }
        }
    }

    #[test]
    fn permission_modes_accept_normalized_and_legacy_host_documents() {
        assert_eq!(permission_mode(&json!({"mode":"unattended"})), "unattended");
        assert_eq!(permission_mode(&json!("auto")), "auto");
        assert_eq!(permission_mode(&Value::Null), "ask");
    }

    #[test]
    fn destination_environment_replaces_source_account_and_runtime_paths() {
        let mut source = BTreeMap::from([
            ("HOME".into(), "/source-home".into()),
            ("USER".into(), "source-user".into()),
            ("PATH".into(), "/source-home/bin".into()),
            (
                "CLAUDE_CONFIG_DIR".into(),
                "/source-home/private-runtime".into(),
            ),
            ("TMPDIR".into(), "/source-temporary".into()),
            ("PROJECT_FILE".into(), "/source-work/file".into()),
        ]);
        let destination = BTreeMap::from([
            ("HOME".into(), "/destination-home".into()),
            ("USER".into(), "destination-user".into()),
            ("PATH".into(), "/destination-home/bin:/usr/bin".into()),
            ("CODEX_HOME".into(), "/destination-home/runtime".into()),
        ]);
        destination_environment(&mut source, &destination);
        for (key, value) in &destination {
            assert_eq!(source.get(key), Some(value));
        }
        assert!(!source.contains_key("CLAUDE_CONFIG_DIR"));
        assert!(!source.contains_key("TMPDIR"));
        assert_eq!(source["PROJECT_FILE"], "/source-work/file");
    }

    #[test]
    fn rollback_outcome_points_to_the_restored_source_session() -> Result<(), ErrorRecord> {
        let mut source = record(State::RolledBack);
        source.spec = json!({"session_id":"original-native-session"});
        let mut destination = record(State::Aborted);
        destination.name = "renamed-destination".into();
        destination.session_id = Some("unverified-destination-session".into());
        let data = outcome(
            &View {
                source: Some(source),
                destination: Some(destination),
                attempts: Vec::new(),
                events: Vec::new(),
            },
            false,
        )?;
        assert_eq!(data["target"], "host-source:sample");
        assert_eq!(data["session_id"], "original-native-session");
        assert_eq!(data["outcome"], "rolled_back");
        Ok(())
    }

    #[test]
    fn move_futures_fit_the_stack_budget() {
        fn size<'a, F: std::future::Future>(
            _: impl FnOnce(&'a Service, &'a mut VerifiedCaller, &'a Invocation) -> F,
        ) -> usize {
            std::mem::size_of::<F>()
        }
        fn record_size<'a, F: std::future::Future>(
            _: impl FnOnce(&'a Service, &'a Record) -> F,
        ) -> usize {
            std::mem::size_of::<F>()
        }
        fn effect_size<'a, F: std::future::Future>(
            _: impl FnOnce(&'a Service, &'a Record, &'a moves::Step) -> F,
        ) -> usize {
            std::mem::size_of::<F>()
        }
        let sizes = [
            ("preflight", size(preflight)),
            ("inspection", size(inspect_preflight)),
            ("admission", size(|s, c, i| admit_move(s, c, i, None, None))),
            (
                "planned",
                size(|s, c, i| mutate_planned(s, c, i, None, None)),
            ),
            ("dispatch", size(|s, c, i| dispatch(s, c, i, None, None))),
            (
                "request",
                size(|s, c, i| dispatch_request(s, c, i, None, None)),
            ),
            ("mutate", size(|s, c, i| mutate(s, c, i, None))),
            (
                "host_operation",
                size(|s, c, i| host_operation(s, c, i, None)),
            ),
            ("precopy", record_size(precopy)),
            ("transfer", record_size(transfer)),
            (
                "effect",
                effect_size(|s, r, step| effect(s, r, r, step, false)),
            ),
            (
                "verify",
                effect_size(|s, r, step| verify_destination(s, r, r, step)),
            ),
            ("advance", record_size(|s, r| advance(s, &r.binding.id))),
            (
                "destination",
                record_size(|s, r| advance_destination(s, &r.binding.id, r.clone(), r.clone())),
            ),
            ("poll", record_size(|s, _| poll(s))),
            (
                "remote_data",
                record_size(|s, r| {
                    remote_data(s, r, CommandId::InternalMoveRecv, Value::Null, None)
                }),
            ),
        ];
        for (name, bytes) in sizes {
            println!("{name}: {bytes} bytes");
        }
        for (name, bytes) in sizes {
            assert!(bytes < 32 * 1024, "{name} future uses {bytes} bytes");
        }
    }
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
    fn precopy_batches_use_the_bounded_bulk_plan() -> Result<(), Box<dyn std::error::Error>> {
        use airship_engine::transport::move_scope::Chunk;
        let chunks: Vec<_> = (0..3)
            .map(|_| {
                let bytes = vec![255; 128 * 1024];
                Chunk {
                    offset: 0,
                    total: bytes.len() as u64,
                    sha256: airship_engine::operations::hash(&bytes),
                    bytes,
                }
            })
            .collect();
        let body = serde_json::to_string(&json!({"precopy":true,"chunks":chunks}))?;
        assert!(body.len() > 1024 * 1024);
        assert!(airship_protocol::ipc::bulk::Plan::new(json!({"body":body}))?.is_some());
        Ok(())
    }

    #[test]
    fn move_rows_retain_source_identity_across_reused_names() {
        let mut original = record(State::RolledBack);
        original.name = "shared-name".into();
        original.binding.unit = "original-unit".into();
        let mut replacement = original.clone();
        replacement.binding.id = "replacement-move".into();
        replacement.binding.unit = "replacement-unit".into();
        let original_row = row(&original);
        let replacement_row = row(&replacement);
        assert_eq!(original_row["unit"], replacement_row["unit"]);
        assert_eq!(original_row["unit_id"], "original-unit");
        assert_eq!(replacement_row["unit_id"], "replacement-unit");
        assert_eq!(
            show(
                &original.binding.id,
                View {
                    source: Some(original.clone()),
                    destination: None,
                    attempts: vec![],
                    events: vec![]
                }
            )["src_record"]["binding"]["unit"],
            original_row["unit_id"]
        );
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
