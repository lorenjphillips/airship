use crate::storage::{Error, Result, db, unsigned};
use rusqlite::{Connection, OptionalExtension, params};

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS move_unit_leases(unit_id TEXT PRIMARY KEY REFERENCES units(id),move_id TEXT NOT NULL,launch_id TEXT NOT NULL,role TEXT NOT NULL,revision INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS move_reservations(move_id TEXT PRIMARY KEY,name TEXT NOT NULL UNIQUE,weight TEXT,expires_at INTEGER NOT NULL);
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

pub(crate) fn capacity(connection: &Connection, now: u64) -> Result<(u64, u64)> {
    Ok(connection.query_row(
        "SELECT count(*),coalesce(sum(weight='heavy'),0) FROM (SELECT weight FROM unit_reservations UNION ALL SELECT weight FROM move_reservations WHERE expires_at>?1)",
        [db(now)?],
        |row| Ok((unsigned(row, 0)?, unsigned(row, 1)?)),
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn database() -> Result<Connection> {
        let connection = Connection::open_in_memory()?;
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
            "INSERT INTO move_reservations VALUES('move','landing','heavy',20)",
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
    fn unexpired_move_reservations_consume_both_capacity_limits() -> Result<()> {
        let connection = database()?;
        connection.execute("INSERT INTO unit_reservations VALUES('unit',NULL,1)", [])?;
        connection.execute(
            "INSERT INTO move_reservations VALUES('move','landing','heavy',20)",
            [],
        )?;
        assert_eq!(capacity(&connection, 19)?, (2, 1));
        assert_eq!(capacity(&connection, 20)?, (1, 0));
        Ok(())
    }
}

pub(crate) fn move_launch(
    transaction: &rusqlite::Transaction<'_>,
    binding: &crate::moves::Binding,
    name: &str,
    launch: &str,
    spec: &crate::units::Spec,
    now: u64,
) -> Result<(super::Unit, super::Launch)> {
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
    transaction.execute("UPDATE units SET name=?1,spec=?2,launch_id=?3,phase='launch_intent',diagnostic=NULL,revision=revision+1 WHERE id=?4",params![name,payload,launch,saved.id])?;
    transaction.execute(
        "INSERT OR IGNORE INTO unit_reservations VALUES(?1,?2,?3)",
        params![saved.id, spec.weight, db(now)?],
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
    unit: &str,
    destination: &str,
    restore: bool,
    now: u64,
) -> Result<()> {
    if restore {
        transaction.execute("UPDATE decisions SET status=moving_from_status,moving_from_status=NULL,moving_to=NULL,updated_at=?1,revision=revision+1 WHERE asker_key=?2 AND status='moving' AND moving_to=?3",params![db(now)?,format!("unit:{unit}"),destination])?;
    } else {
        transaction.execute("UPDATE decisions SET moving_from_status=status,status='moving',moving_to=?1,updated_at=?2,revision=revision+1 WHERE asker_key=?3 AND status IN ('open','answered') AND delivered=0",params![destination,db(now)?,format!("unit:{unit}")])?;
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
            && record.role == crate::moves::Role::Source
            && !record.state.terminal()
    }))
}

pub fn input_authorized(
    writer: &crate::storage::Writer,
    unit: &str,
    launch: &str,
    move_id: &str,
) -> Result<()> {
    let crate::storage::DbReply::Moves(crate::moves::Reply::View(view)) = writer.submit_blocking(
        crate::storage::DbRequest::Moves(crate::moves::Request::Inspect { id: move_id.into() }),
    )?
    else {
        return Err(Error::Closed);
    };
    let source = view.source.ok_or(Error::Refused)?;
    let destination = view.destination.ok_or(Error::Refused)?;
    if source.binding.unit != unit
        || source.state != crate::moves::State::Committing
        || destination.state != crate::moves::State::Verified
        || destination.verified_launch.as_deref() != Some(launch)
        || !view.attempts.iter().any(|attempt| {
            attempt.step.key.role == crate::moves::Role::Destination
                && attempt.step.key.phase == crate::moves::Phase::Go
                && attempt.outcome == crate::moves::Outcome::Intended
        })
    {
        return Err(Error::Refused);
    }
    Ok(())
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
            && record.role == crate::moves::Role::Source
            && !record.state.terminal()
    }))
}
