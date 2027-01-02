use super::*;

fn operator(authorization: &Authorization) -> Result<()> {
    if !matches!(authorization.inspect, InspectionScope::Operator) {
        return Err(Error::Refused);
    }
    Ok(())
}

fn require_answerable(tx: &Transaction<'_>, saved: &Decision) -> Result<()> {
    if let crate::decisions::Asker::Unit { unit } = &saved.input.asker
        && crate::units::move_hooks::lease(tx, unit)?.is_some()
    {
        return Err(code("decision_moving"));
    }
    Ok(())
}

fn framework_message(
    tx: &Transaction<'_>,
    unit: &str,
    launch: &str,
    message: &FrameworkMessage,
    now: u64,
) -> Result<()> {
    use crate::units::{lineage, move_hooks, session_ops};
    move_hooks::require_available(tx, unit)?;
    let valid: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM units WHERE id=?1 AND launch_id=?2 AND closed IS NULL AND phase='live')",
        params![unit,launch], |row| row.get(0),
    )?;
    let mut saved = session_ops::state(tx, unit)?;
    if !valid
        || saved.disabled
        || saved.refresh.is_some()
        || saved.framework_sent_at != 0
            && now < saved.framework_sent_at.saturating_add(message.min_gap)
    {
        return Err(Error::RevisionChanged);
    }
    let mut seen = std::collections::HashSet::new();
    for (child, generation) in &message.completions {
        let id = lineage::unit_id(child);
        if !seen.insert((id, generation)) || saved.has_receipt(id, generation) {
            return Err(Error::RevisionChanged);
        }
    }
    let mut receipts = Vec::new();
    for (child, generation) in &message.completions {
        let id = lineage::unit_id(child);
        if id != child {
            receipts.push(format!("{id}:{generation}"));
            continue;
        }
        let parent = tx
            .query_row(
                "SELECT json_extract(spec,'$.parent') FROM units WHERE id=?1 AND launch_id=?2",
                params![child, generation],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten();
        if child == unit || parent.as_deref().map(lineage::unit_id) != Some(unit) {
            return Err(Error::RevisionChanged);
        }
        let mut state = session_ops::state(tx, child)?;
        if state.reported_launch.as_ref() == Some(generation) {
            return Err(Error::RevisionChanged);
        }
        state.reported_launch = Some(generation.clone());
        session_ops::save(tx, child, &state)?;
    }
    if !receipts.is_empty() {
        saved.merge_receipts(&receipts);
    }
    if let Some(finding) = &message.finding {
        crate::framework::jobs::remember(tx, finding)?;
    }
    saved.framework_sent_at = now;
    session_ops::save(tx, unit, &saved)
}

fn remove(tx: &Transaction<'_>, queue: &mut Queue, message: &Message, now: u64) -> Result<()> {
    let (outcome, result) = if message.status == "delivery_unknown" {
        let (_, mut receipt) = receipts::job(tx, &message.operation)?;
        if receipt["message_id"] != message.id {
            return Err(Error::RevisionChanged);
        }
        receipt["status"] = json!("dismissed");
        receipt["result"] = json!("unconfirmed");
        receipt["delivery"] = json!("unknown");
        ("unknown", receipt)
    } else {
        (
            "confirmed",
            json!({"unit":queue.unit,"result":"cancelled","operation_id":message.operation,"message_id":message.id,"status":"cancelled"}),
        )
    };
    tx.execute("UPDATE operations SET phase='cancelled',outcome=?4,revision=revision+1,updated_at=?1,result=?2 WHERE id=?3",
        params![integer(now)?,result.to_string(),message.operation,outcome])?;
    queue.messages.retain(|saved| saved.id != message.id);
    Ok(())
}

pub(crate) fn withdraw_unsent(
    tx: &Transaction<'_>,
    unit: &str,
    operation: &str,
    now: u64,
) -> Result<()> {
    let mut queue = queue(tx, unit)?;
    let found = queue
        .messages
        .iter()
        .find(|message| message.operation == operation);
    match found.cloned() {
        Some(message) if message.status == "pending" => {
            remove(tx, &mut queue, &message, now)?;
            save_queue(tx, &mut queue, now)
        }
        Some(message) if message.status == "delivering" => Err(Error::RevisionChanged),
        _ => Ok(()),
    }
}

pub(super) fn withdraw(db: &mut Connection, unit: &str, id: &str, now: u64) -> Result<Reply> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut queue = queue(&tx, unit)?;
    let found = queue
        .messages
        .iter()
        .find(|message| message.id == id && message.status == "pending" && message.nudge.is_some());
    let Some(message) = found.cloned() else {
        return Ok(Reply::Updated(false));
    };
    remove(&tx, &mut queue, &message, now)?;
    save_queue(&tx, &mut queue, now)?;
    tx.commit()?;
    Ok(Reply::Updated(true))
}

pub(super) fn lookup_send(db: &Connection, mutation: &Mutation) -> Result<Reply> {
    if !matches!(mutation.action, Action::Send { .. }) || mutation.dry_run {
        return Err(Error::InvalidRequest("send lookup"));
    }
    let digest = hash(&serde_json::to_vec(&(1u8, &mutation.action))?);
    Ok(previous(db, mutation, &digest)?.unwrap_or(Reply::Missing))
}

fn previous(db: &Connection, mutation: &Mutation, digest: &str) -> Result<Option<Reply>> {
    let issued =
        integer(mutation.key.issued_at).map_err(|_| Error::IdempotencyConflict("key_expired"))?;
    let (generation, operation, matches): (String, Option<String>, Option<bool>) = db.query_row(
        "SELECT m.generation, o.id, o.principal_key=?2 AND o.payload_hash=?3 AND o.issued_at=?4
         FROM meta m LEFT JOIN operations o ON o.generation=m.generation AND o.request_key=?1
         WHERE m.singleton=1",
        params![
            mutation.key.random,
            mutation.authorization.principal_key,
            digest,
            issued
        ],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    if generation != mutation.generation {
        return Err(Error::IdempotencyConflict("generation"));
    }
    let Some(operation) = operation else {
        return Ok(None);
    };
    if matches != Some(true) {
        return Err(Error::IdempotencyConflict("payload"));
    }
    let (_, result) = receipts::job(db, &operation)?;
    if mutation.dry_run {
        return Ok(Some(Reply::Result(
            json!({"dry_run":true,"validated":true,"plan":result}),
        )));
    }
    Ok(Some(Reply::Accepted {
        operation,
        result,
        seq: db.query_row("SELECT coalesce(max(seq),0) FROM events", [], |row| {
            unsigned(row, 0)
        })?,
    }))
}

pub(super) fn mutation(
    db: &mut Connection,
    mutation: Mutation,
    now: u64,
    framework: Option<FrameworkMessage>,
) -> Result<Reply> {
    let canonical = serde_json::to_vec(&(1u8, &mutation.action))?;
    let digest = hash(&canonical);
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(reply) = previous(&tx, &mutation, &digest)? {
        return Ok(reply);
    }
    let Mutation {
        authorization,
        generation,
        key,
        action,
        dry_run,
        answered_by,
    } = mutation;
    let (policy, floor) = tx.query_row(
        "SELECT policy_revision,clock_floor FROM meta WHERE singleton=1",
        [],
        |row| Ok((unsigned(row, 0)?, unsigned(row, 1)?)),
    )?;
    let now = now.max(floor);
    key.validate(now)?;
    if authorization.policy_revision != policy {
        return Err(Error::RevisionChanged);
    }
    let (count, running) = crate::storage::generation_counts(&tx, &generation)?;
    if count >= 180000 || running >= 1024 {
        return Err(Error::StoreBusy);
    }
    let operation = format!("op-{}", random_hex(16)?);
    if let Some(message) = &framework {
        let Action::Send {
            unit,
            launch: Some(launch),
            ..
        } = &action
        else {
            return Err(Error::InvalidRequest("framework send"));
        };
        framework_message(&tx, unit, launch, message, now)?;
    }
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
                .filter(|message| matches!(message.status.as_str(), "pending" | "delivering"))
                .count()
                >= 20
            {
                return Err(code("outbox_full"));
            }
            let tick = framework.as_ref().map(FrameworkMessage::tick);
            let replaced: Vec<_> = queue
                .messages
                .iter()
                .filter(|message| message.status == "pending" && message.tick.is_some())
                .filter(|message| message.tick == tick && tick.as_deref() != Some(COMPLETION))
                .cloned()
                .collect();
            for message in &replaced {
                remove(&tx, &mut queue, message, now)?;
            }
            let id = format!("m-{}", random_hex(12)?);
            queue.messages.push(Message {
                tick,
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
                nudge: framework.as_ref().and_then(|message| message.nudge.clone()),
                operation: operation.clone(),
                draft: *draft,
            });
            save_queue(&tx, &mut queue, now)?;
            json!({"unit":unit,"result":"queued","operation_id":operation,"message_id":id,"status":"pending","revision":queue.revision,"attachments":attachments,"delivery":"accepted"})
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
                    if !matches!(message.status.as_str(), "pending" | "delivery_unknown") {
                        return Err(code("queue_delivering"));
                    }
                    let message = message.clone();
                    remove(&tx, &mut queue, &message, now)?;
                }
                Action::Reorder { ids, .. } => {
                    if queue
                        .messages
                        .iter()
                        .any(|message| message.status == "delivering")
                    {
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
            require_answerable(&tx, &saved)?;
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
        Action::SettingsApproved {
            id,
            revision,
            key,
            pushed,
            pending,
        } => {
            kind = "answer";
            operator(&authorization)?;
            let saved = decision(&tx, id)?;
            require_answerable(&tx, &saved)?;
            let mut action = saved.input.action.clone().unwrap_or_default();
            crate::config::proposals::validate(&action)?;
            if saved.status != "open" || saved.revision != *revision {
                return Err(Error::RevisionChanged);
            }
            if action["applied"]["key"] != *key
                || action["applied"]["phase"] != "applied"
                || pushed.len() + pending.len() > 64
            {
                return Err(Error::Refused);
            }
            let summary = action["summary"].as_str().unwrap_or_default().to_owned();
            let answer = if pending.is_empty() {
                format!("Applied: {summary}")
            } else {
                format!(
                    "Applied on the controller: {summary}; push pending to {} (airship config push retries)",
                    pending.join(", ")
                )
            };
            action["applied"]["approved"] =
                json!({"revision":revision,"pushed":pushed,"pending":pending});
            tx.execute(
                "UPDATE decision_actions SET content=?2 WHERE decision=?1",
                params![id, action.to_string()],
            )?;
            tx.execute("UPDATE decisions SET status='answered',answer=?1,answered_at=?2,answered_by=?4,updated_at=?2,revision=revision+1 WHERE id=?3",params![answer,integer(now)?,id,answered_by.as_ref().map(Value::to_string).unwrap_or_else(||json!({"kind":"operator","client":"cli","host":saved.host}).to_string())])?;
            event(&tx, "decision.answered", id, saved.revision + 1, now)?;
            json!({"decision":decision_public(&decision(&tx,id)?,now,None),"delivery":if saved.delivery=="poll" {"poll"} else {"queued"},"reason":"approved","pushed":pushed,"pending":pending})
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
            require_answerable(&tx, &saved)?;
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
            let verbatim =
                text.as_deref().map(str::trim) == Some(saved.input.recommendation.trim());
            if saved.input.action.as_ref().is_some_and(|action| {
                *accept || choose.is_some() || verbatim || !action["applied"].is_null()
            }) {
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
                require_answerable(&tx, &saved)?;
                tx.execute("UPDATE decisions SET status='answered',answer=recommendation,answered_at=?1,answered_by=?3,updated_at=?1,revision=revision+1 WHERE id=?2",params![integer(now)?,saved.id,answered_by.as_ref().map(Value::to_string).unwrap_or_else(||json!({"kind":"operator","client":"cli","host":saved.host}).to_string())])?;
                event(&tx, "decision.answered", &saved.id, saved.revision + 1, now)?;
                answered.push(saved.id);
            }
            json!({"answered":answered,"skipped":skipped})
        }
        Action::Control {
            unit,
            conversation_revision,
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
            if let Some(expected) = conversation_revision
                && *expected != crate::units::conversation::revision(&tx, unit)?
            {
                return Err(code("busy"));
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
        "INSERT INTO delivery_jobs(operation,action,armed) VALUES(?1,?2,?3)",
        params![
            operation,
            serde_json::to_string(&action)?,
            framework.is_some()
        ],
    )?;
    event(&tx, "delivery.accepted", &operation, 1, now)?;
    if framework.is_some() {
        event(&tx, "delivery.ready", &operation, 2, now)?;
    }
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
