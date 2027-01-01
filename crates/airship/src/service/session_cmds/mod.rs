mod commands;
pub(super) use commands::dispatch;
#[cfg(test)]
use commands::remap;
mod adoption;
use adoption::admit_adoption;
use adoption::adopt;
mod lifecycle;
use lifecycle::arm_unit_job;
use lifecycle::handoff_stamp;
use lifecycle::reap;
use lifecycle::replay;
use lifecycle::resume;
pub(super) use lifecycle::server;
pub(super) use lifecycle::service_caller;
use lifecycle::session_key;
mod sweep;
#[cfg(test)]
pub(super) use sweep::settle;
pub(super) use sweep::sweep;
mod health;
pub(super) use health::health;
pub(super) use health::notification_status;
mod cycle;
use cycle::refresh_pass;
use cycle::transition;
mod refresh;
use refresh::framework_for;
pub(super) use refresh::load_framework;
use refresh::refresh;
use refresh::refresh_busy;
use refresh::refresh_text;
use refresh::rehydrate;
use refresh::send_invocation;
mod dependencies;
mod jobs;
#[cfg(test)]
use dependencies::dependency_files;
use dependencies::dependency_plan;
pub(super) use jobs::run_job;
mod controller_upload;
pub(crate) use controller_upload::controller_upload;
#[cfg(test)]
use controller_upload::upload_name;
pub(in crate::service) mod completions;
mod framework_jobs;
#[cfg(test)]
pub(super) use completions::completion_input;
pub(super) use completions::receive as remote_completions;
use framework_jobs::framework_due;
pub(super) use framework_jobs::framework_hook;
use framework_jobs::framework_pass;
pub(super) use framework_jobs::notification_channels;
#[cfg(test)]
pub(super) use framework_jobs::{changed_at, gate_input, nudge_activity};
pub(super) use reparent::reparent_ready;
mod maintenance;
pub(super) use maintenance::FrameworkRows;
pub(super) use maintenance::collect_status;
pub(super) use maintenance::followed;
pub(super) use maintenance::framework_host_status;
use maintenance::framework_snapshot;
pub(super) use maintenance::framework_status;
use maintenance::retire_aliases;
use maintenance::upload_retention;
mod foreign_notifications;
pub(super) use foreign_notifications::schedule_watched_notifications;
mod reparent;
use reparent::reparent_existing;

use super::*;
use airship_engine::units::{
    self as engine_units,
    session_ops::{self, Action, Mutation, Reply, Request},
};

fn failure(failure: storage::Error) -> ErrorRecord {
    match failure {
        storage::Error::NotFound => {
            error("unit_not_found", "session or history record was not found")
        }
        storage::Error::RevisionChanged => {
            error("busy", "unit changed; inspect it before retrying")
        }
        storage::Error::InvalidRequest("conversation_changed") => {
            error("busy", "The conversation changed; reopen the title editor")
        }
        storage::Error::InvalidRequest("no_refresh_cap") => {
            error("no_refresh_cap", "Session does not support context changes")
        }
        storage::Error::InvalidRequest("auto_unchanged") => error(
            "busy",
            "Automatic nudges are already in the requested state",
        ),
        storage::Error::InvalidRequest("refresh_active") => {
            error("busy", "A context refresh is already in progress")
        }
        storage::Error::InvalidRequest("refresh_cooling") => {
            error("busy", "Context refresh is cooling down")
        }
        storage::Error::InvalidRequest("unit_exists") => {
            error("already_exists", "unit name is already in use")
        }
        storage::Error::InvalidRequest("unit_moving") => {
            error("unit_moving", "unit has an active move lease")
        }
        storage::Error::InvalidRequest("not_adoptable") => error(
            "not_adoptable",
            "only in-place adopted units can be released",
        ),
        storage::Error::InvalidRequest("history_pending") => error(
            "busy",
            "This history record is needed by a pending stop or close. Retry when it finishes.",
        ),
        storage::Error::InvalidRequest("session_outcome_unknown") => error(
            "operation_outcome_unknown",
            "session effect outcome is unknown; inspect operation ls before retrying",
        ),
        other => storage_error(other),
    }
}

async fn unit(service: &Service, target: &str) -> Result<engine_units::Unit, ErrorRecord> {
    let target = if let Some((host, name)) = target.split_once(':') {
        if host != service.host {
            return Err(error("host_not_found", "target belongs to another host"));
        }
        name
    } else {
        target
    };
    engine_units::resolve_target(&units::snapshot(service).await?.units, target)
        .filter(|unit| unit.closed.is_none())
        .cloned()
        .ok_or_else(|| error("unit_not_found", "unit was not found"))
}

pub(super) async fn state(
    service: &Service,
    unit: &str,
) -> Result<session_ops::State, ErrorRecord> {
    match session_ops::request(&service.writer, Request::Read(unit.into()))
        .await
        .map_err(failure)?
    {
        Reply::State(state) => Ok(*state),
        _ => Err(error("internal", "unexpected session state reply")),
    }
}

pub(super) async fn decorate(
    service: &Service,
    unit: &engine_units::Unit,
    value: &mut Value,
) -> Result<(), ErrorRecord> {
    let state = state(service, &unit.id).await?;
    value["auto"] = json!(!state.disabled);
    if let Some(origin) = state.origin {
        value["origin"] = json!(origin);
    }
    if state.cooldown_until > 0 {
        value["refresh"]["cooldown_until"] = json!(state.cooldown_until);
    }
    if let Some(phase) = state.refresh {
        value["refresh"]["phase"] = json!(phase.phase);
    }
    if let Some(failure) = state.refresh_failure {
        value["refresh"]["failure"] = json!(failure);
    }
    if state.in_place {
        value["caps"]["refresh"] = json!(false);
        value["caps"]["restart"] = json!(false);
        value["caps_reason"] = json!("adopted in place: reparent to enable");
    }
    Ok(())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod dependency_tests;

#[cfg(test)]
mod upload_tests;

pub(crate) mod upload;
