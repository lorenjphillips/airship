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
    let delivered: Vec<String> = queue
        .messages
        .iter()
        .rev()
        .filter(|message| message.status == "delivered")
        .skip(20)
        .map(|message| message.id.clone())
        .collect();
    queue
        .messages
        .retain(|message| !delivered.contains(&message.id));
    tx.execute("INSERT INTO delivery_queues VALUES(?1,?2,?3) ON CONFLICT(unit) DO UPDATE SET revision=excluded.revision,payload=excluded.payload",params![queue.unit,integer(queue.revision)?,serde_json::to_string(queue)?])?;
    event(tx, "queue.changed", &queue.unit, queue.revision, now)
}
fn attempts(db: &Connection, unit: &str) -> Result<Vec<Attempt>> {
    let mut statement = db.prepare("SELECT payload FROM delivery_attempts WHERE unit=?1 AND confirmed=0 AND coalesce(json_extract(payload,'$.input_stage'),'')<>'not_attempted' ORDER BY rowid LIMIT 201")?;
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
fn pending(db: &Connection, unit: &str) -> Result<Vec<Decision>> {
    let mut result = Vec::new();
    for decision in decisions(db)? {
        if decision.status != "answered"
            || decision.delivered
            || !matches!(&decision.input.asker,crate::decisions::Asker::Unit{unit:asker} if asker==unit)
        {
            continue;
        }
        let armed: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM delivery_jobs j JOIN operations o ON o.id=j.operation JOIN meta m ON m.singleton=1 WHERE ((json_extract(j.action,'$.action') IN ('answer','host_approved') AND json_extract(j.action,'$.id')=?1) OR EXISTS(SELECT 1 FROM json_each(o.result,'$.answered') a WHERE CASE a.type WHEN 'text' THEN a.value WHEN 'object' THEN json_extract(a.value,'$.decision.id') END=?1)) AND armed=1 AND o.policy_revision=m.policy_revision)",[&decision.id],|row|row.get(0))?;
        if armed {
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
fn operator(authorization: &Authorization) -> Result<()> {
    if !matches!(authorization.inspect, InspectionScope::Operator) {
        return Err(Error::Refused);
    }
    Ok(())
}
fn mutation(db: &mut Connection, mutation: Mutation, now: u64) -> Result<Reply> {
    let Mutation {
        authorization,
        generation,
        key,
        action,
        dry_run,
        answered_by,
    } = mutation;
    let canonical = serde_json::to_vec(&(1u8, &action))?;
    let digest = hash(&canonical);
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (current, policy, floor): (String, u64, u64) = tx.query_row(
        "SELECT generation,policy_revision,clock_floor FROM meta WHERE singleton=1",
        [],
        |row| Ok((row.get(0)?, unsigned(row, 1)?, unsigned(row, 2)?)),
    )?;
    let now = now.max(floor);
    if generation != current {
        return Err(Error::IdempotencyConflict("generation"));
    }
    let previous: Option<(String,String,String,String)> = tx.query_row("SELECT id,principal_key,payload_hash,result FROM operations WHERE generation=?1 AND request_key=?2",params![generation,key.random],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?))).optional()?;
    if let Some((operation, principal, saved, result)) = previous {
        if principal != authorization.principal_key || saved != digest {
            return Err(Error::IdempotencyConflict("payload"));
        }
        return Ok(Reply::Accepted {
            operation,
            result: serde_json::from_str(&result)?,
            seq: tx.query_row("SELECT coalesce(max(seq),0) FROM events", [], |row| {
                unsigned(row, 0)
            })?,
        });
    }
    key.validate(now)?;
    if authorization.policy_revision != policy {
        return Err(Error::RevisionChanged);
    }
    let (count,running):(u64,u64)=tx.query_row("SELECT count(*),coalesce(sum(phase NOT IN ('succeeded','failed','cancelled') OR outcome='unknown'),0) FROM operations WHERE generation=?1",[&generation],|row|Ok((unsigned(row,0)?,unsigned(row,1)?)))?;
    if count >= 180000 || running >= 1024 {
        return Err(Error::StoreBusy);
    }
    let operation = format!("op-{}", random_hex(16)?);
    let mut kind = "queue";
    let result = match &action {
        Action::Send {
            unit,
            launch,
            conversation_revision,
            text,
            attachments,
            draft,
        } => {
            kind = "send";
            require_unit(&tx, unit)?;
            let current_conversation = crate::units::conversation::revision(&tx, unit)?;
            if conversation_revision.is_some_and(|expected| expected != current_conversation) {
                return Err(code("busy"));
            }
            if let Some(launch) = launch {
                let current: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM units WHERE id=?1 AND launch_id=?2 AND closed IS NULL)", params![unit, launch], |row| row.get(0))?;
                if !current {
                    return Err(code("busy"));
                }
            }
            forbid_forgery(text)?;
            if text.trim().is_empty() && attachments.is_empty() {
                return Err(Error::InvalidRequest("empty message"));
            }
            attachments::validate_descriptors(attachments)?;
            let mut queue = queue(&tx, unit)?;
            if queue
                .messages
                .iter()
                .filter(|message| message.status != "delivered")
                .count()
                >= 20
            {
                return Err(code("outbox_full"));
            }
            let id = format!("m-{}", random_hex(12)?);
            queue.messages.push(Message {
                id: id.clone(),
                text: text.clone(),
                attachments: attachments.clone(),
                status: "pending".into(),
                created_at: now,
                error: None,
                delivered_at: None,
                session_id: None,
                conversation_revision: Some(current_conversation),
                native_event_id: None,
                control_receipt: None,
                operation: operation.clone(),
                draft: *draft,
            });
            save_queue(&tx, &mut queue, now)?;
            json!({"unit":unit,"result":"queued","operation_id":operation,"message_id":id,"status":"pending","revision":queue.revision,"attachments":attachments})
        }
        Action::Edit { unit, revision, .. }
        | Action::Cancel { unit, revision, .. }
        | Action::Reorder { unit, revision, .. } => {
            require_unit(&tx, unit)?;
            let mut queue = queue(&tx, unit)?;
            if queue.revision != *revision {
                return Err(code("queue_changed"));
            }
            match &action {
                Action::Edit { id, text, .. } => {
                    forbid_forgery(text)?;
                    let message = queue
                        .messages
                        .iter_mut()
                        .find(|message| message.id == *id)
                        .ok_or_else(|| code("queue_message_not_found"))?;
                    if message.status != "pending" {
                        return Err(code("queue_delivering"));
                    }
                    if text.trim().is_empty() && message.attachments.is_empty() {
                        return Err(Error::InvalidRequest("empty message"));
                    }
                    message.text = text.clone();
                }
                Action::Cancel { id, .. } => {
                    let message = queue
                        .messages
                        .iter()
                        .find(|message| message.id == *id)
                        .ok_or_else(|| code("queue_message_not_found"))?;
                    if message.status != "pending" {
                        return Err(code("queue_delivering"));
                    }
                    tx.execute("UPDATE operations SET phase='cancelled',outcome='confirmed',revision=revision+1,updated_at=?1,result=?2 WHERE id=?3", params![integer(now)?,json!({"unit":unit,"result":"cancelled","operation_id":message.operation,"message_id":id,"status":"cancelled"}).to_string(),message.operation])?;
                    queue.messages.retain(|message| message.id != *id);
                }
                Action::Reorder { ids, .. } => {
                    if queue.messages.iter().any(|message| {
                        matches!(message.status.as_str(), "delivering" | "delivery_unknown")
                    }) {
                        return Err(code("queue_delivering"));
                    }
                    let pending: Vec<_> = queue
                        .messages
                        .iter()
                        .filter(|message| message.status == "pending")
                        .map(|message| message.id.clone())
                        .collect();
                    let unique: std::collections::BTreeSet<_> = ids.iter().collect();
                    if ids.len() != pending.len()
                        || unique.len() != ids.len()
                        || ids.iter().any(|id| !pending.contains(id))
                    {
                        return Err(code("queue_changed"));
                    }
                    queue.messages.sort_by_key(|message| {
                        ids.iter()
                            .position(|id| id == &message.id)
                            .map_or(0, |index| index + 1)
                    });
                }
                _ => return Err(Error::InvalidRequest("queue action")),
            }
            save_queue(&tx, &mut queue, now)?;
            serde_json::to_value(queue)?
        }
        Action::HostApproved {
            id,
            revision,
            inventory_key,
            check,
        } => {
            kind = "host approve";
            operator(&authorization)?;
            let saved = decision(&tx, id)?;
            if saved.status != "open" || saved.revision != *revision {
                return Err(Error::RevisionChanged);
            }
            let mut action = saved
                .input
                .action
                .clone()
                .ok_or(Error::InvalidRequest("machine proposal action"))?;
            crate::doctor::proposals::validate(&action)?;
            if action["deployment"]["inventory_key"] != *inventory_key
                || serde_json::from_value::<crate::doctor::Report>(check.clone()).is_err()
            {
                return Err(Error::Refused);
            }
            action["check"] = check.clone();
            if let Some(action) = action.as_object_mut() {
                action.remove("error");
            }
            let answer = format!(
                "Machine {} added. Health report: {}",
                action["host_id"].as_str().unwrap_or_default(),
                check
            );
            tx.execute(
                "UPDATE decision_actions SET content=?2 WHERE decision=?1",
                params![id, action.to_string()],
            )?;
            tx.execute("UPDATE decisions SET status='answered',answer=?1,answered_at=?2,answered_by=?4,updated_at=?2,revision=revision+1 WHERE id=?3",params![answer,integer(now)?,id,answered_by.as_ref().map(Value::to_string).unwrap_or_else(||json!({"kind":"operator","client":"cli","host":saved.host}).to_string())])?;
            event(&tx, "decision.answered", id, saved.revision + 1, now)?;
            json!({"decision":decision_public(&decision(&tx,id)?,now,None),"delivery":if saved.delivery=="poll" {"poll"} else {"queued"},"reason":"approved","host_id":action["host_id"],"check":check})
        }
        Action::Answer {
            id,
            text,
            accept,
            choose,
        } => {
            kind = "answer";
            operator(&authorization)?;
            let saved = decision(&tx, id)?;
            match saved.status.as_str() {
                "delivery_unknown" => return Err(code("decision_delivery_unknown")),
                "moving" => return Err(code("decision_moving")),
                "open" => {}
                _ => return Err(code("already_answered")),
            }
            if usize::from(text.is_some()) + usize::from(*accept) + usize::from(choose.is_some())
                != 1
            {
                return Err(Error::InvalidRequest("answer selection"));
            }
            if saved.input.action.is_some() && (*accept || choose.is_some()) {
                return Err(code("operator_only"));
            }
            let answer = if let Some(text) = text {
                text.trim_end().to_owned()
            } else if *accept {
                saved.input.recommendation.clone()
            } else {
                saved
                    .input
                    .options
                    .get(
                        choose
                            .and_then(|index| index.checked_sub(1))
                            .ok_or(Error::InvalidRequest("choice"))?,
                    )
                    .cloned()
                    .ok_or(Error::InvalidRequest("choice"))?
            };
            if answer.len() > 1024 * 1024 {
                return Err(Error::FieldTooLong("answer"));
            }
            tx.execute("UPDATE decisions SET status='answered',answer=?1,answered_at=?2,answered_by=?4,updated_at=?2,revision=revision+1 WHERE id=?3",params![answer,integer(now)?,id,answered_by.as_ref().map(Value::to_string).unwrap_or_else(||json!({"kind":"operator","client":"cli","host":saved.host}).to_string())])?;
            event(&tx, "decision.answered", id, saved.revision + 1, now)?;
            json!({"decision":decision_public(&decision(&tx,id)?,now,None),"delivery":if saved.delivery=="poll" {"poll"} else {"queued"}})
        }
        Action::AnswerBatch { ids, asker } => {
            kind = "answer";
            operator(&authorization)?;
            let mut answered = Vec::new();
            let mut skipped = Vec::new();
            let current = decisions(&tx)?;
            for id in ids {
                if !current.iter().any(|saved| saved.id == *id) {
                    skipped.push(json!({"id":id,"reason":"decision_not_found"}));
                }
            }
            for saved in current {
                let key = match &saved.input.asker {
                    crate::decisions::Asker::Unit { unit } => unit.as_str(),
                    crate::decisions::Asker::External { label, .. } => label.as_str(),
                    crate::decisions::Asker::Core { .. } => "core",
                };
                if (!ids.is_empty() && !ids.contains(&saved.id))
                    || asker.as_ref().is_some_and(|asker| asker != key)
                {
                    continue;
                }
                if saved.input.action.is_some() {
                    skipped.push(json!({"id":saved.id,"reason":"typed action requires its approval command"}));
                    continue;
                }
                if saved.status != "open" {
                    if !ids.is_empty() {
                        skipped.push(json!({"id":saved.id,"reason":saved.status}));
                    }
                    continue;
                }
                tx.execute("UPDATE decisions SET status='answered',answer=recommendation,answered_at=?1,answered_by=?3,updated_at=?1,revision=revision+1 WHERE id=?2",params![integer(now)?,saved.id,answered_by.as_ref().map(Value::to_string).unwrap_or_else(||json!({"kind":"operator","client":"cli","host":saved.host}).to_string())])?;
                event(&tx, "decision.answered", &saved.id, saved.revision + 1, now)?;
                answered.push(saved.id);
            }
            json!({"answered":answered,"skipped":skipped})
        }
        Action::Control {
            unit,
            kind: control,
            choice,
            fingerprint,
            launch,
            session,
        } => {
            crate::units::move_hooks::require_input_available(&tx, unit)?;
            let valid:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM units WHERE id=?1 AND launch_id=?2 AND session_id IS ?3 AND closed IS NULL)",params![unit,launch,session],|row|row.get(0))?;
            if !valid {
                return Err(Error::RevisionChanged);
            }
            kind = if control == "dialog" {
                "dialog"
            } else {
                "interrupt"
            };
            if control == "dialog" {
                operator(&authorization)?;
            }
            require_unit(&tx, unit)?;
            json!({"unit":unit,"result":"accepted","control":control,"choice":choice,"fingerprint":fingerprint})
        }
        Action::Resolve { id } => {
            kind = "decisions.resolve";
            operator(&authorization)?;
            let saved = decision(&tx, id)?;
            if saved.status != "delivery_unknown" && saved.status != "resolved" {
                return Err(code("decision_not_unknown"));
            }
            if saved.status != "resolved" {
                tx.execute("UPDATE decisions SET status='resolved',revision=revision+1,updated_at=?1 WHERE id=?2",params![integer(now)?,id])?;
                event(&tx, "decision.resolved", id, saved.revision + 1, now)?;
            }
            json!({"decision":decision_public(&decision(&tx,id)?,now,None)})
        }
    };
    if dry_run {
        return Ok(Reply::Result(
            json!({"dry_run":true,"validated":true,"plan":result}),
        ));
    }
    tx.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,payload,kind,phase,outcome,revision,result,created_at,updated_at,policy_revision) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'succeeded','confirmed',1,?9,?10,?10,?11)",params![generation,operation,key.random,integer(key.issued_at)?,authorization.principal_key,digest,canonical,kind,result.to_string(),integer(now)?,integer(policy)?])?;
    tx.execute(
        "INSERT INTO delivery_jobs(operation,action) VALUES(?1,?2)",
        params![operation, serde_json::to_string(&action)?],
    )?;
    event(&tx, "delivery.accepted", &operation, 1, now)?;
    let seq = tx.query_row("SELECT coalesce(max(seq),0) FROM events", [], |row| {
        unsigned(row, 0)
    })?;
    tx.commit()?;
    Ok(Reply::Accepted {
        operation,
        result,
        seq,
    })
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
    value
}

fn intent_with_move(
    db: &mut Connection,
    intent: Intent,
    now: u64,
    move_step: Option<crate::moves::Step>,
) -> Result<Reply> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let fence = &intent.fence;
    if let Some(step) = &move_step {
        if let Some(existing) = move_attempt(&tx, &step.key)? {
            if existing.move_step.as_ref() != Some(step) {
                return Err(Error::IdempotencyConflict("move_input"));
            }
            return Ok(Reply::Attempt(Some(Box::new(existing))));
        }
        if !crate::moves::store::input_authorized(&tx, step, fence)?
            || intent.channel != "terminal"
            || intent.message.is_some()
            || intent.control.is_some()
            || !intent.attachments.is_empty()
            || !matches!(&step.evidence, crate::moves::Evidence::GoPrepared { text, source, .. }
            if intent.native_text.as_ref() == Some(text) && intent.source.as_ref() == Some(source))
        {
            return Err(Error::Refused);
        }
    }
    let reserved = matches!(intent.channel.as_str(), "terminal" | "tick" | "draft");
    if tx.query_row("SELECT EXISTS(SELECT 1 FROM delivery_attempts WHERE unit=?1 AND confirmed=0 AND coalesce(json_extract(payload,'$.input_stage'),'')<>'not_attempted' AND json_extract(payload,'$.input_stage')='reserved')", [&fence.unit], |row| row.get::<_,bool>(0))? {
        return Ok(Reply::Attempt(None));
    }
    if (move_step.is_none() && crate::units::move_hooks::lease(&tx, &fence.unit)?.is_some())
        || super::controls::awaiting_startup_trust(&tx, &fence.unit, &fence.launch)?
    {
        return Ok(Reply::Attempt(None));
    }
    let valid:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM units WHERE id=?1 AND launch_id=?2 AND session_id IS ?3 AND revision=?4 AND closed IS NULL AND phase='live')",params![fence.unit,fence.launch,fence.session,integer(fence.unit_revision)?],|row|row.get(0))?;
    if !valid
        || fence.session.as_deref() == Some("")
        || intent.process.unit_id != fence.unit
        || intent.process.launch_id != fence.launch
    {
        return Err(Error::RevisionChanged);
    }
    let conversation = crate::units::conversation::read(&tx, &fence.unit, &fence.launch)?;
    if conversation.transcript_bound
        && intent.source.is_none()
        && matches!(intent.channel.as_str(), "terminal" | "tick" | "draft")
    {
        return Ok(Reply::Attempt(None));
    }
    let first_input = matches!(intent.channel.as_str(), "terminal" | "tick" | "draft")
        && conversation.first_input()
        && tx.query_row("SELECT EXISTS(SELECT 1 FROM runtime_observations WHERE unit=?1 AND launch=?2 AND session IS ?3 AND revision=?4 AND json_extract(data,'$.first_input_ready')=1 AND coalesce(json_extract(data,'$.continuation'),0)<>1)", params![fence.unit,fence.launch,fence.session,integer(fence.revision)?], |row| row.get::<_,bool>(0))?;
    let observation = first_input || fence.session.is_some() && tx.query_row("SELECT EXISTS(SELECT 1 FROM runtime_observations WHERE unit=?1 AND launch=?2 AND session=?3 AND revision=?4 AND json_extract(data,'$.complete')=1 AND coalesce(json_extract(data,'$.continuation'),0)<>1 AND coalesce(json_extract(data,'$.reconciliation'),0)<>1)",params![fence.unit,fence.launch,fence.session,integer(fence.revision)?],|row|row.get::<_,bool>(0))?;
    if !observation {
        let current: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM runtime_observations WHERE unit=?1 AND launch=?2 AND session=?3 AND revision=?4)", params![fence.unit,fence.launch,fence.session,integer(fence.revision)?], |row| row.get(0))?;
        if !current || !matches!(intent.channel.as_str(), "Stop" | "SessionStart") {
            return Ok(Reply::Attempt(None));
        }
    }
    let floor: u64 = tx.query_row(
        "SELECT clock_floor FROM meta WHERE singleton=1",
        [],
        |row| unsigned(row, 0),
    )?;
    let now = now.max(floor);
    let current_conversation = crate::units::conversation::revision(&tx, &fence.unit)?;
    let selected = pending(&tx, &fence.unit)?;
    let mut queue = queue(&tx, &fence.unit)?;
    let mut message = None;
    let mut original = String::new();
    let (text, decisions) = if move_step.is_some() {
        (intent.native_text.clone().ok_or(Error::Refused)?, vec![])
    } else if let Some(id) = &intent.message {
        if !selected.is_empty() {
            return Ok(Reply::Attempt(None));
        }
        let Some(head_id) = queue
            .next_message(current_conversation)
            .map(|message| message.id.clone())
        else {
            return Ok(Reply::Attempt(None));
        };
        let head = queue
            .messages
            .iter_mut()
            .find(|message| message.id == head_id)
            .ok_or(Error::NotFound)?;
        if head.id != *id || head.status != "pending" {
            return Ok(Reply::Attempt(None));
        }
        if head.conversation_revision.is_none() && current_conversation > 0 {
            let error = json!({"code":"busy","message":"Legacy input has no verified conversation revision after a native clear; it is preserved without delivery"});
            if head.error.as_ref() != Some(&error) {
                head.error = Some(error);
                save_queue(&tx, &mut queue, now)?;
            }
            tx.commit()?;
            return Ok(Reply::Attempt(None));
        }
        if head
            .conversation_revision
            .is_some_and(|revision| current_conversation != revision)
        {
            return Ok(Reply::Attempt(None));
        }
        let armed:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM delivery_jobs j JOIN operations o ON o.id=j.operation JOIN meta m ON m.singleton=1 WHERE j.operation=?1 AND j.armed=1 AND o.policy_revision=m.policy_revision)",[&head.operation],|row|row.get(0))?;
        if !armed {
            return Ok(Reply::Attempt(None));
        }
        forbid_forgery(&head.text)?;
        head.conversation_revision = Some(current_conversation);
        original = head.text.clone();
        head.status = if reserved {
            "delivering"
        } else {
            "delivery_unknown"
        }
        .into();
        message = Some(id.clone());
        (
            intent
                .native_text
                .clone()
                .unwrap_or_else(|| head.text.clone()),
            vec![],
        )
    } else {
        if selected.is_empty() {
            return Ok(Reply::Attempt(None));
        }
        let text = selected
            .iter()
            .map(|decision| {
                format!(
                    "[answer {}] Q: {} — A: {}",
                    decision.id,
                    decision.input.question,
                    decision.answer.as_deref().unwrap_or_default()
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        let text = match intent.channel.as_str() {
            "Stop" => format!("Answers arrived while you were working:\n{text}"),
            "SessionStart" => format!("Answers received while you were away:\n{text}"),
            _ => text,
        };
        (
            text,
            selected
                .iter()
                .map(|decision| decision.id.clone())
                .collect(),
        )
    };
    let unknown: u64 = tx.query_row(
        "SELECT count(*) FROM delivery_attempts WHERE unit=?1 AND confirmed=0 AND coalesce(json_extract(payload,'$.input_stage'),'')<>'not_attempted'",
        [&fence.unit],
        |row| unsigned(row, 0),
    )?;
    if unknown >= 200 {
        return Err(Error::StoreBusy);
    }
    let mut baseline = Vec::new();
    let mut statement=tx.prepare("SELECT id FROM runtime_transcript_events WHERE unit=?1 AND launch=?2 ORDER BY position LIMIT 1025")?;
    for id in statement.query_map(params![fence.unit, fence.launch], |row| {
        row.get::<_, String>(0)
    })? {
        baseline.push(id?);
    }
    drop(statement);
    if baseline.len() > 1024 {
        return Err(Error::StoreBusy);
    }
    let attempt = Attempt {
        move_step,
        id: format!("a-{}", random_hex(16)?),
        fence: intent.fence,
        channel: intent.channel,
        text,
        created_at: now,
        runtime: intent.runtime,
        pane: intent.pane,
        socket: intent.socket,
        process: intent.process,
        source: intent.source,
        baseline,
        decisions,
        operation: queue
            .messages
            .iter()
            .find(|row| Some(&row.id) == message.as_ref())
            .map(|row| row.operation.clone()),
        message,
        attachments: intent.attachments,
        original,
        confirmed: false,
        conversation_revision: Some(current_conversation),
        policy_revision: Some(tx.query_row(
            "SELECT policy_revision FROM meta WHERE singleton=1",
            [],
            |row| unsigned(row, 0),
        )?),
        first_input,
        receipt_rule: intent.receipt_rule,
        receipt_closed: false,
        submit_intended: false,
        input_stage: reserved.then_some(InputStage::Reserved),
        receipt_diagnostic: None,
        control: intent.control,
        control_session: None,
        control_receipt: None,
    };
    if !reserved && attempt.channel != "draft" {
        crate::units::conversation::record_input(&tx, &attempt.fence.launch)?;
    }
    tx.execute(
        "INSERT INTO delivery_attempts VALUES(?1,?2,?3,?4,0,?5)",
        params![
            attempt.id,
            attempt.fence.unit,
            attempt.fence.launch,
            serde_json::to_string(&attempt)?,
            integer(now)?
        ],
    )?;
    tx.execute("INSERT INTO delivery_input_tokens VALUES(?1,?2) ON CONFLICT(unit) DO UPDATE SET token=excluded.token",params![attempt.fence.unit,attempt.id])?;
    close_receipt_owner(
        &tx,
        &attempt.fence.unit,
        "A newer input attempt closed native receipt attribution",
        now,
    )?;
    if attempt.channel != "draft" {
        tx.execute(
            "INSERT INTO delivery_receipt_owners VALUES(?1,?2,0)",
            params![attempt.fence.unit, attempt.id],
        )?;
    }
    if !reserved && attempt.channel != "draft" {
        tx.execute("INSERT INTO delivery_turn_tokens VALUES(?1,?2) ON CONFLICT(unit) DO UPDATE SET token=excluded.token", params![attempt.fence.unit,attempt.id])?;
    }
    for id in &attempt.decisions {
        tx.execute(
            "INSERT INTO delivery_links VALUES(?1,?2)",
            params![id, attempt.id],
        )?;
        if reserved {
            continue;
        }
        tx.execute("UPDATE decisions SET status='delivery_unknown',delivered=0,delivered_via=?1,delivered_at=?2,revision=revision+1,updated_at=?2 WHERE id=?3",params![match attempt.channel.as_str(){"Stop"=>"hook_stop","SessionStart"=>"hook_session_start","tick"=>"tick",_=>"send"},integer(now)?,id])?;
        event(
            &tx,
            "decision.delivery_unknown",
            id,
            decision(&tx, id)?.revision,
            now,
        )?;
    }
    if attempt.message.is_some() {
        save_queue(&tx, &mut queue, now)?;
        let operation = queue
            .messages
            .iter()
            .find(|message| Some(&message.id) == attempt.message.as_ref())
            .map(|message| message.operation.clone())
            .ok_or(Error::NotFound)?;
        if !reserved {
            tx.execute("UPDATE operations SET phase='delivery_unknown',outcome='unknown',revision=revision+1,updated_at=?1 WHERE id=?2",params![integer(now)?,operation])?;
        }
    }
    event(&tx, "delivery.intent", &attempt.id, 1, now)?;
    tx.commit()?;
    Ok(Reply::Attempt(Some(Box::new(attempt))))
}

pub(crate) struct ClearBoundary<'a> {
    pub unit: &'a str,
    pub launch: &'a str,
    pub previous: &'a str,
    pub session: &'a str,
    pub runtime: &'a str,
    pub pane: &'a str,
    pub root: &'a storage::LaunchRoot,
    pub revision: u64,
}

pub(crate) fn confirm_clear(
    tx: &Transaction<'_>,
    boundary: &ClearBoundary<'_>,
    now: u64,
) -> Result<bool> {
    let payload: Option<String> = tx.query_row(
        "SELECT a.payload FROM delivery_receipt_owners o JOIN delivery_attempts a ON a.id=o.attempt WHERE o.unit=?1 AND a.confirmed=0",
        [boundary.unit], |row| row.get(0),
    ).optional()?;
    let Some(payload) = payload else {
        return Ok(false);
    };
    let mut attempt: Attempt = serde_json::from_str(&payload)?;
    if attempt.control != Some(InputControl::Clear)
        || attempt.control_session.as_deref() != Some(boundary.session)
        || attempt.confirmed
        || attempt.receipt_closed
        || !attempt.submit_intended
        || !matches!(attempt.channel.as_str(), "terminal" | "tick")
        || !attempt.belongs_to(boundary.revision)
        || attempt.fence.unit != boundary.unit
        || attempt.fence.launch != boundary.launch
        || attempt.fence.session.as_deref() != Some(boundary.previous)
        || boundary.previous == boundary.session
        || boundary.session.is_empty()
        || attempt.runtime != boundary.runtime
        || attempt.pane != boundary.pane
        || attempt.process.managed()?.process != boundary.root.managed()?.process
        || attempt.process.launch_id != boundary.root.launch_id
        || attempt.process.unit_id != boundary.root.unit_id
    {
        return Ok(false);
    }
    let Some(id) = attempt.message.as_ref() else {
        return Ok(false);
    };
    let mut queue = queue(tx, boundary.unit)?;
    let Some(message) = queue.messages.iter_mut().find(|message| {
        message.id == *id
            && matches!(message.status.as_str(), "delivering" | "delivery_unknown")
            && message.conversation_revision == Some(boundary.revision)
            && !message.draft
    }) else {
        return Ok(false);
    };
    let receipt = ControlReceipt {
        kind: InputControl::Clear,
        session_id: boundary.session.into(),
        conversation_revision: boundary.revision.checked_add(1).ok_or(Error::StoreBusy)?,
    };
    message.status = "delivered".into();
    message.error = None;
    message.delivered_at = Some(now);
    message.session_id = attempt.fence.session.clone();
    message.control_receipt = Some(receipt.clone());
    tx.execute("UPDATE operations SET phase='succeeded',outcome='confirmed',revision=revision+1,updated_at=?1,result=?2 WHERE id=?3",params![integer(now)?,json!({"unit":boundary.unit,"result":"sent","operation_id":message.operation,"message_id":id,"status":"delivered","control_receipt":receipt}).to_string(),message.operation])?;
    attempt.confirmed = true;
    attempt.receipt_diagnostic = None;
    attempt.control_receipt = Some(receipt);
    tx.execute(
        "UPDATE delivery_attempts SET payload=?1,confirmed=1 WHERE id=?2",
        params![serde_json::to_string(&attempt)?, attempt.id],
    )?;
    tx.execute(
        "DELETE FROM delivery_receipt_owners WHERE unit=?1 AND attempt=?2",
        params![boundary.unit, attempt.id],
    )?;
    save_queue(tx, &mut queue, now)?;
    event(tx, "delivery.control_confirmed", &attempt.id, 2, now)?;
    Ok(true)
}

pub(crate) fn bind_queue_generation(
    tx: &Transaction<'_>,
    unit: &str,
    revision: u64,
    replaced: bool,
    now: u64,
) -> Result<()> {
    let mut saved = queue(tx, unit)?;
    let mut changed = false;
    for message in saved
        .messages
        .iter_mut()
        .filter(|message| message.status != "delivered")
    {
        if message.conversation_revision.is_none() && revision == 0 {
            message.conversation_revision = Some(revision);
            changed = true;
        }
        if replaced && message.conversation_revision == Some(revision)
            || revision > 0 && message.conversation_revision.is_none()
        {
            message.error = Some(
                json!({"code":"busy","message":"Input belongs to the previous native conversation; it remains preserved and will not be sent to the replacement"}),
            );
            changed = true;
        }
    }
    if changed {
        save_queue(tx, &mut saved, now)?;
    }
    Ok(())
}

pub(crate) fn bind_first_input(
    tx: &Connection,
    root: &storage::LaunchRoot,
    runtime: &str,
    pane: &str,
    session: &str,
    evidence: &crate::units::SessionEvidence,
) -> Result<()> {
    let crate::units::SessionEvidence::StartingTranscript {
        path,
        device,
        inode,
    } = evidence
    else {
        return Ok(());
    };
    let mut statement = tx.prepare(
        "SELECT payload FROM delivery_attempts WHERE unit=?1 AND launch=?2 AND confirmed=0",
    )?;
    let attempts = statement
        .query_map(params![root.unit_id, root.launch_id], |row| {
            row.get::<_, String>(0)
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    drop(statement);
    for payload in attempts {
        let mut attempt: Attempt = serde_json::from_str(&payload)?;
        if !attempt.belongs_to(crate::units::conversation::revision(tx, &root.unit_id)?)
            || attempt
                .fence
                .session
                .as_deref()
                .is_some_and(|expected| expected != session)
            || attempt.source.is_some()
            || attempt.runtime != runtime
            || attempt.pane != pane
            || attempt.process.managed()?.process != root.managed()?.process
            || !matches!(attempt.channel.as_str(), "terminal" | "tick" | "draft")
        {
            continue;
        }
        attempt.fence.session = Some(session.into());
        attempt.source = Some(Source {
            path: path.clone(),
            device: *device,
            inode: *inode,
            offset: 0,
        });
        tx.execute(
            "UPDATE delivery_attempts SET payload=?1 WHERE id=?2",
            params![serde_json::to_string(&attempt)?, attempt.id],
        )?;
    }
    Ok(())
}

fn receipt_diagnostic(
    tx: &Transaction<'_>,
    attempt: &mut Attempt,
    reason: &str,
    terminal: bool,
    now: u64,
) -> Result<bool> {
    if attempt.confirmed
        || attempt.receipt_closed
        || attempt.receipt_diagnostic.as_deref() == Some(reason) && !terminal
    {
        return Ok(false);
    }
    attempt.receipt_diagnostic = Some(reason.into());
    attempt.receipt_closed = terminal;
    let published_unknown = if terminal {
        tx.execute(
            "DELETE FROM delivery_receipt_owners WHERE unit=?1 AND attempt=?2",
            params![attempt.fence.unit, attempt.id],
        )?;
        reservation::publish_unknown(tx, attempt, reason, now)?
    } else {
        false
    };
    tx.execute(
        "UPDATE delivery_attempts SET payload=?1 WHERE id=?2",
        params![serde_json::to_string(attempt)?, attempt.id],
    )?;
    if !published_unknown && let Some(id) = &attempt.message {
        let mut queue = queue(tx, &attempt.fence.unit)?;
        if let Some(message) = queue
            .messages
            .iter_mut()
            .find(|message| &message.id == id && message.status == "delivery_unknown")
        {
            message.error = Some(
                json!({"kind":"not_ready","code":"not_submitted","message":reason,"hint":"Input will not be replayed. Inspect the native conversation before taking further action.","details":{"attempt_id":attempt.id,"receipt_closed":terminal}}),
            );
            save_queue(tx, &mut queue, now)?;
        }
    }
    event(tx, "delivery.receipt_diagnostic", &attempt.id, 1, now)?;
    Ok(true)
}
pub(crate) fn close_receipt_owner(
    tx: &Transaction<'_>,
    unit: &str,
    reason: &str,
    now: u64,
) -> Result<()> {
    let payload: Option<String> = tx.query_row("SELECT a.payload FROM delivery_receipt_owners o JOIN delivery_attempts a ON a.id=o.attempt WHERE o.unit=?1", [unit], |row| row.get(0)).optional()?;
    if let Some(payload) = payload {
        receipt_diagnostic(tx, &mut serde_json::from_str(&payload)?, reason, true, now)?;
    }
    Ok(())
}

fn confirm(db: &mut Connection, evidence: Evidence, now: u64) -> Result<Reply> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let payload: Option<String> = tx
        .query_row(
            "SELECT payload FROM delivery_attempts WHERE id=?1",
            [&evidence.attempt],
            |row| row.get(0),
        )
        .optional()?;
    let Some(payload) = payload else {
        return Ok(Reply::Updated(false));
    };
    let mut attempt: Attempt = serde_json::from_str(&payload)?;
    let current:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM units WHERE id=?1 AND launch_id=?2 AND session_id=?3 AND closed IS NULL)",params![attempt.fence.unit,attempt.fence.launch,attempt.fence.session],|row|row.get(0))?;
    let owner = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM delivery_receipt_owners WHERE unit=?1 AND attempt=?2)",
        params![attempt.fence.unit, attempt.id],
        |row| row.get::<_, bool>(0),
    )?;
    let source = match (&attempt.source, &evidence.source) {
        (Some(saved), Some(observed)) => {
            saved.path == observed.path
                && saved.device == observed.device
                && saved.inode == observed.inode
                && observed.offset >= saved.offset
        }
        _ => false,
    };
    if attempt.confirmed
        || attempt.receipt_closed
        || attempt.channel == "draft"
        || !current
        || !attempt.belongs_to(crate::units::conversation::revision(
            &tx,
            &attempt.fence.unit,
        )?)
        || evidence.unit != attempt.fence.unit
        || evidence.launch != attempt.fence.launch
        || Some(&evidence.session) != attempt.fence.session.as_ref()
        || !evidence.user
        || !source
        || evidence.native_id.is_empty()
    {
        return Ok(Reply::Updated(false));
    }
    let consumed: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM delivery_native_receipts WHERE unit=?1 AND session=?2 AND native_id=?3)", params![attempt.fence.unit,evidence.session,evidence.native_id], |row| row.get(0))?;
    if !attempt.effect_intended() || !owner {
        let reason = if !attempt.effect_intended() {
            "Native input has no persisted attempt effect boundary"
        } else {
            "Native input receipt attribution has no active owner"
        };
        receipt_diagnostic(&tx, &mut attempt, reason, true, now)?;
        tx.commit()?;
        return Ok(Reply::Updated(false));
    }
    if attempt.control.is_some() {
        receipt_diagnostic(
            &tx,
            &mut attempt,
            "Native user input intervened before the expected control boundary",
            true,
            now,
        )?;
        tx.commit()?;
        return Ok(Reply::Updated(false));
    }
    if consumed
        || !attempt.receipt_matches(&evidence.text, evidence.native_body.as_deref())
        || !evidence.ts.is_finite()
        || evidence.ts + 1.0 < attempt.created_at as f64
        || attempt.baseline.contains(&evidence.native_id)
    {
        let reason = if consumed {
            "Native user event already belongs to another input attempt"
        } else if attempt.baseline.contains(&evidence.native_id)
            || !evidence.ts.is_finite()
            || evidence.ts + 1.0 < attempt.created_at as f64
        {
            "First native user event does not follow the input attempt"
        } else {
            "First native user event differs from the attempted input"
        };
        receipt_diagnostic(&tx, &mut attempt, reason, true, now)?;
        tx.commit()?;
        return Ok(Reply::Updated(false));
    }
    tx.execute(
        "INSERT INTO delivery_native_receipts VALUES(?1,?2,?3,?4)",
        params![
            attempt.fence.unit,
            evidence.session,
            evidence.native_id,
            attempt.id
        ],
    )?;
    tx.execute(
        "DELETE FROM delivery_receipt_owners WHERE unit=?1 AND attempt=?2",
        params![attempt.fence.unit, attempt.id],
    )?;
    attempt.confirmed = true;
    attempt.receipt_diagnostic = None;
    tx.execute(
        "UPDATE delivery_attempts SET payload=?1,confirmed=1 WHERE id=?2",
        params![serde_json::to_string(&attempt)?, attempt.id],
    )?;
    for id in &attempt.decisions {
        let changed=tx.execute("UPDATE decisions SET status='answered',delivered=1,delivered_at=?1,updated_at=?1,revision=revision+1 WHERE id=?2 AND status='delivery_unknown'",params![integer(now)?,id])?;
        if changed > 0 {
            event(
                &tx,
                "decision.delivered",
                id,
                decision(&tx, id)?.revision,
                now,
            )?;
        }
    }
    if let Some(id) = &attempt.message {
        let mut queue = queue(&tx, &attempt.fence.unit)?;
        if let Some(message) = queue.messages.iter_mut().find(|message| {
            message.id == *id
                && matches!(message.status.as_str(), "delivering" | "delivery_unknown")
        }) {
            message.status = "delivered".into();
            message.error = None;
            message.delivered_at = Some(now);
            message.session_id = attempt.fence.session.clone();
            message.native_event_id = Some(evidence.native_id.clone());
            tx.execute("UPDATE operations SET phase='succeeded',outcome='confirmed',revision=revision+1,updated_at=?1,result=?2 WHERE id=?3",params![integer(now)?,json!({"unit":attempt.fence.unit,"result":"sent","operation_id":message.operation,"message_id":id,"status":"delivered"}).to_string(),message.operation])?;
            save_queue(&tx, &mut queue, now)?;
        }
    }
    if (!attempt.attachments.is_empty() || attempt.move_step.is_some())
        && source
        && !evidence.native_id.is_empty()
    {
        tx.execute(
            "INSERT INTO delivery_receipts VALUES(?1,?2,?3,?4,?5)",
            params![
                attempt.id,
                attempt.fence.unit,
                attempt.fence.session,
                serde_json::to_string(&NativeReceipt {
                    attempt: attempt.clone(),
                    native_id: evidence.native_id,
                    ts: evidence.ts,
                    source: evidence.source,
                    display_text: Some(
                        evidence
                            .native_body
                            .unwrap_or_else(|| evidence.text.clone())
                    ),
                    native_text: Some(evidence.text),
                })?,
                integer(now)?
            ],
        )?;
        tx.execute("DELETE FROM delivery_receipts WHERE rowid NOT IN (SELECT rowid FROM delivery_receipts ORDER BY rowid DESC LIMIT 200)",[])?;
    }
    event(&tx, "delivery.confirmed", &attempt.id, 2, now)?;
    tx.commit()?;
    Ok(Reply::Updated(true))
}

pub(crate) fn move_attempt(
    db: &Connection,
    key: &crate::moves::StepKey,
) -> Result<Option<Attempt>> {
    let payload: Option<String> = db.query_row(
        "SELECT payload FROM delivery_attempts WHERE json_extract(payload,'$.move_step.key')=json(?1) LIMIT 1",
        [serde_json::to_string(key)?], |row| row.get(0)).optional()?;
    payload
        .map(|payload| serde_json::from_str(&payload).map_err(Error::from))
        .transpose()
}

fn input_attempt(db: &Connection, id: &str) -> Result<Reply> {
    let payload: Option<String> = db
        .query_row(
            "SELECT payload FROM delivery_attempts WHERE id=?1 AND confirmed=0",
            [id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(payload) = payload else {
        return Ok(Reply::Attempt(None));
    };
    let attempt: Attempt = serde_json::from_str(&payload)?;
    let valid: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM units u JOIN unit_launches l ON l.id=u.launch_id AND l.root_launch=l.id JOIN delivery_input_tokens t ON t.unit=u.id JOIN meta m ON m.singleton=1 WHERE u.id=?1 AND u.launch_id=?2 AND u.session_id IS ?3 AND u.pane=?4 AND json_extract(u.spec,'$.runtime')=?5 AND coalesce(json_extract(u.spec,'$.socket'),'')=?6 AND u.closed IS NULL AND u.phase='live' AND u.diagnostic IS NULL AND t.token=?7 AND m.policy_revision=?8)",
        params![attempt.fence.unit, attempt.fence.launch, attempt.fence.session, attempt.pane, attempt.runtime, attempt.socket, attempt.id, attempt.policy_revision.map(integer).transpose()?],
        |row| row.get(0),
    )?;
    if !valid
        || !attempt.belongs_to(crate::units::conversation::revision(
            db,
            &attempt.fence.unit,
        )?)
        || match &attempt.move_step {
            Some(step) => !crate::moves::store::input_authorized(db, step, &attempt.fence)?,
            None => crate::units::move_hooks::lease(db, &attempt.fence.unit)?.is_some(),
        }
    {
        return Ok(Reply::Attempt(None));
    }
    let root = storage::load_launch_roots(db)?
        .into_iter()
        .find(|root| root.unit_id == attempt.fence.unit && root.launch_id == attempt.fence.launch);
    if root
        .as_ref()
        .map(|root| root.managed())
        .transpose()?
        .map(|root| root.process)
        != Some(attempt.process.managed()?.process)
    {
        return Ok(Reply::Attempt(None));
    }
    Ok(Reply::Attempt(Some(Box::new(attempt))))
}

pub fn apply(db: &mut Connection, request: Request, now: u64) -> Result<Reply> {
    match request {
        Request::Control(request) => super::controls::apply(db, request, now),
        Request::Mutate(mutation) => mutation_fn(db, *mutation, now),
        Request::Job(operation) => {
            let (action,result):(String,String)=db.query_row("SELECT j.action,o.result FROM delivery_jobs j JOIN operations o ON o.id=j.operation WHERE j.operation=?1",[operation],|row|Ok((row.get(0)?,row.get(1)?)))?;
            Ok(Reply::Result(
                json!({"action":serde_json::from_str::<Value>(&action)?,"result":serde_json::from_str::<Value>(&result)?}),
            ))
        }
        Request::Queue(unit) => Ok(Reply::Queue(queue(db, &unit)?)),
        Request::Unsettled(unit) => Ok(Reply::Result(json!(
            crate::units::move_hooks::unsettled_delivery(db, &unit)?
        ))),
        Request::TurnToken(unit) => {
            let token: Option<String> = db
                .query_row(
                    "SELECT token FROM delivery_turn_tokens WHERE unit=?1",
                    [unit],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(Reply::Result(json!(token)))
        }
        Request::Decisions => Ok(Reply::Decisions(decisions(db)?)),
        Request::Intent(intent) => intent_fn(db, *intent, now),
        Request::MoveIntent {
            step,
            intent: value,
        } => intent_with_move(db, *value, now, Some(*step)),
        Request::MoveAttempt(key) => Ok(Reply::Attempt(move_attempt(db, &key)?.map(Box::new))),
        Request::Receipt(id) => Ok(Reply::Receipt(
            db.query_row(
                "SELECT native_id FROM delivery_native_receipts WHERE attempt=?1",
                [id],
                |row| row.get(0),
            )
            .optional()?,
        )),
        Request::InputAttempt(id) => input_attempt(db, &id),
        Request::PasteIntent(id) => reservation::paste(db, &id, now),
        Request::InputUncertain { attempt, reason } => {
            reservation::uncertain(db, &attempt, &reason, now)
        }
        Request::NoInputEffect { attempt, reason } => {
            reservation::release(db, &attempt, &reason, now)
        }
        Request::SealClear {
            attempt: id,
            session,
        } => {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Reply::Attempt(Some(mut attempt)) = input_attempt(&tx, &id)? else {
                return Ok(Reply::Updated(false));
            };
            let owner: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM delivery_receipt_owners WHERE unit=?1 AND attempt=?2)",
                params![attempt.fence.unit, id],
                |row| row.get(0),
            )?;
            if !owner
                || attempt.receipt_closed
                || !attempt.submit_intended
                || attempt.control != Some(InputControl::Clear)
                || attempt.source.is_none()
                || !matches!(attempt.channel.as_str(), "terminal" | "tick")
                || session.is_empty()
                || session.len() > 256
                || session.contains(['/', '\\', '\0'])
                || Some(session.as_str()) == attempt.fence.session.as_deref()
            {
                return Ok(Reply::Updated(false));
            }
            attempt.control_session = Some(session);
            tx.execute(
                "UPDATE delivery_attempts SET payload=?1 WHERE id=?2",
                params![serde_json::to_string(&attempt)?, id],
            )?;
            event(&tx, "delivery.clear_window_verified", &id, 1, now)?;
            tx.commit()?;
            Ok(Reply::Updated(true))
        }
        Request::SubmitIntent(id) => {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Reply::Attempt(Some(mut attempt)) = input_attempt(&tx, &id)? else {
                return Ok(Reply::Updated(false));
            };
            if attempt.input_stage == Some(InputStage::Reserved)
                || attempt.input_stage == Some(InputStage::NotAttempted)
                || attempt.submit_intended
                || attempt.receipt_closed
                || !matches!(attempt.channel.as_str(), "terminal" | "tick")
            {
                return Ok(Reply::Updated(false));
            }
            attempt.submit_intended = true;
            tx.execute(
                "UPDATE delivery_attempts SET payload=?1 WHERE id=?2",
                params![serde_json::to_string(&attempt)?, id],
            )?;
            event(&tx, "delivery.submit_intended", &id, 1, now)?;
            tx.commit()?;
            Ok(Reply::Updated(true))
        }
        Request::Confirm(evidence) => confirm(db, *evidence, now),
        Request::ReceiptIssue {
            attempt: id,
            reason,
            terminal,
        } => {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let payload: Option<String> = tx
                .query_row(
                    "SELECT payload FROM delivery_attempts WHERE id=?1 AND confirmed=0",
                    [&id],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(payload) = payload else {
                return Ok(Reply::Updated(false));
            };
            let mut attempt: Attempt = serde_json::from_str(&payload)?;
            let current: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM units WHERE id=?1 AND launch_id=?2 AND session_id IS ?3 AND closed IS NULL)", params![attempt.fence.unit,attempt.fence.launch,attempt.fence.session], |row| row.get(0))?;
            if !current
                || attempt.receipt_closed
                || !attempt.belongs_to(crate::units::conversation::revision(
                    &tx,
                    &attempt.fence.unit,
                )?)
            {
                return Ok(Reply::Updated(false));
            }
            let changed = receipt_diagnostic(&tx, &mut attempt, &reason, terminal, now)?;
            tx.commit()?;
            Ok(Reply::Updated(changed))
        }
        Request::Supersede { fence } => {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let valid:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM units WHERE id=?1 AND launch_id=?2 AND session_id=?3 AND closed IS NULL)",params![fence.unit,fence.launch,fence.session],|row|row.get(0))?;
            if !valid {
                return Err(Error::RevisionChanged);
            }
            if tx.execute(
                "UPDATE delivery_receipt_owners SET submit_seen=1 WHERE unit=?1 AND submit_seen=0 AND attempt IN (SELECT id FROM delivery_attempts WHERE json_extract(payload,'$.submit_intended')=1 AND json_extract(payload,'$.control') IS NULL)",
                [&fence.unit],
            )? == 0
            {
                close_receipt_owner(
                    &tx,
                    &fence.unit,
                    "A later native input closed receipt attribution",
                    now,
                )?;
            }
            let token = format!("native-{}", random_hex(16)?);
            if !super::controls::awaiting_startup_trust(&tx, &fence.unit, &fence.launch)? {
                tx.execute("INSERT INTO delivery_input_tokens VALUES(?1,?2) ON CONFLICT(unit) DO UPDATE SET token=excluded.token",params![fence.unit,token])?;
            }
            tx.execute("INSERT INTO delivery_turn_tokens VALUES(?1,?2) ON CONFLICT(unit) DO UPDATE SET token=excluded.token",params![fence.unit,token])?;
            event(&tx, "delivery.native_input", &fence.unit, 1, now)?;
            tx.commit()?;
            Ok(Reply::Updated(true))
        }
        Request::ConfirmDraft {
            attempt,
            fence,
            text,
        } => {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Reply::Attempt(Some(mut saved)) = input_attempt(&tx, &attempt)? else {
                return Ok(Reply::Updated(false));
            };
            if saved.input_stage == Some(InputStage::Reserved)
                || saved.input_stage == Some(InputStage::NotAttempted)
                || saved.channel != "draft"
                || saved.fence.unit != fence.unit
                || saved.fence.launch != fence.launch
                || saved.fence.session != fence.session
                || saved.text != text
            {
                return Ok(Reply::Updated(false));
            }
            let mut queue = queue(&tx, &fence.unit)?;
            let Some(message) = queue.messages.iter_mut().find(|message| {
                Some(&message.id) == saved.message.as_ref() && message.status == "delivery_unknown"
            }) else {
                return Ok(Reply::Updated(false));
            };
            message.status = "delivered".into();
            message.delivered_at = Some(now);
            message.session_id = fence.session.clone();
            let result = json!({"unit":fence.unit,"result":"drafted","operation_id":message.operation,"message_id":message.id,"status":"delivered"});
            saved.confirmed = true;
            tx.execute(
                "UPDATE delivery_attempts SET payload=?1,confirmed=1 WHERE id=?2",
                params![serde_json::to_string(&saved)?, attempt],
            )?;
            tx.execute("UPDATE operations SET phase='succeeded',outcome='confirmed',result=?1,revision=revision+1,updated_at=?2 WHERE id=?3", params![result.to_string(),integer(now)?,message.operation])?;
            save_queue(&tx, &mut queue, now)?;
            event(&tx, "delivery.drafted", &attempt, 2, now)?;
            tx.commit()?;
            Ok(Reply::Updated(true))
        }
        Request::Receipts { unit, session } => {
            let mut statement=db.prepare("SELECT payload FROM delivery_receipts WHERE unit=?1 AND session=?2 ORDER BY rowid LIMIT 200")?;
            let mut receipts = Vec::new();
            let mut bytes = 0;
            for row in statement.query_map(params![unit, session], |row| row.get::<_, String>(0))? {
                let payload = row?;
                bytes += payload.len();
                if bytes > 4 * 1024 * 1024 {
                    return Err(Error::StoreBusy);
                }
                receipts.push(serde_json::from_str(&payload)?);
            }
            Ok(Reply::Receipts(receipts))
        }
        Request::Attempts(unit) => Ok(Reply::Attempts(attempts(db, &unit)?)),
        Request::PendingUnits | Request::WorkUnits => {
            let sql = if matches!(request, Request::WorkUnits) {
                "SELECT unit FROM delivery_attempts WHERE confirmed=0 AND coalesce(json_extract(payload,'$.input_stage'),'')<>'not_attempted' UNION SELECT q.unit FROM delivery_queues q,json_each(q.payload,'$.messages') m WHERE json_extract(m.value,'$.status')='pending' UNION SELECT json_extract(asker,'$.unit') FROM decisions WHERE asker_kind='unit' AND status='answered' AND delivered=0 ORDER BY unit LIMIT 10001"
            } else {
                "SELECT DISTINCT unit FROM delivery_attempts WHERE confirmed=0 AND coalesce(json_extract(payload,'$.input_stage'),'')<>'not_attempted' ORDER BY unit LIMIT 10001"
            };
            let mut statement = db.prepare(sql)?;
            let units = statement
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            if units.len() > 10000 || units.iter().map(String::len).sum::<usize>() > 1024 * 1024 {
                return Err(Error::StoreBusy);
            }
            Ok(Reply::PendingUnits(units))
        }
        Request::Arm(operation) => {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let changed = tx.execute(
                "UPDATE delivery_jobs SET armed=1 WHERE operation=?1 AND armed=0",
                [&operation],
            )? > 0;
            if changed {
                event(&tx, "delivery.ready", &operation, 2, now)?;
            }
            tx.commit()?;
            Ok(Reply::Updated(changed))
        }
        Request::Poll(id) => {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let saved = decision(&tx, &id)?;
            if saved.delivery == "poll" && saved.status == "answered" && !saved.delivered {
                tx.execute("UPDATE decisions SET delivered=1,delivered_at=?1,delivered_via='poll',revision=revision+1,updated_at=?1 WHERE id=?2",params![integer(now)?,id])?;
                event(&tx, "decision.delivered", &id, saved.revision + 1, now)?;
            }
            let value = decision_public(&decision(&tx, &id)?, now, None);
            tx.commit()?;
            Ok(Reply::Result(value))
        }
        Request::MessageError {
            unit,
            id,
            code,
            message: reason,
        } => {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut queue = queue(&tx, &unit)?;
            let mut changed = false;
            if let Some(message) = queue
                .messages
                .iter_mut()
                .find(|message| message.id == id && message.status == "pending")
                && message
                    .error
                    .as_ref()
                    .and_then(|error| error["code"].as_str())
                    != Some(&code)
            {
                message.error = Some(
                    json!({"kind":"usage","code":code,"message":reason,"hint":"Inspect this queue entry before editing or cancelling it.","details":{}}),
                );
                changed = true;
            }
            if changed {
                save_queue(&tx, &mut queue, now)?;
            }
            tx.commit()?;
            Ok(Reply::Updated(changed))
        }
    }
}
fn mutation_fn(db: &mut Connection, value: Mutation, now: u64) -> Result<Reply> {
    mutation(db, value, now)
}
fn intent(db: &mut Connection, value: Intent, now: u64) -> Result<Reply> {
    intent_with_move(db, value, now, None)
}
fn intent_fn(db: &mut Connection, value: Intent, now: u64) -> Result<Reply> {
    intent(db, value, now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operations::RequestKey;
    #[test]
    fn clear_receipt_requires_its_original_owned_submit_boundary() -> Result<()> {
        for invalid in [
            "",
            "unsubmitted",
            "unsealed",
            "closed",
            "missing-owner",
            "wrong-root",
            "wrong-launch",
            "wrong-session",
            "wrong-revision",
            "wrong-pane",
            "wrong-runtime",
            "plain-text",
        ] {
            let mut db = database()?;
            let id = enqueue(&mut db, "/clear")?;
            let mut intent = intent_request(Some(id.clone()), "terminal");
            if invalid != "plain-text" {
                intent.control = Some(InputControl::Clear);
            }
            let Reply::Attempt(Some(attempt)) =
                apply(&mut db, Request::Intent(Box::new(intent)), 1000)?
            else {
                return Err(Error::NotFound);
            };
            paste(&mut db, &attempt)?;
            if invalid != "unsubmitted" {
                submit(&mut db, &attempt)?;
            }
            if !matches!(invalid, "unsubmitted" | "unsealed" | "plain-text") {
                assert!(matches!(
                    apply(
                        &mut db,
                        Request::SealClear {
                            attempt: attempt.id.clone(),
                            session: "next-session".into()
                        },
                        1001
                    )?,
                    Reply::Updated(true)
                ));
            }
            if invalid == "closed" {
                apply(
                    &mut db,
                    Request::ReceiptIssue {
                        attempt: attempt.id.clone(),
                        reason: "Refused input".into(),
                        terminal: true,
                    },
                    1001,
                )?;
            }
            if invalid == "missing-owner" {
                db.execute("DELETE FROM delivery_receipt_owners", [])?;
            }
            let original_operation = queue(&db, "unit")?.messages[0].operation.clone();
            let mut root = attempt.process.clone();
            if invalid == "wrong-root" {
                root.native_start = "ticks:8".into();
            }
            let tx = db.transaction()?;
            let boundary = ClearBoundary {
                unit: "unit",
                launch: if invalid == "wrong-launch" {
                    "other"
                } else {
                    "launch"
                },
                previous: if invalid == "wrong-session" {
                    "other"
                } else {
                    "session"
                },
                session: "next-session",
                runtime: if invalid == "wrong-runtime" {
                    "other"
                } else {
                    "fixture"
                },
                pane: if invalid == "wrong-pane" { "%2" } else { "%1" },
                root: &root,
                revision: u64::from(invalid == "wrong-revision"),
            };
            assert_eq!(
                confirm_clear(&tx, &boundary, 1002)?,
                invalid.is_empty(),
                "{invalid}"
            );
            assert!(!confirm_clear(&tx, &boundary, 1003)?, "{invalid}");
            tx.commit()?;
            expire_receipt(&mut db, &attempt)?;
            let saved = queue(&db, "unit")?;
            let row = &saved.messages[0];
            assert_eq!(row.id, id);
            assert_eq!(row.operation, original_operation);
            assert_eq!(row.conversation_revision, Some(0));
            assert!(row.native_event_id.is_none());
            assert_eq!(
                row.status,
                if invalid.is_empty() {
                    "delivered"
                } else {
                    "delivery_unknown"
                }
            );
            assert_eq!(
                row.control_receipt,
                invalid.is_empty().then(|| ControlReceipt {
                    kind: InputControl::Clear,
                    session_id: "next-session".into(),
                    conversation_revision: 1
                })
            );
            assert_eq!(
                db.query_row("SELECT count(*) FROM delivery_native_receipts", [], |row| {
                    row.get::<_, i64>(0)
                })?,
                0
            );
        }
        Ok(())
    }

    #[test]
    fn clear_cannot_be_confirmed_by_a_native_user_text_receipt() -> Result<()> {
        let mut db = database()?;
        let id = enqueue(&mut db, "/clear")?;
        let mut intent = intent_request(Some(id), "terminal");
        intent.control = Some(InputControl::Clear);
        let Reply::Attempt(Some(attempt)) =
            apply(&mut db, Request::Intent(Box::new(intent)), 1000)?
        else {
            return Err(Error::NotFound);
        };
        submit(&mut db, &attempt)?;
        assert!(!confirmed(&mut db, evidence(&attempt))?);
        assert_eq!(queue(&db, "unit")?.messages[0].status, "delivery_unknown");
        Ok(())
    }

    #[test]
    fn native_user_submit_immediately_closes_a_clear_window() -> Result<()> {
        let mut db = database()?;
        let id = enqueue(&mut db, "/clear")?;
        let mut intent = intent_request(Some(id), "terminal");
        intent.control = Some(InputControl::Clear);
        let Reply::Attempt(Some(attempt)) =
            apply(&mut db, Request::Intent(Box::new(intent)), 1000)?
        else {
            return Err(Error::NotFound);
        };
        submit(&mut db, &attempt)?;
        assert!(matches!(
            apply(
                &mut db,
                Request::SealClear {
                    attempt: attempt.id.clone(),
                    session: "next-session".into()
                },
                1001
            )?,
            Reply::Updated(true)
        ));

        apply(
            &mut db,
            Request::Supersede {
                fence: attempt.fence.clone(),
            },
            1001,
        )?;
        let tx = db.transaction()?;
        assert!(!confirm_clear(
            &tx,
            &ClearBoundary {
                unit: "unit",
                launch: "launch",
                previous: "session",
                session: "next-session",
                runtime: "fixture",
                pane: "%1",
                root: &attempt.process,
                revision: 0
            },
            1002
        )?);
        assert_eq!(queue(&tx, "unit")?.messages[0].status, "delivery_unknown");
        Ok(())
    }

    fn database() -> Result<Connection> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(storage::SCHEMA)?;
        db.execute_batch(crate::units::store::SCHEMA)?;
        db.execute_batch(crate::units::move_hooks::SCHEMA)?;
        db.execute_batch(crate::observations::store::SCHEMA)?;
        db.execute_batch(SCHEMA)?;
        db.execute(
            "INSERT INTO meta VALUES(1,2,'fixture','generation',0,0,0,1000,0)",
            [],
        )?;
        db.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,payload,kind,phase,outcome,revision,created_at,updated_at,policy_revision) VALUES('generation','start','start',1000,'external:fixture','hash',x'7b7d','start','succeeded','confirmed',1,1000,1000,0)",[])?;
        db.execute("INSERT INTO units VALUES('unit','fixture','fixture','{}','launch','session','%1','live',NULL,1,1000,NULL,'start')",[])?;
        db.execute("INSERT INTO unit_launches(id,operation_id,unit_id,phase,created_at) VALUES('launch','start','unit','released',1000)",[])?;
        db.execute("INSERT INTO runtime_observations VALUES('unit','launch','session','fixture',1,0,'{\"complete\":true}')",[])?;
        Ok(db)
    }
    fn authorization() -> Authorization {
        Authorization {
            principal_key: "external:fixture".into(),
            asker_key: "label:fixture".into(),
            policy_revision: 0,
            inspect: InspectionScope::Operator,
        }
    }
    fn mutate(db: &mut Connection, action: Action, dry_run: bool) -> Result<Reply> {
        apply(
            db,
            Request::Mutate(Box::new(Mutation {
                authorization: authorization(),
                generation: "generation".into(),
                key: RequestKey::generate(1000)?,
                action,
                dry_run,
                answered_by: None,
            })),
            1000,
        )
    }
    fn enqueue(db: &mut Connection, text: &str) -> Result<String> {
        let Reply::Accepted {
            operation, result, ..
        } = mutate(
            db,
            Action::Send {
                unit: "unit".into(),
                launch: None,
                conversation_revision: None,
                text: text.into(),
                attachments: vec![],
                draft: false,
            },
            false,
        )?
        else {
            return Err(Error::NotFound);
        };
        apply(db, Request::Arm(operation), 1000)?;
        result["message_id"]
            .as_str()
            .map(String::from)
            .ok_or(Error::NotFound)
    }
    fn insert_decision(db: &Connection, id: &str) -> Result<()> {
        db.execute("INSERT INTO decisions(id,host,asker_key,asker_kind,asker,question,recommendation,options,context,status,revision,created_at,updated_at,delivery) VALUES(?1,'fixture','unit:unit','unit','{\"kind\":\"unit\",\"unit\":\"unit\"}','Which?','verbatim\nanswer','[\"one\",\"two\"]','','open',1,1000,1000,'pane')",[id])?;
        Ok(())
    }
    fn answer(db: &mut Connection, id: &str) -> Result<()> {
        let Reply::Accepted { operation, .. } = mutate(
            db,
            Action::Answer {
                id: id.into(),
                text: None,
                accept: true,
                choose: None,
            },
            false,
        )?
        else {
            return Err(Error::NotFound);
        };
        apply(db, Request::Arm(operation), 1000)?;
        Ok(())
    }
    fn intent_request(message: Option<String>, channel: &str) -> Intent {
        Intent {
            control: None,
            receipt_rule: ReceiptRule::Exact,
            fence: crate::observations::Fence {
                unit: "unit".into(),
                launch: "launch".into(),
                session: Some("session".into()),
                unit_revision: 1,
                revision: 0,
            },
            channel: channel.into(),
            source: Some(Source {
                path: "/fixture/transcript".into(),
                device: 1,
                inode: 2,
                offset: 100,
            }),
            process: storage::LaunchRoot {
                launch_id: "launch".into(),
                unit_id: "unit".into(),
                pid: 42,
                native_start: "ticks:7".into(),
                boot_id: "fixture".into(),
                uid: 1000,
                gid: 1000,
                capabilities: None,
                oneshot: false,
                read_only: false,
                created_at: 1000,
            },
            pane: "%1".into(),
            socket: "fixture".into(),
            runtime: "fixture".into(),
            message,
            native_text: None,
            attachments: vec![],
        }
    }
    fn begin(
        db: &mut Connection,
        message: Option<String>,
        channel: &str,
    ) -> Result<Option<Attempt>> {
        match apply(
            db,
            Request::Intent(Box::new(intent_request(message, channel))),
            1000,
        )? {
            Reply::Attempt(attempt) => {
                if let Some(attempt) = &attempt
                    && attempt.input_stage == Some(InputStage::Reserved)
                {
                    paste(db, attempt)?;
                }
                Ok(attempt.map(|mut attempt| {
                    if attempt.input_stage.is_some() {
                        attempt.input_stage = Some(InputStage::PasteRequested);
                    }
                    *attempt
                }))
            }
            _ => Err(Error::NotFound),
        }
    }
    fn paste(db: &mut Connection, attempt: &Attempt) -> Result<()> {
        if !db.query_row("SELECT EXISTS(SELECT 1 FROM launch_roots)", [], |row| {
            row.get::<_, bool>(0)
        })? {
            own_input(db)?;
        }
        assert!(matches!(
            apply(db, Request::PasteIntent(attempt.id.clone()), 1000)?,
            Reply::Updated(true)
        ));
        Ok(())
    }
    fn submit(db: &mut Connection, attempt: &Attempt) -> Result<()> {
        let saved: String = db.query_row(
            "SELECT payload FROM delivery_attempts WHERE id=?1",
            [&attempt.id],
            |row| row.get(0),
        )?;
        if serde_json::from_str::<Attempt>(&saved)?.input_stage == Some(InputStage::Reserved) {
            paste(db, attempt)?;
        }
        if !db.query_row("SELECT EXISTS(SELECT 1 FROM launch_roots)", [], |row| {
            row.get::<_, bool>(0)
        })? {
            own_input(db)?;
        }
        assert!(matches!(
            apply(db, Request::SubmitIntent(attempt.id.clone()), 1000)?,
            Reply::Updated(true)
        ));
        Ok(())
    }
    fn expire_receipt(db: &mut Connection, attempt: &Attempt) -> Result<()> {
        apply(
            db,
            Request::InputUncertain {
                attempt: attempt.id.clone(),
                reason: "Native receipt observation deadline expired".into(),
            },
            1005,
        )?;
        Ok(())
    }
    fn evidence(attempt: &Attempt) -> Evidence {
        Evidence {
            attempt: attempt.id.clone(),
            unit: "unit".into(),
            launch: "launch".into(),
            session: "session".into(),
            source: Some(Source {
                path: "/fixture/transcript".into(),
                device: 1,
                inode: 2,
                offset: 100,
            }),
            native_id: format!("native-{}", attempt.id),
            ts: attempt.created_at as f64,
            text: attempt.text.clone(),
            native_body: None,
            user: true,
            token: None,
        }
    }
    fn confirmed(db: &mut Connection, evidence: Evidence) -> Result<bool> {
        match apply(db, Request::Confirm(Box::new(evidence)), 1001)? {
            Reply::Updated(changed) => Ok(changed),
            _ => Err(Error::NotFound),
        }
    }
    #[test]
    fn legacy_clear_keeps_unversioned_pending_input_unassigned() -> Result<()> {
        let mut db = database()?;
        let id = enqueue(&mut db, "legacy ambiguous input")?;
        db.execute("UPDATE delivery_queues SET payload=json_remove(payload,'$.messages[0].conversation_revision')", [])?;
        db.execute(
            "INSERT INTO unit_session_bindings VALUES('launch','session','\"ClearingHook\"')",
            [],
        )?;
        db.execute_batch(crate::units::store::SCHEMA)?;
        assert_eq!(crate::units::conversation::revision(&db, "unit")?, 1);
        assert!(begin(&mut db, Some(id), "terminal")?.is_none());
        assert!(attempts(&db, "unit")?.is_empty());
        let saved = queue(&db, "unit")?;
        assert_eq!(saved.messages[0].conversation_revision, None);
        assert_eq!(saved.messages[0].status, "pending");
        assert_eq!(
            saved.messages[0].error.as_ref().map(|value| &value["code"]),
            Some(&json!("busy"))
        );
        let tx = db.transaction()?;
        bind_queue_generation(&tx, "unit", 1, false, 1001)?;
        tx.commit()?;
        assert_eq!(queue(&db, "unit")?.messages[0].conversation_revision, None);
        Ok(())
    }

    #[test]
    fn conversation_replacement_refuses_old_acceptance_and_old_pending_input() -> Result<()> {
        let mut db = database()?;
        let id = enqueue(&mut db, "previous conversation input")?;
        db.execute(
            "INSERT INTO unit_conversation_generations VALUES('unit',1)",
            [],
        )?;
        assert!(begin(&mut db, Some(id.clone()), "terminal")?.is_none());
        assert!(attempts(&db, "unit")?.is_empty());
        assert!(matches!(
            mutate(
                &mut db,
                Action::Send {
                    unit: "unit".into(),
                    launch: Some("launch".into()),
                    conversation_revision: Some(0),
                    text: "captured prior draft".into(),
                    attachments: vec![],
                    draft: false
                },
                false
            ),
            Err(Error::DeliveryCode("busy"))
        ));
        let saved = queue(&db, "unit")?;
        assert_eq!(saved.messages.len(), 1);
        assert_eq!(saved.messages[0].id, id);
        assert_eq!(saved.messages[0].status, "pending");
        assert_eq!(saved.messages[0].conversation_revision, Some(0));
        Ok(())
    }

    #[test]
    fn old_unbound_attempt_cannot_acquire_a_new_conversation_source() -> Result<()> {
        let mut db = database()?;
        db.execute("INSERT INTO unit_fresh_launches VALUES('launch')", [])?;
        db.execute("INSERT INTO unit_jobs VALUES('start','unit','start','launch','{\"launch\":{\"mode\":\"tui\"}}','finished')", [])?;
        db.execute("UPDATE units SET session_id=NULL", [])?;
        db.execute("UPDATE runtime_observations SET session=NULL,data='{\"first_input_ready\":true,\"complete\":false}'", [])?;
        let message = enqueue(&mut db, "original unknown input")?;
        let mut intent = intent_request(Some(message.clone()), "terminal");
        intent.fence.session = None;
        intent.source = None;
        let Reply::Attempt(Some(original)) = super::intent(&mut db, intent, 1000)? else {
            return Err(Error::NotFound);
        };
        paste(&mut db, &original)?;
        expire_receipt(&mut db, &original)?;
        db.execute(
            "INSERT INTO unit_conversation_generations VALUES('unit',1)",
            [],
        )?;
        db.execute("UPDATE units SET session_id='replacement'", [])?;
        bind_first_input(
            &db,
            &original.process,
            "fixture",
            "%1",
            "replacement",
            &crate::units::SessionEvidence::StartingTranscript {
                path: "/fixture/replacement".into(),
                device: 1,
                inode: 3,
            },
        )?;
        let retained = attempts(&db, "unit")?.remove(0);
        assert!(retained.fence.session.is_none());
        assert!(retained.source.is_none());
        assert_eq!(queue(&db, "unit")?.messages[0].id, message);
        assert_eq!(queue(&db, "unit")?.messages[0].status, "delivery_unknown");
        Ok(())
    }

    #[test]
    fn current_conversation_input_preserves_and_bypasses_known_older_rows() -> Result<()> {
        let mut db = database()?;
        let unknown = enqueue(&mut db, "previous unknown")?;
        let original = begin(&mut db, Some(unknown.clone()), "terminal")?.ok_or(Error::NotFound)?;
        expire_receipt(&mut db, &original)?;
        let pending = enqueue(&mut db, "previous pending")?;
        let before = queue(&db, "unit")?;
        db.execute(
            "INSERT INTO unit_conversation_generations VALUES('unit',1)",
            [],
        )?;
        let current = enqueue(&mut db, "current input")?;
        let attempt = begin(&mut db, Some(current.clone()), "terminal")?.ok_or(Error::NotFound)?;
        assert_eq!(serde_json::to_value(&attempt)?["conversation_revision"], 1);
        let after = queue(&db, "unit")?;
        assert_eq!(
            serde_json::to_value(&before.messages)?,
            serde_json::to_value(&after.messages[..2])?
        );
        assert_eq!(after.messages[0].id, unknown);
        assert_eq!(after.messages[1].id, pending);
        assert_eq!(after.messages[2].id, current);
        assert_eq!(after.messages[2].status, "delivering");
        submit(&mut db, &attempt)?;
        assert!(!confirmed(&mut db, evidence(&original))?);
        assert!(confirmed(&mut db, evidence(&attempt))?);
        Ok(())
    }

    #[test]
    fn display_equivalent_whitespace_is_not_a_native_receipt() -> Result<()> {
        let original = " \u{a0}alpha beta\t\n";
        for text in [
            "alphabeta",
            "  alpha beta\t\n",
            " \u{a0}alpha beta \n",
            " \u{a0}alpha beta\t",
            original,
        ] {
            let mut db = database()?;
            let id = enqueue(&mut db, original)?;
            let attempt = begin(&mut db, Some(id), "terminal")?.ok_or(Error::NotFound)?;
            submit(&mut db, &attempt)?;
            let mut observed = evidence(&attempt);
            observed.text = text.into();
            assert_eq!(confirmed(&mut db, observed)?, text == original);
            assert_eq!(
                queue(&db, "unit")?.messages[0].status,
                if text == original {
                    "delivered"
                } else {
                    "delivery_unknown"
                }
            );
            assert!(!confirmed(&mut db, evidence(&attempt))?);
            assert_eq!(queue(&db, "unit")?.messages[0].text, original);
        }
        Ok(())
    }

    #[test]
    fn future_unknown_ownership_blocks_current_input() -> Result<()> {
        let mut db = database()?;
        enqueue(&mut db, "future unknown")?;
        let mut retained = queue(&db, "unit")?;
        retained.messages[0].conversation_revision = Some(1);
        retained.messages[0].status = "delivery_unknown".into();
        let tx = db.transaction()?;
        save_queue(&tx, &mut retained, 1000)?;
        tx.commit()?;
        let current = enqueue(&mut db, "current input")?;
        assert!(begin(&mut db, Some(current), "terminal")?.is_none());
        let saved = queue(&db, "unit")?;
        assert_eq!(saved.messages[0].conversation_revision, Some(1));
        assert_eq!(saved.messages[0].status, "delivery_unknown");
        assert_eq!(saved.messages[1].status, "pending");
        assert!(attempts(&db, "unit")?.is_empty());
        Ok(())
    }

    #[test]
    fn input_steps_follow_first_binding_and_refuse_replacement_or_supersession() -> Result<()> {
        let mut db = database()?;
        db.execute("INSERT INTO unit_fresh_launches VALUES('launch')", [])?;
        db.execute("INSERT INTO unit_jobs VALUES('start','unit','start','launch','{\"launch\":{\"mode\":\"tui\"}}','finished')", [])?;
        db.execute("UPDATE units SET session_id=NULL,spec='{\"runtime\":\"fixture\",\"socket\":\"fixture\"}'", [])?;
        db.execute("INSERT INTO launch_roots VALUES('launch','unit',42,'ticks:7','fixture',1000,1000,'[null,false,false]',1000)", [])?;
        db.execute("UPDATE unit_launches SET root_launch='launch'", [])?;
        db.execute("UPDATE runtime_observations SET session=NULL,data='{\"first_input_ready\":true,\"complete\":false}'", [])?;
        let message = enqueue(&mut db, "input spanning native first binding")?;
        let mut intent = intent_request(Some(message.clone()), "terminal");
        intent.fence.session = None;
        intent.source = None;
        let Reply::Attempt(Some(attempt)) = super::intent(&mut db, intent, 1000)? else {
            return Err(Error::NotFound);
        };
        paste(&mut db, &attempt)?;
        let active = |db: &Connection| -> Result<Option<Attempt>> {
            match input_attempt(db, &attempt.id)? {
                Reply::Attempt(attempt) => Ok(attempt.map(|attempt| *attempt)),
                _ => Err(Error::NotFound),
            }
        };
        assert!(active(&db)?.is_some());
        bind_first_input(
            &db,
            &attempt.process,
            "fixture",
            "%1",
            "session",
            &crate::units::SessionEvidence::StartingTranscript {
                path: "/fixture/transcript".into(),
                device: 1,
                inode: 2,
            },
        )?;
        db.execute(
            "UPDATE units SET session_id='session',revision=revision+1",
            [],
        )?;
        let bound = active(&db)?.ok_or(Error::NotFound)?;
        assert_eq!(bound.conversation_revision, Some(0));
        assert_eq!(bound.fence.session.as_deref(), Some("session"));
        assert!(bound.first_input && bound.source.is_some());
        let observed: Option<String> =
            db.query_row("SELECT session FROM runtime_observations", [], |row| {
                row.get(0)
            })?;
        assert!(observed.is_none());
        for (change, restore) in [
            (
                "UPDATE units SET diagnostic='Terminal launch evidence unavailable'",
                "UPDATE units SET diagnostic=NULL",
            ),
            (
                "UPDATE launch_roots SET native_start='ticks:8'",
                "UPDATE launch_roots SET native_start='ticks:7'",
            ),
            ("UPDATE units SET pane='%2'", "UPDATE units SET pane='%1'"),
            (
                "UPDATE units SET phase='stopped'",
                "UPDATE units SET phase='live'",
            ),
            (
                "UPDATE meta SET policy_revision=1",
                "UPDATE meta SET policy_revision=0",
            ),
        ] {
            db.execute(change, [])?;
            assert!(active(&db)?.is_none(), "{change}");
            db.execute(restore, [])?;
            assert!(active(&db)?.is_some());
        }
        db.execute("UPDATE delivery_input_tokens SET token='later-input'", [])?;
        assert!(active(&db)?.is_none());
        db.execute("UPDATE delivery_input_tokens SET token=?1", [&attempt.id])?;
        db.execute(
            "INSERT INTO unit_conversation_generations VALUES('unit',1)",
            [],
        )?;
        assert!(active(&db)?.is_none());
        assert_eq!(queue(&db, "unit")?.messages[0].id, message);
        expire_receipt(&mut db, &attempt)?;
        assert_eq!(queue(&db, "unit")?.messages[0].status, "delivery_unknown");
        Ok(())
    }

    #[test]
    fn later_conversation_cannot_confirm_an_old_unsealed_receipt() -> Result<()> {
        let mut db = database()?;
        let message = enqueue(&mut db, "same text")?;
        let attempt = begin(&mut db, Some(message), "terminal")?.ok_or(Error::NotFound)?;
        expire_receipt(&mut db, &attempt)?;
        db.execute(
            "INSERT INTO unit_conversation_generations VALUES('unit',2)",
            [],
        )?;
        assert!(!confirmed(&mut db, evidence(&attempt))?);
        assert_eq!(queue(&db, "unit")?.messages[0].status, "delivery_unknown");
        Ok(())
    }

    #[test]
    fn cancelling_pending_input_updates_the_original_operation() -> Result<()> {
        let mut db = database()?;
        let id = enqueue(&mut db, "cancelled input")?;
        let before = queue(&db, "unit")?;
        let operation = before.messages[0].operation.clone();
        mutate(
            &mut db,
            Action::Cancel {
                unit: "unit".into(),
                revision: before.revision,
                id: id.clone(),
            },
            false,
        )?;
        assert!(queue(&db, "unit")?.messages.is_empty());
        let (phase, result): (String, String) = db.query_row(
            "SELECT phase,result FROM operations WHERE id=?1",
            [&operation],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let result: Value = serde_json::from_str(&result)?;
        assert_eq!(phase, "cancelled");
        assert_eq!(result["message_id"], id);
        assert_eq!(result["result"], "cancelled");
        assert_eq!(result["status"], "cancelled");
        assert!(attempts(&db, "unit")?.is_empty());
        Ok(())
    }
    #[test]
    fn active_receipt_grace_confirms_without_unknown_and_stays_unsettled() -> Result<()> {
        for channel in ["terminal", "tick"] {
            let mut db = database()?;
            own_input(&db)?;
            let id = enqueue(&mut db, "input awaiting native receipt")?;
            let Reply::Attempt(Some(attempt)) =
                super::intent(&mut db, intent_request(Some(id.clone()), channel), 1000)?
            else {
                return Err(Error::NotFound);
            };
            paste(&mut db, &attempt)?;
            submit(&mut db, &attempt)?;
            assert_eq!(queue(&db, "unit")?.messages[0].status, "delivering");
            assert!(crate::units::move_hooks::unsettled_delivery(&db, "unit")?);
            assert!(begin(&mut db, Some(id), channel)?.is_none());
            assert!(matches!(
                apply(
                    &mut db,
                    Request::NoInputEffect {
                        attempt: attempt.id.clone(),
                        reason: "not proof".into()
                    },
                    1001
                )?,
                Reply::Updated(false)
            ));
            apply(
                &mut db,
                Request::ReceiptIssue {
                    attempt: attempt.id.clone(),
                    reason: "partial native record".into(),
                    terminal: false,
                },
                1002,
            )?;
            assert_eq!(queue(&db, "unit")?.messages[0].status, "delivering");
            assert!(confirmed(&mut db, evidence(&attempt))?);
            assert_eq!(queue(&db, "unit")?.messages[0].status, "delivered");
            assert!(!crate::units::move_hooks::unsettled_delivery(&db, "unit")?);
            assert!(matches!(
                apply(
                    &mut db,
                    Request::InputUncertain {
                        attempt: attempt.id.clone(),
                        reason: "deadline".into()
                    },
                    1005
                )?,
                Reply::Updated(false)
            ));
            assert_eq!(queue(&db, "unit")?.messages[0].status, "delivered");
        }
        Ok(())
    }

    #[test]
    fn receipt_grace_expiry_and_restart_never_release_attempted_input() -> Result<()> {
        for end in ["deadline", "restart", "paste_restart"] {
            let mut db = database()?;
            own_input(&db)?;
            let id = enqueue(&mut db, "input awaiting native receipt")?;
            let Reply::Attempt(Some(attempt)) =
                super::intent(&mut db, intent_request(Some(id.clone()), "terminal"), 1000)?
            else {
                return Err(Error::NotFound);
            };
            paste(&mut db, &attempt)?;
            if end != "paste_restart" {
                submit(&mut db, &attempt)?;
            }
            assert_eq!(queue(&db, "unit")?.messages[0].status, "delivering");
            if end == "deadline" {
                apply(
                    &mut db,
                    Request::InputUncertain {
                        attempt: attempt.id.clone(),
                        reason: "deadline".into(),
                    },
                    1005,
                )?;
            } else {
                reservation::recover(&mut db, 1001)?;
            }
            let saved = queue(&db, "unit")?;
            assert_eq!(saved.messages[0].status, "delivery_unknown");
            assert!(saved.messages[0].error.is_some());
            reservation::recover(&mut db, 1006)?;
            assert_eq!(
                serde_json::to_value(queue(&db, "unit")?)?,
                serde_json::to_value(saved)?
            );
            assert!(begin(&mut db, Some(id), "terminal")?.is_none());
            assert_eq!(attempts(&db, "unit")?.len(), 1);
            assert_eq!(
                confirmed(&mut db, evidence(&attempt))?,
                end != "paste_restart"
            );
        }
        Ok(())
    }

    #[test]
    fn terminal_receipt_failure_ends_grace_immediately() -> Result<()> {
        let mut db = database()?;
        own_input(&db)?;
        let id = enqueue(&mut db, "input awaiting native receipt")?;
        let Reply::Attempt(Some(attempt)) =
            super::intent(&mut db, intent_request(Some(id), "terminal"), 1000)?
        else {
            return Err(Error::NotFound);
        };
        paste(&mut db, &attempt)?;
        submit(&mut db, &attempt)?;
        apply(
            &mut db,
            Request::ReceiptIssue {
                attempt: attempt.id.clone(),
                reason: "unrelated native input".into(),
                terminal: true,
            },
            1001,
        )?;
        let saved = queue(&db, "unit")?;
        assert_eq!(saved.messages[0].status, "delivery_unknown");
        assert_eq!(
            saved.messages[0]
                .error
                .as_ref()
                .map(|value| &value["message"]),
            Some(&json!("unrelated native input"))
        );
        assert!(!confirmed(&mut db, evidence(&attempt))?);
        Ok(())
    }

    #[test]
    fn unversioned_pending_input_reserves_and_pastes_in_the_original_conversation() -> Result<()> {
        for expected in [None, Some("session")] {
            let mut db = database()?;
            own_input(&db)?;
            db.execute("INSERT INTO unit_fresh_launches VALUES('launch')", [])?;
            db.execute("INSERT INTO unit_jobs VALUES('start','unit','start','launch','{\"launch\":{\"mode\":\"tui\"}}','finished')", [])?;
            db.execute("UPDATE units SET session_id=?1", [expected])?;
            db.execute("UPDATE runtime_observations SET session=?1,data='{\"first_input_ready\":true,\"complete\":false}'", [expected])?;
            crate::units::conversation::initialize(&db, "launch", 0, None)?;
            let id = enqueue(&mut db, "original unversioned input")?;
            db.execute("UPDATE delivery_queues SET payload=json_remove(payload,'$.messages[0].conversation_revision')", [])?;
            let original = queue(&db, "unit")?.messages.remove(0);
            let mut request = intent_request(Some(id.clone()), "terminal");
            request.fence.session = expected.map(String::from);
            request.source = None;
            let Reply::Attempt(Some(attempt)) = super::intent(&mut db, request, 1000)? else {
                return Err(Error::NotFound);
            };
            assert_eq!(attempt.input_stage, Some(InputStage::Reserved));
            assert!(matches!(
                apply(&mut db, Request::PasteIntent(attempt.id.clone()), 1001)?,
                Reply::Updated(true)
            ));
            let row = queue(&db, "unit")?.messages.remove(0);
            assert_eq!(row.id, id);
            assert_eq!(row.operation, original.operation);
            assert_eq!(row.text, original.text);
            assert_eq!(row.conversation_revision, Some(0));
            assert_eq!(row.status, "delivering");
            assert!(matches!(
                apply(&mut db, Request::PasteIntent(attempt.id), 1002)?,
                Reply::Updated(false)
            ));
        }
        Ok(())
    }

    #[test]
    fn unversioned_reserved_input_recovers_without_reassigning_a_changed_conversation() -> Result<()>
    {
        for revision in [0, 1] {
            let mut db = database()?;
            own_input(&db)?;
            let id = enqueue(&mut db, "original reserved input")?;
            let original = queue(&db, "unit")?.messages.remove(0);
            let Reply::Attempt(Some(attempt)) =
                super::intent(&mut db, intent_request(Some(id.clone()), "terminal"), 1000)?
            else {
                return Err(Error::NotFound);
            };
            db.execute("UPDATE delivery_queues SET payload=json_remove(payload,'$.messages[0].conversation_revision')", [])?;
            db.execute("UPDATE delivery_attempts SET payload=json_set(payload,'$.receipt_closed',json('true'),'$.receipt_diagnostic','Paste intent refused changed input ownership; native receipt attribution is closed') WHERE id=?1", [&attempt.id])?;
            db.execute(
                "INSERT INTO unit_conversation_generations VALUES('unit',?1)",
                [revision],
            )?;
            reservation::recover(&mut db, 1001)?;
            let row = queue(&db, "unit")?.messages.remove(0);
            assert_eq!(row.status, "pending");
            assert_eq!(row.id, id);
            assert_eq!(row.operation, original.operation);
            assert_eq!(row.text, original.text);
            assert_eq!(
                row.error.ok_or(Error::NotFound)?["details"]["input_outcome"],
                "not_attempted"
            );
            assert!(attempts(&db, "unit")?.is_empty());
            assert!(matches!(
                apply(&mut db, Request::PasteIntent(attempt.id), 1002)?,
                Reply::Updated(false)
            ));
            let next = begin(&mut db, Some(id), "terminal")?;
            if revision == 0 {
                let next = next.ok_or(Error::NotFound)?;
                submit(&mut db, &next)?;
                assert!(confirmed(&mut db, evidence(&next))?);
            } else {
                assert!(next.is_none());
                assert_ne!(
                    queue(&db, "unit")?.messages[0].conversation_revision,
                    Some(1)
                );
            }
        }
        Ok(())
    }

    #[test]
    fn no_effect_recovery_reuses_the_original_row_without_erasing_native_facts() -> Result<()> {
        for native_history in [false, true] {
            let mut db = database()?;
            own_input(&db)?;
            let id = enqueue(&mut db, "one original accepted input")?;
            let original = queue(&db, "unit")?.messages.remove(0);
            let Reply::Attempt(Some(attempt)) =
                super::intent(&mut db, intent_request(Some(id.clone()), "terminal"), 1000)?
            else {
                return Err(Error::NotFound);
            };
            if native_history {
                crate::units::conversation::record_input(&db, "launch")?;
                crate::units::conversation::record_history(&db, "launch")?;
                crate::units::conversation::record_source(&db, "launch")?;
            }
            let before = crate::units::conversation::read(&db, "unit", "launch")?;
            reservation::recover(&mut db, 1001)?;
            let after = crate::units::conversation::read(&db, "unit", "launch")?;
            assert_eq!(
                (
                    before.input_seen,
                    before.history_seen,
                    before.transcript_bound
                ),
                (after.input_seen, after.history_seen, after.transcript_bound)
            );
            let row = queue(&db, "unit")?.messages.remove(0);
            assert_eq!(row.id, original.id);
            assert_eq!(row.operation, original.operation);
            assert_eq!(row.text, original.text);
            assert_eq!(row.conversation_revision, original.conversation_revision);
            assert_eq!(row.status, "pending");
            assert_eq!(
                row.error.ok_or(Error::NotFound)?["details"]["input_outcome"],
                "not_attempted"
            );
            assert!(attempts(&db, "unit")?.is_empty());
            assert!(matches!(
                apply(&mut db, Request::PasteIntent(attempt.id.clone()), 1001)?,
                Reply::Updated(false)
            ));
            assert!(matches!(
                apply(
                    &mut db,
                    Request::NoInputEffect {
                        attempt: attempt.id,
                        reason: "repeat".into()
                    },
                    1001
                )?,
                Reply::Updated(false)
            ));
            let next = begin(&mut db, Some(id), "terminal")?.ok_or(Error::NotFound)?;
            assert_ne!(next.input_stage, Some(InputStage::Reserved));
            submit(&mut db, &next)?;
            assert!(confirmed(&mut db, evidence(&next))?);
            assert_eq!(
                queue(&db, "unit")?.messages[0].native_event_id,
                Some(format!("native-{}", next.id))
            );
        }
        Ok(())
    }

    #[test]
    fn paste_request_and_legacy_unknown_never_recover_as_not_attempted() -> Result<()> {
        for channel in ["terminal", "tick", "draft"] {
            for legacy in [false, true] {
                let mut db = database()?;
                let id = enqueue(&mut db, "uncertain native input")?;
                let attempt = begin(&mut db, Some(id), channel)?.ok_or(Error::NotFound)?;
                if legacy {
                    db.execute("UPDATE delivery_attempts SET payload=json_remove(payload,'$.input_stage') WHERE id=?1",[&attempt.id])?;
                }
                assert!(matches!(
                    apply(
                        &mut db,
                        Request::NoInputEffect {
                            attempt: attempt.id.clone(),
                            reason: "transport failed".into()
                        },
                        1001
                    )?,
                    Reply::Updated(false)
                ));
                reservation::recover(&mut db, 1002)?;
                assert_eq!(queue(&db, "unit")?.messages[0].status, "delivery_unknown");
                assert_eq!(attempts(&db, "unit")?.len(), 1);
                assert!(begin(&mut db, attempt.message.clone(), channel)?.is_none());
            }
        }
        Ok(())
    }

    #[test]
    fn reserved_paste_requires_the_original_authority_and_one_transition() -> Result<()> {
        for invalidation in [
            "none", "root", "token", "policy", "revision", "session", "closed",
        ] {
            let mut db = database()?;
            own_input(&db)?;
            let id = enqueue(&mut db, "reserved input")?;
            let Reply::Attempt(Some(attempt)) =
                super::intent(&mut db, intent_request(Some(id), "terminal"), 1000)?
            else {
                return Err(Error::NotFound);
            };
            match invalidation {
                "root" => {
                    db.execute("UPDATE launch_roots SET native_start='ticks:9'", [])?;
                }
                "token" => {
                    db.execute("UPDATE delivery_input_tokens SET token='later-owner'", [])?;
                }
                "policy" => {
                    db.execute("UPDATE meta SET policy_revision=1", [])?;
                }
                "revision" => {
                    db.execute(
                        "INSERT INTO unit_conversation_generations VALUES('unit',1)",
                        [],
                    )?;
                }
                "session" => {
                    db.execute("UPDATE units SET session_id='other-session'", [])?;
                }
                "closed" => {
                    db.execute("UPDATE units SET closed=1001", [])?;
                }
                _ => {}
            }
            assert!(
                matches!(apply(&mut db,Request::PasteIntent(attempt.id.clone()),1001)?,Reply::Updated(changed) if changed==(invalidation=="none"))
            );
            assert!(matches!(
                apply(&mut db, Request::PasteIntent(attempt.id), 1001)?,
                Reply::Updated(false)
            ));
        }
        Ok(())
    }
    #[test]
    fn edited_input_recovery_preserves_operation_and_rejects_wrong_association() -> Result<()> {
        for wrong in [false, true] {
            let mut db = database()?;
            own_input(&db)?;
            let id = enqueue(&mut db, "original body")?;
            let original = queue(&db, "unit")?;
            let operation = original.messages[0].operation.clone();
            mutate(
                &mut db,
                Action::Edit {
                    unit: "unit".into(),
                    revision: original.revision,
                    id: id.clone(),
                    text: "edited body".into(),
                },
                false,
            )?;
            let Reply::Attempt(Some(attempt)) =
                super::intent(&mut db, intent_request(Some(id.clone()), "terminal"), 1000)?
            else {
                return Err(Error::NotFound);
            };
            if wrong {
                db.execute("UPDATE operations SET result=json_set(result,'$.message_id','different-message') WHERE id=?1",[&operation])?;
            }
            assert!(
                matches!(apply(&mut db,Request::NoInputEffect{attempt:attempt.id.clone(),reason:"not ready".into()},1001)?,Reply::Updated(value) if value!=wrong)
            );
            if wrong {
                assert_eq!(queue(&db, "unit")?.messages[0].status, "delivering");
                continue;
            }
            reservation::recover(&mut db, 1002)?;
            let row = queue(&db, "unit")?.messages.remove(0);
            assert_eq!(row.id, id);
            assert_eq!(row.operation, operation);
            assert_eq!(row.text, "edited body");
            assert_eq!(row.status, "pending");
            let next = begin(&mut db, Some(id), "terminal")?.ok_or(Error::NotFound)?;
            assert_eq!(next.text, "edited body");
            submit(&mut db, &next)?;
            assert!(confirmed(&mut db, evidence(&next))?);
        }
        Ok(())
    }
    #[test]
    fn first_input_reservation_does_not_claim_an_external_effect() -> Result<()> {
        for expected in [None, Some("session")] {
            let mut db = database()?;
            own_input(&db)?;
            db.execute("INSERT INTO unit_fresh_launches VALUES('launch')", [])?;
            db.execute("INSERT INTO unit_jobs VALUES('start','unit','start','launch','{\"launch\":{\"mode\":\"tui\"}}','finished')", [])?;
            db.execute("UPDATE units SET session_id=?1", [expected])?;
            db.execute("UPDATE runtime_observations SET session=?1,data='{\"first_input_ready\":true,\"complete\":false}'", [expected])?;
            crate::units::conversation::initialize(&db, "launch", 0, None)?;
            let id = enqueue(&mut db, "same accepted first input")?;
            let original = queue(&db, "unit")?.messages.remove(0);
            let operation: String = db.query_row(
                "SELECT phase || ':' || outcome || ':' || result FROM operations WHERE id=?1",
                [&original.operation],
                |row| row.get(0),
            )?;
            let mut intent = intent_request(Some(id.clone()), "terminal");
            intent.fence.session = expected.map(String::from);
            intent.source = None;
            let Reply::Attempt(Some(attempt)) = super::intent(&mut db, intent.clone(), 1000)?
            else {
                return Err(Error::NotFound);
            };
            let state = crate::units::conversation::read(&db, "unit", "launch")?;
            assert!(!state.input_seen && state.first_input());
            let row = queue(&db, "unit")?.messages.remove(0);
            assert_eq!(row.id, id);
            assert_eq!(row.operation, original.operation);
            assert_eq!(row.text, original.text);
            assert_eq!(row.status, "delivering");
            assert_eq!(
                operation,
                db.query_row(
                    "SELECT phase || ':' || outcome || ':' || result FROM operations WHERE id=?1",
                    [&original.operation],
                    |row| row.get::<_, String>(0)
                )?
            );
            assert!(!confirmed(&mut db, evidence(&attempt))?);
            assert!(matches!(
                super::intent(&mut db, intent, 1000)?,
                Reply::Attempt(None)
            ));
        }
        Ok(())
    }
    #[test]
    fn first_input_requires_ready_launch_and_binds_only_observed_receipt() -> Result<()> {
        for (expected, old_event) in [
            (None, false),
            (None, true),
            (Some("session"), false),
            (Some("session"), true),
        ] {
            let mut db = database()?;
            db.execute("INSERT INTO unit_fresh_launches VALUES('launch')", [])?;
            db.execute("INSERT INTO unit_jobs VALUES('start','unit','start','launch','{\"launch\":{\"mode\":\"tui\"}}','finished')", [])?;
            db.execute("UPDATE units SET session_id=?1", [expected])?;
            db.execute(
                "UPDATE runtime_observations SET session=?1,data='{}'",
                [expected],
            )?;
            let message = enqueue(&mut db, "first exact input")?;
            let mut intent = intent_request(Some(message.clone()), "terminal");
            intent.fence.session = expected.map(String::from);
            intent.source = None;
            assert!(matches!(
                super::intent(&mut db, intent.clone(), 1000)?,
                Reply::Attempt(None)
            ));
            db.execute("UPDATE runtime_observations SET data='{\"first_input_ready\":true,\"complete\":false}'", [])?;
            let mut stale = intent.clone();
            stale.fence.launch = "stale-launch".into();
            assert!(matches!(
                super::intent(&mut db, stale, 1000),
                Err(Error::RevisionChanged)
            ));
            let Reply::Attempt(Some(attempt)) = super::intent(&mut db, intent.clone(), 1000)?
            else {
                return Err(Error::NotFound);
            };
            assert!(matches!(
                super::intent(&mut db, intent, 1000)?,
                Reply::Attempt(None)
            ));
            submit(&mut db, &attempt)?;
            assert_eq!(queue(&db, "unit")?.messages[0].status, "delivering");
            assert!(!confirmed(&mut db, evidence(&attempt))?);
            let binding = crate::units::SessionEvidence::StartingTranscript {
                path: "/fixture/transcript".into(),
                device: 1,
                inode: 2,
            };
            let mut stale_root = attempt.process.clone();
            stale_root.native_start = "ticks:8".into();
            bind_first_input(&db, &stale_root, "fixture", "%1", "session", &binding)?;
            let payload: String = db.query_row(
                "SELECT payload FROM delivery_attempts WHERE id=?1",
                [&attempt.id],
                |row| row.get(0),
            )?;
            assert_eq!(
                serde_json::from_str::<Attempt>(&payload)?
                    .fence
                    .session
                    .as_deref(),
                expected
            );
            if expected.is_some() {
                bind_first_input(
                    &db,
                    &attempt.process,
                    "fixture",
                    "%1",
                    "foreign-session",
                    &binding,
                )?;
                let unchanged: String = db.query_row(
                    "SELECT payload FROM delivery_attempts WHERE id=?1",
                    [&attempt.id],
                    |row| row.get(0),
                )?;
                let unchanged: Attempt = serde_json::from_str(&unchanged)?;
                assert!(unchanged.source.is_none());
                assert_eq!(unchanged.fence.session.as_deref(), expected);
            }
            bind_first_input(&db, &attempt.process, "fixture", "%1", "session", &binding)?;
            db.execute("UPDATE units SET session_id='session'", [])?;
            if old_event {
                let mut old = evidence(&attempt);
                old.ts = 998.0;
                assert!(!confirmed(&mut db, old)?);
                assert!(!confirmed(&mut db, evidence(&attempt))?);
                assert_eq!(queue(&db, "unit")?.messages[0].status, "delivery_unknown");
                continue;
            }
            let mut wrong = evidence(&attempt);
            if let Some(source) = wrong.source.as_mut() {
                source.inode = 3;
            }
            assert!(!confirmed(&mut db, wrong)?);
            assert!(confirmed(&mut db, evidence(&attempt))?);
            assert!(!confirmed(&mut db, evidence(&attempt))?);
            let queue = queue(&db, "unit")?;
            assert_eq!(queue.messages[0].status, "delivered");
            assert_eq!(queue.messages[0].session_id.as_deref(), Some("session"));
            bind_first_input(
                &db,
                &attempt.process,
                "fixture",
                "%1",
                "replacement",
                &binding,
            )?;
            let payload: String = db.query_row(
                "SELECT payload FROM delivery_attempts WHERE id=?1",
                [&attempt.id],
                |row| row.get(0),
            )?;
            assert_eq!(
                serde_json::from_str::<Attempt>(&payload)?
                    .fence
                    .session
                    .as_deref(),
                Some("session")
            );
        }
        Ok(())
    }
    #[test]
    fn stop_intent_survives_reopen_without_stdout_and_never_replays() -> Result<()> {
        let mut db = database()?;
        insert_decision(&db, "d-fixture")?;
        answer(&mut db, "d-fixture")?;
        let attempt = begin(&mut db, None, "Stop")?.ok_or(Error::NotFound)?;
        assert_eq!(
            attempt.text,
            "Answers arrived while you were working:\n[answer d-fixture] Q: Which? — A: verbatim\nanswer"
        );
        assert_eq!(decision(&db, "d-fixture")?.status, "delivery_unknown");
        for channel in ["Stop", "SessionStart", "terminal"] {
            assert!(begin(&mut db, None, channel)?.is_none());
        }
        db.execute_batch(SCHEMA)?;
        assert!(begin(&mut db, None, "Stop")?.is_none());
        assert!(!decision(&db, "d-fixture")?.delivered);
        assert!(confirmed(&mut db, evidence(&attempt))?);
        assert!(decision(&db, "d-fixture")?.delivered);
        assert!(begin(&mut db, None, "Stop")?.is_none());
        Ok(())
    }
    #[test]
    fn receipts_reject_partial_assistant_old_offset_wrong_identity_and_launch() -> Result<()> {
        for index in 0..8 {
            let mut db = database()?;
            let id = enqueue(&mut db, "whole message")?;
            let attempt = begin(&mut db, Some(id), "terminal")?.ok_or(Error::NotFound)?;
            submit(&mut db, &attempt)?;
            let mut cases = vec![];
            let mut value = evidence(&attempt);
            value.text = "whole".into();
            cases.push(value);
            let mut value = evidence(&attempt);
            value.user = false;
            cases.push(value);
            let mut value = evidence(&attempt);
            value.ts = 998.0;
            cases.push(value);
            let mut value = evidence(&attempt);
            value.launch = "new-launch".into();
            cases.push(value);
            let mut value = evidence(&attempt);
            value.session = "other-session".into();
            cases.push(value);
            let mut value = evidence(&attempt);
            if let Some(source) = value.source.as_mut() {
                source.offset = 99;
            }
            cases.push(value);
            let mut value = evidence(&attempt);
            if let Some(source) = value.source.as_mut() {
                source.inode = 3;
            }
            cases.push(value);
            let mut value = evidence(&attempt);
            value.source = None;
            cases.push(value);
            assert!(!confirmed(&mut db, cases.remove(index))?);
            let closes = matches!(index, 0 | 2);
            assert_eq!(confirmed(&mut db, evidence(&attempt))?, !closes);
            assert_eq!(
                queue(&db, "unit")?.messages[0].status,
                if closes {
                    "delivery_unknown"
                } else {
                    "delivered"
                }
            );
            assert!(!confirmed(&mut db, evidence(&attempt))?);
        }
        Ok(())
    }
    fn unsubmitted_native_attempt(db: &mut Connection, text: &str) -> Result<Attempt> {
        let message = enqueue(db, text)?;
        let mut intent = intent_request(Some(message), "terminal");
        intent.receipt_rule = ReceiptRule::NativeWhitespaceV1;
        match apply(db, Request::Intent(Box::new(intent)), 1000)? {
            Reply::Attempt(Some(mut attempt)) => {
                paste(db, &attempt)?;
                attempt.input_stage = Some(InputStage::PasteRequested);
                Ok(*attempt)
            }
            _ => Err(Error::NotFound),
        }
    }
    fn native_attempt(db: &mut Connection, text: &str) -> Result<Attempt> {
        if !db.query_row("SELECT EXISTS(SELECT 1 FROM launch_roots)", [], |row| {
            row.get::<_, bool>(0)
        })? {
            own_input(db)?;
        }
        let attempt = unsubmitted_native_attempt(db, text)?;
        assert!(matches!(
            apply(db, Request::SubmitIntent(attempt.id.clone()), 1000)?,
            Reply::Updated(true)
        ));
        Ok(attempt)
    }
    #[test]
    fn native_receipt_first_mismatch_closes_the_persisted_window() -> Result<()> {
        let mut db = database()?;
        let attempt = native_attempt(&mut db, "intended text")?;
        let mut first = evidence(&attempt);
        first.text = "different complete native input ".repeat(2048);
        first.native_id = "native-first".into();
        assert!(!confirmed(&mut db, first)?);
        db.execute_batch(SCHEMA)?;
        let mut later = evidence(&attempt);
        later.native_id = "native-later".into();
        later.source.as_mut().ok_or(Error::NotFound)?.offset = 200;
        assert!(!confirmed(&mut db, later)?);
        assert_eq!(queue(&db, "unit")?.messages[0].status, "delivery_unknown");
        Ok(())
    }
    #[test]
    fn native_receipt_before_submit_cannot_confirm_manual_input() -> Result<()> {
        for text in ["intended text", "intendedtext"] {
            let mut db = database()?;
            let attempt = unsubmitted_native_attempt(&mut db, "intended text")?;
            let mut native = evidence(&attempt);
            native.text = text.into();
            assert!(!confirmed(&mut db, native)?);
            apply(
                &mut db,
                Request::Supersede {
                    fence: attempt.fence.clone(),
                },
                1001,
            )?;
            db.execute_batch(SCHEMA)?;
            assert!(!confirmed(&mut db, evidence(&attempt))?);
            assert_eq!(queue(&db, "unit")?.messages[0].status, "delivery_unknown");
        }
        Ok(())
    }
    #[test]
    fn native_submit_intent_is_fenced_once_and_survives_reopen() -> Result<()> {
        for invalidation in [
            "none",
            "token",
            "policy",
            "generation",
            "root",
            "diagnostic",
        ] {
            let mut db = database()?;
            own_input(&db)?;
            let attempt = unsubmitted_native_attempt(&mut db, "owned native input")?;
            match invalidation {
                "token" => {
                    db.execute("UPDATE delivery_input_tokens SET token='newer-input'", [])?;
                }
                "policy" => {
                    db.execute("UPDATE meta SET policy_revision=1", [])?;
                }
                "generation" => {
                    db.execute(
                        "INSERT INTO unit_conversation_generations VALUES('unit',1)",
                        [],
                    )?;
                }
                "root" => {
                    db.execute("UPDATE launch_roots SET native_start='ticks:8'", [])?;
                }
                "diagnostic" => {
                    db.execute("UPDATE units SET diagnostic='unavailable proof'", [])?;
                }
                _ => {}
            }
            assert!(
                matches!(apply(&mut db, Request::SubmitIntent(attempt.id.clone()), 1000)?, Reply::Updated(changed) if changed == (invalidation == "none"))
            );
            assert!(matches!(
                apply(&mut db, Request::SubmitIntent(attempt.id.clone()), 1000)?,
                Reply::Updated(false)
            ));
            db.execute_batch(SCHEMA)?;
            assert_eq!(
                confirmed(&mut db, evidence(&attempt))?,
                invalidation == "none"
            );
        }
        Ok(())
    }
    #[test]
    fn native_hook_before_submit_closes_owner_without_restoring_effect_token() -> Result<()> {
        let mut db = database()?;
        own_input(&db)?;
        let attempt = unsubmitted_native_attempt(&mut db, "owned native input")?;
        apply(
            &mut db,
            Request::Supersede {
                fence: attempt.fence.clone(),
            },
            1000,
        )?;
        assert!(matches!(
            apply(&mut db, Request::SubmitIntent(attempt.id.clone()), 1000)?,
            Reply::Updated(false)
        ));
        assert!(!confirmed(&mut db, evidence(&attempt))?);
        db.execute_batch(SCHEMA)?;
        assert!(attempts(&db, "unit")?[0].receipt_closed);
        assert!(!attempts(&db, "unit")?[0].submit_intended);
        Ok(())
    }
    #[test]
    fn receipt_diagnostics_are_visible_idempotent_and_do_not_replay() -> Result<()> {
        let mut db = database()?;
        let attempt = native_attempt(&mut db, "original input")?;
        for index in 0..3 {
            let reply = apply(
                &mut db,
                Request::ReceiptIssue {
                    attempt: attempt.id.clone(),
                    reason: "Native receipt source is unavailable (PermissionDenied)".into(),
                    terminal: false,
                },
                1001,
            )?;
            assert!(matches!(reply, Reply::Updated(changed) if changed == (index == 0)));
        }
        assert_eq!(queue(&db, "unit")?.messages[0].status, "delivering");
        expire_receipt(&mut db, &attempt)?;
        let saved = queue(&db, "unit")?;
        assert_eq!(saved.messages[0].status, "delivery_unknown");
        assert_eq!(saved.messages[0].text, "original input");
        assert_eq!(
            saved.messages[0].error.as_ref().ok_or(Error::NotFound)?["message"],
            "Native receipt source is unavailable (PermissionDenied)"
        );
        assert!(begin(&mut db, attempt.message.clone(), "terminal")?.is_none());
        assert!(confirmed(&mut db, evidence(&attempt))?);
        assert!(queue(&db, "unit")?.messages[0].error.is_none());
        Ok(())
    }
    #[test]
    fn terminal_receipt_limit_stays_closed_across_schema_reopen() -> Result<()> {
        let mut db = database()?;
        let attempt = native_attempt(&mut db, "original input")?;
        apply(
            &mut db,
            Request::ReceiptIssue {
                attempt: attempt.id.clone(),
                reason: "Native receipt exceeds the 1024-record inspection limit".into(),
                terminal: true,
            },
            1001,
        )?;
        db.execute_batch(SCHEMA)?;
        assert!(!confirmed(&mut db, evidence(&attempt))?);
        assert!(matches!(
            apply(
                &mut db,
                Request::ReceiptIssue {
                    attempt: attempt.id.clone(),
                    reason: "later temporary error".into(),
                    terminal: false
                },
                1002
            )?,
            Reply::Updated(false)
        ));
        let saved = queue(&db, "unit")?;
        assert_eq!(saved.messages[0].status, "delivery_unknown");
        assert_eq!(
            saved.messages[0].error.as_ref().ok_or(Error::NotFound)?["details"]["receipt_closed"],
            true
        );
        Ok(())
    }
    #[test]
    fn existing_confirmed_queue_backfills_native_event_consumption() -> Result<()> {
        let mut db = database()?;
        let first = native_attempt(&mut db, "first input")?;
        let native = evidence(&first);
        let native_id = native.native_id.clone();
        assert!(confirmed(&mut db, native)?);
        db.execute("DELETE FROM delivery_native_receipts", [])?;
        db.execute_batch(SCHEMA)?;
        assert_eq!(
            db.query_row("SELECT count(*) FROM delivery_native_receipts", [], |row| {
                row.get::<_, i64>(0)
            })?,
            1
        );
        let second = native_attempt(&mut db, "firstinput")?;
        let mut reused = evidence(&second);
        reused.native_id = native_id;
        assert!(!confirmed(&mut db, reused)?);
        Ok(())
    }
    #[test]
    fn native_receipt_event_cannot_settle_two_equivalent_attempts() -> Result<()> {
        let mut db = database()?;
        let first = native_attempt(&mut db, "a b")?;
        let mut original = evidence(&first);
        original.native_id = "one-native-event".into();
        assert!(confirmed(&mut db, original)?);
        let second = native_attempt(&mut db, "ab")?;
        let mut duplicate = evidence(&second);
        duplicate.native_id = "one-native-event".into();
        duplicate.text = "a b".into();
        assert!(!confirmed(&mut db, duplicate)?);
        assert_eq!(queue(&db, "unit")?.messages[1].status, "delivery_unknown");
        Ok(())
    }
    #[test]
    fn native_receipt_own_submit_keeps_window_and_later_submit_closes_it() -> Result<()> {
        for submits in [1, 2] {
            let mut db = database()?;
            let attempt = native_attempt(&mut db, "owned input")?;
            for _ in 0..submits {
                apply(
                    &mut db,
                    Request::Supersede {
                        fence: attempt.fence.clone(),
                    },
                    1000,
                )?;
            }
            assert_eq!(confirmed(&mut db, evidence(&attempt))?, submits == 1);
        }
        Ok(())
    }

    #[test]
    fn newer_hook_context_closes_a_native_receipt_window() -> Result<()> {
        let mut db = database()?;
        let first = native_attempt(&mut db, "prior native input")?;
        insert_decision(&db, "d-new-context")?;
        answer(&mut db, "d-new-context")?;
        let second = begin(&mut db, None, "Stop")?.ok_or(Error::NotFound)?;
        assert_eq!(second.receipt_rule, ReceiptRule::Exact);
        assert!(!confirmed(&mut db, evidence(&first))?);
        assert!(confirmed(&mut db, evidence(&second))?);
        assert_eq!(queue(&db, "unit")?.messages[0].status, "delivery_unknown");
        Ok(())
    }
    fn exact_hook_attempt(db: &mut Connection, channel: &str) -> Result<Attempt> {
        insert_decision(db, "hook-receipt")?;
        answer(db, "hook-receipt")?;
        begin(db, None, channel)?.ok_or(Error::NotFound)
    }

    #[test]
    fn exact_terminal_receipt_requires_owner_even_after_submit_intent() -> Result<()> {
        for channel in ["terminal", "tick"] {
            let mut db = database()?;
            let id = enqueue(&mut db, "exact submitted input")?;
            let attempt = begin(&mut db, Some(id), channel)?.ok_or(Error::NotFound)?;
            submit(&mut db, &attempt)?;
            db.execute("DELETE FROM delivery_receipt_owners WHERE unit='unit'", [])?;
            db.execute_batch(SCHEMA)?;
            assert!(!confirmed(&mut db, evidence(&attempt))?);
            assert_eq!(queue(&db, "unit")?.messages[0].status, "delivery_unknown");
        }
        Ok(())
    }

    #[test]
    fn exact_hook_receipt_cannot_skip_an_intervening_native_user() -> Result<()> {
        for channel in ["Stop", "SessionStart"] {
            let mut db = database()?;
            let attempt = exact_hook_attempt(&mut db, channel)?;
            let mut other = evidence(&attempt);
            other.native_id = "manual-other".into();
            other.text = "other manual input".into();
            assert!(!confirmed(&mut db, other)?);
            db.execute_batch(SCHEMA)?;
            assert!(!confirmed(&mut db, evidence(&attempt))?);
            assert_eq!(decision(&db, "hook-receipt")?.status, "delivery_unknown");
        }
        Ok(())
    }

    #[test]
    fn exact_hook_receipt_requires_its_unsuperseded_owner() -> Result<()> {
        for channel in ["Stop", "SessionStart"] {
            for boundary in ["manual", "control", "legacy"] {
                let mut db = database()?;
                let attempt = exact_hook_attempt(&mut db, channel)?;
                match boundary {
                    "manual" => {
                        apply(
                            &mut db,
                            Request::Supersede {
                                fence: attempt.fence.clone(),
                            },
                            1000,
                        )?;
                    }
                    "control" => {
                        let tx = db.transaction()?;
                        close_receipt_owner(
                            &tx,
                            "unit",
                            "A native control closed receipt attribution",
                            1000,
                        )?;
                        tx.commit()?;
                    }
                    _ => {
                        db.execute("DELETE FROM delivery_receipt_owners WHERE unit='unit'", [])?;
                    }
                }
                db.execute_batch(SCHEMA)?;
                assert!(!confirmed(&mut db, evidence(&attempt))?);
                assert!(!decision(&db, "hook-receipt")?.delivered);
            }
        }
        Ok(())
    }

    #[test]
    fn legacy_terminal_without_submit_proof_cannot_claim_later_manual_input() -> Result<()> {
        for channel in ["terminal", "tick"] {
            let mut db = database()?;
            let id = enqueue(&mut db, "legacy exact input")?;
            let attempt = begin(&mut db, Some(id.clone()), channel)?.ok_or(Error::NotFound)?;
            let mut stored = serde_json::to_value(&attempt)?;
            let fields = stored.as_object_mut().ok_or(Error::NotFound)?;
            for field in [
                "receipt_rule",
                "submit_intended",
                "receipt_closed",
                "receipt_diagnostic",
            ] {
                fields.remove(field);
            }
            db.execute(
                "UPDATE delivery_attempts SET payload=?1 WHERE id=?2",
                params![stored.to_string(), attempt.id],
            )?;
            db.execute("DELETE FROM delivery_receipt_owners WHERE unit='unit'", [])?;
            db.execute_batch(SCHEMA)?;
            let restored = attempts(&db, "unit")?
                .into_iter()
                .find(|row| row.id == attempt.id)
                .ok_or(Error::NotFound)?;
            assert_eq!(restored.receipt_rule, ReceiptRule::Exact);
            assert!(!restored.submit_intended);
            let mut other = evidence(&attempt);
            other.native_id = "manual-other".into();
            other.text = "other manual input".into();
            assert!(!confirmed(&mut db, other)?);
            db.execute_batch(SCHEMA)?;
            let mut identical = evidence(&attempt);
            identical.native_id = "manual-identical".into();
            assert!(!confirmed(&mut db, identical)?);
            let after = queue(&db, "unit")?;
            assert_eq!(after.messages[0].id, id);
            assert_eq!(after.messages[0].text, "legacy exact input");
            assert_eq!(after.messages[0].status, "delivery_unknown");
            assert_eq!(
                db.query_row("SELECT count(*) FROM delivery_receipts", [], |row| row
                    .get::<_, i64>(0))?,
                0
            );
            assert_eq!(
                db.query_row("SELECT count(*) FROM delivery_native_receipts", [], |row| {
                    row.get::<_, i64>(0)
                })?,
                0
            );
            assert_eq!(
                db.query_row("SELECT count(*) FROM delivery_attempts", [], |row| row
                    .get::<_, i64>(0))?,
                1
            );
        }
        Ok(())
    }

    #[test]
    fn confirmed_legacy_receipt_survives_missing_submit_fields_and_reopen() -> Result<()> {
        let mut db = database()?;
        let attempt = native_attempt(&mut db, "confirmed legacy input")?;
        assert!(confirmed(&mut db, evidence(&attempt))?);
        let before = serde_json::to_value(queue(&db, "unit")?)?;
        let receipt: String = db.query_row(
            "SELECT native_id FROM delivery_native_receipts WHERE attempt=?1",
            [&attempt.id],
            |row| row.get(0),
        )?;
        db.execute("UPDATE delivery_attempts SET payload=json_remove(payload,'$.receipt_rule','$.submit_intended','$.receipt_closed','$.receipt_diagnostic') WHERE id=?1", [&attempt.id])?;
        db.execute_batch(SCHEMA)?;
        assert_eq!(serde_json::to_value(queue(&db, "unit")?)?, before);
        assert_eq!(
            db.query_row(
                "SELECT native_id FROM delivery_native_receipts WHERE attempt=?1",
                [&attempt.id],
                |row| row.get::<_, String>(0)
            )?,
            receipt
        );
        assert!(!confirmed(&mut db, evidence(&attempt))?);
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM delivery_native_receipts WHERE attempt=?1",
                [&attempt.id],
                |row| row.get::<_, i64>(0)
            )?,
            1
        );
        Ok(())
    }

    #[test]
    fn legacy_receipt_without_rule_stays_exact_after_schema_reopen() -> Result<()> {
        for text in ["exact input", "  exact\tinput  "] {
            let mut db = database()?;
            let id = enqueue(&mut db, "  exact\tinput  ")?;
            let attempt = begin(&mut db, Some(id), "terminal")?.ok_or(Error::NotFound)?;
            submit(&mut db, &attempt)?;
            db.execute("UPDATE delivery_attempts SET payload=json_remove(payload,'$.receipt_rule') WHERE id=?1", [&attempt.id])?;
            db.execute_batch(SCHEMA)?;
            let restored = attempts(&db, "unit")?.remove(0);
            assert_eq!(restored.receipt_rule, ReceiptRule::Exact);
            assert!(restored.submit_intended);
            let mut observed = evidence(&attempt);
            observed.text = text.into();
            assert_eq!(confirmed(&mut db, observed)?, text == attempt.text);
            assert!(!confirmed(&mut db, evidence(&attempt))?);
        }
        Ok(())
    }

    #[test]
    fn native_receipt_keeps_every_non_whitespace_character() -> Result<()> {
        for text in [
            "alphaBeta",
            "alpha beta!",
            "alphabetaX",
            "alphabeta\u{200b}",
        ] {
            let mut db = database()?;
            let attempt = native_attempt(&mut db, "alpha beta")?;
            let mut changed = evidence(&attempt);
            changed.text = text.into();
            assert!(!confirmed(&mut db, changed)?, "{text}");
        }
        let mut db = database()?;
        let attempt = native_attempt(&mut db, "alpha beta")?;
        let mut spacing = evidence(&attempt);
        spacing.text = "\u{a0}alpha\u{2003}beta\t\n".into();
        assert!(confirmed(&mut db, spacing)?);
        Ok(())
    }

    #[test]
    fn versioned_native_receipt_allows_whitespace_without_changing_payload() -> Result<()> {
        let mut db = database()?;
        let original = "  first\tsecond\r\nλ  ";
        let attempt = native_attempt(&mut db, original)?;
        assert_eq!(attempt.receipt_rule, ReceiptRule::NativeWhitespaceV1);
        let mut observed = evidence(&attempt);
        observed.text = "first    second\nλ".into();
        assert!(confirmed(&mut db, observed)?);
        assert_eq!(queue(&db, "unit")?.messages[0].text, original);
        let saved: String = db.query_row(
            "SELECT payload FROM delivery_attempts WHERE id=?1",
            [&attempt.id],
            |row| row.get(0),
        )?;
        let saved: Attempt = serde_json::from_str(&saved)?;
        assert_eq!(saved.text, original);
        assert!(saved.confirmed);
        Ok(())
    }

    #[test]
    fn old_baseline_and_superseded_generic_tokens_cannot_confirm() -> Result<()> {
        let mut db = database()?;
        db.execute(
            "INSERT INTO runtime_transcript_events VALUES('unit','launch','old','{}',0)",
            [],
        )?;
        let id = enqueue(&mut db, "same text")?;
        let first = begin(&mut db, Some(id), "terminal")?.ok_or(Error::NotFound)?;
        submit(&mut db, &first)?;
        let mut old = evidence(&first);
        old.native_id = "old".into();
        assert!(!confirmed(&mut db, old)?);
        insert_decision(&db, "d-next")?;
        answer(&mut db, "d-next")?;
        let second = begin(&mut db, None, "Stop")?.ok_or(Error::NotFound)?;
        let mut generic = evidence(&first);
        generic.token = Some(first.id.clone());
        generic.source = None;
        assert!(!confirmed(&mut db, generic)?);
        assert!(!confirmed(&mut db, evidence(&first))?);
        assert!(confirmed(&mut db, evidence(&second))?);
        Ok(())
    }
    #[test]
    fn fifo_unknown_head_blocks_outbox_but_not_new_answers() -> Result<()> {
        let mut db = database()?;
        let first = enqueue(&mut db, "first")?;
        let second = enqueue(&mut db, "second")?;
        assert!(begin(&mut db, Some(second.clone()), "terminal")?.is_none());
        let unknown = begin(&mut db, Some(first.clone()), "terminal")?.ok_or(Error::NotFound)?;
        assert!(begin(&mut db, Some(first), "terminal")?.is_none());
        assert!(begin(&mut db, Some(second.clone()), "terminal")?.is_none());
        insert_decision(&db, "d-priority")?;
        answer(&mut db, "d-priority")?;
        let priority = begin(&mut db, None, "Stop")?.ok_or(Error::NotFound)?;
        assert_eq!(priority.decisions, vec!["d-priority"]);
        assert!(!confirmed(&mut db, evidence(&unknown))?);
        assert!(confirmed(&mut db, evidence(&priority))?);
        assert!(begin(&mut db, Some(second), "terminal")?.is_none());
        assert_eq!(queue(&db, "unit")?.messages[0].status, "delivery_unknown");
        Ok(())
    }
    #[test]
    fn queue_cas_unknown_edit_and_capacity_are_atomic() -> Result<()> {
        let mut db = database()?;
        let id = enqueue(&mut db, "first")?;
        let before = queue(&db, "unit")?.revision;
        mutate(
            &mut db,
            Action::Edit {
                unit: "unit".into(),
                revision: before,
                id: id.clone(),
                text: "changed".into(),
            },
            false,
        )?;
        assert!(matches!(
            mutate(
                &mut db,
                Action::Cancel {
                    unit: "unit".into(),
                    revision: before,
                    id: id.clone()
                },
                false
            ),
            Err(Error::DeliveryCode("queue_changed"))
        ));
        let attempt = begin(&mut db, Some(id.clone()), "terminal")?.ok_or(Error::NotFound)?;
        assert!(
            matches!(apply(&mut db, Request::PendingUnits, 1000)?, Reply::PendingUnits(units) if units == ["unit"])
        );
        let revision = queue(&db, "unit")?.revision;
        assert!(matches!(
            mutate(
                &mut db,
                Action::Edit {
                    unit: "unit".into(),
                    revision,
                    id,
                    text: "retry".into()
                },
                false
            ),
            Err(Error::DeliveryCode("queue_delivering"))
        ));
        for _ in 1..20 {
            enqueue(&mut db, "pending")?;
        }
        assert!(matches!(
            enqueue(&mut db, "overflow"),
            Err(Error::DeliveryCode("outbox_full"))
        ));
        assert_eq!(queue(&db, "unit")?.messages.len(), 20);
        submit(&mut db, &attempt)?;
        assert!(confirmed(&mut db, evidence(&attempt))?);
        assert!(
            matches!(apply(&mut db, Request::PendingUnits, 1000)?, Reply::PendingUnits(units) if units.is_empty())
        );
        enqueue(&mut db, "now fits")?;
        Ok(())
    }
    #[test]
    fn work_units_include_queued_answers_and_uncertain_deliveries() -> Result<()> {
        let mut db = database()?;
        let work = |db: &mut Connection| -> Result<Vec<String>> {
            match apply(db, Request::WorkUnits, 1000)? {
                Reply::PendingUnits(units) => Ok(units),
                _ => Err(Error::NotFound),
            }
        };
        assert!(work(&mut db)?.is_empty());
        let id = enqueue(&mut db, "queued")?;
        assert_eq!(work(&mut db)?, ["unit"]);
        let attempt = begin(&mut db, Some(id), "tick")?.ok_or(Error::NotFound)?;
        assert_eq!(work(&mut db)?, ["unit"]);
        submit(&mut db, &attempt)?;
        assert!(confirmed(&mut db, evidence(&attempt))?);
        assert!(work(&mut db)?.is_empty());
        insert_decision(&db, "decision")?;
        assert!(work(&mut db)?.is_empty());
        answer(&mut db, "decision")?;
        assert_eq!(work(&mut db)?, ["unit"]);
        let attempt = begin(&mut db, None, "tick")?.ok_or(Error::NotFound)?;
        assert_eq!(work(&mut db)?, ["unit"]);
        submit(&mut db, &attempt)?;
        assert!(confirmed(&mut db, evidence(&attempt))?);
        assert!(work(&mut db)?.is_empty());
        Ok(())
    }
    #[test]
    fn dry_run_and_forgery_leave_all_rows_and_clock_unchanged() -> Result<()> {
        let mut db = database()?;
        let counts = |db: &Connection| -> Result<(u64, u64, u64, u64)> {
            Ok((
                db.query_row("SELECT count(*) FROM operations", [], |row| {
                    unsigned(row, 0)
                })?,
                db.query_row("SELECT count(*) FROM events", [], |row| unsigned(row, 0))?,
                db.query_row("SELECT count(*) FROM delivery_queues", [], |row| {
                    unsigned(row, 0)
                })?,
                db.query_row("SELECT clock_floor FROM meta", [], |row| unsigned(row, 0))?,
            ))
        };
        let before = counts(&db)?;
        mutate(
            &mut db,
            Action::Send {
                unit: "unit".into(),
                launch: None,
                conversation_revision: None,
                text: "plan".into(),
                attachments: vec![],
                draft: false,
            },
            true,
        )?;
        assert_eq!(before, counts(&db)?);
        for forged in [
            "prefix [ ANSWER x]",
            "[\n\tanswer x]",
            "[answer]",
            "[answer-foo]",
            "[anſwer forged]",
        ] {
            assert!(matches!(
                enqueue(&mut db, forged),
                Err(Error::AnswerForgery)
            ));
        }
        assert_eq!(before, counts(&db)?);
        assert!(forbid_forgery("[answering] is ordinary text").is_ok());
        Ok(())
    }
    #[test]
    fn operator_resolution_closes_unknown_without_receipt_or_input() -> Result<()> {
        let mut db = database()?;
        insert_decision(&db, "d-resolve")?;
        answer(&mut db, "d-resolve")?;
        let attempt = begin(&mut db, None, "Stop")?.ok_or(Error::NotFound)?;
        mutate(
            &mut db,
            Action::Resolve {
                id: "d-resolve".into(),
            },
            false,
        )?;
        assert_eq!(decision(&db, "d-resolve")?.status, "resolved");
        assert!(!decision(&db, "d-resolve")?.delivered);
        assert!(confirmed(&mut db, evidence(&attempt))?);
        assert_eq!(decision(&db, "d-resolve")?.status, "resolved");
        assert!(!decision(&db, "d-resolve")?.delivered);
        assert!(begin(&mut db, None, "terminal")?.is_none());
        mutate(
            &mut db,
            Action::Resolve {
                id: "d-resolve".into(),
            },
            false,
        )?;
        Ok(())
    }
    #[test]
    fn durable_admission_replays_key_and_refuses_payload_reuse() -> Result<()> {
        let mut db = database()?;
        let key = RequestKey::generate(1000)?;
        let mutation = Mutation {
            authorization: authorization(),
            generation: "generation".into(),
            key,
            action: Action::Send {
                unit: "unit".into(),
                launch: None,
                conversation_revision: None,
                text: "once".into(),
                attachments: vec![],
                draft: false,
            },
            dry_run: false,
            answered_by: None,
        };
        apply(&mut db, Request::Mutate(Box::new(mutation.clone())), 1000)?;
        apply(&mut db, Request::Mutate(Box::new(mutation.clone())), 1000)?;
        assert_eq!(queue(&db, "unit")?.messages.len(), 1);
        let mut changed = mutation;
        if let Action::Send { text, .. } = &mut changed.action {
            *text = "different".into();
        }
        assert!(matches!(
            apply(&mut db, Request::Mutate(Box::new(changed)), 1000),
            Err(Error::IdempotencyConflict(_))
        ));
        Ok(())
    }
    #[test]
    fn attachment_receipts_keep_only_two_hundred_confirmed_snapshots() -> Result<()> {
        let mut db = database()?;
        let descriptor = attachments::Attachment {
            name: "source.txt".into(),
            host_path: "/fixture/source.txt".into(),
            size: 1,
            kind: "file".into(),
            host: "fixture".into(),
            delivery: "host_reference".into(),
            sha256: "a".repeat(64),
            line_start: None,
            line_end: None,
        };
        let mut first = String::new();
        for index in 0..201 {
            let Reply::Accepted {
                operation, result, ..
            } = mutate(
                &mut db,
                Action::Send {
                    unit: "unit".into(),
                    launch: None,
                    conversation_revision: None,
                    text: format!("message {index}"),
                    attachments: vec![descriptor.clone()],
                    draft: false,
                },
                false,
            )?
            else {
                return Err(Error::NotFound);
            };
            apply(&mut db, Request::Arm(operation), 1000)?;
            let mut intent =
                intent_request(result["message_id"].as_str().map(String::from), "terminal");
            intent.attachments = vec![descriptor.clone()];
            let Reply::Attempt(Some(attempt)) =
                apply(&mut db, Request::Intent(Box::new(intent)), 1000)?
            else {
                return Err(Error::NotFound);
            };
            if index == 0 {
                first = attempt.id.clone();
            }
            submit(&mut db, &attempt)?;
            let mut proof = evidence(&attempt);
            proof.native_id = format!("native-{index}");
            assert!(confirmed(&mut db, proof)?);
        }
        let count: u64 = db.query_row("SELECT count(*) FROM delivery_receipts", [], |row| {
            unsigned(row, 0)
        })?;
        assert_eq!(count, 200);
        let retained: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM delivery_receipts WHERE attempt=?1)",
            [first],
            |row| row.get(0),
        )?;
        assert!(!retained);
        Ok(())
    }
    #[test]
    fn captured_launch_and_close_fence_queue_acceptance_atomically() -> Result<()> {
        let mut db = database()?;
        let action = |launch: &str| Action::Send {
            unit: "unit".into(),
            launch: Some(launch.into()),
            conversation_revision: None,
            text: "preserved draft".into(),
            attachments: vec![],
            draft: false,
        };
        assert!(matches!(
            mutate(&mut db, action("stale-launch"), false),
            Err(Error::DeliveryCode("busy"))
        ));
        assert!(queue(&db, "unit")?.messages.is_empty());
        db.execute("UPDATE units SET phase='stop_intent'", [])?;
        db.execute(
            "INSERT INTO unit_jobs VALUES('start','unit','close','launch','{}','accepted')",
            [],
        )?;
        assert!(matches!(
            mutate(&mut db, action("launch"), false),
            Err(Error::DeliveryCode("busy"))
        ));
        assert!(queue(&db, "unit")?.messages.is_empty());
        db.execute("UPDATE unit_jobs SET command='stop'", [])?;
        assert!(matches!(
            mutate(&mut db, action("launch"), false)?,
            Reply::Accepted { .. }
        ));
        assert_eq!(queue(&db, "unit")?.messages.len(), 1);
        Ok(())
    }
    #[test]
    fn same_text_hook_cannot_supply_its_own_attempt_proof() -> Result<()> {
        let mut db = database()?;
        let id = enqueue(&mut db, "repeated exact text")?;
        let first = begin(&mut db, Some(id), "terminal")?.ok_or(Error::NotFound)?;
        submit(&mut db, &first)?;
        assert!(confirmed(&mut db, evidence(&first))?);
        let id = enqueue(&mut db, "repeated exact text")?;
        let next = begin(&mut db, Some(id), "terminal")?.ok_or(Error::NotFound)?;
        submit(&mut db, &next)?;
        let mut delayed_hook = evidence(&next);
        delayed_hook.source = None;
        delayed_hook.native_id.clear();
        delayed_hook.token = Some(next.id.clone());
        assert!(!confirmed(&mut db, delayed_hook)?);
        assert_eq!(queue(&db, "unit")?.messages[1].status, "delivering");
        assert!(confirmed(&mut db, evidence(&next))?);
        Ok(())
    }
    #[test]
    fn native_inputs_and_control_keys_supersede_generic_submit_tokens() -> Result<()> {
        let mut db = database()?;
        let id = enqueue(&mut db, "prior input")?;
        let attempt = begin(&mut db, Some(id), "terminal")?.ok_or(Error::NotFound)?;
        apply(
            &mut db,
            Request::Supersede {
                fence: attempt.fence.clone(),
            },
            1000,
        )?;
        let mut generic = evidence(&attempt);
        generic.source = None;
        generic.token = Some(attempt.id.clone());
        assert!(!confirmed(&mut db, generic)?);
        assert!(!confirmed(&mut db, evidence(&attempt))?);
        assert_eq!(queue(&db, "unit")?.messages[0].status, "delivery_unknown");
        let mut db = database()?;
        let id = enqueue(&mut db, "another input")?;
        let prior = begin(&mut db, Some(id), "terminal")?.ok_or(Error::NotFound)?;
        submit(&mut db, &prior)?;
        let Reply::Accepted { operation, .. } = mutate(
            &mut db,
            Action::Control {
                unit: "unit".into(),
                launch: "launch".into(),
                session: Some("session".into()),
                kind: "dialog".into(),
                choice: Some(1),
                fingerprint: Some("fingerprint".into()),
            },
            false,
        )?
        else {
            return Err(Error::NotFound);
        };
        apply(&mut db, Request::Arm(operation.clone()), 1000)?;
        let step = super::super::controls::Step {
            move_trust: None,
            id: String::new(),
            operation,
            fence: prior.fence.clone(),
            kind: "dialog".into(),
            fingerprint: "fingerprint".into(),
            choice: Some(1),
            position: Some(1),
            key: "Enter".into(),
            process: prior.process.clone(),
            pane: "%1".into(),
            confirmed: false,
            created_at: 1000,
            source: None,
            turn_token: None,
            startup_trust: false,
            conversation_revision: None,
            bound_session: None,
        };
        apply(
            &mut db,
            Request::Control(super::super::controls::Request::Intent(Box::new(step))),
            1000,
        )?;
        let mut generic = evidence(&prior);
        generic.source = None;
        generic.token = Some(prior.id.clone());
        assert!(!confirmed(&mut db, generic)?);
        assert!(!confirmed(&mut db, evidence(&prior))?);
        Ok(())
    }
    #[test]
    fn incomplete_and_stale_observation_revisions_cannot_create_input_intent() -> Result<()> {
        let mut db = database()?;
        let id = enqueue(&mut db, "wait")?;
        db.execute(
            "UPDATE runtime_observations SET data='{\"complete\":false}'",
            [],
        )?;
        assert!(begin(&mut db, Some(id.clone()), "terminal")?.is_none());
        db.execute(
            "UPDATE runtime_observations SET data='{\"complete\":true}',revision=1",
            [],
        )?;
        assert!(begin(&mut db, Some(id), "terminal")?.is_none());
        assert_eq!(queue(&db, "unit")?.messages[0].status, "pending");
        Ok(())
    }
    #[test]
    fn answer_batch_excludes_unknown_and_keeps_answered_order_with_equal_timestamps() -> Result<()>
    {
        let mut db = database()?;
        insert_decision(&db, "d-z-first")?;
        insert_decision(&db, "d-a-second")?;
        answer(&mut db, "d-z-first")?;
        answer(&mut db, "d-a-second")?;
        let attempt = begin(&mut db, None, "Stop")?.ok_or(Error::NotFound)?;
        assert_eq!(attempt.decisions, vec!["d-z-first", "d-a-second"]);
        insert_decision(&db, "d-open")?;
        let Reply::Accepted { result, .. } = mutate(
            &mut db,
            Action::AnswerBatch {
                ids: vec![],
                asker: None,
            },
            false,
        )?
        else {
            return Err(Error::NotFound);
        };
        assert_eq!(result["answered"].as_array().map(Vec::len), Some(1));
        assert_eq!(result["answered"], json!(["d-open"]));
        assert_eq!(result["skipped"], json!([]));
        assert_eq!(decision(&db, "d-z-first")?.status, "delivery_unknown");
        Ok(())
    }
    #[test]
    fn answer_text_trims_only_trailing_whitespace_and_batch_arms_relay() -> Result<()> {
        let mut db = database()?;
        insert_decision(&db, "d-exact")?;
        let Reply::Accepted { operation, .. } = mutate(
            &mut db,
            Action::Answer {
                id: "d-exact".into(),
                text: Some("line\ninner line\n\n \t".into()),
                accept: false,
                choose: None,
            },
            false,
        )?
        else {
            return Err(Error::NotFound);
        };
        apply(&mut db, Request::Arm(operation), 1000)?;
        let attempt = begin(&mut db, None, "Stop")?.ok_or(Error::NotFound)?;
        assert!(attempt.text.ends_with("line\ninner line"));
        insert_decision(&db, "d-batch")?;
        let Reply::Accepted {
            operation, result, ..
        } = mutate(
            &mut db,
            Action::AnswerBatch {
                ids: vec!["d-batch".into(), "d-missing".into(), "d-exact".into()],
                asker: None,
            },
            false,
        )?
        else {
            return Err(Error::NotFound);
        };
        assert_eq!(result["answered"], json!(["d-batch"]));
        assert_eq!(result["skipped"].as_array().map(Vec::len), Some(2));
        assert!(begin(&mut db, None, "SessionStart")?.is_none());
        apply(&mut db, Request::Arm(operation), 1000)?;
        assert_eq!(
            begin(&mut db, None, "SessionStart")?
                .ok_or(Error::NotFound)?
                .decisions,
            vec!["d-batch"]
        );
        Ok(())
    }
    #[test]
    fn verified_hook_channels_can_relay_before_transcript_projection_completes() -> Result<()> {
        let mut db = database()?;
        insert_decision(&db, "d-hook")?;
        answer(&mut db, "d-hook")?;
        db.execute(
            "UPDATE runtime_observations SET data='{\"complete\":false}'",
            [],
        )?;
        assert!(begin(&mut db, None, "terminal")?.is_none());
        assert!(begin(&mut db, None, "SessionStart")?.is_some());
        assert!(begin(&mut db, None, "Stop")?.is_none());
        Ok(())
    }
    #[test]
    fn draft_paste_is_confirmed_without_inventing_a_native_user_receipt() -> Result<()> {
        let mut db = database()?;
        own_input(&db)?;
        let Reply::Accepted {
            operation, result, ..
        } = mutate(
            &mut db,
            Action::Send {
                unit: "unit".into(),
                launch: None,
                conversation_revision: None,
                text: "draft".into(),
                attachments: vec![],
                draft: true,
            },
            false,
        )?
        else {
            return Err(Error::NotFound);
        };
        apply(&mut db, Request::Arm(operation), 1000)?;
        let attempt = begin(
            &mut db,
            result["message_id"].as_str().map(String::from),
            "draft",
        )?
        .ok_or(Error::NotFound)?;
        assert!(matches!(
            apply(
                &mut db,
                Request::ConfirmDraft {
                    attempt: attempt.id.clone(),
                    fence: attempt.fence.clone(),
                    text: "draft".into()
                },
                1001
            )?,
            Reply::Updated(true)
        ));
        assert_eq!(queue(&db, "unit")?.messages[0].status, "delivered");
        assert!(attempts(&db, "unit")?.is_empty());
        let receipts: u64 = db.query_row("SELECT count(*) FROM delivery_receipts", [], |row| {
            unsigned(row, 0)
        })?;
        assert_eq!(receipts, 0);
        assert!(!confirmed(&mut db, evidence(&attempt))?);
        assert!(attempts(&db, "unit")?.is_empty());
        assert!(queue(&db, "unit")?.messages[0].native_event_id.is_none());
        Ok(())
    }

    fn own_input(db: &Connection) -> Result<()> {
        db.execute(
            "UPDATE units SET spec='{\"runtime\":\"fixture\",\"socket\":\"fixture\"}'",
            [],
        )?;
        db.execute("INSERT INTO launch_roots VALUES('launch','unit',42,'ticks:7','fixture',1000,1000,'[null,false,false]',1000)", [])?;
        db.execute("UPDATE unit_launches SET root_launch='launch'", [])?;
        Ok(())
    }

    #[test]
    fn draft_placement_follows_only_the_same_conversation_binding() -> Result<()> {
        for invalidation in ["none", "generation", "token", "policy", "root"] {
            let mut db = database()?;
            own_input(&db)?;
            db.execute("INSERT INTO unit_fresh_launches VALUES('launch')", [])?;
            db.execute("INSERT INTO unit_jobs VALUES('start','unit','start','launch','{\"launch\":{\"mode\":\"tui\"}}','finished')", [])?;
            db.execute("UPDATE units SET session_id=NULL", [])?;
            db.execute("UPDATE runtime_observations SET session=NULL,data='{\"first_input_ready\":true,\"complete\":false}'", [])?;
            let id = enqueue(&mut db, "draft spanning native binding")?;
            let mut intent = intent_request(Some(id), "draft");
            intent.fence.session = None;
            intent.source = None;
            let Reply::Attempt(Some(attempt)) = super::intent(&mut db, intent, 1000)? else {
                return Err(Error::NotFound);
            };
            paste(&mut db, &attempt)?;
            bind_first_input(
                &db,
                &attempt.process,
                "fixture",
                "%1",
                "session",
                &crate::units::SessionEvidence::StartingTranscript {
                    path: "/fixture/transcript".into(),
                    device: 1,
                    inode: 2,
                },
            )?;
            db.execute(
                "UPDATE units SET session_id='session',revision=revision+1",
                [],
            )?;
            let bound = attempts(&db, "unit")?.remove(0);
            assert_eq!(bound.fence.session.as_deref(), Some("session"));
            assert!(bound.source.is_some());
            match invalidation {
                "generation" => {
                    db.execute(
                        "INSERT INTO unit_conversation_generations VALUES('unit',1)",
                        [],
                    )?;
                }
                "token" => {
                    db.execute("UPDATE delivery_input_tokens SET token='replacement'", [])?;
                }
                "policy" => {
                    db.execute("UPDATE meta SET policy_revision=1", [])?;
                }
                "root" => {
                    db.execute("UPDATE launch_roots SET pid=43", [])?;
                }
                _ => {}
            }
            let confirmed = apply(
                &mut db,
                Request::ConfirmDraft {
                    attempt: bound.id,
                    fence: bound.fence,
                    text: bound.text,
                },
                1001,
            )?;
            assert!(
                matches!(confirmed, Reply::Updated(value) if value == (invalidation == "none"))
            );
            assert_eq!(
                attempts(&db, "unit")?.len(),
                usize::from(invalidation != "none")
            );
            assert!(queue(&db, "unit")?.messages[0].native_event_id.is_none());
        }
        Ok(())
    }

    #[test]
    fn control_receipts_are_session_scoped_and_superseded_keys_cannot_confirm() -> Result<()> {
        let mut db = database()?;
        let Reply::Accepted { operation, .. } = mutate(
            &mut db,
            Action::Control {
                unit: "unit".into(),
                launch: "launch".into(),
                session: Some("session".into()),
                kind: "dialog".into(),
                choice: Some(1),
                fingerprint: Some("menu".into()),
            },
            false,
        )?
        else {
            return Err(Error::NotFound);
        };
        apply(&mut db, Request::Arm(operation.clone()), 1000)?;
        let proof = intent_request(None, "terminal");
        let step = super::super::controls::Step {
            move_trust: None,
            id: String::new(),
            operation,
            fence: proof.fence.clone(),
            kind: "dialog".into(),
            fingerprint: "menu".into(),
            choice: Some(1),
            key: "Enter".into(),
            position: Some(1),
            process: proof.process,
            pane: proof.pane,
            confirmed: false,
            created_at: 1000,
            source: None,
            turn_token: None,
            startup_trust: false,
            conversation_revision: None,
            bound_session: None,
        };
        let Reply::Result(saved) = apply(
            &mut db,
            Request::Control(super::super::controls::Request::Intent(Box::new(step))),
            1000,
        )?
        else {
            return Err(Error::NotFound);
        };
        let saved: super::super::controls::Step = serde_json::from_value(saved)?;
        let find = |session: &str, choice| {
            Request::Control(super::super::controls::Request::Find {
                unit: "unit".into(),
                launch: "launch".into(),
                session: Some(session.into()),
                kind: "dialog".into(),
                fingerprint: "menu".into(),
                choice,
            })
        };
        assert!(
            matches!(apply(&mut db, find("other-session", Some(1)), 1001)?, Reply::Result(value) if value.is_null())
        );
        assert!(
            matches!(apply(&mut db, find("session", Some(2)), 1001)?, Reply::Result(value) if value["id"]==saved.id)
        );
        apply(
            &mut db,
            Request::Supersede {
                fence: saved.fence.clone(),
            },
            1001,
        )?;
        assert!(matches!(
            apply(
                &mut db,
                Request::Control(super::super::controls::Request::Confirm {
                    id: saved.id,
                    fence: saved.fence
                }),
                1001
            )?,
            Reply::Updated(false)
        ));
        Ok(())
    }

    #[test]
    fn startup_trust_acknowledges_before_queued_delivery() -> Result<()> {
        for (session, has_source) in [
            (None, false),
            (Some("session"), false),
            (Some("session"), true),
        ] {
            let mut db = database()?;
            db.execute("UPDATE units SET session_id=?1", [session])?;
            db.execute("UPDATE runtime_observations SET session=?1,data=?2", params![session,
                json!({"complete":has_source,"observation":{"blocked":{"kind":"trust"},"transcript":has_source.then_some("/fixture/native.jsonl")}}).to_string()])?;
            let id = enqueue(&mut db, "after-trust")?;
            let Reply::Accepted { operation, .. } = mutate(
                &mut db,
                Action::Control {
                    unit: "unit".into(),
                    launch: "launch".into(),
                    session: session.map(String::from),
                    kind: "dialog".into(),
                    choice: Some(1),
                    fingerprint: Some("trust".into()),
                },
                false,
            )?
            else {
                return Err(Error::NotFound);
            };
            apply(&mut db, Request::Arm(operation.clone()), 1000)?;
            let proof = intent_request(None, "terminal");
            let mut fence = proof.fence;
            fence.session = session.map(String::from);
            let step = super::super::controls::Step {
                move_trust: None,
                id: String::new(),
                operation,
                fence: fence.clone(),
                kind: "dialog".into(),
                fingerprint: "trust".into(),
                choice: Some(1),
                key: "Enter".into(),
                position: Some(1),
                process: proof.process,
                pane: proof.pane,
                confirmed: false,
                created_at: 1000,
                source: if has_source { proof.source } else { None },
                turn_token: None,
                startup_trust: true,
                conversation_revision: None,
                bound_session: None,
            };
            let Reply::Result(saved) = apply(
                &mut db,
                Request::Control(super::super::controls::Request::Intent(Box::new(step))),
                1000,
            )?
            else {
                return Err(Error::NotFound);
            };
            let saved: super::super::controls::Step = serde_json::from_value(saved)?;
            let find = |session| {
                Request::Control(super::super::controls::Request::Find {
                    unit: "unit".into(),
                    launch: "launch".into(),
                    session,
                    kind: "dialog".into(),
                    fingerprint: "trust".into(),
                    choice: Some(1),
                })
            };
            assert!(
                matches!(apply(&mut db, find(Some("other-session".into())),1000)?, Reply::Result(value) if value.is_null())
            );
            assert!(
                matches!(apply(&mut db, find(session.map(String::from)),1000)?, Reply::Result(value) if value["id"]==saved.id)
            );
            db.execute(
                "UPDATE runtime_observations SET data='{\"complete\":true}'",
                [],
            )?;
            if session.is_some() {
                assert!(begin(&mut db, Some(id.clone()), "terminal")?.is_none());
                apply(
                    &mut db,
                    Request::Supersede {
                        fence: fence.clone(),
                    },
                    1001,
                )?;
                let token: String = db.query_row(
                    "SELECT token FROM delivery_input_tokens WHERE unit='unit'",
                    [],
                    |row| row.get(0),
                )?;
                assert_eq!(token, saved.id);
                let turn: String = db.query_row(
                    "SELECT token FROM delivery_turn_tokens WHERE unit='unit'",
                    [],
                    |row| row.get(0),
                )?;
                assert!(turn.starts_with("native-"));
            }
            assert!(matches!(
                apply(
                    &mut db,
                    Request::Control(super::super::controls::Request::Confirm {
                        id: saved.id,
                        fence,
                    }),
                    1001
                )?,
                Reply::Updated(true)
            ));
            if session.is_some() {
                let attempt =
                    begin(&mut db, Some(id.clone()), "terminal")?.ok_or(Error::NotFound)?;
                submit(&mut db, &attempt)?;
                assert!(confirmed(&mut db, evidence(&attempt))?);
                assert!(begin(&mut db, Some(id), "terminal")?.is_none());
            }
        }
        Ok(())
    }

    #[test]
    fn public_decisions_use_protocol_names_and_retain_uncertainty_after_resolution() -> Result<()> {
        let mut db = database()?;
        insert_decision(&db, "d-public")?;
        answer(&mut db, "d-public")?;
        let attempt = begin(&mut db, None, "Stop")?.ok_or(Error::NotFound)?;
        let saved = decision(&db, "d-public")?;
        let value = decision_public(&saved, 1001, Some(&attempt));
        assert_eq!(value["created"], 1000);
        assert_eq!(value["answered"], 1000);
        assert_eq!(value["answered_by"]["kind"], "operator");
        assert_eq!(value["delivered_via"], "hook_stop");
        assert_eq!(value["delivered_at"], 1000);
        assert_eq!(value["delivery_pending"], true);
        assert!(value.get("input").is_none());
        assert!(decision_public(&saved, 1010, Some(&attempt))["delivery_hint"].is_string());
        mutate(&mut db, Action::Resolve { id: saved.id }, false)?;
        let value = decision_public(&decision(&db, "d-public")?, 1010, Some(&attempt));
        assert_eq!(value["resolved_at"], 1000);
        assert_eq!(value["delivered"], false);
        assert_eq!(value["delivery_pending"], false);
        Ok(())
    }

    #[test]
    fn typed_proposals_cannot_be_accepted_by_generic_answers() -> Result<()> {
        let mut db = database()?;
        insert_decision(&db, "proposal")?;
        db.execute("INSERT INTO decision_actions VALUES('proposal',?1)",[json!({"kind":"host.add","host_id":"box-b","ssh":"box-b","check":{"verdict":"ok","checks":[]}}).to_string()])?;
        assert!(matches!(
            answer(&mut db, "proposal"),
            Err(Error::DeliveryCode("operator_only"))
        ));
        let batch = mutate(
            &mut db,
            Action::AnswerBatch {
                ids: vec!["proposal".into()],
                asker: None,
            },
            false,
        )?;
        assert!(
            matches!(batch,Reply::Accepted{ref result,..} if result["answered"].as_array().is_some_and(Vec::is_empty))
        );
        assert_eq!(decision(&db, "proposal")?.status, "open");
        mutate(
            &mut db,
            Action::Answer {
                id: "proposal".into(),
                text: Some("Not now".into()),
                accept: false,
                choose: None,
            },
            false,
        )?;
        assert_eq!(
            decision(&db, "proposal")?.answer.as_deref(),
            Some("Not now")
        );
        Ok(())
    }
    include!("store/move_tests.rs");
}
