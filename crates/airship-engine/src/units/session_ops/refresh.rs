use super::*;
use crate::notifications::Kind;

pub(super) fn submitted(connection: &Connection, key: &str) -> Result<Reply> {
    let operation = connection
        .query_row(
            "SELECT id FROM operations WHERE generation=(SELECT generation FROM meta WHERE singleton=1) AND request_key=?1 AND kind='send'",
            [key],
            |row| row.get(0),
        )
        .optional()?;
    Ok(Reply::Submitted(operation))
}

pub(super) fn transition(
    transaction: &rusqlite::Transaction<'_>,
    transition: Transition,
    now: u64,
) -> Result<Reply> {
    let Transition {
        unit,
        launch,
        expected,
        cycle,
        cooldown_until,
        failure,
    } = transition;
    crate::units::move_hooks::require_available(transaction, &unit)?;
    let valid: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM units WHERE id=?1 AND launch_id=?2 AND closed IS NULL AND (phase='live' OR ?3))",
        params![unit, launch, cycle.is_none()],
        |row| row.get(0),
    )?;
    if !valid {
        return Err(Error::RevisionChanged);
    }
    let mut saved = state(transaction, &unit)?;
    let previous = saved.refresh.take();
    if previous
        .as_ref()
        .map(|cycle| format!("{}:{}", cycle.id, cycle.phase))
        != expected
    {
        return Err(Error::RevisionChanged);
    }
    if let Some(next) = &cycle
        && next.phase == "handoff"
        && previous
            .as_ref()
            .is_some_and(|previous| previous.phase == "handoff_intent")
        && next.operation.is_some()
    {
        let target: String = transaction.query_row(
            "SELECT host||':'||name FROM units WHERE id=?1",
            [&unit],
            |row| row.get(0),
        )?;
        transaction.execute("UPDATE operations SET phase='succeeded',outcome='succeeded',result=?1,updated_at=?2 WHERE request_key=?3 AND kind='refresh' AND phase='running'",params![serde_json::json!({"command":"refresh","result":{"unit":target,"mode":"handoff","phase":"handoff"}}).to_string(),db(now)?,next.id])?;
    }
    if let Some(operation) = previous
        .as_ref()
        .and_then(|previous| previous.operation.as_deref())
        && cycle.as_ref().and_then(|next| next.operation.as_deref()) != Some(operation)
    {
        crate::delivery::store::withdraw_unsent(transaction, &unit, operation, now)?;
    }
    if cycle.is_none()
        && let Some(previous) = &previous
    {
        let name: String =
            transaction.query_row("SELECT name FROM units WHERE id=?1", [&unit], |row| {
                row.get(0)
            })?;
        let success = previous.phase == "resuming" && failure.is_none();
        let (kind, title) = if success {
            (Kind::Refreshed, "{unit}: context refreshed")
        } else {
            (Kind::RefreshGiveup, "{unit}: refresh stopped")
        };
        let cleared = matches!(
            previous.phase.as_str(),
            "clearing" | "resuming_intent" | "resuming"
        );
        crate::notifications::emit(
            transaction,
            &crate::notifications::Event {
                kind,
                unit: Some(name.clone()),
                title: title.into(),
                body: failure.clone().unwrap_or_default(),
                key: format!("refresh:{name}:{}", previous.id),
                data: serde_json::json!({"cycle":previous.id,"cleared":cleared}),
            },
            now,
        )?;
    }
    saved.refresh = cycle;
    saved.refresh_failure = failure;
    saved.cooldown_until = cooldown_until;
    transaction.execute("INSERT INTO unit_session_state VALUES(?1,?2) ON CONFLICT(unit) DO UPDATE SET payload=excluded.payload",params![unit,serde_json::to_string(&saved)?])?;
    changed(transaction, &unit, now)?;
    Ok(Reply::State(Box::new(saved)))
}
