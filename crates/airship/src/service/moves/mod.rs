mod presentation;
#[cfg(test)]
use presentation::row;
use presentation::{attention, listing, outcome, show};
mod commands;
pub(super) use commands::dispatch;
#[cfg(test)]
use commands::dispatch_request;
mod ahead;
pub(super) use ahead::schedule as copy_ahead;
mod cleanup;
mod effects;
mod original;
mod size;
use effects::effect;
use effects::native;
use effects::verify_destination;
mod destination;
use destination::allocate_destination_session;
#[cfg(test)]
use destination::destination_environment;
#[cfg(test)]
use destination::destination_session;
use destination::framework_preflight_checks;
use destination::launch_unit;
use destination::observed_context;
use destination::prepare_destination;
mod progress;
use progress::advance;
#[cfg(test)]
use progress::advance_destination;
pub(super) use progress::poll;
use progress::resolve_effect;
mod preflight;
use preflight::apply_landing_options;
use preflight::destination_facts;
pub(super) use preflight::inspect_preflight;
use preflight::move_id;
use preflight::preflight;
use preflight::preflight_probe;
mod destination_runtime;
mod landing;
use landing::preflight_destination;
mod admission;
#[cfg(test)]
use admission::admit_move;
use admission::mutate;
use admission::mutate_planned;
mod recovery;
use recovery::cancel_destination;
use recovery::cancel_source;
use recovery::pure_transition;
use recovery::reconcile_copy;
use recovery::reconcile_rollback;
use recovery::recover_rollback_transition;
use recovery::refuse_stop;
use recovery::rollback;
use recovery::rollback_destination_down;
use recovery::rollback_launch;
mod evacuation;
use evacuation::evacuate;
pub(super) use evacuation::movable_units;
pub(super) use presentation::decorate;
pub(super) use presentation::decorate_records;
mod host;
pub(super) use host::host_operation;
use host::phase_command;
use host::remote;
use host::remote_data;
use host::transport_problem;
mod transfer;
use transfer::context_socket;
use transfer::destination_generation;
use transfer::move_directory;
use transfer::offer_history;
use transfer::precopy;
use transfer::transfer;
mod continuation;
mod conversation;
use continuation::abort_local;
use continuation::deliver;
use continuation::empty_session;
use continuation::handoff_stamp;
pub(super) use continuation::runner_hold;
use continuation::runner_verified;
use continuation::selected_destination;
use continuation::transcript_evidence;
use continuation::wait_reason;
mod fault;
mod framework_policy;

use fault::test_fault;
use framework_policy::move_brief;
use framework_policy::move_framework;
use framework_policy::move_policy;
pub(super) use host::forward_live;
use host::same_move_driver;

use super::*;
use airship_engine::moves::{self, Record, Reply, Request, Role, State, View};
use std::collections::BTreeMap;

#[path = "../move_trust.rs"]
mod trust;

#[cfg(debug_assertions)]
#[path = "../move_admission_fault.rs"]
mod admission_fault;

fn failure(failure: storage::Error) -> ErrorRecord {
    if matches!(failure, storage::Error::NotFound) {
        error("move_not_found", "move does not exist on this host")
    } else {
        storage_error(failure)
    }
}

fn permission_mode(value: &Value) -> &str {
    value["mode"]
        .as_str()
        .or_else(|| value.as_str())
        .unwrap_or("ask")
}

fn fan_out_refusal(refusal: identity::FanOutRefusal) -> ErrorRecord {
    match refusal {
        identity::FanOutRefusal::Onward => error(
            "delegation_invalid",
            "move check --to all cannot forward onward from a delegated request; run it on the controller",
        ),
        identity::FanOutRefusal::Changed => {
            error("caller_unverified", "Move preflight caller changed")
        }
        identity::FanOutRefusal::Unverified => error(
            "caller_unverified",
            "caller provenance could not be verified",
        ),
    }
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
        .iter()
        .find(|unit| unit.id == id && unit.closed.is_none())
        .cloned()
        .ok_or_else(|| error("unit_not_found", "move unit is unavailable"))
}

async fn move_root(
    service: &Service,
    saved: &airship_engine::units::Unit,
) -> Result<storage::LaunchRoot, ErrorRecord> {
    let snapshot = units::snapshot(service).await?;
    if !snapshot.units.iter().any(|current| {
        current.id == saved.id
            && current.closed.is_none()
            && current.phase == "live"
            && current.launch_id == saved.launch_id
            && current.revision == saved.revision
            && current.conversation_revision == saved.conversation_revision
    }) {
        return Err(error(
            "preflight_failed",
            "move unit changed during inspection",
        ));
    }
    snapshot
        .launches
        .iter()
        .find(|launch| launch.id == saved.launch_id && launch.unit_id == saved.id)
        .and_then(|launch| launch.root.as_ref())
        .filter(|root| root.unit_id == saved.id && root.launch_id == saved.launch_id)
        .cloned()
        .ok_or_else(|| error("preflight_failed", "move requires a verified launch root"))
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
                let mut message = "move rolled back; the source session was restored".to_owned();
                if let Some(reason) = view.source.as_ref().and_then(|row| row.error.as_deref()) {
                    message.push_str(": ");
                    message.push_str(reason);
                }
                let mut failure = error("move_rolled_back", message);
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
    history: Option<moves::workspace::history::Known>,
    framework_checks: Vec<Value>,
    move_id: String,
}

impl PreflightInspection {
    fn value(&self) -> Value {
        json!({"on_move":self.on_move,"framework":self.framework,"carry":self.carry,
            "saved":self.saved,"reference":self.reference,"identity":self.identity,
            "ready":self.ready,"moving":self.moving,"native_failure":self.native_failure,"projection":self.projection,
            "workspace":self.workspace,"auxiliary":self.auxiliary,"history":self.history,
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
            history: field!("history"),
            framework_checks: field!("framework_checks"),
            move_id: field!("move_id"),
        })
    }
}

#[cfg(test)]
#[path = "../move_reservation_tests.rs"]
mod reservation_tests;

#[cfg(test)]
mod tests;
