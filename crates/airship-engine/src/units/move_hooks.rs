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
