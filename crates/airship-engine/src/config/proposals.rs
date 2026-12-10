use super::write::{self, Action, HostAction};
use crate::{
    operations::{Authorization, InspectionScope, RequestKey, hash, random_hex},
    paths::{OwnerLock, Paths},
    storage::{self, db, unsigned},
};
use rusqlite::{Connection, TransactionBehavior, params};
use serde_json::{Value, json};
use std::time::Instant;

pub const KIND: &str = "settings.change";
const INVALID: storage::Error = storage::Error::InvalidRequest("settings proposal action");

pub fn validate(action: &Value) -> storage::Result<()> {
    let summary = action["summary"].as_str().unwrap_or_default();
    if action["kind"] != KIND
        || summary.trim().is_empty()
        || summary.chars().count() > 400
        || action.as_object().is_none_or(|fields| {
            fields
                .keys()
                .any(|key| !["kind", "summary", "change", "applied"].contains(&key.as_str()))
        })
    {
        return Err(INVALID);
    }
    crate::delivery::forbid_forgery(summary)?;
    change(action).map(|_| ())
}

fn change(action: &Value) -> storage::Result<Action> {
    match serde_json::from_value(action["change"].clone()) {
        Ok(Action::Edit(edit))
            if edit.key != "providers"
                && !edit.key.starts_with("providers.")
                && !edit.key.contains(".providers.") =>
        {
            Ok(Action::Edit(edit))
        }
        Ok(Action::Host {
            action: HostAction::Set,
            id,
            fields,
        }) => Ok(Action::Host {
            action: HostAction::Set,
            id,
            fields,
        }),
        _ => Err(INVALID),
    }
}

pub struct Apply {
    pub authorization: Authorization,
    pub generation: String,
    pub decision: String,
    pub revision: u64,
}

impl Apply {
    pub(crate) fn bytes(&self) -> storage::Result<usize> {
        if self.decision.len() > 128 {
            return Err(storage::Error::FieldTooLong("decision"));
        }
        Ok(4096 + self.decision.len())
    }
}

pub(crate) fn apply(
    connection: &mut Connection,
    paths: &Paths,
    owner: &OwnerLock,
    request: Apply,
    now: u64,
) -> storage::Result<Value> {
    owner.validate()?;
    if !matches!(request.authorization.inspect, InspectionScope::Operator) {
        return Err(storage::Error::Refused);
    }
    let (generation, policy): (String, u64) = connection.query_row(
        "SELECT generation,policy_revision FROM meta WHERE singleton=1",
        [],
        |row| Ok((row.get(0)?, unsigned(row, 1)?)),
    )?;
    if generation != request.generation || policy != request.authorization.policy_revision {
        return Err(storage::Error::RevisionChanged);
    }
    let decision = storage::read_decisions(connection, Instant::now(), 8 * 1024 * 1024)?
        .into_iter()
        .find(|decision| decision.id == request.decision)
        .ok_or(storage::Error::NotFound)?;
    if decision.status != "open" || decision.revision != request.revision {
        return Err(storage::Error::RevisionChanged);
    }
    let mut action = decision.input.action.clone().ok_or(INVALID)?;
    validate(&action)?;
    let key = hash(format!("settings-approval:{}", decision.id).as_bytes())[..32].to_owned();
    let requester = format!("proposal:{}", decision.id);
    let outcome = write::apply(
        connection,
        paths,
        owner,
        write::Request {
            authorization: Authorization {
                principal_key: requester.clone(),
                asker_key: requester,
                policy_revision: policy,
                inspect: InspectionScope::Unit(decision.id.clone()),
            },
            generation,
            key: RequestKey {
                random: key.clone(),
                issued_at: now,
            },
            action: change(&action)?,
            dry_run: false,
            #[cfg(test)]
            cutpoint: None,
        },
        now,
    )?;
    let result = match outcome {
        Ok(result) => result,
        Err(failure) if failure.code == "partial" => failure.details,
        Err(failure) => return Ok(json!({"error":failure})),
    };
    action["applied"] = json!({"key":key});
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let changed = tx.execute("UPDATE decisions SET revision=revision+1,updated_at=?2 WHERE id=?1 AND revision=?3 AND status='open'", params![decision.id,db(now)?,db(decision.revision)?])?;
    if changed != 1 {
        return Err(storage::Error::RevisionChanged);
    }
    tx.execute(
        "UPDATE decision_actions SET content=?2 WHERE decision=?1",
        params![decision.id, action.to_string()],
    )?;
    tx.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'settings.proposal_applied',?2,?3,'operator','{}',?4)", params![random_hex(16)?,decision.id,db(decision.revision+1)?,db(now)?])?;
    tx.commit()?;
    Ok(json!({"revision":decision.revision+1,"key":key,"result":result}))
}

#[cfg(test)]
#[path = "proposal_tests.rs"]
mod tests;
