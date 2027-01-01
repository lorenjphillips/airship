pub mod policy;
pub mod process;
pub(crate) mod store;

use crate::{
    runtimes::TranscriptEvent,
    storage,
    units::steps::{Progress, Stage},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Fence {
    pub unit: String,
    pub launch: String,
    pub session: Option<String>,
    pub unit_revision: u64,
    pub revision: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Projection {
    pub fence: Fence,
    pub runtime: String,
    pub data: Value,
}

pub fn keep_dialog_start(saved: &Value, observation: &mut Value) {
    let saved = &saved["blocked"];
    let blocked = &observation["blocked"];
    let identified = blocked["fingerprint"]
        .as_str()
        .is_some_and(|fingerprint| !fingerprint.is_empty());
    if blocked.is_object()
        && saved["since"].is_number()
        && saved["kind"] == blocked["kind"]
        && saved["fingerprint"] == blocked["fingerprint"]
        && (identified || saved["text"] == blocked["text"])
    {
        observation["blocked"]["since"] = saved["since"].clone();
    }
}

pub fn context_tokens(data: &Value) -> Option<u64> {
    data["observation"]["ctx_tokens"].as_u64()
}

pub enum Request {
    Policy(policy::Request),
    Read(String),
    Progress(Box<crate::units::Unit>),
    Events {
        unit: String,
        launch: String,
    },
    Commit {
        projection: Box<Projection>,
        events: Vec<TranscriptEvent>,
        retain: Option<Vec<String>>,
        reset: bool,
    },
}

#[derive(Clone, Debug)]
pub enum Reply {
    Policy(policy::Reply),
    Projection(Option<Projection>),
    Progress(Option<Progress>),
    Events(Vec<Value>),
    Committed { revision: u64, changed: bool },
}

impl Request {
    pub(crate) fn bytes(&self) -> storage::Result<usize> {
        let bytes = match self {
            Self::Policy(request) => request.bytes()?,
            Self::Read(unit) => unit.len(),
            Self::Progress(unit) => serde_json::to_vec(unit)?.len(),
            Self::Events { unit, launch } => unit.len() + launch.len(),
            Self::Commit {
                projection,
                events,
                retain,
                ..
            } => {
                serde_json::to_vec(projection)?.len()
                    + serde_json::to_vec(events)?.len()
                    + serde_json::to_vec(retain)?.len()
            }
        };
        if bytes > 5 * 1024 * 1024 {
            return Err(storage::Error::StoreBusy);
        }
        Ok(bytes)
    }
}

pub(crate) fn clear(
    connection: &rusqlite::Connection,
    fence: &Fence,
) -> crate::storage::Result<bool> {
    Ok(connection.execute(
        "DELETE FROM runtime_transcript_events WHERE unit=?1 AND launch=?2",
        rusqlite::params![fence.unit, fence.launch],
    )? > 0)
}

pub(crate) fn retained(
    connection: &rusqlite::Connection,
    fence: &Fence,
    stored: bool,
    changed: bool,
) -> crate::storage::Result<(u64, u64)> {
    use crate::storage::unsigned;
    let scope = rusqlite::params![fence.unit, fence.launch];
    if stored {
        return Ok(connection.query_row("SELECT count(*),coalesce(sum(length(CAST(payload AS BLOB))),0) FROM runtime_transcript_events WHERE unit=?1 AND launch=?2", scope, |row| Ok((unsigned(row, 0)?, unsigned(row, 1)?)))?);
    }
    if !changed {
        return Ok((0, 0));
    }
    let count = connection.query_row(
        "SELECT count(*) FROM runtime_transcript_events WHERE unit=?1 AND launch=?2",
        scope,
        |row| unsigned(row, 0),
    )?;
    Ok((count, 0))
}

pub const TRANSCRIPT_STORE_BOUND: &str = "transcript store bound reached";

pub(crate) fn mark_bound(data: &mut Value) {
    data["first_input_ready"] = serde_json::json!(false);
    data["complete"] = serde_json::json!(false);
    data["reconciliation"] = serde_json::json!(true);
    data["degraded"] = serde_json::json!(TRANSCRIPT_STORE_BOUND);
    data["diagnostic"] = data["degraded"].clone();
}

pub async fn request(writer: &storage::Writer, mut request: Request) -> storage::Result<Reply> {
    if matches!(request.bytes(), Err(storage::Error::StoreBusy))
        && let Request::Commit {
            projection,
            events,
            retain,
            reset,
        } = &mut request
        && projection.data.is_object()
    {
        mark_bound(&mut projection.data);
        events.clear();
        *retain = None;
        *reset = true;
    }
    match writer
        .submit(storage::DbRequest::Observations(request))
        .await?
    {
        storage::DbReply::Observations(reply) => Ok(reply),
        _ => Err(storage::Error::InvalidRequest("observation reply")),
    }
}

pub async fn progress(
    writer: &storage::Writer,
    unit: &crate::units::Unit,
) -> storage::Result<Option<Progress>> {
    if !unit.spec.framework_runner() {
        return Ok(None);
    }
    match request(writer, Request::Progress(Box::new(unit.clone()))).await? {
        Reply::Progress(progress) => Ok(progress),
        _ => Err(storage::Error::InvalidRequest("observation reply")),
    }
}

fn show_progress(unit: &crate::units::Unit, progress: Progress, value: &mut Value) {
    let failed = unit
        .spec
        .runner
        .as_ref()
        .is_some_and(|r| r.failure.is_some());
    if failed || matches!(unit.phase.as_str(), "stopped" | "closed") {
        return;
    }
    value["turn_active"] = serde_json::json!(false);
    if !value["finished"].is_null() {
        value["activity"] = serde_json::json!("stopped");
    } else if unit.phase == "launch_intent" {
        value["activity"] = serde_json::json!("starting");
        value["reason"] = serde_json::json!("Waiting for the runner to start.");
    } else {
        value["activity"] = serde_json::json!("working");
        value["reason"] = serde_json::json!(progress.reason());
        value["since"] = serde_json::json!(progress.since);
        value["turn_active"] = serde_json::json!(progress.stage == Stage::Open);
    }
}

pub fn public_unit(
    unit: &crate::units::Unit,
    projection: Option<&Projection>,
    progress: Option<Progress>,
) -> Value {
    let mut value = crate::units::public_unit(unit);
    value["wait_reason"] = Value::Null;
    if unit.phase == "launch_unknown" || unit.phase == "live" && unit.diagnostic.is_some() {
        value["activity"] = serde_json::json!("unknown");
        value["reason"] = serde_json::json!(unit.diagnostic.as_deref().unwrap_or_default());
        value["observation_complete"] = serde_json::json!(false);
        value["observation_diagnostic"] = serde_json::json!(unit.diagnostic);
        return value;
    }
    if let Some(projection) = projection.filter(|projection| {
        projection.fence.launch == unit.launch_id && projection.fence.session == unit.session_id
    }) {
        if let Some(fields) = projection.data["observation"].as_object() {
            for field in [
                "activity",
                "reason",
                "since",
                "blocked",
                "last_message",
                "transcript",
                "model_seen",
                "turn_active",
            ] {
                let screen = ["activity", "reason", "blocked", "turn_active"].contains(&field);
                if screen && progress.is_some() {
                    continue;
                }
                if let Some(observed) = fields.get(field) {
                    value[field] = observed.clone();
                }
            }
        }
        value["ctx_tokens"] = context_tokens(&projection.data).map_or(Value::Null, Value::from);
        for field in [
            "turn_id",
            "exit",
            "finished",
            "ctx_window",
            "window_source",
            "ctx_limit",
            "ctx_limit_source",
        ] {
            if let Some(observed) = projection.data.get(field) {
                value[field] = observed.clone();
            }
        }
        if let Some(limit) = unit
            .spec
            .inputs
            .context_limit(projection.data["ctx_window"].as_u64())
        {
            value["ctx_limit"] = serde_json::json!(limit);
        }
        value["observation_diagnostic"] = projection.data["diagnostic"].clone();
        value["observation_complete"] = projection.data["complete"].clone();
    }
    if let Some(progress) = progress {
        show_progress(unit, progress, &mut value);
    }
    if !matches!(
        value["activity"].as_str(),
        Some("stopped" | "done" | "failed" | "refreshing" | "moving")
    ) && matches!(
        value["blocked"]["kind"].as_str(),
        Some("trust" | "login" | "picker" | "setup" | "bypass_confirm" | "permission" | "question")
    ) {
        value["activity"] = serde_json::json!("needs_you");
        value["reason"] = value["blocked"]["text"].clone();
        value["turn_active"] = serde_json::json!(false);
    }
    if unit.phase == "stopped" {
        value["activity"] = serde_json::json!("stopped");
    }
    value["wait_reason"] = if value["activity"] == "needs_you" {
        value["reason"].clone()
    } else {
        Value::Null
    };
    value
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn blocking_screen_projects_attention_and_wait_reason() -> Result<(), Box<dyn std::error::Error>>
    {
        let unit: crate::units::Unit = serde_json::from_value(json!({
            "id":"fixture-unit", "name":"sample", "host":"fixture-host",
            "launch_id":"fixture-launch", "session_id":null, "pane":"%1",
            "phase":"live", "diagnostic":null, "revision":1, "started":0,
            "closed":null, "operation_id":"fixture-operation",
            "spec":{
                "role":"agent", "runtime":"claude", "cwd":"/fixture",
                "tier":null, "model":null, "effort":null,
                "permissions":"ask", "framework":"fixture", "parent":null,
                "tags":{}, "capabilities":[], "oneshot":false,
                "launch":{
                    "unit":"sample", "cwd":"/fixture", "unit_dir":"/fixture/unit",
                    "mode":"tui", "permission":"ask", "allow":[], "extra_dirs":[], "env":{}
                }
            }
        }))?;
        for kind in [
            "trust",
            "login",
            "picker",
            "setup",
            "bypass_confirm",
            "permission",
            "question",
        ] {
            let reason = format!("{kind} prompt requires attention");
            let mut projection = Projection {
                fence: Fence {
                    unit: unit.id.clone(),
                    launch: unit.launch_id.clone(),
                    session: None,
                    unit_revision: 1,
                    revision: 1,
                },
                runtime: "claude".into(),
                data: json!({"observation":{
                    "activity":"working", "reason":"", "turn_active":true,
                    "blocked":{"kind":kind,"text":reason,"source":"screen"}
                }}),
            };
            let public = public_unit(&unit, Some(&projection), None);
            assert_eq!(public["activity"], "needs_you");
            assert_eq!(public["reason"], reason);
            assert_eq!(public["wait_reason"], reason);
            assert_eq!(public["turn_active"], false);
            let mut unavailable = unit.clone();
            unavailable.diagnostic = Some("terminal evidence unavailable".into());
            let fenced = public_unit(&unavailable, Some(&projection), None);
            assert_eq!(fenced["activity"], "unknown");
            assert_eq!(fenced["reason"], "terminal evidence unavailable");
            assert_eq!(fenced["observation_complete"], false);
            assert!(fenced["wait_reason"].is_null());
            let mut sized = unit.clone();
            sized.spec.inputs.ctx_limit = Some(140_000);
            projection.data["ctx_window"] = json!(1_000_000);
            assert_eq!(
                public_unit(&sized, Some(&projection), None)["ctx_limit"],
                140_000
            );
            sized.spec.inputs.ctx_limit_source = Some("derived:70%".into());
            assert_eq!(
                public_unit(&sized, Some(&projection), None)["ctx_limit"],
                700_000
            );
            let mut stopped = unit.clone();
            stopped.phase = "stopped".into();
            assert_eq!(
                public_unit(&stopped, Some(&projection), None)["activity"],
                "stopped"
            );
            assert!(public_unit(&stopped, Some(&projection), None)["wait_reason"].is_null());
            projection.data["observation"] =
                json!({"activity":"working","reason":"","blocked":null});
            assert!(public_unit(&unit, Some(&projection), None)["wait_reason"].is_null());
        }
        Ok(())
    }
}
