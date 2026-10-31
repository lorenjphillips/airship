use crate::storage::{self, Result};
use rusqlite::{Connection, params};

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
    pub transcript_bound: bool,
}

impl State {
    pub fn first_input(&self) -> bool {
        self.fresh_launch && !self.input_seen && !self.transcript_bound
    }
}

pub(crate) fn read(db: &Connection, unit: &str, launch: &str) -> Result<State> {
    let fresh_launch = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM units u JOIN unit_launches l ON l.id=u.launch_id JOIN unit_jobs j ON j.launch=l.id WHERE u.id=?1 AND l.id=?2 AND ((l.previous IS NULL AND j.command='start' AND (EXISTS(SELECT 1 FROM unit_fresh_launches f WHERE f.launch=l.id) OR EXISTS(SELECT 1 FROM events e WHERE e.entity_id=u.id AND e.kind='unit.changed' AND e.revision=1 AND json_extract(e.payload,'$.phase')='launch_intent'))) OR (j.command='restart' AND EXISTS(SELECT 1 FROM unit_fresh_launches f WHERE f.launch=l.id))) AND json_extract(j.spec,'$.launch.mode')='tui' AND json_extract(j.spec,'$.launch.resume_id') IS NULL AND json_extract(j.spec,'$.launch.prompt') IS NULL AND json_extract(j.spec,'$.runner') IS NULL AND NOT EXISTS(SELECT 1 FROM unit_session_state s WHERE s.unit=u.id AND json_extract(s.payload,'$.adoption') IS NOT NULL))",
        params![unit, launch], |row| row.get(0),
    )?;
    let input_seen = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM unit_conversation_inputs WHERE launch=?2) OR EXISTS(SELECT 1 FROM delivery_attempts WHERE unit=?1 AND launch=?2) OR EXISTS(SELECT 1 FROM runtime_observations WHERE unit=?1 AND launch=?2 AND json_extract(data,'$.submitted_at') IS NOT NULL) OR EXISTS(SELECT 1 FROM runtime_transcript_events WHERE unit=?1 AND launch=?2 AND json_extract(payload,'$.kind')='user')",
        params![unit, launch], |row| row.get(0),
    )?;
    let transcript_bound = db.query_row(
        "SELECT CASE WHEN EXISTS(SELECT 1 FROM unit_conversation_transcripts WHERE launch=?1) OR EXISTS(SELECT 1 FROM runtime_observations WHERE launch=?1 AND json_extract(data,'$.complete')=1) OR EXISTS(SELECT 1 FROM unit_session_bindings WHERE launch=?1) THEN 1 ELSE EXISTS(SELECT 1 FROM events WHERE entity_id=?2 AND kind='runtime.observed' AND json_extract(payload,'$.launch')=?1 AND (json_extract(payload,'$.complete')=1 OR json_extract(payload,'$.events')>0)) END",
        params![launch,unit],
        |row| row.get(0),
    )?;
    Ok(State {
        fresh_launch,
        input_seen,
        transcript_bound,
    })
}

pub(crate) fn record_input(db: &Connection, launch: &str) -> Result<()> {
    db.execute(
        "INSERT OR IGNORE INTO unit_conversation_inputs VALUES(?1)",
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
