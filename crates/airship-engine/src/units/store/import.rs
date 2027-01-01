use super::*;

#[derive(Clone, Debug)]
pub(crate) struct Stopped {
    pub unit: Unit,
    pub history: Option<Value>,
}

pub(crate) fn import_stopped(tx: &Transaction<'_>, records: &[Stopped]) -> Result<()> {
    for record in records {
        let unit = &record.unit;
        if !valid_name(&unit.name)
            || !matches!(unit.phase.as_str(), "stopped" | "closed")
            || unit.pane.is_some()
            || unit.closed.is_some() != record.history.is_some()
            || unit.spec.launch.session_id != unit.session_id
            || unit.spec.launch.resume_id != unit.session_id
        {
            return Err(Error::MigrationRequired);
        }
        let payload = serde_json::to_vec(unit)?;
        tx.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,payload,kind,phase,outcome,revision,result,created_at,updated_at,policy_revision) SELECT generation,?1,?1,?2,'migration',?3,?4,'migration_import','succeeded','confirmed',1,'{}',?2,?2,policy_revision FROM meta WHERE singleton=1", params![unit.operation_id,db(unit.started)?,hash(&payload),payload])?;
        tx.execute(
            "INSERT INTO units VALUES(?1,?2,?3,?4,?5,?6,NULL,?7,NULL,1,?8,?9,?10)",
            params![
                unit.id,
                unit.name,
                unit.host,
                serde_json::to_string(&unit.spec)?,
                unit.launch_id,
                unit.session_id,
                unit.phase,
                db(unit.started)?,
                unit.closed.map(db).transpose()?,
                unit.operation_id
            ],
        )?;
        tx.execute("INSERT INTO unit_launches(id,operation_id,unit_id,phase,created_at) VALUES(?1,?2,?3,'released',?4)",params![unit.launch_id,unit.operation_id,unit.id,db(unit.started)?])?;
        tx.execute(
            "INSERT INTO unit_launch_specs VALUES(?1,?2)",
            params![unit.launch_id, serde_json::to_string(&unit.spec)?],
        )?;
        if let Some(session) = &unit.session_id {
            tx.execute(
                "INSERT INTO unit_session_bindings VALUES(?1,?2,?3)",
                params![
                    unit.launch_id,
                    session,
                    serde_json::json!({"migration":true}).to_string()
                ],
            )?;
        }
        if let Some(history) = &record.history {
            let id = history["id"].as_str().ok_or(Error::MigrationRequired)?;
            tx.execute(
                "INSERT INTO unit_history VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
                params![
                    id,
                    unit.id,
                    unit.launch_id,
                    unit.name,
                    unit.host,
                    unit.spec.role,
                    unit.spec.runtime,
                    unit.spec.cwd,
                    unit.session_id,
                    db(unit.started)?,
                    unit.closed.map(db).transpose()?,
                    unit.spec.model,
                    serde_json::to_string(&unit.spec.tags)?
                ],
            )?;
            tx.execute(
                "INSERT INTO unit_history_details VALUES(?1,?2)",
                params![unit.launch_id, history.to_string()],
            )?;
        }
    }
    launch_snapshot(tx)?;
    Ok(())
}
