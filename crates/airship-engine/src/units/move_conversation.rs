use crate::{
    moves::Record,
    storage::{self, Error, Result},
};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Snapshot {
    pub revision: u64,
    pub session_id: Option<String>,
    pub input_seen: bool,
    pub history_seen: bool,
    pub transcript_bound: bool,
}

pub(crate) fn snapshot(record: &Record) -> Result<Snapshot> {
    let value = record
        .spec
        .get("conversation")
        .ok_or(Error::InvalidRequest("move_conversation_unavailable"))?;
    serde_json::from_value(value.clone()).map_err(Into::into)
}

pub(crate) fn capture(db: &Connection, record: &mut Record, refresh: bool) -> Result<()> {
    let (launch, session): (String, Option<String>) = db.query_row(
        "SELECT launch_id,session_id FROM units WHERE id=?1 AND closed IS NULL",
        [&record.binding.unit],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if launch != record.binding.source_launch
        || record.spec["session_id"].as_str() != session.as_deref()
    {
        return Err(Error::RevisionChanged);
    }
    let revision = super::conversation::revision(db, &record.binding.unit)?;
    let prior = if refresh && record.spec.get("conversation").is_some() {
        Some(snapshot(record)?)
    } else {
        None
    };
    if prior
        .as_ref()
        .is_some_and(|prior| prior.revision != revision || prior.session_id != session)
    {
        return Err(Error::RevisionChanged);
    }
    let state = super::conversation::read(db, &record.binding.unit, &launch)?;
    let captured = Snapshot {
        revision,
        session_id: session,
        input_seen: state.input_seen || prior.as_ref().is_some_and(|prior| prior.input_seen),
        history_seen: state.history_seen || prior.as_ref().is_some_and(|prior| prior.history_seen),
        transcript_bound: state.transcript_bound
            || prior.as_ref().is_some_and(|prior| prior.transcript_bound),
    };
    let spec = record
        .spec
        .as_object_mut()
        .ok_or(Error::InvalidRequest("move_spec"))?;
    if let Some(unit) = spec.get_mut("unit") {
        if unit["id"] != record.binding.unit
            || unit["launch_id"] != launch
            || unit["session_id"].as_str() != captured.session_id.as_deref()
            || refresh && unit["conversation_revision"].as_u64().unwrap_or(0) != captured.revision
        {
            return Err(Error::RevisionChanged);
        }
        unit.as_object_mut()
            .ok_or(Error::InvalidRequest("move_unit"))?
            .insert("conversation_revision".into(), captured.revision.into());
    }
    spec.insert("conversation".into(), serde_json::to_value(captured)?);
    Ok(())
}

fn generation(db: &Connection, unit: &str, revision: u64) -> Result<()> {
    db.execute("INSERT INTO unit_conversation_generations VALUES(?1,?2) ON CONFLICT(unit) DO UPDATE SET revision=excluded.revision",params![unit,storage::db(revision)?])?;
    Ok(())
}

pub(crate) fn import(db: &Connection, record: &Record, unit: &super::Unit) -> Result<()> {
    let captured = snapshot(record)?;
    if captured.revision != unit.conversation_revision
        || captured.session_id != unit.session_id
        || super::conversation::revision(db, &unit.id)? > captured.revision
    {
        return Err(Error::RevisionChanged);
    }
    generation(db, &unit.id, captured.revision)?;
    db.execute("INSERT INTO unit_conversation_facts VALUES(?1,?2,0,?3,?4,0) ON CONFLICT(launch,revision) DO UPDATE SET input_seen=max(input_seen,excluded.input_seen),history_seen=max(history_seen,excluded.history_seen)",params![unit.launch_id,storage::db(captured.revision)?,captured.input_seen,captured.history_seen])?;
    Ok(())
}

pub(crate) fn launch(
    db: &Connection,
    record: &Record,
    launch: &str,
    spec: &super::Spec,
    rollback: bool,
) -> Result<()> {
    let captured = snapshot(record)?;
    let command = spec.runner.is_some() || super::plain::is_plain(spec);
    let exact = rollback || record.spec["strategy"] == "resume" || command;
    if !exact && !matches!(record.spec["strategy"].as_str(), Some("fresh" | "handoff")) {
        return Err(Error::InvalidRequest("move_strategy"));
    }
    if exact
        && !command
        && (!captured.transcript_bound
            || captured.session_id.is_none()
            || spec.launch.resume_id != captured.session_id
            || spec.launch.session_id != captured.session_id)
    {
        return Err(Error::InvalidRequest("move_conversation_unavailable"));
    }
    if !exact
        && (spec.launch.resume_id.is_some()
            || spec
                .launch
                .session_id
                .as_ref()
                .is_some_and(|session| captured.session_id.as_ref() == Some(session)))
    {
        return Err(Error::RevisionChanged);
    }
    let revision = if exact {
        captured.revision
    } else {
        captured
            .revision
            .checked_add(1)
            .ok_or(Error::RevisionChanged)?
    };
    generation(db, &record.binding.unit, revision)?;
    let prior = super::conversation::State {
        fresh_launch: !exact,
        input_seen: exact && captured.input_seen,
        history_seen: exact && captured.history_seen,
        transcript_bound: false,
    };
    super::conversation::initialize(db, launch, revision, Some(&prior))
}
