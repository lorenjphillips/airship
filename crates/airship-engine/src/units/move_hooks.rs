use crate::storage::{Error, Result, db, unsigned};
use rusqlite::{Connection, OptionalExtension, params};

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS move_unit_leases(unit_id TEXT PRIMARY KEY REFERENCES units(id),move_id TEXT NOT NULL,launch_id TEXT NOT NULL,role TEXT NOT NULL,revision INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS move_leases_role ON move_unit_leases(role,move_id,unit_id);
CREATE TABLE IF NOT EXISTS move_decision_exports(
    unit TEXT NOT NULL REFERENCES move_unit_leases(unit_id) ON DELETE CASCADE,
    move_id TEXT NOT NULL, decision TEXT NOT NULL, PRIMARY KEY(unit,move_id,decision)
);
CREATE TABLE IF NOT EXISTS move_reservations(move_id TEXT PRIMARY KEY,name TEXT NOT NULL UNIQUE,expires_at INTEGER NOT NULL);
";

pub fn lease(connection: &Connection, unit: &str) -> Result<Option<String>> {
    Ok(connection
        .query_row(
            "SELECT move_id FROM move_unit_leases WHERE unit_id=?1",
            [unit],
            |row| row.get(0),
        )
        .optional()?)
}

pub fn require_available(connection: &Connection, unit: &str) -> Result<()> {
    if lease(connection, unit)?.is_some() {
        return Err(Error::InvalidRequest("unit_moving"));
    }
    Ok(())
}

pub(crate) fn unsettled_delivery(connection: &Connection, unit: &str) -> Result<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM delivery_queues q,json_each(q.payload,'$.messages') m WHERE q.unit=?1 AND json_extract(m.value,'$.status') IN ('pending','delivering')) OR EXISTS(SELECT 1 FROM delivery_attempts WHERE unit=?1 AND confirmed=0 AND coalesce(json_extract(payload,'$.input_stage'),'')<>'not_attempted' AND json_extract(payload,'$.message') IS NULL AND (coalesce(json_type(payload,'$.move_step'),'')<>'object' OR coalesce(json_extract(payload,'$.receipt_closed'),0)<>1))",
        [unit], |row| row.get(0),
    )?)
}

pub(crate) fn require_settled_delivery(connection: &Connection, unit: &str) -> Result<()> {
    if unsettled_delivery(connection, unit)? {
        return Err(Error::DeliveryCode("busy"));
    }
    Ok(())
}

pub(crate) fn admit(connection: &Connection, name: &str, now: u64) -> Result<()> {
    let leased: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM units u JOIN move_unit_leases l ON l.unit_id=u.id WHERE u.name=?1 AND u.closed IS NULL) OR EXISTS(SELECT 1 FROM move_reservations WHERE name=?1 AND expires_at>?2)",
        params![name, db(now)?],
        |row| row.get(0),
    )?;
    if leased {
        return Err(Error::InvalidRequest("unit_moving"));
    }
    Ok(())
}

pub(crate) fn capacity(connection: &Connection, now: u64) -> Result<u64> {
    Ok(connection.query_row(
        "SELECT (SELECT count(*) FROM unit_reservations)+(SELECT count(*) FROM move_reservations WHERE expires_at>?1)",
        [db(now)?],
        |row| unsigned(row, 0),
    )?)
}

pub(crate) fn move_launch(
    transaction: &rusqlite::Transaction<'_>,
    source: &crate::moves::Record,
    name: &str,
    launch: &str,
    spec: &crate::units::Spec,
    rollback: bool,
    now: u64,
) -> Result<(super::Unit, super::Launch)> {
    let binding = &source.binding;
    if launch.len() != 32
        || !launch.bytes().all(|byte| byte.is_ascii_hexdigit())
        || !super::valid_name(name)
    {
        return Err(Error::InvalidRequest("move_launch"));
    }
    let snapshot = super::store::snapshot(transaction)?;
    let saved = snapshot
        .units
        .iter()
        .find(|unit| unit.id == binding.unit && unit.closed.is_none())
        .ok_or(Error::NotFound)?;
    if saved.launch_id == launch {
        let launch = snapshot
            .launches
            .into_iter()
            .find(|row| row.id == launch)
            .ok_or(Error::NotFound)?;
        return Ok((saved.clone(), launch));
    }
    if saved.phase != "stopped" {
        return Err(Error::RevisionChanged);
    }
    let leased: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM move_unit_leases WHERE unit_id=?1 AND move_id=?2)",
        params![binding.unit, binding.id],
        |row| row.get(0),
    )?;
    if !leased {
        return Err(Error::Refused);
    }
    let payload = serde_json::to_string(spec)?;
    transaction.execute("INSERT INTO unit_launches(id,operation_id,unit_id,previous,phase,created_at) VALUES(?1,?2,?3,?4,'intent',?5)",params![launch,saved.operation_id,saved.id,saved.launch_id,db(now)?])?;
    transaction.execute(
        "INSERT INTO unit_launch_specs VALUES(?1,?2)",
        params![launch, payload],
    )?;
    super::move_conversation::launch(transaction, source, launch, spec, rollback)?;
    if !rollback && binding.source != binding.destination {
        transaction.execute(
            "UPDATE move_imports SET destination_launch=?1 WHERE move_id=?2",
            params![launch, binding.id],
        )?;
    }
    transaction.execute("UPDATE units SET name=?1,spec=?2,launch_id=?3,session_id=?5,phase='launch_intent',diagnostic=NULL,revision=revision+1 WHERE id=?4",params![name,payload,launch,saved.id,spec.launch.session_id])?;
    transaction.execute(
        "INSERT OR IGNORE INTO unit_reservations(unit_id,created_at) VALUES(?1,?2)",
        params![saved.id, db(now)?],
    )?;
    super::steps::rebind(transaction, &saved.id, &saved.launch_id, launch, now)?;
    let snapshot = super::store::snapshot(transaction)?;
    Ok((
        snapshot
            .units
            .into_iter()
            .find(|unit| unit.id == saved.id)
            .ok_or(Error::NotFound)?,
        snapshot
            .launches
            .into_iter()
            .find(|row| row.id == launch)
            .ok_or(Error::NotFound)?,
    ))
}

pub(crate) fn decisions(
    transaction: &rusqlite::Transaction<'_>,
    binding: &crate::moves::Binding,
    restore: bool,
    now: u64,
) -> Result<()> {
    let asker = format!("unit:{}", binding.unit);
    if restore {
        let mut restore = transaction.prepare(
            "UPDATE decisions SET status=moving_from_status,moving_from_status=NULL,moving_to=NULL,
                    updated_at=?1,revision=revision+1
             WHERE asker_key=?2 AND status='moving' AND moving_to=?3 AND delivered=0 AND id IN (
                SELECT decision FROM move_decision_exports WHERE unit=?4 AND move_id=?5
                UNION ALL SELECT decision FROM move_decision_inserts WHERE move_id=?5 AND action=0
                UNION ALL SELECT decision FROM move_decision_changes WHERE move_id=?5
             ) RETURNING id,answer,answered_at,status='answered' AND delivery<>'poll' AND EXISTS(
                SELECT 1 FROM move_unit_leases WHERE unit_id=?4 AND move_id=?5 AND role='destination'
             )",
        )?;
        let mut rows = restore.query(params![
            db(now)?,
            asker,
            binding.destination,
            binding.unit,
            binding.id
        ])?;
        while let Some(row) = rows.next()? {
            if row.get::<_, bool>(3)? {
                imports::arm(
                    transaction,
                    &binding.id,
                    row.get(0)?,
                    row.get(1)?,
                    unsigned(row, 2)?,
                )?;
            }
        }
    } else {
        transaction.execute(
            "INSERT OR IGNORE INTO move_decision_exports
             SELECT l.unit_id,l.move_id,d.id FROM move_unit_leases l JOIN decisions d ON d.asker_key=?3
             WHERE l.unit_id=?1 AND l.move_id=?2 AND l.role='source'
             AND d.status IN ('open','answered') AND d.delivered=0
             AND (d.status='answered' OR d.answer IS NULL)
             AND NOT EXISTS(SELECT 1 FROM delivery_links WHERE decision=d.id)",
            params![binding.unit, binding.id, asker],
        )?;
        transaction.execute(
            "UPDATE decisions SET moving_from_status=status,status='moving',moving_to=?1,
                    updated_at=?2,revision=revision+1
             WHERE status IN ('open','answered') AND id IN (
                SELECT decision FROM move_decision_exports WHERE unit=?3 AND move_id=?4
             )",
            params![binding.destination, db(now)?, binding.unit, binding.id],
        )?;
    }
    Ok(())
}

pub fn reconciliation_held(writer: &crate::storage::Writer, unit: &str) -> Result<bool> {
    let crate::storage::DbReply::Moves(crate::moves::Reply::Records(records)) = writer
        .submit_blocking(crate::storage::DbRequest::Moves(
            crate::moves::Request::List { active_only: true },
        ))?
    else {
        return Err(Error::Closed);
    };
    Ok(records.iter().any(|record| {
        record.binding.unit == unit
            && (!record.state.terminal() || crate::moves::rollback::quarantined(record))
    }))
}

pub fn require_input_available(connection: &Connection, unit: &str) -> Result<()> {
    if lease(connection, unit)?.is_some() {
        return Err(Error::DeliveryCode("unit_moving"));
    }
    Ok(())
}

pub async fn moving(writer: &crate::storage::Writer, unit: &str) -> Result<bool> {
    let crate::moves::Reply::Records(records) =
        crate::moves::request(writer, crate::moves::Request::List { active_only: true }).await?
    else {
        return Err(Error::Closed);
    };
    Ok(records.iter().any(|record| {
        record.binding.unit == unit
            && (!record.state.terminal() || crate::moves::rollback::quarantined(record))
    }))
}

pub(crate) mod imports;
mod returning;
pub const DESTINATION_ABORTED: &str = "Move destination aborted; source recovery owns the unit";
pub(crate) use returning::abort_destination;

fn import_operation(id: &str) -> String {
    format!("op-{}", crate::operations::hash(id.as_bytes()))
}

pub(crate) fn import_move(
    transaction: &rusqlite::Transaction<'_>,
    source: &crate::moves::Record,
    destination: &crate::moves::Record,
    now: u64,
) -> Result<()> {
    let existing = super::store::select_units(transaction, "id=?1", [&source.binding.unit])?.pop();
    if let Some(saved) = &existing {
        match lease(transaction, &saved.id)? {
            Some(id) if id == source.binding.id => return Ok(()),
            Some(_) => return Err(Error::Refused),
            None => {}
        }
        if saved.closed.is_none() {
            return Err(Error::RevisionChanged);
        }
    }
    let mut unit: super::Unit = serde_json::from_value(source.spec["unit"].clone())?;
    if unit.id != source.binding.unit || unit.launch_id != source.binding.source_launch {
        return Err(Error::Refused);
    }
    unit.name = destination.name.clone();
    unit.host = destination.binding.destination.clone();
    unit.pane = existing
        .as_ref()
        .filter(|saved| saved.name == destination.name)
        .and_then(|saved| saved.pane.clone());
    unit.phase = "stopped".into();
    unit.closed = None;
    unit.operation_id = import_operation(&source.binding.id);
    let payload = serde_json::to_vec(&unit)?;
    transaction.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,payload,kind,phase,outcome,revision,result,created_at,updated_at,policy_revision) SELECT generation,?1,?1,?2,'move_job',?3,?4,'move_import','succeeded','confirmed',1,'{}',?2,?2,policy_revision FROM meta WHERE singleton=1",params![unit.operation_id,db(now)?,crate::operations::hash(&payload),payload])?;
    transaction.execute(
        "INSERT INTO move_imports(move_id,unit,prior_launch,source_launch) VALUES(?1,?2,?3,?4)",
        params![
            source.binding.id,
            unit.id,
            existing.as_ref().map(|saved| &saved.launch_id),
            unit.launch_id
        ],
    )?;
    if existing.is_some() {
        returning::save(transaction, &source.binding.id, &unit)?;
        transaction.execute("UPDATE units SET name=?1,host=?2,spec=?3,launch_id=?4,session_id=?5,pane=?6,phase='stopped',diagnostic=NULL,revision=revision+1,started=?7,closed=NULL,operation_id=?8 WHERE id=?9",
            params![unit.name,unit.host,serde_json::to_string(&unit.spec)?,unit.launch_id,unit.session_id,unit.pane,db(now)?,unit.operation_id,unit.id])?;
    } else {
        transaction.execute(
            "INSERT INTO units VALUES(?1,?2,?3,?4,?5,?6,NULL,'stopped',NULL,1,?7,NULL,?8)",
            params![
                unit.id,
                unit.name,
                unit.host,
                serde_json::to_string(&unit.spec)?,
                unit.launch_id,
                unit.session_id,
                db(now)?,
                unit.operation_id
            ],
        )?;
    }
    crate::titles::import(transaction, &unit.id, &source.spec["display_title"])?;
    transaction.execute("INSERT OR IGNORE INTO unit_launches(id,operation_id,unit_id,phase,created_at) VALUES(?1,?2,?3,'released',?4)",params![unit.launch_id,unit.operation_id,unit.id,db(now)?])?;
    let bound: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM unit_launches WHERE id=?1 AND unit_id=?2)",
        params![unit.launch_id, unit.id],
        |row| row.get(0),
    )?;
    if !bound {
        return Err(Error::Refused);
    }
    transaction.execute(
        "INSERT OR IGNORE INTO unit_launch_specs VALUES(?1,?2)",
        params![unit.launch_id, serde_json::to_string(&unit.spec)?],
    )?;
    transaction.execute(
        "INSERT INTO move_unit_leases VALUES(?1,?2,?3,'destination',1)",
        params![unit.id, source.binding.id, unit.launch_id],
    )?;
    super::move_conversation::import(transaction, source, &unit)?;
    Ok(())
}

fn redirect(host: &str) -> String {
    format!("moved to {host}")
}

pub fn moved_to(unit: &super::Unit) -> Option<&str> {
    unit.diagnostic.as_deref()?.strip_prefix("moved to ")
}

pub(crate) fn release_source(
    transaction: &rusqlite::Transaction<'_>,
    record: &crate::moves::Record,
    now: u64,
) -> Result<()> {
    if record.binding.source == record.binding.destination {
        return Ok(());
    }
    transaction.execute("INSERT OR IGNORE INTO unit_history SELECT ?1,id,launch_id,name,host,json_extract(spec,'$.role'),json_extract(spec,'$.runtime'),json_extract(spec,'$.cwd'),session_id,started,?2,json_extract(spec,'$.model'),json_extract(spec,'$.tags') FROM units WHERE id=?3 AND launch_id=?4",params![format!("moved-{}",record.binding.id),db(now)?,record.binding.unit,record.binding.source_launch])?;
    transaction.execute("UPDATE units SET phase='closed',closed=?1,diagnostic=?2,revision=revision+1 WHERE id=?3 AND launch_id=?4 AND phase='stopped'",params![db(now)?,redirect(&record.binding.destination),record.binding.unit,record.binding.source_launch])?;
    transaction.execute(
        "DELETE FROM unit_reservations WHERE unit_id=?1",
        [&record.binding.unit],
    )?;
    Ok(())
}

pub(crate) fn import_carry(
    transaction: &rusqlite::Transaction<'_>,
    source: &crate::moves::Record,
    carry: &crate::moves::Carry,
    now: u64,
) -> Result<()> {
    if carry.steps.len() > 1000 || carry.decisions.len() > 1000 {
        return Err(Error::StoreBusy);
    }
    if !carry.remote_reported.is_empty() {
        let unit = &source.binding.unit;
        let mut owner = super::session_ops::state(transaction, unit)?;
        owner.merge_receipts(&carry.remote_reported);
        super::session_ops::save(transaction, unit, &owner)?;
    }
    for step in &carry.steps {
        if step.unit_id != source.binding.unit {
            return Err(Error::Refused);
        }
        let mut step = step.clone();
        step.launch_id = source.binding.source_launch.clone();
        step.execution = None;
        if step.phase != "finished" {
            step.phase = "unfinished".into();
        }
        let latest = transaction.query_row(
            "SELECT revision FROM runner_steps WHERE unit=?1 AND key=?2 ORDER BY revision DESC LIMIT 1",
            params![step.unit_id, step.key],
            |row| unsigned(row, 0),
        ).optional()?;
        if latest.is_some_and(|revision| revision > step.revision) {
            return Err(Error::RevisionChanged);
        }
        if latest != Some(step.revision) {
            transaction.execute(
                "INSERT INTO runner_steps VALUES(?1,?2,?3,?4,?5,?6,?7)",
                params![
                    step.unit_id,
                    step.key,
                    db(step.revision)?,
                    step.launch_id,
                    step.phase != "finished",
                    serde_json::to_string(&step)?,
                    db(now)?
                ],
            )?;
        }
    }
    let mut carried = Vec::new();
    for value in &carry.decisions {
        let mut decision: crate::decisions::Decision = serde_json::from_value(value.clone())?;
        if !matches!(&decision.input.asker,crate::decisions::Asker::Unit{unit} if unit == &source.binding.unit)
            || decision.status != "moving"
            || decision.delivered
        {
            return Err(Error::Refused);
        }
        if decision.moving_to.as_ref() != Some(&source.binding.destination) {
            continue;
        }
        decision.host = source.binding.destination.clone();
        let inserted = transaction.execute("INSERT OR IGNORE INTO decisions VALUES(?1,?2,?3,'unit',?4,?5,?6,?7,?8,'moving',?9,?10,?11,?12,?13,?14,?15,0,NULL,NULL,?16,?17)",params![decision.id,decision.host,format!("unit:{}",source.binding.unit),serde_json::to_string(&decision.input.asker)?,decision.input.question,decision.input.recommendation,serde_json::to_string(&decision.input.options)?,decision.input.context,db(decision.revision)?,db(decision.created_at)?,db(now)?,decision.answer,decision.answered_at.map(db).transpose()?,decision.answered_by,decision.delivery,decision.moving_from_status,source.binding.destination])?;
        let imported =
            inserted != 0 || imports::reconcile(transaction, &source.binding, &decision, now)?;
        let action_inserted = if let Some(action) = &decision.input.action {
            transaction.execute(
                "INSERT OR IGNORE INTO decision_actions
                 SELECT id,?2 FROM decisions WHERE id=?1 AND asker_key=?3 AND delivered=0
                 AND (status='open' OR (status='moving' AND ?4))",
                params![
                    decision.id,
                    serde_json::to_string(action)?,
                    format!("unit:{}", source.binding.unit),
                    imported
                ],
            )?
        } else {
            0
        };
        for (action, count) in [(false, inserted), (true, action_inserted)] {
            if count != 0 {
                transaction.execute(
                    "INSERT OR IGNORE INTO move_decision_inserts VALUES(?1,?2,?3)",
                    params![source.binding.id, decision.id, action],
                )?;
            }
        }
        carried.push(decision.id);
    }
    imports::record_omissions(transaction, &source.binding, &carried)
}

pub fn require_runner_available(connection: &Connection, unit: &str) -> Result<()> {
    if let Some(id) = lease(connection, unit)? {
        let live:bool = connection.query_row("SELECT EXISTS(SELECT 1 FROM move_records WHERE id=?1 AND role='destination' AND json_extract(payload,'$.state') IN ('live','committed') AND coalesce(json_extract(payload,'$.report.quarantined'),0)=0)",[id],|row|row.get(0))?;
        if !live {
            return Err(Error::InvalidRequest("unit_moving"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn database() -> Result<Connection> {
        let connection = Connection::open_in_memory()?;
        connection.execute_batch(crate::storage::SCHEMA)?;
        connection.execute_batch(crate::units::store::SCHEMA)?;
        connection.execute_batch(SCHEMA)?;
        connection.execute("INSERT INTO units VALUES('unit','sample','local','{}','launch',NULL,NULL,'live',NULL,1,1,NULL,'operation')", [])?;
        Ok(connection)
    }

    #[test]
    fn leases_refuse_mutations_and_reserved_names_until_expiry() -> Result<()> {
        let connection = database()?;
        admit(&connection, "sample", 10)?;
        connection.execute(
            "INSERT INTO move_unit_leases VALUES('unit','move','launch','source',1)",
            [],
        )?;
        assert_eq!(lease(&connection, "unit")?.as_deref(), Some("move"));
        assert!(matches!(
            admit(&connection, "sample", 10),
            Err(Error::InvalidRequest("unit_moving"))
        ));
        assert!(matches!(
            require_available(&connection, "unit"),
            Err(Error::InvalidRequest("unit_moving"))
        ));
        connection.execute(
            "INSERT INTO move_reservations VALUES('move','landing',20)",
            [],
        )?;
        assert!(matches!(
            admit(&connection, "landing", 19),
            Err(Error::InvalidRequest("unit_moving"))
        ));
        admit(&connection, "landing", 20)?;
        Ok(())
    }

    #[test]
    fn unexpired_move_reservations_consume_slots() -> Result<()> {
        let connection = database()?;
        connection.execute("INSERT INTO unit_reservations VALUES('unit',1)", [])?;
        connection.execute(
            "INSERT INTO move_reservations VALUES('move','landing',20)",
            [],
        )?;
        assert_eq!(capacity(&connection, 19)?, 2);
        assert_eq!(capacity(&connection, 20)?, 1);
        Ok(())
    }
}
