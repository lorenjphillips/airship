use super::*;

pub(crate) fn repair_holds(connection: &Connection) -> Result<()> {
    if connection.table_exists(None, "runner_step_holds")? {
        connection.execute(
            "UPDATE runner_step_holds AS h INDEXED BY runner_step_active_hold
             SET released=1 WHERE released=0 AND EXISTS(
                SELECT 1 FROM move_records WHERE id=h.move_id AND role='source'
                AND state=?1 AND terminal=1 AND json_extract(payload,'$.binding.unit')=h.unit
             )",
            [serde_json::to_string(&crate::moves::State::Released)?],
        )?;
    }
    Ok(())
}

pub(crate) fn release_hold(
    transaction: &Transaction<'_>,
    unit: &str,
    move_id: &str,
    now: u64,
) -> Result<()> {
    if transaction.table_exists(None, "runner_step_holds")?
        && transaction.execute(
            "UPDATE runner_step_holds SET released=1 WHERE unit=?1 AND move_id=?2 AND released=0",
            params![unit, move_id],
        )? != 0
    {
        move_event(transaction, unit, move_id, "runner.release", now)?;
    }
    Ok(())
}

pub(super) fn move_event(
    transaction: &Transaction<'_>,
    unit: &str,
    move_id: &str,
    event: &str,
    now: u64,
) -> Result<()> {
    transaction.execute("UPDATE units SET revision=revision+1 WHERE id=?1", [unit])?;
    transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) SELECT ?1,?2,id,revision,'public',?3,?4 FROM units WHERE id=?5",params![crate::operations::random_hex(16)?,event,serde_json::json!({"move":move_id}).to_string(),db(now)?,unit])?;
    transaction.execute(
        "UPDATE meta SET clock_floor=?1 WHERE singleton=1",
        [db(now)?],
    )?;
    Ok(())
}
