use crate::{
    operations::{Authorization, InspectionScope, RequestKey, hash, random_hex},
    storage::{self, db, unsigned},
};
use airship_protocol::public::ErrorRecord;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::time::Instant;

pub fn validate(action: &Value) -> storage::Result<()> {
    if action["kind"] != "host.add"
        || !action["host_id"]
            .as_str()
            .is_some_and(crate::config::valid_id)
        || !action["ssh"].as_str().is_some_and(super::ssh::valid_alias)
        || serde_json::from_value::<super::Report>(action["check"].clone()).is_err()
        || action.as_object().is_none_or(|fields| {
            fields
                .keys()
                .any(|key| !["kind", "host_id", "ssh", "check", "error"].contains(&key.as_str()))
        })
    {
        return Err(storage::Error::InvalidRequest("machine proposal action"));
    }
    Ok(())
}

pub struct Failure {
    pub authorization: Authorization,
    pub generation: String,
    pub key: RequestKey,
    pub decision: String,
    pub revision: u64,
    pub failure: ErrorRecord,
    pub check: Option<Value>,
}

impl Failure {
    pub(crate) fn bytes(&self) -> storage::Result<usize> {
        let bytes =
            serde_json::to_vec(&(&self.failure, &self.check))?.len() + self.decision.len() + 4096;
        if bytes > 1024 * 1024 {
            return Err(storage::Error::StoreBusy);
        }
        Ok(bytes)
    }
}

pub(crate) fn record_failure(
    connection: &mut Connection,
    request: Failure,
    now: u64,
) -> storage::Result<Value> {
    if !matches!(request.authorization.inspect, InspectionScope::Operator) {
        return Err(storage::Error::Refused);
    }
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (generation, policy, floor): (String, u64, u64) = tx.query_row(
        "SELECT generation,policy_revision,clock_floor FROM meta WHERE singleton=1",
        [],
        |row| Ok((row.get(0)?, unsigned(row, 1)?, unsigned(row, 2)?)),
    )?;
    let now = now.max(floor);
    if generation != request.generation {
        return Err(storage::Error::IdempotencyConflict("generation"));
    }
    if policy != request.authorization.policy_revision {
        return Err(storage::Error::RevisionChanged);
    }
    let payload = serde_json::to_vec(&(
        &request.decision,
        request.revision,
        &request.failure,
        &request.check,
    ))?;
    let digest = hash(&payload);
    let previous: Option<(String,String,String)> = tx.query_row("SELECT principal_key,payload_hash,result FROM operations WHERE generation=?1 AND request_key=?2", params![generation,request.key.random], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?))).optional()?;
    if let Some((principal, saved_digest, result)) = previous {
        if principal != request.authorization.principal_key || saved_digest != digest {
            return Err(storage::Error::IdempotencyConflict("payload_or_principal"));
        }
        return Ok(serde_json::from_str(&result)?);
    }
    request.key.validate(now)?;
    let count: u64 = tx.query_row(
        "SELECT count(*) FROM operations WHERE generation=?1",
        [&generation],
        |row| unsigned(row, 0),
    )?;
    if count >= 180000 {
        return Err(storage::Error::StoreBusy);
    }
    let decision = storage::read_decisions(&tx, Instant::now(), 8 * 1024 * 1024)?
        .into_iter()
        .find(|row| row.id == request.decision)
        .ok_or(storage::Error::NotFound)?;
    if decision.status != "open" || decision.revision != request.revision {
        return Err(storage::Error::RevisionChanged);
    }
    let mut action = decision
        .input
        .action
        .clone()
        .ok_or(storage::Error::InvalidRequest("machine proposal action"))?;
    validate(&action)?;
    if let Some(check) = request.check {
        action["check"] = check;
    }
    action["error"] = serde_json::to_value(request.failure)?;
    validate(&action)?;
    tx.execute(
        "UPDATE decision_actions SET content=?2 WHERE decision=?1",
        params![decision.id, action.to_string()],
    )?;
    tx.execute("UPDATE decisions SET revision=revision+1,updated_at=?2 WHERE id=?1 AND revision=?3 AND status='open'", params![decision.id,db(now)?,db(request.revision)?])?;
    let mut updated = decision;
    updated.input.action = Some(action.clone());
    updated.revision += 1;
    updated.updated_at = now;
    let result = json!({"decision":crate::delivery::store::decision_public(&updated, now, None),"delivery":"none","reason":"failed","host_id":action["host_id"],"check":action["check"]});
    let operation = format!("op-{}", random_hex(16)?);
    tx.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,payload,kind,phase,outcome,revision,result,created_at,updated_at,policy_revision) VALUES(?1,?2,?3,?4,?5,?6,?7,'host approve','succeeded','confirmed',1,?8,?9,?9,?10)", params![generation,operation,request.key.random,db(request.key.issued_at)?,request.authorization.principal_key,digest,payload,result.to_string(),db(now)?,db(policy)?])?;
    tx.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'host.proposal_failed',?2,?3,'public',?4,?5)", params![operation,updated.id,db(updated.revision)?,json!({"host_id":action["host_id"],"error":action["error"]}).to_string(),db(now)?])?;
    tx.execute(
        "UPDATE meta SET clock_floor=max(clock_floor,?1) WHERE singleton=1",
        [db(now)?],
    )?;
    tx.commit()?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proposal_actions_require_an_exact_kind_valid_inventory_identity_and_report() {
        let valid = json!({"kind":"host.add","host_id":"box-b","ssh":"box-b","check":{"verdict":"warn","checks":[]}});
        assert!(validate(&valid).is_ok());
        for (key, value) in [
            ("kind", json!("other")),
            ("host_id", json!("all")),
            ("ssh", json!("-option")),
            ("check", json!({"verdict":"ok"})),
        ] {
            let mut invalid = valid.clone();
            invalid[key] = value;
            assert!(validate(&invalid).is_err());
        }
    }
}
