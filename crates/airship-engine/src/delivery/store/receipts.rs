use super::*;
use std::{cell::Cell, rc::Rc};

pub(super) fn job(db: &Connection, operation: &str) -> Result<(Action, Value)> {
    let (action, result, kind, digest): (String, Option<String>, String, String) = db.query_row(
        "SELECT j.action,o.result,o.kind,o.payload_hash FROM delivery_jobs j
         JOIN operations o ON o.id=j.operation WHERE j.operation=?1",
        [operation],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )?;
    let action: Action = serde_json::from_str(&action)?;
    if let Some(saved) = result
        && !(kind == "migration_import" && saved == "{}" && matches!(action, Action::Send { .. }))
    {
        return Ok((action, serde_json::from_str(&saved)?));
    }
    let Action::Send {
        unit,
        attachments,
        draft,
        ..
    } = &action
    else {
        return Err(Error::IdempotencyConflict("key_expired"));
    };
    let expected = match kind.as_str() {
        "send" => serde_json::to_vec(&(1u8, &action))?,
        "migration_import" => serde_json::to_vec(&action)?,
        _ => return Err(Error::RevisionChanged),
    };
    let queue = queue(db, unit)?;
    let mut matches = queue
        .messages
        .iter()
        .filter(|message| message.operation == operation);
    let Some(message) = matches.next() else {
        return Err(Error::IdempotencyConflict("key_expired"));
    };
    if queue.unit != *unit
        || matches.next().is_some()
        || message.draft != *draft
        || message.attachments != *attachments
        || hash(&expected) != digest
    {
        return Err(Error::RevisionChanged);
    }
    let result = match message.status.as_str() {
        "pending" | "delivering" => json!({"unit":unit,"result":"queued","operation_id":operation,
            "message_id":message.id,"status":message.status,"revision":queue.revision,
            "attachments":attachments,"delivery":"accepted"}),
        "delivery_unknown" => json!({"unit":unit,"result":"unconfirmed","operation_id":operation,
            "message_id":message.id,"status":message.status,"delivery":"unknown"}),
        _ => return Err(Error::IdempotencyConflict("key_expired")),
    };
    Ok((action, result))
}

pub(super) fn owns_send(db: &Connection, attempt: &Attempt, message: &Message) -> Result<bool> {
    let (action, receipt) = job(db, &message.operation)?;
    Ok(
        matches!(action, Action::Send { unit, draft, .. } if unit == attempt.fence.unit && draft == message.draft)
            && receipt["message_id"] == message.id,
    )
}

pub(super) fn save_send(
    tx: &Transaction<'_>,
    attempt: &Attempt,
    message: &Message,
    now: u64,
) -> Result<()> {
    if attempt.message.as_ref() != Some(&message.id)
        || !owns_send(tx, attempt, message)?
        || attempt
            .operation
            .as_ref()
            .is_some_and(|id| id != &message.operation)
    {
        return Err(Error::RevisionChanged);
    }
    let (phase, outcome, result, delivery) = match message.status.as_str() {
        "delivering" if attempt.submitted_at.is_some() => {
            ("running", "unknown", "queued", "submitted")
        }
        "delivering" => ("running", "unknown", "queued", "attempting"),
        "delivery_unknown" => ("delivery_unknown", "unknown", "unconfirmed", "unknown"),
        "delivered" if message.draft => ("succeeded", "confirmed", "drafted", "drafted"),
        "delivered" => ("succeeded", "confirmed", "sent", "confirmed"),
        _ => return Err(Error::RevisionChanged),
    };
    let mut receipt = json!({
        "unit":attempt.fence.unit,
        "launch_id":attempt.fence.launch,
        "session_id":attempt.fence.session,
        "conversation_revision":attempt.conversation_revision,
        "operation_id":message.operation,
        "message_id":message.id,
        "attempt_id":attempt.id,
        "result":result,
        "delivery":delivery,
    });
    if message.status == "delivering" {
        receipt["reason"] = json!("delivering");
    } else {
        receipt["status"] = json!(message.status);
    }
    if let Some(at) = attempt.submitted_at {
        receipt["submitted_at"] = json!(at);
    }
    if let Some(id) = &message.native_event_id {
        receipt["native_event_id"] = json!(id);
    }
    if let Some(control) = &message.control_receipt {
        receipt["control_receipt"] = json!(control);
    }
    if tx.execute(
        "UPDATE operations SET phase=?1,outcome=?2,revision=revision+1,updated_at=?3,result=?4
         WHERE id=?5",
        params![
            phase,
            outcome,
            integer(now)?,
            receipt.to_string(),
            message.operation
        ],
    )? != 1
    {
        return Err(Error::RevisionChanged);
    }
    Ok(())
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
    save_send(tx, &attempt, message, now)?;
    attempt.confirmed = true;
    attempt.receipt_closed = false;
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

pub(super) fn receipt_diagnostic(
    tx: &Transaction<'_>,
    attempt: &mut Attempt,
    reason: &str,
    terminal: bool,
    now: u64,
) -> Result<bool> {
    if attempt.confirmed
        || attempt.receipt_diagnostic.as_deref() == Some(reason)
            && (!terminal || attempt.receipt_closed)
    {
        return Ok(false);
    }
    attempt.receipt_diagnostic = Some(reason.into());
    attempt.receipt_closed |= terminal;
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
            message.error = Some(reservation::uncertain_error(attempt, reason));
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

fn sent_again(db: &Connection, attempt: &Attempt, evidence: &Evidence) -> Result<bool> {
    let others = if attempt.left_in_composer() {
        "id<>?3 AND (confirmed=0 OR rowid>(SELECT rowid FROM delivery_attempts WHERE id=?3)) AND coalesce(json_extract(payload,'$.input_stage'),'')<>'not_attempted'"
    } else {
        "rowid>(SELECT rowid FROM delivery_attempts WHERE id=?3) AND coalesce(json_extract(payload,'$.input_stage'),'') NOT IN ('reserved','not_attempted')"
    };
    let mut statement = db.prepare(&format!(
        "SELECT payload FROM delivery_attempts WHERE unit=?1 AND launch=?2 AND {others}"
    ))?;
    let mut rows = statement.query(params![
        attempt.fence.unit,
        attempt.fence.launch,
        attempt.id
    ])?;
    let recorded = evidence.source.as_ref().map(|source| source.offset);
    while let Some(row) = rows.next()? {
        let other: Attempt = serde_json::from_str(&row.get::<_, String>(0)?)?;
        if other.source.as_ref().map(|source| source.offset) <= recorded
            && other.receipt_matches(&evidence.text, evidence.native_body.as_deref())
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn confirm(db: &mut Connection, evidence: Evidence, now: u64) -> Result<Reply> {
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
        || attempt.receipt_closed && (attempt.message.is_none() || attempt.control.is_some())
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
    if attempt.message.is_some() {
        let active: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM delivery_pending_attempts WHERE id=?1)",
            [&attempt.id],
            |row| row.get(0),
        )?;
        if !active {
            return Ok(Reply::Updated(false));
        }
    }
    let consumed: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM delivery_native_receipts WHERE unit=?1 AND session=?2 AND native_id=?3)", params![attempt.fence.unit,evidence.session,evidence.native_id], |row| row.get(0))?;
    let owner: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM delivery_receipt_owners WHERE unit=?1 AND attempt=?2)",
        params![attempt.fence.unit, attempt.id],
        |row| row.get(0),
    )?;
    let left = attempt.left_in_composer();
    if left
        && (evidence.native_body.is_none()
            || !attempt.receipt_matches(&evidence.text, evidence.native_body.as_deref())
            || sent_again(&tx, &attempt, &evidence)?)
    {
        return Ok(Reply::Updated(false));
    }
    if !left && !attempt.effect_intended() || attempt.message.is_none() && !owner {
        receipt_diagnostic(
            &tx,
            &mut attempt,
            "No matching input submission was recorded",
            true,
            now,
        )?;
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
        if attempt.message.is_none() {
            receipt_diagnostic(
                &tx,
                &mut attempt,
                "Native input does not match this delivery",
                true,
                now,
            )?;
            tx.commit()?;
        }
        return Ok(Reply::Updated(false));
    }
    if !left && sent_again(&tx, &attempt, &evidence)? {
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
    if attempt.decisions.is_empty()
        && attempt.channel != "draft"
        && attempt.belongs_to(crate::units::conversation::revision(
            &tx,
            &attempt.fence.unit,
        )?)
        && crate::titles::input(&tx, &attempt.fence.unit, &attempt.text)?
    {
        event(&tx, "unit.title_changed", &attempt.fence.unit, 1, now)?;
    }
    attempt.confirmed = true;
    attempt.receipt_closed = false;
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
            save_send(&tx, &attempt, message, now)?;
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

enum Authority<'a> {
    Retained(&'a Connection),
    Live(
        std::path::PathBuf,
        Option<Connection>,
        Rc<Cell<Option<i64>>>,
    ),
}

pub(crate) struct SubmittedInput<'a> {
    authority: Authority<'a>,
    owner: String,
    session: String,
    source: Source,
}

impl<'a> SubmittedInput<'a> {
    pub(crate) fn retained(
        connection: &'a Connection,
        runtime: &str,
        session: &str,
        source: Source,
    ) -> Self {
        Self {
            authority: Authority::Retained(connection),
            owner: runtime.into(),
            session: session.into(),
            source,
        }
    }
    pub(crate) fn session(&self) -> &str {
        &self.session
    }

    fn revision(db: &Connection, unit: &str, session: &str) -> Result<i64> {
        Ok(db.query_row("SELECT coalesce(max(rowid),0) FROM delivery_native_receipts WHERE unit=?1 AND session=?2", params![unit,session], |row| row.get(0))?)
    }

    fn open(path: &std::path::Path) -> Result<Connection> {
        let db = crate::storage::open_connection(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.busy_timeout(std::time::Duration::ZERO)?;
        Ok(db)
    }

    pub(crate) fn current(paths: &crate::paths::Paths, unit: &str, session: &str) -> Result<i64> {
        Self::revision(&Self::open(&paths.database())?, unit, session)
    }

    pub(crate) fn new(
        paths: &crate::paths::Paths,
        unit: &str,
        session: &str,
        source: Source,
        pending: Rc<Cell<Option<i64>>>,
    ) -> Self {
        Self {
            authority: Authority::Live(paths.database(), None, pending),
            owner: unit.into(),
            session: session.into(),
            source,
        }
    }

    fn snapshot<'db>(
        path: &std::path::Path,
        slot: &'db mut Option<Connection>,
    ) -> Result<&'db Connection> {
        Ok(match slot {
            Some(db) => db,
            None => {
                let db = Self::open(path)?;
                db.execute_batch("BEGIN")?;
                slot.insert(db)
            }
        })
    }

    pub(crate) fn launches(&mut self) -> Result<Vec<(Option<String>, Option<String>)>> {
        let (connection, owner) = match &mut self.authority {
            Authority::Retained(db) => (*db, "runtime"),
            Authority::Live(path, slot, _) => (Self::snapshot(path, slot)?, "unit"),
        };
        let mut statement = connection.prepare_cached(&format!(
            "SELECT json_extract(s.spec,'$.launch.brief'),json_extract(s.spec,'$.launch.prompt')
             FROM retained_sessions r JOIN unit_launch_specs s ON s.launch=r.launch
             WHERE r.{owner}=?1 AND r.session=?2"
        ))?;
        let rows = statement.query_map(params![self.owner, self.session], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn matches(
        &mut self,
        id: &str,
        offset: u64,
        native: &str,
        body: &str,
    ) -> Result<bool> {
        let (connection, sql, pending) = match &mut self.authority {
            Authority::Retained(db) => (*db,
                "SELECT a.payload FROM delivery_native_receipts r JOIN delivery_attempts a ON a.id=r.attempt
                 WHERE r.unit IN (SELECT unit FROM retained_sessions WHERE runtime=?1 AND session=?2)
                 AND r.session=?2 AND r.native_id=?3 AND a.unit=r.unit AND a.confirmed=1", None),
            Authority::Live(path, slot, pending) => {
                (Self::snapshot(path, slot)?, "SELECT a.payload FROM delivery_native_receipts r JOIN delivery_attempts a ON a.id=r.attempt
                 WHERE r.unit=?1 AND r.session=?2 AND r.native_id=?3 AND a.unit=r.unit AND a.confirmed=1", Some(pending))
            }
        };
        let mut statement = connection.prepare_cached(sql)?;
        let mut rows = statement.query(params![self.owner, self.session, id])?;
        let mut found = false;
        while let Some(row) = rows.next()? {
            found = true;
            let attempt: Attempt = serde_json::from_str(&row.get::<_, String>(0)?)?;
            if attempt.source.as_ref().is_some_and(|source| {
                source.path == self.source.path
                    && source.device == self.source.device
                    && source.inode == self.source.inode
                    && source.offset <= offset
            }) && attempt.receipt_matches(native, Some(body))
            {
                return Ok(true);
            }
        }
        if !found
            && let Some(pending) = pending
            && pending.get().is_none()
        {
            pending.set(Some(Self::revision(
                connection,
                &self.owner,
                &self.session,
            )?));
        }
        Ok(false)
    }
}
