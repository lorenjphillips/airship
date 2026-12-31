use super::*;

pub(super) fn paste(db: &mut Connection, id: &str, now: u64) -> Result<Reply> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Reply::Attempt(Some(mut attempt)) = input_attempt(&tx, id)? else {
        return Ok(Reply::Updated(false));
    };
    if attempt.input_stage != Some(InputStage::Reserved) || attempt.receipt_closed {
        return Ok(Reply::Updated(false));
    }
    let mut queue = queue(&tx, &attempt.fence.unit)?;
    if let Some(id) = &attempt.message {
        let Some(message) = queue.messages.iter_mut().find(|message| {
            &message.id == id
                && message.status == "delivering"
                && message.conversation_revision == attempt.conversation_revision
                && message.text == attempt.original
                && Some(&message.operation) == attempt.operation.as_ref()
        }) else {
            return Ok(Reply::Updated(false));
        };
        message.error = None;
        if attempt.channel == "draft" {
            message.status = "delivery_unknown".into();
        }
        receipts::save_send(&tx, &attempt, message, now)?;
        save_queue(&tx, &mut queue, now)?;
    }
    for id in &attempt.decisions {
        let valid: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM decisions d JOIN delivery_links l ON l.decision=d.id WHERE d.id=?1 AND l.attempt=?2 AND d.status='answered' AND d.delivered=0)", params![id,attempt.id], |row| row.get(0))?;
        if !valid {
            return Ok(Reply::Updated(false));
        }
        tx.execute("UPDATE decisions SET status='delivery_unknown',delivered_via=?1,delivered_at=?2,revision=revision+1,updated_at=?2 WHERE id=?3",params![if attempt.channel=="tick" {"tick"} else {"send"},integer(now)?,id])?;
        event(
            &tx,
            "decision.delivery_unknown",
            id,
            decision(&tx, id)?.revision,
            now,
        )?;
    }
    if attempt.channel != "draft" {
        crate::units::conversation::record_input(&tx, &attempt.fence.launch)?;
        tx.execute("INSERT INTO delivery_turn_tokens VALUES(?1,?2) ON CONFLICT(unit) DO UPDATE SET token=excluded.token",params![attempt.fence.unit,attempt.id])?;
    }
    attempt.input_stage = Some(InputStage::PasteRequested);
    tx.execute(
        "UPDATE delivery_attempts SET payload=?1 WHERE id=?2",
        params![serde_json::to_string(&attempt)?, id],
    )?;
    event(&tx, "delivery.paste_requested", id, 1, now)?;
    tx.commit()?;
    Ok(Reply::Updated(true))
}

pub(super) fn submitted(db: &mut Connection, id: &str, now: u64) -> Result<Reply> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let payload: Option<String> = tx
        .query_row(
            "SELECT payload FROM delivery_attempts WHERE id=?1",
            [id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(payload) = payload else {
        return Ok(Reply::Updated(false));
    };
    let mut attempt: Attempt = serde_json::from_str(&payload)?;
    if !attempt.submit_intended
        || attempt.submitted_at.is_some()
        || !matches!(attempt.channel.as_str(), "terminal" | "tick")
    {
        return Ok(Reply::Updated(false));
    }
    let changed = tx.execute(
        "UPDATE operations SET revision=revision+1,updated_at=?1,
         result=json_set(result,'$.submitted_at',?1,'$.delivery',
           CASE json_extract(result,'$.delivery') WHEN 'attempting' THEN 'submitted'
           ELSE json_extract(result,'$.delivery') END)
         WHERE id=?2 AND json_extract(result,'$.message_id')=?3
         AND json_extract(result,'$.attempt_id')=?4 AND json_extract(result,'$.submitted_at') IS NULL",
        params![integer(now)?, attempt.operation, attempt.message, id],
    )?;
    if changed == 0 {
        return Ok(Reply::Updated(false));
    }
    attempt.submitted_at = Some(now);
    tx.execute(
        "UPDATE delivery_attempts SET payload=?1 WHERE id=?2",
        params![serde_json::to_string(&attempt)?, id],
    )?;
    if attempt.confirmed && !attempt.attachments.is_empty() {
        tx.execute("UPDATE delivery_receipts SET payload=json_set(payload,'$.attempt.submitted_at',?1) WHERE attempt=?2", params![integer(now)?, id])?;
    }
    event(&tx, "delivery.submitted", id, 1, now)?;
    tx.commit()?;
    Ok(Reply::Updated(true))
}

pub(super) fn release(db: &mut Connection, id: &str, reason: &str, now: u64) -> Result<Reply> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let payload: Option<String> = tx
        .query_row(
            "SELECT payload FROM delivery_attempts WHERE id=?1 AND confirmed=0",
            [id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(payload) = payload else {
        return Ok(Reply::Updated(false));
    };
    let mut attempt: Attempt = serde_json::from_str(&payload)?;
    if attempt.input_stage != Some(InputStage::Reserved) || attempt.submit_intended {
        return Ok(Reply::Updated(false));
    }
    if let Some(id) = &attempt.message {
        let mut queue = queue(&tx, &attempt.fence.unit)?;
        let Some(message) = queue.messages.iter_mut().find(|message| {
            &message.id == id
                && message.status == "delivering"
                && (message.conversation_revision == attempt.conversation_revision
                    || message.conversation_revision.is_none()
                        && attempt.conversation_revision == Some(0))
                && message.text == attempt.original
                && Some(&message.operation) == attempt.operation.as_ref()
        }) else {
            return Ok(Reply::Updated(false));
        };
        if !receipts::owns_send(&tx, &attempt, message)? {
            return Ok(Reply::Updated(false));
        }
        message.status = "pending".into();
        message.error = Some(
            json!({"kind":"not_ready","code":"busy","message":reason,"hint":waiting::INPUT_HINT,"details":{"attempt_id":attempt.id,"input_outcome":"not_attempted"}}),
        );
        save_queue(&tx, &mut queue, now)?;
    }
    tx.execute("DELETE FROM delivery_links WHERE attempt=?1", [id])?;
    tx.execute(
        "DELETE FROM delivery_input_tokens WHERE unit=?1 AND token=?2",
        params![attempt.fence.unit, id],
    )?;
    tx.execute(
        "DELETE FROM delivery_receipt_owners WHERE unit=?1 AND attempt=?2",
        params![attempt.fence.unit, id],
    )?;
    attempt.input_stage = Some(InputStage::NotAttempted);
    attempt.receipt_closed = true;
    attempt.receipt_diagnostic = Some(reason.into());
    tx.execute(
        "UPDATE delivery_attempts SET payload=?1 WHERE id=?2",
        params![serde_json::to_string(&attempt)?, id],
    )?;
    event(&tx, "delivery.not_attempted", id, 1, now)?;
    tx.execute("DELETE FROM delivery_attempts WHERE unit=?1 AND json_extract(payload,'$.input_stage')='not_attempted' AND id NOT IN (SELECT id FROM delivery_attempts WHERE unit=?1 AND json_extract(payload,'$.input_stage')='not_attempted' ORDER BY rowid DESC LIMIT 200)",[&attempt.fence.unit])?;
    tx.commit()?;
    Ok(Reply::Updated(true))
}

pub(crate) fn recover(db: &mut Connection, now: u64) -> Result<()> {
    let mut after = 0_i64;
    loop {
        let ids = {
            let mut statement = db.prepare("SELECT rowid,id FROM delivery_attempts WHERE rowid>?1 AND confirmed=0 AND coalesce(json_extract(payload,'$.input_stage'),'')<>'not_attempted' ORDER BY rowid LIMIT 200")?;
            statement
                .query_map([after], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?
        };
        if ids.is_empty() {
            break;
        }
        for (row, id) in ids {
            release(
                db,
                &id,
                "Service stopped before any native paste request",
                now,
            )?;
            uncertain(
                db,
                &id,
                "Service stopped before native receipt confirmation",
                now,
            )?;
            after = row;
        }
    }
    Ok(())
}

pub(super) fn uncertain(db: &mut Connection, id: &str, reason: &str, now: u64) -> Result<Reply> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let payload: Option<String> = tx.query_row(
        "SELECT payload FROM delivery_attempts WHERE id=?1 AND confirmed=0 AND coalesce(json_extract(payload,'$.input_stage'),'') NOT IN ('reserved','not_attempted')",
        [id], |row| row.get(0),
    ).optional()?;
    let Some(payload) = payload else {
        return Ok(Reply::Updated(false));
    };
    let attempt: Attempt = serde_json::from_str(&payload)?;
    let changed = publish_unknown(&tx, &attempt, reason, now)?;
    tx.commit()?;
    Ok(Reply::Updated(changed))
}

pub(super) fn end_hold(db: &mut Connection, id: &str, reason: &str, now: u64) -> Result<Reply> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let payload: Option<String> = tx
        .query_row(
            "SELECT payload FROM delivery_attempts WHERE id=?1 AND confirmed=0 AND json_extract(payload,'$.turn')='held'",
            [id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(payload) = payload else {
        return Ok(Reply::Updated(false));
    };
    let mut attempt: Attempt = serde_json::from_str(&payload)?;
    attempt.turn = None;
    tx.execute(
        "UPDATE delivery_attempts SET payload=?1 WHERE id=?2",
        params![serde_json::to_string(&attempt)?, id],
    )?;
    publish_unknown(&tx, &attempt, reason, now)?;
    tx.commit()?;
    Ok(Reply::Updated(true))
}

pub(super) fn publish_unknown(
    tx: &Transaction<'_>,
    attempt: &Attempt,
    reason: &str,
    now: u64,
) -> Result<bool> {
    if matches!(
        attempt.input_stage,
        Some(InputStage::Reserved | InputStage::NotAttempted)
    ) || attempt.turn == Some(Turn::Held)
    {
        return Ok(false);
    }
    let Some(id) = &attempt.message else {
        return Ok(false);
    };
    let mut queue = queue(tx, &attempt.fence.unit)?;
    let Some(message) = queue.messages.iter_mut().find(|message| {
        &message.id == id
            && matches!(message.status.as_str(), "delivering" | "delivery_unknown")
            && Some(&message.operation) == attempt.operation.as_ref()
    }) else {
        return Ok(false);
    };
    if message.status == "delivery_unknown"
        && message
            .error
            .as_ref()
            .is_some_and(|error| error["code"] == "operation_outcome_unknown")
    {
        let stale: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM operations WHERE id=?1 AND outcome='unknown'
             AND (result IS NULL OR (json_extract(result,'$.message_id')=?2 AND json_extract(result,'$.status')='pending')))",
            params![message.operation, message.id],
            |row| row.get(0),
        )?;
        if stale {
            receipts::save_send(tx, attempt, message, now)?;
            event(tx, "delivery.receipt_recovered", &attempt.id, 1, now)?;
        }
        return Ok(stale);
    }
    message.status = "delivery_unknown".into();
    message.error = Some(uncertain_error(attempt, reason));
    receipts::save_send(tx, attempt, message, now)?;
    save_queue(tx, &mut queue, now)?;
    Ok(true)
}

pub(super) fn uncertain_error(attempt: &Attempt, reason: &str) -> Value {
    json!({
        "kind": "unreachable",
        "code": "operation_outcome_unknown",
        "message": "The runtime may have received this message, but delivery has not been confirmed.",
        "hint": "Airship won’t retry. Pasted text may still be in Terminal. Check Terminal before sending again. Dismissing this entry stops delivery checks and leaves Terminal text untouched.",
        "details": {
            "attempt_id": attempt.id,
            "reason": attempt.receipt_diagnostic.as_deref().unwrap_or(reason)
        }
    })
}
