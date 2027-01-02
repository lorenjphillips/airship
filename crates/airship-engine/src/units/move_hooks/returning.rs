use crate::{
    moves::Record,
    storage::{Error, Result},
    units::{Unit, store},
};
use rusqlite::{Transaction, params};

pub(super) fn save(tx: &Transaction<'_>, id: &str, incoming: &Unit) -> Result<()> {
    let saved = tx.execute(
        "INSERT INTO move_returns
         SELECT ?1,u.id,u.name,u.host,u.spec,u.launch_id,u.session_id,u.pane,u.phase,u.diagnostic,
                u.revision,u.started,u.closed,u.operation_id,g.revision,s.payload,
                ?4,EXISTS(SELECT 1 FROM unit_launch_specs WHERE launch=?5),f.input_seen,f.history_seen,
                o.launch,o.session,o.runtime,o.unit_revision,o.revision,o.data,
                'session:'||?3,t.manual,t.runtime,t.generated,t.local,t.first_user,t.first_reply,t.attempts,t.next_at,t.epoch
         FROM units u
         LEFT JOIN unit_conversation_generations g ON g.unit=u.id
         LEFT JOIN unit_session_state s ON s.unit=u.id
         LEFT JOIN unit_conversation_facts f ON f.launch=?5 AND f.revision=?4
         LEFT JOIN runtime_observations o ON o.unit=u.id
         LEFT JOIN conversation_titles t ON t.unit=u.id AND t.key='session:'||?3
         WHERE u.id=?2 AND u.closed IS NOT NULL",
        params![id, incoming.id, incoming.session_id, crate::storage::db(incoming.conversation_revision)?,incoming.launch_id],
    )?;
    if saved != 1 {
        return Err(Error::RevisionChanged);
    }
    Ok(())
}

fn discard_launch(tx: &Transaction<'_>, unit: &str, launch: &str) -> Result<()> {
    for statement in [
        "DELETE FROM runtime_transcript_events WHERE unit=?1 AND launch=?2",
        "DELETE FROM runtime_observations WHERE unit=?1 AND launch=?2",
        "DELETE FROM runner_steps WHERE unit=?1 AND launch=?2",
        "DELETE FROM unit_history WHERE unit_id=?1 AND launch_id=?2",
    ] {
        tx.execute(statement, [unit, launch])?;
    }
    for statement in [
        "DELETE FROM unit_launch_specs WHERE launch=?1",
        "DELETE FROM unit_session_bindings WHERE launch=?1",
        "DELETE FROM unit_conversation_facts WHERE launch=?1",
        "DELETE FROM unit_conversation_transcripts WHERE launch=?1",
        "DELETE FROM unit_conversation_inputs WHERE launch=?1",
        "DELETE FROM unit_fresh_launches WHERE launch=?1",
        "DELETE FROM unit_stop_evidence WHERE launch=?1",
        "DELETE FROM unit_outcomes WHERE launch=?1",
        "DELETE FROM unit_history_details WHERE launch=?1",
        "DELETE FROM unit_launches WHERE id=?1",
        "DELETE FROM launch_roots WHERE launch_id=?1",
    ] {
        tx.execute(statement, [launch])?;
    }
    Ok(())
}

pub(crate) fn abort_destination(tx: &Transaction<'_>, record: &Record, now: u64) -> Result<()> {
    let binding = &record.binding;
    let unit = &binding.unit;
    let id = &binding.id;
    let saved: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM move_returns WHERE move_id=?1)",
        [id],
        |row| row.get(0),
    )?;
    if binding.source == binding.destination || super::lease(tx, unit)?.as_ref() != Some(id) {
        return if saved {
            Err(Error::RevisionChanged)
        } else {
            Ok(())
        };
    }
    if tx.table_exists(None, "runner_step_holds")? {
        tx.execute(
            "DELETE FROM runner_step_holds WHERE unit=?1 AND move_id=?2",
            params![unit, id],
        )?;
    }
    tx.execute(
        "DELETE FROM unit_conversation_generations WHERE unit=?1",
        [unit],
    )?;
    tx.execute("DELETE FROM unit_session_state WHERE unit=?1", [unit])?;
    let operation = super::import_operation(id);
    if !saved {
        let redirect = super::redirect(&binding.source);
        let closed = tx.execute(
            "UPDATE units SET phase='closed',closed=?1,diagnostic=?2,session_id=NULL,revision=revision+1
             WHERE id=?3 AND operation_id=?4 AND closed IS NULL
             AND (phase IN ('stopped','launch_intent') OR ?5 IS NULL OR EXISTS(
                 SELECT 1 FROM unit_launches WHERE id=?5 AND unit_id=?3 AND operation_id=?4
                 AND phase IN ('intent','not_attempted')
             ))",
            params![crate::storage::db(now)?, redirect, unit, operation, record.destination_launch],
        )?;
        if closed == 1 {
            tx.execute("DELETE FROM unit_reservations WHERE unit_id=?1", [unit])?;
            store::event(tx, unit, "closed", now)?;
        } else if tx.execute(
            "UPDATE units SET diagnostic=?1,session_id=NULL,pane=NULL,revision=revision+1
             WHERE id=?2 AND operation_id=?3 AND closed IS NOT NULL AND diagnostic=?4",
            params![redirect, unit, operation, super::DESTINATION_ABORTED],
        )? != 1
        {
            return Err(Error::RevisionChanged);
        }
        return super::imports::undo(tx, id, unit);
    }
    let restored = tx.execute(
        "UPDATE units SET (name,host,spec,launch_id,session_id,pane,phase,diagnostic,revision,started,closed,operation_id)=
            (r.name,r.host,r.spec,r.launch_id,r.session_id,
             CASE WHEN units.name=r.name AND EXISTS(
                SELECT 1 FROM unit_launches WHERE id=?3 AND unit_id=r.unit AND operation_id=?4
                AND phase NOT IN ('intent','not_attempted')
             ) THEN NULL ELSE r.pane END,
             r.phase,r.diagnostic,r.revision,r.started,r.closed,r.operation_id)
         FROM move_returns r WHERE r.move_id=?1 AND r.unit=?2 AND units.id=r.unit",
        params![id, unit, record.destination_launch, operation],
    )?;
    if restored != 1 {
        return Err(Error::RevisionChanged);
    }

    tx.execute("DELETE FROM unit_reservations WHERE unit_id=?1", [unit])?;
    for launch in [
        Some(&binding.source_launch),
        record.destination_launch.as_ref(),
    ]
    .into_iter()
    .flatten()
    {
        let created: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM unit_launches WHERE id=?1 AND unit_id=?2 AND operation_id=?3)",
            params![launch, unit, operation], |row| row.get(0),
        )?;
        if created {
            discard_launch(tx, unit, launch)?;
        } else if launch == &binding.source_launch {
            tx.execute(
                "DELETE FROM unit_launch_specs WHERE launch=?1 AND
                (SELECT had_spec FROM move_returns WHERE move_id=?2)=0",
                params![launch, id],
            )?;
            tx.execute("DELETE FROM unit_conversation_facts WHERE launch=?1 AND revision=(
                SELECT incoming_revision FROM move_returns WHERE move_id=?2 AND input_seen IS NULL)",params![launch,id])?;
            tx.execute("UPDATE unit_conversation_facts SET input_seen=r.input_seen,history_seen=r.history_seen
                FROM move_returns r WHERE r.move_id=?1 AND r.input_seen IS NOT NULL
                AND launch=?2 AND unit_conversation_facts.revision=r.incoming_revision",params![id,launch])?;
        }
    }
    super::imports::undo(tx, id, unit)?;
    for statement in [
        "INSERT INTO unit_conversation_generations SELECT unit,conversation_revision FROM move_returns
         WHERE move_id=?1 AND conversation_revision IS NOT NULL",
        "INSERT INTO unit_session_state SELECT unit,session_state FROM move_returns
         WHERE move_id=?1 AND session_state IS NOT NULL",
        "INSERT OR REPLACE INTO runtime_observations
         SELECT unit,observed_launch,observed_session,runtime,unit_revision,observation_revision,observation
         FROM move_returns WHERE move_id=?1 AND observation IS NOT NULL",
        "DELETE FROM conversation_titles WHERE (unit,key)=(SELECT unit,title_key FROM move_returns WHERE move_id=?1)",
        "INSERT INTO conversation_titles
         SELECT unit,title_key,manual,runtime_title,generated,local,first_user,first_reply,attempts,next_at,epoch
         FROM move_returns WHERE move_id=?1 AND attempts IS NOT NULL",
    ] {
        tx.execute(statement, [id])?;
    }
    store::event(tx, unit, "closed", now)
}
