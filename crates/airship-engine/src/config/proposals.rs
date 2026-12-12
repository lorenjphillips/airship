use super::write::{self, Action, Edit, HostAction};
use crate::{
    operations::{Authorization, InspectionScope, RequestKey, hash, random_hex},
    paths::{OwnerLock, Paths},
    storage::{self, db, unsigned},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};

pub const KIND: &str = "settings.change";
const INVALID: storage::Error = storage::Error::InvalidRequest("settings proposal action");
const RUNS: [&str; 3] = ["extra_path", "python", "framework_overrides"];

pub fn invisible(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{200e}' | '\u{200f}' | '\u{061c}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

pub fn runs(action: &Value) -> Option<String> {
    let flagged = |text: &str| RUNS.iter().any(|key| text.contains(key));
    match change(action).ok().filter(|_| action["kind"] == KIND)? {
        Action::Batch(edits) => edits
            .into_iter()
            .find_map(|edit| runs(&json!({"kind":KIND,"change":Action::Edit(edit)}))),
        Action::Edit(edit) => {
            let key = edit.host.map_or(edit.key.clone(), |host| {
                format!("hosts.{host}.{}", edit.key)
            });
            let parts: Vec<_> = key.split('.').collect();
            let target = match parts.as_slice() {
                ["hosts", host, ..] => (*host).to_owned(),
                _ => "every host".to_owned(),
            };
            (parts.iter().any(|part| RUNS.contains(part))
                || edit.value.is_some_and(|value| flagged(&value.to_string())))
            .then_some(target)
        }
        Action::Host { id, fields, .. } => fields.keys().any(|key| flagged(key)).then_some(id),
        _ => None,
    }
}

pub fn validate(action: &Value) -> storage::Result<()> {
    let summary = action["summary"].as_str().unwrap_or_default();
    let edit = &action["change"]["Edit"];
    let summary_limit = if edit["key"]
        .as_str()
        .is_some_and(|key| key.starts_with("tiers."))
    {
        let quoted_bytes = 4 * edit["value"].to_string().len();
        (400 + quoted_bytes).max(32768)
    } else {
        400
    };
    if action["kind"] != KIND
        || summary.trim().is_empty()
        || summary.chars().count() > summary_limit
        || summary.chars().any(invisible)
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
    let plain = |edit: &Edit| {
        edit.key != "providers"
            && !edit.key.starts_with("providers.")
            && !edit.key.contains(".providers.")
    };
    match serde_json::from_value(action["change"].clone()) {
        Ok(Action::Edit(edit)) if plain(&edit) => Ok(Action::Edit(edit)),
        Ok(Action::Batch(edits))
            if !edits.is_empty() && edits.len() <= 16 && edits.iter().all(plain) =>
        {
            Ok(Action::Batch(edits))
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
    #[cfg(test)]
    pub(crate) cutpoint: Option<write::Cutpoint>,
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
    let id = request.decision;
    let (status, mut revision, content): (String, u64, Option<String>) = connection
        .query_row(
            "SELECT status,revision,(SELECT content FROM decision_actions WHERE decision=?1) FROM decisions WHERE id=?1",
            [&id],
            |row| Ok((row.get(0)?, unsigned(row, 1)?, row.get(2)?)),
        )
        .optional()?
        .ok_or(storage::Error::NotFound)?;
    if status != "open" || revision != request.revision {
        return Err(storage::Error::RevisionChanged);
    }
    let mut action: Value = serde_json::from_str(&content.ok_or(INVALID)?)?;
    validate(&action)?;
    let key = hash(format!("settings-approval:{id}").as_bytes())[..32].to_owned();
    let done = action["applied"]["phase"] == "applied";
    if action["applied"].is_null() {
        action["applied"] = json!({"key":key,"phase":"applying"});
        revision = mark(connection, &id, revision, &action, "applying", now)?;
    }
    let requester = format!("proposal:{id}");
    let outcome = write::apply(
        connection,
        paths,
        owner,
        write::Request {
            authorization: Authorization {
                principal_key: requester.clone(),
                asker_key: requester,
                policy_revision: policy,
                inspect: InspectionScope::Unit(id.clone()),
            },
            generation,
            key: RequestKey {
                random: key.clone(),
                issued_at: now,
            },
            action: change(&action)?,
            dry_run: false,
            #[cfg(test)]
            cutpoint: request.cutpoint,
        },
        now,
    )?;
    let result = match outcome {
        Ok(result) => result,
        Err(failure) if failure.code == "partial" => failure.details,
        Err(failure) => {
            if let Some(fields) = action.as_object_mut().filter(|_| !done) {
                fields.remove("applied");
                mark(connection, &id, revision, &action, "failed", now)?;
            }
            return Ok(json!({"error":failure}));
        }
    };
    if !done {
        action["applied"]["phase"] = json!("applied");
        revision = mark(connection, &id, revision, &action, "applied", now)?;
    }
    Ok(json!({"revision":revision,"key":key,"result":result}))
}

fn mark(
    connection: &mut Connection,
    id: &str,
    revision: u64,
    action: &Value,
    phase: &str,
    now: u64,
) -> storage::Result<u64> {
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let changed = tx.execute("UPDATE decisions SET revision=revision+1,updated_at=?2 WHERE id=?1 AND revision=?3 AND status='open'", params![id,db(now)?,db(revision)?])?;
    if changed != 1 {
        return Err(storage::Error::RevisionChanged);
    }
    tx.execute(
        "UPDATE decision_actions SET content=?2 WHERE decision=?1",
        params![id, action.to_string()],
    )?;
    tx.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,?2,?3,?4,'operator','{}',?5)", params![random_hex(16)?,format!("settings.proposal_{phase}"),id,db(revision+1)?,db(now)?])?;
    tx.commit()?;
    Ok(revision + 1)
}

#[cfg(test)]
#[path = "proposal_tests.rs"]
mod tests;
