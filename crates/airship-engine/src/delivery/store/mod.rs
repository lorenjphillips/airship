mod mutations;
pub(crate) use mutations::withdraw_unsent;
use mutations::{mutation, withdraw};
mod intent;
#[cfg(test)]
use intent::intent;
use intent::intent_fn;
use intent::intent_with_move;
mod receipts;
pub(crate) use receipts::ClearBoundary;
pub(crate) use receipts::SubmittedInput;
pub(crate) use receipts::bind_first_input;
pub(crate) use receipts::bind_queue_generation;
pub(crate) use receipts::close_receipt_owner;
use receipts::confirm;
pub(crate) use receipts::confirm_clear;
use receipts::receipt_diagnostic;
mod requests;
pub use requests::apply;
use requests::input_attempt;
pub(crate) use requests::move_attempt;

mod import;
mod reservation;
pub(crate) use import::import;
pub(crate) use reservation::recover;

use super::*;
use crate::operations::{InspectionScope, hash, random_hex};
use crate::storage::{db as integer, unsigned};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::json;
use std::time::Instant;

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS delivery_controls(id TEXT PRIMARY KEY,operation TEXT NOT NULL REFERENCES operations(id),unit TEXT NOT NULL REFERENCES units(id),launch TEXT NOT NULL,session TEXT NOT NULL,kind TEXT NOT NULL,fingerprint TEXT NOT NULL,choice INTEGER,payload TEXT NOT NULL,confirmed INTEGER NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS delivery_turn_tokens(unit TEXT PRIMARY KEY REFERENCES units(id),token TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS delivery_input_tokens(unit TEXT PRIMARY KEY REFERENCES units(id),token TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS delivery_queues(unit TEXT PRIMARY KEY REFERENCES units(id),revision INTEGER NOT NULL,payload TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS delivery_jobs(operation TEXT PRIMARY KEY REFERENCES operations(id),action TEXT NOT NULL,armed INTEGER NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS delivery_attempts(id TEXT PRIMARY KEY,unit TEXT NOT NULL REFERENCES units(id),launch TEXT NOT NULL REFERENCES unit_launches(id),payload TEXT NOT NULL,confirmed INTEGER NOT NULL DEFAULT 0,created_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS delivery_receipt_owners(unit TEXT PRIMARY KEY REFERENCES units(id),attempt TEXT NOT NULL REFERENCES delivery_attempts(id),submit_seen INTEGER NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS delivery_native_receipts(unit TEXT NOT NULL,session TEXT NOT NULL,native_id TEXT NOT NULL,attempt TEXT NOT NULL REFERENCES delivery_attempts(id),PRIMARY KEY(unit,session,native_id));
CREATE INDEX IF NOT EXISTS delivery_native_session ON delivery_native_receipts(unit,session);
CREATE VIEW IF NOT EXISTS delivery_pending_attempts AS SELECT a.rowid AS position,a.* FROM delivery_attempts a WHERE a.confirmed=0 AND coalesce(json_extract(a.payload,'$.input_stage'),'')<>'not_attempted' AND (json_extract(a.payload,'$.message') IS NULL OR EXISTS(SELECT 1 FROM delivery_queues q,json_each(q.payload,'$.messages') m WHERE q.unit=a.unit AND json_extract(m.value,'$.id')=json_extract(a.payload,'$.message') AND json_extract(m.value,'$.status') IN ('delivering','delivery_unknown')));
CREATE INDEX IF NOT EXISTS delivery_attempt_unit ON delivery_attempts(unit,created_at,id);
CREATE TABLE IF NOT EXISTS delivery_links(decision TEXT PRIMARY KEY REFERENCES decisions(id),attempt TEXT NOT NULL REFERENCES delivery_attempts(id));
CREATE TABLE IF NOT EXISTS delivery_receipts(attempt TEXT PRIMARY KEY REFERENCES delivery_attempts(id),unit TEXT NOT NULL,session TEXT NOT NULL,payload TEXT NOT NULL,created_at INTEGER NOT NULL);
INSERT OR IGNORE INTO delivery_native_receipts SELECT a.unit,json_extract(m.value,'$.session_id'),json_extract(m.value,'$.native_event_id'),a.id FROM delivery_attempts a JOIN delivery_queues q ON q.unit=a.unit JOIN json_each(q.payload,'$.messages') m ON json_extract(m.value,'$.id')=json_extract(a.payload,'$.message') WHERE a.confirmed=1 AND json_extract(m.value,'$.status')='delivered' AND json_extract(m.value,'$.session_id') IS NOT NULL AND json_extract(m.value,'$.native_event_id') IS NOT NULL;
INSERT OR IGNORE INTO delivery_native_receipts SELECT unit,session,json_extract(payload,'$.native_id'),attempt FROM delivery_receipts WHERE json_extract(payload,'$.native_id') IS NOT NULL;

";

fn code(code: &'static str) -> Error {
    Error::DeliveryCode(code)
}
pub(super) fn event(
    tx: &Transaction<'_>,
    kind: &str,
    id: &str,
    revision: u64,
    now: u64,
) -> Result<()> {
    tx.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,?2,?3,?4,'public','{}',?5)",params![random_hex(16)?,kind,id,integer(revision)?,integer(now)?])?;
    tx.execute(
        "UPDATE meta SET clock_floor=max(clock_floor,?1) WHERE singleton=1",
        [integer(now)?],
    )?;
    Ok(())
}
fn decisions(db: &Connection) -> Result<Vec<Decision>> {
    storage::read_decisions(db, Instant::now(), 8 * 1024 * 1024)
}
fn decision(db: &Connection, id: &str) -> Result<Decision> {
    decisions(db)?
        .into_iter()
        .find(|decision| decision.id == id)
        .ok_or_else(|| code("decision_not_found"))
}
pub(crate) fn queue(db: &Connection, unit: &str) -> Result<Queue> {
    let payload: Option<String> = db
        .query_row(
            "SELECT payload FROM delivery_queues WHERE unit=?1",
            [unit],
            |row| row.get(0),
        )
        .optional()?;
    payload
        .map(|text| serde_json::from_str(&text).map_err(Error::from))
        .unwrap_or_else(|| {
            Ok(Queue {
                unit: unit.into(),
                revision: 0,
                messages: vec![],
            })
        })
}
fn save_queue(tx: &Transaction<'_>, queue: &mut Queue, now: u64) -> Result<()> {
    queue.revision = queue.revision.checked_add(1).ok_or(Error::StoreBusy)?;
    let mut delivered: Vec<String> = queue
        .messages
        .iter()
        .rev()
        .filter(|message| message.status == "delivered")
        .skip(20)
        .map(|message| message.id.clone())
        .collect();
    delivered.extend(
        queue
            .messages
            .iter()
            .rev()
            .filter(|message| message.status == "delivery_unknown")
            .skip(20)
            .map(|message| message.id.clone()),
    );
    queue
        .messages
        .retain(|message| !delivered.contains(&message.id));
    tx.execute("INSERT INTO delivery_queues VALUES(?1,?2,?3) ON CONFLICT(unit) DO UPDATE SET revision=excluded.revision,payload=excluded.payload",params![queue.unit,integer(queue.revision)?,serde_json::to_string(queue)?])?;
    event(tx, "queue.changed", &queue.unit, queue.revision, now)
}
fn attempts(db: &Connection, unit: &str) -> Result<Vec<Attempt>> {
    let mut statement = db.prepare(
        "SELECT payload FROM delivery_pending_attempts WHERE unit=?1 ORDER BY position LIMIT 201",
    )?;
    let mut result = Vec::new();
    let mut bytes = 0;
    for row in statement.query_map([unit], |row| row.get::<_, String>(0))? {
        let payload = row?;
        bytes += payload.len();
        if bytes > 4 * 1024 * 1024 || result.len() >= 200 {
            return Err(Error::StoreBusy);
        }
        result.push(serde_json::from_str(&payload)?);
    }
    Ok(result)
}
fn require_unit(db: &Connection, unit: &str) -> Result<()> {
    crate::units::move_hooks::require_input_available(db, unit)?;
    let exists: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM units WHERE id=?1 AND closed IS NULL)",
        [unit],
        |row| row.get(0),
    )?;
    if !exists {
        return Err(code("unit_not_found"));
    }
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM units u JOIN unit_jobs j ON j.operation=u.operation_id WHERE u.id=?1 AND j.command='close' AND j.phase NOT IN ('finished','cancelled'))",
        [unit],
        |row| row.get::<_, bool>(0),
    )? {
        return Err(code("busy"));
    }
    Ok(())
}
fn armed_answer(db: &Connection, id: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM delivery_jobs j JOIN operations o ON o.id=j.operation
            JOIN meta m ON m.singleton=1 WHERE j.armed=1
            AND (o.policy_revision=m.policy_revision OR json_extract(j.action,'$.action') IN ('answer','answer_batch'))
            AND ((json_extract(j.action,'$.action') IN ('answer','host_approved','settings_approved')
                  AND json_extract(j.action,'$.id')=?1)
                 OR EXISTS(SELECT 1 FROM json_each(o.result,'$.answered') a
                           WHERE CASE a.type WHEN 'text' THEN a.value
                           WHEN 'object' THEN json_extract(a.value,'$.decision.id') END=?1)))",
        [id],
        |row| row.get(0),
    )?)
}
fn pending(db: &Connection, unit: &str) -> Result<Vec<Decision>> {
    let mut result = Vec::new();
    for decision in decisions(db)? {
        if decision.status != "answered"
            || decision.delivered
            || !matches!(&decision.input.asker,crate::decisions::Asker::Unit{unit:asker} if asker==unit)
        {
            continue;
        }
        if armed_answer(db, &decision.id)? {
            result.push(decision);
        }
    }
    let mut ordered = Vec::new();
    for decision in result {
        let order:u64=db.query_row("SELECT coalesce(max(seq),0) FROM events WHERE kind='decision.answered' AND entity_id=?1",[&decision.id],|row|unsigned(row,0))?;
        ordered.push((order, decision));
    }
    ordered.sort_by_key(|(order, _)| *order);
    let result = ordered.into_iter().map(|(_, decision)| decision).collect();
    Ok(result)
}
pub fn decision_public(decision: &Decision, now: u64, attempt: Option<&Attempt>) -> Value {
    let pending = decision.status == "delivery_unknown"
        && now
            < attempt
                .map_or(decision.updated_at, |attempt| attempt.created_at)
                .saturating_add(10);
    let answered_by = decision.answered_by.as_ref().map(|actor| {
        serde_json::from_str::<Value>(actor)
            .ok()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({"kind":"operator","client":"cli","host":decision.host}))
    });
    let via = decision
        .delivered_via
        .as_deref()
        .map(|channel| match channel {
            "terminal" => "send",
            "Stop" => "hook_stop",
            "SessionStart" => "hook_session_start",
            channel => channel,
        });
    let mut value = json!({
        "id":decision.id,"host":decision.host,"asker":decision.input.asker,
        "created":decision.created_at,"status":decision.status,"moving_from_status":decision.moving_from_status,"moving_to":decision.moving_to,
        "question":decision.input.question,"recommendation":decision.input.recommendation,"options":decision.input.options,"context":decision.input.context,
        "answer":decision.answer,"answered":decision.answered_at,"answered_by":answered_by,
        "delivery":decision.delivery,"delivered":decision.delivered,"delivered_at":decision.delivered_at,"delivered_via":via,
        "asker_live":null,"age_s":now.saturating_sub(decision.created_at),"delivery_pending":pending
    });
    if let Some(reason) = attempt.and_then(|attempt| attempt.receipt_diagnostic.as_deref()) {
        value["delivery_hint"] = json!(reason);
    } else if decision.status == "delivery_unknown" && !pending {
        value["delivery_hint"] =
            json!("Check Terminal, then airship decisions resolve with --operator");
    }
    if decision.status == "resolved" {
        value["resolved_at"] = json!(decision.updated_at);
    }
    if let Some(Value::Object(action)) = &decision.input.action {
        let mut action = action.clone();
        action.retain(|key, _| !["deployment", "applied", "change"].contains(&key.as_str()));
        if let Some(host) = decision
            .input
            .action
            .as_ref()
            .and_then(crate::config::proposals::runs)
        {
            action.insert("runs".into(), json!(host));
        }
        value["action"] = Value::Object(action);
    }
    value
}

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::{answer, evidence, intent_request};
