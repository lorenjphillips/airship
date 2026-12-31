use super::*;

pub(super) fn intent_with_move(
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
    if tx.query_row("SELECT EXISTS(SELECT 1 FROM delivery_pending_attempts WHERE unit=?1 AND json_extract(payload,'$.input_stage')='reserved')", [&fence.unit], |row| row.get::<_,bool>(0))? {
        return Ok(Reply::Attempt(None));
    }
    if (move_step.is_none() && crate::units::move_hooks::lease(&tx, &fence.unit)?.is_some())
        || super::super::controls::awaiting_startup_trust(&tx, &fence.unit, &fence.launch, now)?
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
    let open = intent.turn == Some(Turn::Open) && intent.message.is_some();
    if open {
        let bound = intent.source.is_some() && fence.session.is_some() && tx.query_row("SELECT EXISTS(SELECT 1 FROM runtime_observations WHERE unit=?1 AND launch=?2 AND session=?3 AND revision=?4 AND coalesce(json_extract(data,'$.continuation'),0)<>1 AND coalesce(json_extract(data,'$.reconciliation'),0)<>1)",params![fence.unit,fence.launch,fence.session,integer(fence.revision)?],|row|row.get::<_,bool>(0))?;
        let answering: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM delivery_receipt_owners o JOIN delivery_attempts a ON a.id=o.attempt WHERE o.unit=?1 AND a.confirmed=0 AND json_array_length(a.payload,'$.decisions')>0 AND json_extract(a.payload,'$.created_at')+10>?2)", params![fence.unit,integer(now)?], |row| row.get(0))?;
        if !bound || answering {
            return Ok(Reply::Attempt(None));
        }
    } else if !observation {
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
        if !selected.is_empty() && !open {
            return Ok(Reply::Attempt(None));
        }
        let next = if open {
            queue.next_during_turn(current_conversation)
        } else {
            queue.next_message(current_conversation)
        };
        let Some(head_id) = next.map(|message| message.id.clone()) else {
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
        "SELECT count(*) FROM delivery_pending_attempts WHERE unit=?1",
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
        receipt_cursor: None,
        submit_intended: false,
        submitted_at: None,
        input_stage: reserved.then_some(InputStage::Reserved),
        receipt_diagnostic: None,
        control: intent.control,
        control_session: None,
        control_receipt: None,
        turn: intent.turn.filter(|_| intent.message.is_some()),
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

pub(super) fn intent(db: &mut Connection, value: Intent, now: u64) -> Result<Reply> {
    intent_with_move(db, value, now, None)
}
pub(super) fn intent_fn(db: &mut Connection, value: Intent, now: u64) -> Result<Reply> {
    intent(db, value, now)
}
