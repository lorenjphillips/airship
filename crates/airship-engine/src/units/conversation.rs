use crate::storage::{self, Result};
use rusqlite::{Connection, OptionalExtension, params};

pub(crate) fn revision(db: &Connection, unit: &str) -> Result<u64> {
    db.query_row(
        "SELECT coalesce((SELECT revision FROM unit_conversation_generations WHERE unit=?1),0)",
        [unit],
        |row| storage::unsigned(row, 0),
    )
    .map_err(Into::into)
}

#[derive(Clone, Debug)]
pub struct State {
    pub fresh_launch: bool,
    pub input_seen: bool,
    pub history_seen: bool,
    pub transcript_bound: bool,
}

impl State {
    pub fn first_input(&self) -> bool {
        (self.fresh_launch || self.transcript_bound) && !self.input_seen && !self.history_seen
    }

    pub fn unused_launch(&self) -> bool {
        self.first_input() && !self.transcript_bound
    }
}

pub(crate) const FRESH_LAUNCH: &str = "SELECT EXISTS(SELECT 1 FROM units u JOIN unit_launches l ON l.id=u.launch_id JOIN unit_jobs j ON j.launch=l.id WHERE u.id=?1 AND l.id=?2 AND ((l.previous IS NULL AND j.command='start' AND (EXISTS(SELECT 1 FROM unit_fresh_launches f WHERE f.launch=l.id) OR EXISTS(SELECT 1 FROM events e WHERE e.entity_id=u.id AND e.kind='unit.changed' AND e.revision=1 AND json_extract(e.payload,'$.phase')='launch_intent'))) OR (j.command='restart' AND EXISTS(SELECT 1 FROM unit_fresh_launches f WHERE f.launch=l.id))) AND json_extract(j.spec,'$.launch.mode')='tui' AND json_extract(j.spec,'$.launch.resume_id') IS NULL AND json_extract(j.spec,'$.launch.prompt') IS NULL AND json_extract(j.spec,'$.runner') IS NULL AND NOT EXISTS(SELECT 1 FROM unit_session_state s WHERE s.unit=u.id AND json_extract(s.payload,'$.adoption') IS NOT NULL))";

pub(crate) fn read(db: &Connection, unit: &str, launch: &str) -> Result<State> {
    let current_revision = revision(db, unit)?;
    let facts: Option<(bool, bool, bool, bool)> = db.query_row(
        "SELECT cleared,input_seen,history_seen,source_bound FROM unit_conversation_facts WHERE launch=?1 AND revision=?2",
        params![launch, storage::db(current_revision)?],
        |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?)),
    ).optional()?;
    let input_seen = if let Some((_, input, _, _)) = facts {
        input || db.query_row("SELECT EXISTS(SELECT 1 FROM delivery_attempts WHERE unit=?1 AND launch=?2 AND coalesce(json_extract(payload,'$.input_stage'),'') NOT IN ('reserved','not_attempted') AND coalesce(json_extract(payload,'$.conversation_revision'),0)=?3 AND (json_extract(payload,'$.channel')<>'draft' OR confirmed=0))", params![unit, launch, storage::db(current_revision)?], |row| row.get(0))?
    } else {
        db.query_row(
        "SELECT EXISTS(SELECT 1 FROM unit_conversation_inputs WHERE launch=?2) OR EXISTS(SELECT 1 FROM delivery_attempts WHERE unit=?1 AND launch=?2 AND coalesce(json_extract(payload,'$.input_stage'),'') NOT IN ('reserved','not_attempted')) OR EXISTS(SELECT 1 FROM runtime_observations WHERE unit=?1 AND launch=?2 AND json_extract(data,'$.submitted_at') IS NOT NULL) OR EXISTS(SELECT 1 FROM runtime_transcript_events WHERE unit=?1 AND launch=?2 AND json_extract(payload,'$.kind')='user')",
        params![unit, launch], |row| row.get(0),
    )?
    };
    let history_seen = if let Some((_, _, history, _)) = facts {
        history
    } else {
        db.query_row(
        "SELECT CASE WHEN EXISTS(SELECT 1 FROM unit_conversation_transcripts WHERE launch=?1) OR EXISTS(SELECT 1 FROM runtime_observations WHERE launch=?1 AND json_extract(data,'$.complete')=1) OR EXISTS(SELECT 1 FROM unit_session_bindings WHERE launch=?1) THEN 1 ELSE EXISTS(SELECT 1 FROM events WHERE entity_id=?2 AND kind='runtime.observed' AND json_extract(payload,'$.launch')=?1 AND (json_extract(payload,'$.complete')=1 OR json_extract(payload,'$.events')>0)) END",
        params![launch,unit],
        |row| row.get(0),
    )?
    };
    let transcript_bound = facts.is_some_and(|(_,_,_,bound)|bound) || db.query_row("SELECT EXISTS(SELECT 1 FROM unit_session_bindings b JOIN units u ON u.launch_id=b.launch AND u.session_id=b.session WHERE b.launch=?1 AND u.id=?2 AND b.evidence<>'\"ClearingHook\"')", params![launch, unit], |row| row.get::<_, bool>(0))?;
    let fresh_launch = facts.is_some_and(|(cleared, _, _, _)| cleared)
        || current_revision == 0
            && db.query_row(FRESH_LAUNCH, params![unit, launch], |row| row.get(0))?;
    Ok(State {
        fresh_launch,
        input_seen,
        history_seen,
        transcript_bound,
    })
}

pub(crate) fn starting(db: &Connection, unit: &str, launch: &str) -> Result<bool> {
    db.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM delivery_attempts WHERE unit=?1 AND launch=?2 AND coalesce(json_extract(payload,'$.input_stage'),'') NOT IN ('reserved','not_attempted')) AND NOT EXISTS(SELECT 1 FROM runtime_observations WHERE unit=?1 AND launch=?2 AND json_extract(data,'$.submitted_at') IS NOT NULL) AND NOT EXISTS(SELECT 1 FROM unit_session_bindings WHERE launch=?2 AND json_extract(evidence,'$.StartingTranscript') IS NULL) AND NOT EXISTS(SELECT 1 FROM unit_launch_specs WHERE launch=?2 AND json_extract(spec,'$.launch.prompt') IS NOT NULL) AND NOT EXISTS(SELECT 1 FROM runtime_transcript_events e JOIN unit_launches l ON l.id=e.launch WHERE e.unit=?1 AND e.launch=?2 AND json_extract(e.payload,'$.kind')='user' AND json_extract(e.payload,'$.ts')>l.created_at)",
        params![unit, launch],
        |row| row.get(0),
    )
    .map_err(Into::into)
}

pub(crate) fn record_input(db: &Connection, launch: &str) -> Result<()> {
    let current = preserve(db, launch)?;
    db.execute(
        "UPDATE unit_conversation_facts SET input_seen=1 WHERE launch=?1 AND revision=?2 AND input_seen=0",
        params![launch, storage::db(current)?],
    )?;
    db.execute(
        "INSERT OR IGNORE INTO unit_conversation_inputs VALUES(?1)",
        [launch],
    )?;
    Ok(())
}

pub(crate) fn preserve(db: &Connection, launch: &str) -> Result<u64> {
    let unit: String = db.query_row(
        "SELECT unit_id FROM unit_launches WHERE id=?1",
        [launch],
        |row| row.get(0),
    )?;
    let current = revision(db, &unit)?;
    let preserved: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM unit_conversation_facts WHERE launch=?1 AND revision=?2)",
        params![launch, storage::db(current)?],
        |row| row.get(0),
    )?;
    if preserved {
        return Ok(current);
    }
    let saved = read(db, &unit, launch)?;
    db.execute(
        "INSERT OR IGNORE INTO unit_conversation_facts VALUES(?1,?2,0,?3,?4,?5)",
        params![
            launch,
            storage::db(current)?,
            saved.input_seen,
            saved.history_seen,
            saved.transcript_bound
        ],
    )?;
    Ok(current)
}

pub(crate) fn initialize(
    db: &Connection,
    launch: &str,
    revision: u64,
    prior: Option<&State>,
) -> Result<()> {
    db.execute(
        "INSERT INTO unit_conversation_facts VALUES(?1,?2,?3,?4,?5,0)",
        params![
            launch,
            storage::db(revision)?,
            prior.is_some_and(State::unused_launch),
            prior.is_some_and(|state| state.input_seen),
            prior.is_some_and(|state| state.history_seen)
        ],
    )?;
    Ok(())
}

pub(crate) fn begin(db: &Connection, unit: &super::Unit) -> Result<()> {
    initialize(db, &unit.launch_id, unit.conversation_revision, None)?;
    let usable = |prompt: &&String| crate::titles::phrase(prompt) != "New conversation";
    if let Some(prompt) = unit.spec.launch.prompt.as_ref().filter(usable) {
        crate::titles::input(db, &unit.id, prompt)?;
    }
    Ok(())
}

pub(crate) fn clear(db: &Connection, unit: &str, launch: &str, revision: u64) -> Result<()> {
    db.execute(
        "DELETE FROM conversation_titles WHERE unit=?1 AND key LIKE 'launch:%'",
        [unit],
    )?;
    db.execute(
        "INSERT INTO unit_conversation_facts VALUES(?1,?2,1,0,0,0)",
        params![launch, storage::db(revision)?],
    )?;
    db.execute(
        "DELETE FROM runtime_observations WHERE unit=?1 AND launch=?2",
        params![unit, launch],
    )?;
    db.execute(
        "DELETE FROM runtime_transcript_events WHERE unit=?1 AND launch=?2",
        params![unit, launch],
    )?;
    Ok(())
}

pub(crate) fn record_source(db: &Connection, launch: &str) -> Result<()> {
    let current = preserve(db, launch)?;
    db.execute(
        "UPDATE unit_conversation_facts SET source_bound=1 WHERE launch=?1 AND revision=?2 AND source_bound=0",
        params![launch, storage::db(current)?],
    )?;
    Ok(())
}

pub(crate) fn record_history(db: &Connection, launch: &str) -> Result<()> {
    let current = preserve(db, launch)?;
    db.execute(
        "UPDATE unit_conversation_facts SET history_seen=1 WHERE launch=?1 AND revision=?2 AND history_seen=0",
        params![launch, storage::db(current)?],
    )?;
    db.execute(
        "INSERT OR IGNORE INTO unit_conversation_transcripts VALUES(?1)",
        [launch],
    )?;
    Ok(())
}

pub async fn state(writer: &storage::Writer, unit: &str, launch: &str) -> Result<State> {
    match super::request(
        writer,
        super::Request::Conversation {
            unit: unit.into(),
            launch: launch.into(),
        },
    )
    .await?
    {
        super::Reply::Conversation(state) => Ok(state),
        _ => Err(storage::Error::InvalidRequest("conversation reply")),
    }
}
