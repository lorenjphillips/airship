use super::*;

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

pub(super) fn input_attempt(db: &Connection, id: &str) -> Result<Reply> {
    let payload: Option<String> = db
        .query_row(
            "SELECT payload FROM delivery_pending_attempts WHERE id=?1",
            [id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(payload) = payload else {
        return Ok(Reply::Attempt(None));
    };
    let attempt: Attempt = serde_json::from_str(&payload)?;
    let policy = db.query_row(
        "SELECT m.policy_revision FROM units u JOIN unit_launches l ON l.id=u.launch_id AND l.root_launch=l.id JOIN delivery_input_tokens t ON t.unit=u.id JOIN meta m ON m.singleton=1 WHERE u.id=?1 AND u.launch_id=?2 AND u.session_id IS ?3 AND u.pane=?4 AND json_extract(u.spec,'$.runtime')=?5 AND coalesce(json_extract(u.spec,'$.socket'),'')=?6 AND u.closed IS NULL AND u.phase='live' AND u.diagnostic IS NULL AND t.token=?7",
        params![attempt.fence.unit, attempt.fence.launch, attempt.fence.session, attempt.pane, attempt.runtime, attempt.socket, attempt.id],
        |row| unsigned(row, 0),
    ).optional()?;
    let valid = match (policy, attempt.policy_revision) {
        (Some(current), Some(reserved)) if current == reserved => true,
        (Some(_), Some(_)) if !attempt.decisions.is_empty() => {
            for id in &attempt.decisions {
                if !armed_answer(db, id)? {
                    return Ok(Reply::Attempt(None));
                }
            }
            true
        }
        _ => false,
    };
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
    let root = storage::load_launch_root(db, &attempt.fence.unit, &attempt.fence.launch)?;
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
        Request::Control(request) => super::super::controls::apply(db, request, now),
        Request::LookupSend(value) => mutations::lookup_send(db, &value),
        Request::Mutate(value) => mutation(db, *value, now, None),
        Request::FrameworkSend(value, message) => mutation(db, *value, now, Some(message)),
        Request::Job(operation) => {
            let (action, result) = receipts::job(db, &operation)?;
            Ok(Reply::Result(json!({"action":action,"result":result})))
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
        Request::Submitted(id) => reservation::submitted(db, &id, now),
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
        Request::HoldEnded { attempt, reason } => reservation::end_hold(db, &attempt, &reason, now),
        Request::SubmitIntent(ref id) | Request::HoldIntent(ref id) => {
            let held = matches!(request, Request::HoldIntent(_));
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Reply::Attempt(Some(mut attempt)) = input_attempt(&tx, id)? else {
                return Ok(Reply::Updated(false));
            };
            if attempt.input_stage == Some(InputStage::Reserved)
                || attempt.input_stage == Some(InputStage::NotAttempted)
                || held && attempt.turn.is_none()
                || attempt.submit_intended
                || attempt.receipt_closed && !attempt.pasted_only()
                || !matches!(attempt.channel.as_str(), "terminal" | "tick")
            {
                return Ok(Reply::Updated(false));
            }
            attempt.submit_intended = true;
            if held {
                attempt.turn = Some(Turn::Held);
            }
            tx.execute(
                "UPDATE delivery_attempts SET payload=?1 WHERE id=?2",
                params![serde_json::to_string(&attempt)?, id],
            )?;
            event(&tx, "delivery.submit_intended", id, 1, now)?;
            tx.commit()?;
            Ok(Reply::Updated(true))
        }
        Request::Confirm(evidence) => confirm(db, *evidence, now),
        Request::ReceiptProgress {
            attempt: id,
            cursor,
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
            if !attempt.can_reconcile()
                || attempt
                    .source
                    .as_ref()
                    .is_none_or(|source| cursor.offset < source.offset)
                || attempt.receipt_cursor.is_some_and(|previous| {
                    previous.reader == cursor.reader && cursor.offset <= previous.offset
                })
            {
                return Ok(Reply::Updated(false));
            }
            attempt.receipt_cursor = Some(cursor);
            tx.execute(
                "UPDATE delivery_attempts SET payload=?1 WHERE id=?2",
                params![serde_json::to_string(&attempt)?, id],
            )?;
            tx.commit()?;
            Ok(Reply::Updated(true))
        }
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
            if !super::super::controls::awaiting_startup_trust(
                &tx,
                &fence.unit,
                &fence.launch,
                now,
            )? {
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
            saved.confirmed = true;
            tx.execute(
                "UPDATE delivery_attempts SET payload=?1,confirmed=1 WHERE id=?2",
                params![serde_json::to_string(&saved)?, attempt],
            )?;
            receipts::save_send(&tx, &saved, message, now)?;
            save_queue(&tx, &mut queue, now)?;
            event(&tx, "delivery.drafted", &attempt, 2, now)?;
            tx.commit()?;
            Ok(Reply::Updated(true))
        }
        Request::Receipts {
            unit,
            session,
            native_ids,
        } => {
            let mut statement=db.prepare("SELECT r.payload FROM delivery_receipts r
                JOIN delivery_native_receipts n ON n.attempt=r.attempt
                WHERE n.unit=?1 AND n.session=?2 AND n.native_id IN (SELECT value FROM json_each(?3))
                AND r.unit=?1 AND r.session=?2 ORDER BY r.rowid LIMIT 200")?;
            let mut receipts = Vec::new();
            let mut bytes = 0;
            for row in statement.query_map(
                params![unit, session, serde_json::to_string(&native_ids)?],
                |row| row.get::<_, String>(0),
            )? {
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
                "SELECT u.id FROM units u INDEXED BY units_active_name
                 WHERE u.closed IS NULL AND u.phase='live' AND (
                     EXISTS (SELECT 1 FROM delivery_pending_attempts a WHERE a.unit=u.id)
                     OR EXISTS (SELECT 1 FROM delivery_queues q, json_each(q.payload,'$.messages') m
                                WHERE q.unit=u.id AND json_extract(m.value,'$.status')='pending')
                     OR EXISTS (SELECT 1 FROM decisions d INDEXED BY decisions_asker
                                WHERE d.asker_key='unit:'||u.id AND d.asker_kind='unit'
                                  AND d.status='answered' AND d.delivered=0)
                 ) ORDER BY u.id LIMIT 10001"
            } else {
                "SELECT DISTINCT unit FROM delivery_pending_attempts ORDER BY unit LIMIT 10001"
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
        Request::Withdraw { unit, id } => withdraw(db, &unit, &id, now),
        Request::MessageError {
            unit,
            id,
            code,
            message: reason,
        } => {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut queue = queue(&tx, &unit)?;
            let hint = if code == STALLED_CODE {
                waiting::INPUT_HINT
            } else {
                "Inspect this queue entry before editing or cancelling it."
            };
            let error =
                json!({"kind":"usage","code":code,"message":reason,"hint":hint,"details":{}});
            let Some(message) = queue.messages.iter_mut().find(|message| {
                message.id == id
                    && message.status == "pending"
                    && message.error.as_ref() != Some(&error)
            }) else {
                return Ok(Reply::Updated(false));
            };
            message.error = Some(error);
            save_queue(&tx, &mut queue, now)?;
            tx.commit()?;
            Ok(Reply::Updated(true))
        }
    }
}
