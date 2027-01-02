mod commands;
pub(super) use commands::dispatch as dispatch_with_framework;
mod jobs;
mod review;
pub(super) use jobs::admit;
pub(super) use jobs::arm;
use jobs::make_intent;
use jobs::prepare_intent;
pub use jobs::run_job;
mod reconciliation;
pub use reconciliation::flush;
pub use reconciliation::hook;
pub use reconciliation::poll;
pub use reconciliation::reconcile;
pub use reconciliation::reconcile_all;
pub(super) use reconciliation::seal_clear;
pub(super) use reconciliation::{poll_units, work_units};
mod input;
pub(in crate::service) use input::Inputs;
pub(super) use input::input;
use input::submit_leftover;
pub(in crate::service) use reconciliation::Held;
mod control;
use control::control_frame;
use control::control_frame_scoped;
use control::interrupt_fingerprint;
use control::run_control;
use control::run_control_scoped;

use super::*;
use airship_engine::{
    delivery::{
        self, Action, Attempt, Evidence, Intent, Mutation, Reply, Request, Source, attachments,
    },
    observations::Projection,
    runtimes::{Observation, ReadAdapter},
    units::{Unit, lineage},
};

#[cfg(debug_assertions)]
#[path = "../delivery_move_fault.rs"]
mod move_fault;

pub async fn dispatch(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> DispatchResult {
    if invocation.command != CommandId::Transcript {
        return Box::pin(commands::dispatch(service, caller, invocation, key, None)).await;
    }
    let observers = service
        .units
        .as_ref()
        .filter(|_| flag(invocation, "follow"))
        .map(|context| &context.observers);
    let changes = observers.map(|observers| observers.transcripts.subscribe());
    let unit = find_unit(service, text(invocation, "target")).await?;
    let file = observers.map(|observers| observers.transcript_change(&unit.launch_id));
    let mut reply = Box::pin(commands::transcript(service, invocation, &unit, None)).await?;
    let detail = service
        .units
        .as_ref()
        .filter(|_| adapter(service, &unit).is_ok_and(ReadAdapter::live_detail))
        .filter(|_| text(invocation, "full").is_empty() && text(invocation, "before").is_empty())
        .map(|context| &context.observers.live);
    let (Some(observers), Some(changes), Some(file)) = (observers, changes, file) else {
        attach(detail, &mut reply.0);
        return Ok(reply);
    };
    let held =
        ["launch_id", "session_id"].map(|key| reply.0[key].as_str().unwrap_or_default().to_owned());
    let known = invocation.options.get("live").and_then(Value::as_u64);
    let changed = async {
        if let (Some(live), Some(known)) = (detail, known) {
            race(file, live.moved(&held[0], &held[1], known)).await;
        } else {
            file.await;
        }
    };
    let after = text(invocation, "after");
    let mut reply = wait_for_transcript(changes, changed, reply, after, async {
        if matches!(
            caller.verification_evidence(),
            identity::VerificationEvidence::Delegated(_)
        ) {
            caller
                .revalidate(
                    &NativeProcessInspector,
                    &scope(&service.host, service.uid, &[]),
                )
                .map_err(|e| error(e.code(), e.to_string()))?;
        } else if caller.verified() {
            revalidate(service, caller).await?;
        }
        if matches!(caller.principal(), Principal::Helper { .. }) {
            airship_engine::operations::authorize_callback(caller, invocation, None)
                .map_err(storage_error)?;
        }
        let current = units::snapshot(service)
            .await?
            .units
            .iter()
            .find(|saved| saved.id == unit.id && saved.closed.is_none())
            .cloned()
            .ok_or_else(|| error("unit_not_found", "managed unit unavailable"))?;
        let limit = Some(&observers.transcript_refreshes);
        Box::pin(commands::transcript(service, invocation, &current, limit)).await
    })
    .await?;
    attach(detail, &mut reply.0);
    Ok(reply)
}

fn attach(live: Option<&observations::live::Live>, page: &mut Value) {
    if let Some(live) = live
        && let Some(launch) = page["launch_id"].as_str()
        && let Some(session) = page["session_id"].as_str()
    {
        page["live"] = live.view(launch, session);
    }
}

async fn wait_for_transcript(
    mut changes: tokio::sync::broadcast::Receiver<String>,
    file: impl Future<Output = ()>,
    mut reply: (Value, Option<Receipt>),
    after: &str,
    refresh: impl Future<Output = DispatchResult>,
) -> DispatchResult {
    use tokio::sync::broadcast::error::RecvError;
    let page = &reply.0;
    if let Some(unit) = page["unit_id"].as_str()
        && page["events"].as_array().is_some_and(Vec::is_empty)
        && page["reset"] != true
        && page["cursor"].as_str().unwrap_or_default() == after
        && matches!(
            page["reason"].as_str(),
            None | Some("session_unknown" | "transcript_missing")
        )
    {
        let wake = async {
            loop {
                match changes.recv().await {
                    Ok(changed) if changed != unit => continue,
                    Ok(_) | Err(RecvError::Lagged(_)) => return true,
                    Err(RecvError::Closed) => return false,
                }
            }
        };
        let update = async {
            if matches!(race(wake, file).await, Left(true) | Right(())) {
                Some(refresh.await)
            } else {
                None
            }
        };
        if let Ok(Some(fresh)) = tokio::time::timeout(Duration::from_secs(1), update).await {
            reply = fresh?;
        }
        reply.0["follow_waited"] = json!(true);
    }
    Ok(reply)
}

#[cfg(test)]
mod transcript_tests;

pub(super) fn require_staged_remote_attachments(
    invocation: &Invocation,
) -> Result<(), ErrorRecord> {
    if invocation.command == CommandId::Send
        && ["attach", "attach_range"].iter().any(|key| {
            invocation
                .arguments
                .get(*key)
                .and_then(Value::as_array)
                .is_some_and(|values| !values.is_empty())
        })
    {
        let mut failure = error(
            "attachment_upload_failed",
            "Remote send requires attachments staged on the destination host",
        );
        failure.hint = Some(
            "Keep this draft. Upload the file to the destination, then send its verified host descriptor with --attachment.".into(),
        );
        return Err(failure);
    }
    Ok(())
}

fn nearest_reader(units: &[Unit], lane: &Unit) -> Option<String> {
    let mut lane = lane;
    for _ in 0..64 {
        if let lineage::Owner::Elsewhere { host, unit } = lineage::owner(units, lane) {
            return Some(format!("{host}:{unit}"));
        }
        let id = lineage::unit_id(lane.spec.parent.as_deref()?);
        lane = units
            .iter()
            .find(|unit| unit.id == id && unit.closed.is_none())?;
        if lane.reads_messages() {
            return Some(format!("{}:{}", lane.host, lane.name));
        }
    }
    None
}

async fn require_reader(service: &Service, unit: &Unit) -> Result<(), ErrorRecord> {
    if unit.reads_messages() {
        return Ok(());
    }
    let owner = nearest_reader(&units::snapshot(service).await?.units, unit);
    let mut failure = error(
        "lane_cannot_receive",
        format!(
            "{} works from its brief and never reads messages",
            unit.name
        ),
    );
    failure.hint = Some(match &owner {
        Some(owner) => format!("Message its owner: airship send {owner} --queue --text TEXT"),
        None => {
            "It has no open owner to message. Start a new lane with the change in its brief.".into()
        }
    });
    failure.details = json!({"unit":format!("{}:{}", unit.host, unit.name),"owner":owner});
    Err(failure)
}

enum RenderProbe {
    Ready,
    ObservationPending,
    Pending(String),
    Mismatch(([u8; 32], Option<[usize; 3]>)),
}

fn wait_for_paste_render(
    limit: std::time::Duration,
    check: impl FnMut() -> Result<RenderProbe, ErrorRecord>,
) -> Result<(), ErrorRecord> {
    wait_for_paste_render_paced(limit, std::time::Instant::now, std::thread::sleep, check)
}

fn wait_for_paste_render_paced(
    limit: std::time::Duration,
    mut clock: impl FnMut() -> std::time::Instant,
    mut pause: impl FnMut(std::time::Duration),
    mut check: impl FnMut() -> Result<RenderProbe, ErrorRecord>,
) -> Result<(), ErrorRecord> {
    let until = clock() + limit;
    let mut mismatch: Option<([u8; 32], std::time::Instant)> = None;
    loop {
        let probe = check()?;
        let now = clock();
        let reason = match probe {
            RenderProbe::Ready if now < until => return Ok(()),
            RenderProbe::Ready => "render completed after deadline".into(),
            RenderProbe::ObservationPending => {
                mismatch = None;
                "native input source observation is pending".into()
            }
            RenderProbe::Pending(reason) => {
                mismatch = None;
                reason
            }
            RenderProbe::Mismatch((key, counts)) => {
                if let Some((prior, since)) = &mismatch
                    && prior == &key
                    && now.duration_since(*since) >= std::time::Duration::from_millis(300)
                {
                    let reason = "Composer text mismatch persisted across captures";
                    let message = match counts {
                        Some([expected, actual, first_diff]) => format!(
                            "{reason} (expected_chars={expected}, actual_chars={actual}, first_diff_index={first_diff})"
                        ),
                        None => reason.into(),
                    };
                    return Err(error("not_submitted", message));
                }
                if mismatch.as_ref().is_none_or(|(prior, _)| prior != &key) {
                    mismatch = Some((key, now));
                }
                "composer text mismatch has not stabilized".into()
            }
        };
        let remaining = until.saturating_duration_since(now);
        if remaining.is_zero() {
            return Err(error(
                "not_submitted",
                format!("Input render deadline expired: {reason}"),
            ));
        }
        pause(remaining.min(std::time::Duration::from_millis(100)));
    }
}

async fn request(service: &Service, request: Request) -> Result<Reply, ErrorRecord> {
    delivery::request(&service.writer, request)
        .await
        .map_err(storage_error)
}
pub(super) async fn decisions(service: &Service) -> Result<Vec<Decision>, ErrorRecord> {
    match request(service, Request::Decisions).await? {
        Reply::Decisions(decisions) => Ok(decisions),
        _ => Err(error("internal", "decision reply")),
    }
}
pub(super) async fn queue(service: &Service, unit: &str) -> Result<delivery::Queue, ErrorRecord> {
    match request(service, Request::Queue(unit.into())).await? {
        Reply::Queue(queue) => Ok(queue),
        _ => Err(error("internal", "queue reply")),
    }
}
pub(super) async fn last_submitted(
    service: &Service,
    unit: &Unit,
) -> Result<Option<delivery::Message>, ErrorRecord> {
    Ok(queue(service, &unit.id).await?.last_submitted().cloned())
}
pub(super) async fn public_queue(service: &Service, unit: &Unit) -> Result<Value, ErrorRecord> {
    let mut value = serde_json::to_value(queue(service, &unit.id).await?)
        .map_err(|failure| error("internal", failure.to_string()))?;
    value["unit"] = json!(unit.name);
    Ok(value)
}
async fn attempts(service: &Service, unit: &str) -> Result<Vec<Attempt>, ErrorRecord> {
    match request(service, Request::Attempts(unit.into())).await? {
        Reply::Attempts(attempts) => Ok(attempts),
        _ => Err(error("internal", "attempt reply")),
    }
}
pub(super) async fn public_decision(
    service: &Service,
    decision: &Decision,
) -> Result<Value, ErrorRecord> {
    let attempt = if let Asker::Unit { unit } = &decision.input.asker {
        attempts(service, unit)
            .await?
            .into_iter()
            .find(|attempt| attempt.decisions.contains(&decision.id))
    } else {
        None
    };
    let at = now();
    let saved = match asker_id(decision) {
        Some(id) => units::by_id(service, id).await?,
        None => None,
    };
    Ok(decision_row(decision, at, attempt.as_ref(), |_| {
        saved.as_ref().map(|unit| unit.name.as_str())
    }))
}

mod status_decisions;
use status_decisions::{asker_id, decision_row, status_decisions};

async fn find_unit(service: &Service, target: &str) -> Result<Unit, ErrorRecord> {
    find_retained_unit(service, target, false).await
}

async fn find_retained_unit(
    service: &Service,
    target: &str,
    retained: bool,
) -> Result<Unit, ErrorRecord> {
    let name = target
        .strip_prefix(&format!("{}:", service.host))
        .unwrap_or(target);
    let saved = units::snapshot(service).await?;
    let found = airship_engine::units::resolve_target(&saved.units, name);
    let unit = match found {
        None if retained => units::by_id(service, name).await?,
        _ => found.cloned(),
    };
    unit.filter(|unit| unit.closed.is_none() || retained)
        .ok_or_else(|| {
            error(
                if name.contains('%') {
                    "not_managed"
                } else {
                    "unit_not_found"
                },
                "managed unit unavailable",
            )
        })
}
fn number(invocation: &Invocation, name: &str) -> Option<u64> {
    invocation.arguments.get(name).and_then(|value| {
        value
            .as_u64()
            .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
    })
}
fn strings(invocation: &Invocation, name: &str) -> Vec<String> {
    invocation
        .arguments
        .get(name)
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}
fn source(projection: &Projection) -> Option<Source> {
    let path = projection.data["observation"]["transcript"]
        .as_str()
        .or_else(|| projection.data["transcript"].as_str())?;
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    Some(Source {
        path: path.into(),
        device: metadata.dev(),
        inode: metadata.ino(),
        offset: metadata.len(),
    })
}
fn adapter(service: &Service, unit: &Unit) -> Result<ReadAdapter, ErrorRecord> {
    service
        .units
        .as_ref()
        .and_then(|context| context.read_adapters.get(&unit.spec.runtime))
        .copied()
        .ok_or_else(|| error("not_running", "runtime adapter unavailable"))
}

pub(super) async fn gate(
    service: &Service,
    unit: &Unit,
) -> Result<(String, Projection), ErrorRecord> {
    live_gate(service, unit)
        .await
        .map(|gate| (gate.reason, gate.projection))
}

struct Gate {
    reason: String,
    detail: &'static str,
    turn: &'static str,
    projection: Projection,
}
impl Gate {
    fn closed(reason: &str, detail: &'static str, projection: Projection) -> Self {
        Self {
            reason: reason.into(),
            detail,
            turn: "busy",
            projection,
        }
    }
    fn open_during_turn(&self) -> bool {
        self.reason == "busy" && self.turn.is_empty()
    }
}

async fn live_gate(service: &Service, unit: &Unit) -> Result<Gate, ErrorRecord> {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("not_running", "unit context unavailable"))?;
    let projection = observations::projection(service, unit).await?;
    if airship_engine::units::move_hooks::moving(&service.writer, &unit.id)
        .await
        .map_err(storage_error)?
    {
        return Ok(Gate::closed(
            "unit_moving",
            "The unit is moving",
            projection,
        ));
    }
    if context
        .observers
        .retrying
        .lock()
        .map_err(|_| error("internal", "inspection retry state unavailable"))?
        .contains(&unit.launch_id)
    {
        return Ok(Gate::closed(
            "runtime_observation_unavailable",
            "Runtime inspection is retrying",
            projection,
        ));
    }
    ready_projection(service, unit, projection).await
}

async fn ready_projection(
    service: &Service,
    unit: &Unit,
    projection: Projection,
) -> Result<Gate, ErrorRecord> {
    if unit.diagnostic.is_some() {
        return Ok(Gate::closed(
            "busy",
            "The unit has a launch diagnostic",
            projection,
        ));
    }
    let mut observation: Observation =
        serde_json::from_value(projection.data["observation"].clone()).unwrap_or(Observation {
            activity: "unknown".into(),
            reason: String::new(),
            since: None,
            blocked: None,
            draft: String::new(),
            turn_active: None,
            session_id: None,
            transcript: None,
            ctx_tokens: None,
            last_message: String::new(),
            model_seen: None,
        });
    let root = units::snapshot(service)
        .await?
        .launches
        .iter()
        .find(|launch| launch.id == unit.launch_id)
        .cloned()
        .and_then(|launch| launch.root)
        .ok_or_else(|| error("not_running", "launch root unavailable"))?;
    let process = root.managed().map_err(storage_error)?.process;
    let server = super::session_cmds::server(service, unit).await?;
    let saved = unit.clone();
    let adapter = adapter(service, unit)?;
    let (running, frame) = tokio::task::spawn_blocking(move || -> Result<_, ErrorRecord> {
        let id = saved
            .pane
            .as_deref()
            .ok_or_else(|| error("not_running", "pane unavailable"))?;
        let (panes, frame) = server
            .read()
            .panes_with_screen(id, true)
            .map_err(|_| error("not_running", "pane unavailable"))?;
        let pane = panes
            .into_iter()
            .find(|pane| {
                Some(&pane.id) == saved.pane.as_ref()
                    && pane.launch == saved.launch_id
                    && pane.unit == saved.name
            })
            .ok_or_else(|| error("not_running", "pane unavailable"))?;
        let running = !pane.dead && server.process_matches(&pane, &process);
        Ok((running, frame))
    })
    .await
    .map_err(|_| error("internal", "ready gate failed"))??;
    adapter.delivery_screen(&frame, &mut observation, now() as i64);
    let gate = input_gate(adapter, unit, projection, &observation, &frame, running);
    if gate.reason.is_empty() && gate.projection.data["first_input_ready"] == true {
        let conversation =
            airship_engine::units::conversation::state(&service.writer, &unit.id, &unit.launch_id)
                .await
                .map_err(storage_error)?;
        if !conversation.first_input() {
            return Ok(Gate::closed(
                "busy",
                "The conversation no longer qualifies for first input",
                gate.projection,
            ));
        }
        if conversation.transcript_bound
            && (gate.projection.data["complete"] != true || source(&gate.projection).is_none())
        {
            return Ok(Gate::closed(
                "busy",
                "The bound transcript is incomplete or unavailable",
                gate.projection,
            ));
        }
    }
    Ok(gate)
}

fn input_gate(
    adapter: ReadAdapter,
    unit: &Unit,
    projection: Projection,
    observation: &Observation,
    frame: &str,
    running: bool,
) -> Gate {
    let data = &projection.data;
    let first_input = unit.session_id == projection.fence.session
        && data["first_input_ready"] == true
        && data["continuation"] != true
        && adapter.first_input_ready(frame, observation);
    let unbound = if data["continuation"] == true {
        Some("Transcript discovery is continuing")
    } else if data["reconciliation"] == true {
        Some("Transcript reconciliation is pending")
    } else if unit.session_id.is_none() {
        Some("The session is unbound")
    } else if observation.session_id != unit.session_id {
        Some("The observed session changed")
    } else {
        None
    };
    let complete = unbound.is_none() && data["complete"] == true;
    let reason = if first_input {
        delivery::first_input_ready(running, &unit.phase, observation)
    } else {
        delivery::ready(running, &unit.phase, complete, observation)
    };
    let (reason, detail) = match reason {
        "" if !adapter.ready(observation, data) => ("busy", "The runtime declined input"),
        "" if !adapter.shows_input_box(frame) => ("busy", "The input box was not recognized"),
        "busy" if let Some(detail) = unbound => (reason, detail),
        "busy" if !complete => (reason, "The runtime observation is incomplete"),
        "busy" if observation.turn_active == Some(true) => (reason, "A turn is still active"),
        "busy" => (reason, "Turn completion is unconfirmed"),
        "not_running" => (reason, "The managed process is not running"),
        "dialog_open" => (reason, "A dialog is open"),
        "draft_in_input" => (reason, "The input box contains a draft"),
        "starting" => (reason, "The runtime is starting"),
        _ => (reason, reason),
    };
    let turn = if reason == "busy"
        && unbound.is_none()
        && projection.fence.session == unit.session_id
        && source(&projection).is_some()
    {
        adapter.turn_gate(frame, observation, data)
    } else {
        "busy"
    };
    Gate {
        reason: reason.into(),
        detail: match turn {
            "draft_in_input" => "The input box contains a draft",
            "compacting" => "The runtime is compacting the conversation",
            _ => detail,
        },
        turn,
        projection,
    }
}
async fn revalidate(service: &Service, caller: &mut VerifiedCaller) -> Result<(), ErrorRecord> {
    service.revalidate(caller, CallerCheck::Helpers).await
}

#[path = "../delivery_move.rs"]
mod move_input;
pub(super) use move_input::{move_continuation, move_trust};

pub(super) fn failure_envelope(command: &str, host: &str, mut failure: ErrorRecord) -> Envelope {
    if failure.hint.is_none() {
        failure.hint = match failure.code.as_str() {
            "dialog_closed" | "dialog_changed" => {
                Some("Read the current dialog and use its current fingerprint.".into())
            }
            "dialog_unanswerable" => {
                Some("Open Terminal and answer this unsupported dialog there.".into())
            }
            "dialog_unconfirmed" => {
                Some("Check Terminal; the uncertain Enter will not be sent again. A startup dialog that is still open can be answered again after 10 seconds.".into())
            }
            "interrupt_timeout" => {
                Some("Check the current turn in Terminal before issuing another interrupt.".into())
            }
            code if code.starts_with("attachment") => {
                Some("Correct the file path, type, range, or size, then reattach the file.".into())
            }
            _ => None,
        };
    }
    let data = if matches!(
        failure.code.as_str(),
        "not_answered" | "decision_delivery_unknown"
    ) && failure.details.get("decision").is_some()
    {
        json!({"decision":failure.details["decision"]})
    } else if failure.code == "partial" {
        failure.details["data"].clone()
    } else {
        Value::Null
    };
    let mut envelope = Envelope::failure(command, host, failure);
    envelope.data = data;
    envelope
}

pub(super) async fn host_status(
    service: &Service,
    status: &Status,
    brief: bool,
) -> Result<Value, ErrorRecord> {
    host_status_with_view(service, status, brief, None).await
}

pub(super) async fn host_status_with_view(
    service: &Service,
    status: &Status,
    brief: bool,
    view: Option<Arc<airship_engine::units::view::Snapshot>>,
) -> Result<Value, ErrorRecord> {
    let mut data = empty_host(&status.host_identity, Vec::new(), brief);
    super::placement::publish(service, &mut data).await?;
    data["events"] = super::session_cmds::notification_status(service).await?;
    let mut extras = super::session_cmds::framework_host_status(service).await?;
    if !brief {
        status_units(service, &mut data, view, &extras).await?;
        let ids: Vec<_> = status
            .decisions
            .iter()
            .filter(|row| matches!(row.status.as_str(), "open" | "moving" | "delivery_unknown"))
            .filter_map(|row| asker_id(row).map(String::from))
            .collect();
        let saved = if ids.is_empty() {
            Vec::new()
        } else {
            units::select(service, units::Selection::Ids(ids)).await?
        };
        let names = saved
            .iter()
            .map(|unit| (unit.id.as_str(), unit.name.as_str()));
        data["decisions"] = Value::Array(
            status_decisions(&status.decisions, names, now(), |id| attempts(service, id)).await?,
        );
    }
    extras["chips"] = extras["host"]["chips"].clone();
    extras["data"] = extras["host"]["data"].clone();
    if let Some(object) = extras.as_object_mut() {
        object.remove("units");
        object.remove("host");
    }
    data["framework"] = extras;
    super::bound_status(&mut data)?;
    Ok(data)
}

pub(super) async fn status_units(
    service: &Service,
    data: &mut Value,
    view: Option<Arc<airship_engine::units::view::Snapshot>>,
    host_framework: &Value,
) -> Result<(), ErrorRecord> {
    let (units, mut history) = match view {
        Some(view) => units::public_shared_view(service, host_framework, view).await?,
        None => units::public_view(service, host_framework, units::view(service).await?).await?,
    };
    super::lane_run::decorate_history(service, &mut history).await?;
    data["stopped"] = super::public::count_stopped(&units);
    data["units"] = Value::Array(units);
    data["history"] = Value::Array(history);
    Ok(())
}

#[cfg(test)]
mod render_wait_tests;
