use super::{Unit, session_ops, store};
use crate::{delivery, observations, storage};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Row {
    pub unit: Unit,
    pub value: Value,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Snapshot {
    pub units: Vec<Row>,
    pub history: Vec<Value>,
}

#[derive(Clone, Debug)]
pub struct SharedSnapshot {
    snapshot: std::sync::Arc<Snapshot>,
    bytes: usize,
}

impl SharedSnapshot {
    pub(crate) fn new(snapshot: Snapshot) -> storage::Result<Self> {
        let bytes = serde_json::to_vec(&snapshot)?.len();
        Ok(Self {
            snapshot: std::sync::Arc::new(snapshot),
            bytes,
        })
    }

    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }

    pub(crate) fn view(&self) -> &Snapshot {
        &self.snapshot
    }

    pub fn into_snapshot(self) -> std::sync::Arc<Snapshot> {
        self.snapshot
    }
}

pub(crate) fn read(connection: &Connection) -> storage::Result<Snapshot> {
    let mut result = Snapshot {
        units: Vec::new(),
        history: store::history(connection, 20, false)?
            .into_iter()
            .map(|row| row.record)
            .collect(),
    };
    let mut bytes = serde_json::to_vec(&result.history)?.len();
    for unit in store::units(connection)?
        .into_iter()
        .filter(|unit| unit.closed.is_none())
    {
        let mut projection = observations::store::read(connection, &unit.id)?
            .filter(|projection| {
                projection.fence.launch == unit.launch_id
                    && projection.fence.session == unit.session_id
            })
            .unwrap_or_else(|| observations::Projection {
                fence: observations::Fence {
                    unit: unit.id.clone(),
                    launch: unit.launch_id.clone(),
                    session: unit.session_id.clone(),
                    unit_revision: unit.revision,
                    revision: 0,
                },
                runtime: unit.spec.runtime.clone(),
                data: json!({}),
            });
        projection.data["ctx_limit"] = json!(unit.spec.inputs.ctx_limit);
        projection.data["ctx_limit_source"] = json!(unit.spec.inputs.ctx_limit_source);
        let mut value = observations::public_unit(
            &unit,
            Some(&projection),
            super::steps::progress(connection, &unit)?,
        );
        crate::titles::decorate(
            connection,
            &unit.id,
            &crate::titles::key(connection, &unit.id)?,
            &mut value,
        )?;
        let mut queue = serde_json::to_value(delivery::store::queue(connection, &unit.id)?)?;
        queue["unit"] = json!(unit.name);
        value["queue"] = queue;
        delivery::mark_held(&mut value, &projection);
        delivery::omit_delivered(&mut value);
        let state = session_ops::state(connection, &unit.id)?;
        value["auto"] = json!(!state.disabled);
        if let Some(origin) = state.origin {
            value["origin"] = json!(origin);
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
        if let Some(pending) = observations::policy::read(connection, &unit.id)?
            && !pending.applied
        {
            if let Some(reason) = pending.failure {
                value["model_warning"] = json!(reason);
            } else {
                value["pending"] = pending.settings();
            }
        }
        let row = Row { unit, value };
        bytes += serde_json::to_vec(&row)?.len();
        if bytes > 8 * 1024 * 1024 {
            return Err(storage::Error::StoreBusy);
        }
        result.units.push(row);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_views_retain_exact_byte_charges_and_one_immutable_snapshot() -> storage::Result<()> {
        let snapshot = Snapshot {
            units: vec![],
            history: vec![json!({"message":"synthetic history","value":42})],
        };
        let bytes = serde_json::to_vec(&snapshot)?.len();
        let shared = SharedSnapshot::new(snapshot)?;
        assert_eq!(shared.bytes(), bytes);
        let other = shared.clone().into_snapshot();
        let original = shared.into_snapshot();
        assert!(std::sync::Arc::ptr_eq(&original, &other));
        assert_eq!(serde_json::to_vec(original.as_ref())?.len(), bytes);
        Ok(())
    }
}
