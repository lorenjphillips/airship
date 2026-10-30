pub mod policy;
pub mod process;
pub(crate) mod store;

use crate::{runtimes::TranscriptEvent, storage};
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

pub enum Request {
    Policy(policy::Request),
    Read(String),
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
    Events(Vec<Value>),
    Committed { revision: u64, changed: bool },
}

impl Request {
    pub(crate) fn bytes(&self) -> storage::Result<usize> {
        let bytes = match self {
            Self::Policy(request) => request.bytes()?,
            Self::Read(unit) => unit.len(),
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

pub(crate) fn mark_bound(data: &mut Value) {
    data["complete"] = serde_json::json!(false);
    data["reconciliation"] = serde_json::json!(true);
    data["degraded"] = serde_json::json!("transcript store bound reached");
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

pub fn public_unit(unit: &crate::units::Unit, projection: Option<&Projection>) -> Value {
    let mut value = crate::units::public_unit(unit);
    if unit.phase == "launch_unknown" {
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
                "ctx_tokens",
                "last_message",
                "transcript",
                "model_seen",
                "turn_active",
            ] {
                if let Some(observed) = fields.get(field) {
                    value[field] = observed.clone();
                }
            }
        }
        for field in [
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
        value["observation_diagnostic"] = projection.data["diagnostic"].clone();
        value["observation_complete"] = projection.data["complete"].clone();
    }
    if unit.phase == "stopped" {
        value["activity"] = serde_json::json!("stopped");
    }
    value
}
