use super::*;
use crate::migrate::selector::{self, Selector};
use serde_json::Value;
use std::{
    fs::{self, File, OpenOptions},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

fn validate_file(path: &Path, uid: u32) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata)
            if metadata.is_file()
                && !metadata.file_type().is_symlink()
                && metadata.uid() == uid
                && metadata.nlink() == 1
                && metadata.mode() & 0o077 == 0 =>
        {
            Ok(true)
        }
        Ok(_) => Err(Error::MigrationRequired),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn connection(path: &Path, uid: u32, writable: bool) -> Result<Option<Connection>> {
    if !validate_file(path, uid)? {
        return Ok(None);
    }
    for suffix in ["-wal", "-shm"] {
        validate_file(&PathBuf::from(format!("{}{suffix}", path.display())), uid)?;
    }
    let connection = Connection::open_with_flags(
        fs::canonicalize(path)?,
        if writable {
            OpenFlags::SQLITE_OPEN_READ_WRITE
        } else {
            OpenFlags::SQLITE_OPEN_READ_ONLY
        } | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    configure(&connection, writable)?;
    Ok(Some(connection))
}

pub(crate) fn migration_accepted(
    home: &Path,
    uid: u32,
    selected: Option<&Selector>,
) -> Result<bool> {
    for directory in [home.to_owned(), home.join("state")] {
        match fs::symlink_metadata(directory) {
            Ok(metadata)
                if !metadata.is_dir()
                    || metadata.file_type().is_symlink()
                    || metadata.uid() != uid =>
            {
                return Err(Error::MigrationRequired);
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        }
    }
    let Some(connection) = connection(&home.join("state/control.sqlite3"), uid, false)? else {
        return if selected.is_some_and(|selected| selected.engine == "rust") {
            Err(Error::MigrationRequired)
        } else {
            Ok(false)
        };
    };
    let (generation, epoch, accepted): (String, u64, bool) = connection.query_row(
        "SELECT generation,migration_epoch,rust_accepted FROM meta WHERE singleton=1",
        [],
        |row| Ok((row.get(0)?, unsigned(row, 1)?, row.get(2)?)),
    )?;
    if selected.is_none_or(|selected| {
        selected.generation != generation || selected.migration_epoch != epoch
    }) {
        return Err(Error::MigrationRequired);
    }
    if accepted && selected.is_none_or(|selected| selected.engine != "rust") {
        return Err(Error::MigrationRequired);
    }
    Ok(accepted)
}

fn staging(paths: &Paths, generation: &str) -> Result<PathBuf> {
    if generation.len() != 32 || !generation.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(Error::MigrationRequired);
    }
    Ok(paths
        .home()
        .join(format!("state/migration-{generation}.sqlite3")))
}

pub(crate) fn migration_create(
    paths: &Paths,
    owner: &OwnerLock,
    host: &str,
    generation: &str,
    epoch: u64,
) -> Result<()> {
    owner.validate()?;
    if host.is_empty() || host.len() > 256 || paths.database().try_exists()? {
        return Err(Error::MigrationRequired);
    }
    let path = staging(paths, generation)?;
    if path.try_exists()? {
        let uid = fs::metadata(paths.home())?.uid();
        let connection = connection(&path, uid, false)?.ok_or(Error::MigrationRequired)?;
        let saved: (String, u64, bool) = connection.query_row(
            "SELECT generation,migration_epoch,rust_accepted FROM meta WHERE singleton=1",
            [],
            |row| Ok((row.get(0)?, unsigned(row, 1)?, row.get(2)?)),
        )?;
        if saved != (generation.to_owned(), epoch, false) {
            return Err(Error::MigrationRequired);
        }
        return validate(&connection);
    }
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?
        .sync_all()?;
    let mut connection = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    configure(&connection, true)?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    transaction.execute_batch(SCHEMA)?;
    transaction.execute_batch(crate::units::store::SCHEMA)?;
    transaction.execute_batch(crate::notifications::SCHEMA)?;
    transaction.execute_batch(crate::config::write::SCHEMA)?;
    transaction.execute_batch(crate::moves::store::SCHEMA)?;
    transaction.execute_batch(crate::framework::jobs::SCHEMA)?;
    transaction.execute_batch(crate::observations::store::SCHEMA)?;
    transaction.execute_batch(crate::units::move_hooks::SCHEMA)?;
    transaction.execute_batch(crate::runtimes::providers::SCHEMA)?;
    transaction.execute_batch(crate::install::SCHEMA)?;
    transaction.execute_batch(crate::delivery::store::SCHEMA)?;
    transaction.execute_batch(crate::transport::inventory::SCHEMA)?;
    transaction.execute(
        "INSERT INTO meta VALUES(1,2,?1,?2,?3,0,0,0,0)",
        params![host, generation, db(epoch)?],
    )?;
    transaction.commit()?;
    validate(&connection)?;
    connection.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode=DELETE;")?;
    drop(connection);
    File::open(path)?.sync_all()?;
    File::open(paths.home().join("state"))?.sync_all()?;
    owner.validate()?;
    Ok(())
}

pub(crate) fn migration_import(
    paths: &Paths,
    owner: &OwnerLock,
    generation: &str,
    digest: &str,
    imported: &crate::migrate::records::Import,
) -> Result<()> {
    owner.validate()?;
    let uid = fs::metadata(paths.home())?.uid();
    let mut connection =
        connection(&staging(paths, generation)?, uid, true)?.ok_or(Error::MigrationRequired)?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (saved, host, accepted): (String, String, bool) = tx.query_row(
        "SELECT generation,host_identity,rust_accepted FROM meta WHERE singleton=1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    if saved != generation
        || accepted
        || imported.units.iter().any(|record| record.unit.host != host)
        || imported
            .decisions
            .iter()
            .any(|decision| decision.host != host)
    {
        return Err(Error::MigrationRequired);
    }
    tx.execute_batch("CREATE TABLE IF NOT EXISTS migration_imports(generation TEXT PRIMARY KEY,digest TEXT NOT NULL);")?;
    let previous: Option<String> = tx
        .query_row(
            "SELECT digest FROM migration_imports WHERE generation=?1",
            [generation],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(previous) = previous {
        if previous != digest {
            return Err(Error::MigrationRequired);
        }
    } else {
        crate::units::store::import_stopped(&tx, &imported.units)?;
        crate::delivery::store::import(&tx, &imported.queues, &imported.decisions)?;
        tx.execute(
            "INSERT INTO migration_imports VALUES(?1,?2)",
            params![generation, digest],
        )?;
    }
    let clock_floor = imported
        .units
        .iter()
        .map(|record| record.unit.closed.unwrap_or(record.unit.started))
        .chain(
            imported
                .decisions
                .iter()
                .map(|decision| decision.updated_at),
        )
        .chain(imported.queues.iter().flat_map(|queue| {
            queue
                .messages
                .iter()
                .map(|message| message.delivered_at.unwrap_or(message.created_at))
        }))
        .max()
        .unwrap_or(0);
    tx.execute(
        "UPDATE meta SET clock_floor=max(clock_floor,?1) WHERE singleton=1",
        [db(clock_floor)?],
    )?;
    tx.commit()?;
    validate(&connection)?;
    let snapshot = crate::units::store::snapshot(&connection)?;
    let decisions = read_decisions(&connection, Instant::now(), 8 * 1024 * 1024)?;
    if snapshot.units.len() != imported.units.len() || decisions.len() != imported.decisions.len() {
        return Err(Error::MigrationRequired);
    }
    for expected in &imported.units {
        let saved = snapshot
            .units
            .iter()
            .find(|unit| unit.id == expected.unit.id)
            .ok_or(Error::MigrationRequired)?;
        if serde_json::to_value(saved)? != serde_json::to_value(&expected.unit)? {
            return Err(Error::MigrationRequired);
        }
        if let Some(history) = &expected.history
            && snapshot
                .history
                .iter()
                .find(|row| row.unit_id == saved.id)
                .is_none_or(|row| &row.record != history)
        {
            return Err(Error::MigrationRequired);
        }
    }
    for expected in &imported.decisions {
        if !decisions.contains(expected) {
            return Err(Error::MigrationRequired);
        }
    }
    for expected in &imported.queues {
        let payload: String = connection.query_row(
            "SELECT payload FROM delivery_queues WHERE unit=?1",
            [&expected.unit],
            |row| row.get(0),
        )?;
        if serde_json::from_str::<Value>(&payload)? != serde_json::to_value(expected)? {
            return Err(Error::MigrationRequired);
        }
    }
    connection.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode=DELETE;")?;
    drop(connection);
    File::open(staging(paths, generation)?)?.sync_all()?;
    Ok(())
}

fn validate(connection: &Connection) -> Result<()> {
    let integrity: String = connection.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    let mut foreign = connection.prepare("PRAGMA foreign_key_check")?;
    if integrity != "ok" || foreign.query([])?.next()?.is_some() {
        return Err(Error::MigrationRequired);
    }
    crate::units::store::snapshot(connection)?;
    read_decisions(connection, Instant::now(), 8 * 1024 * 1024)?;
    let jobs: u64 =
        connection.query_row("SELECT count(*) FROM unit_jobs", [], |row| unsigned(row, 0))?;
    if jobs != 0 {
        return Err(Error::MigrationRequired);
    }
    Ok(())
}

pub(crate) fn migration_publish(paths: &Paths, owner: &OwnerLock, generation: &str) -> Result<()> {
    owner.validate()?;
    let uid = fs::metadata(paths.home())?.uid();
    let source = staging(paths, generation)?;
    if paths.database().try_exists()? {
        let connection =
            connection(&paths.database(), uid, false)?.ok_or(Error::MigrationRequired)?;
        let saved: (String, bool) = connection.query_row(
            "SELECT generation,rust_accepted FROM meta WHERE singleton=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if saved != (generation.to_owned(), false) {
            return Err(Error::MigrationRequired);
        }
        return validate(&connection);
    }
    let connection = connection(&source, uid, false)?.ok_or(Error::MigrationRequired)?;
    validate(&connection)?;
    drop(connection);
    fs::rename(source, paths.database())?;
    File::open(paths.home().join("state"))?.sync_all()?;
    Ok(())
}

pub(crate) fn migration_accept(
    paths: &Paths,
    owner: &OwnerLock,
    selected: &Selector,
) -> Result<()> {
    owner.validate()?;
    let uid = fs::metadata(paths.home())?.uid();
    if selector::load(paths.home(), uid)?.as_ref() != Some(selected) || selected.engine != "rust" {
        return Err(Error::MigrationRequired);
    }
    let mut connection =
        connection(&paths.database(), uid, true)?.ok_or(Error::MigrationRequired)?;
    validate(&connection)?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let changed=transaction.execute("UPDATE meta SET rust_accepted=1 WHERE singleton=1 AND generation=?1 AND migration_epoch=?2 AND rust_accepted=0",params![selected.generation,db(selected.migration_epoch)?])?;
    if changed != 1 {
        return Err(Error::MigrationRequired);
    }
    transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'migration.accepted',?2,1,'public','{}',0)",params![random_hex(16)?,selected.generation])?;
    transaction.commit()?;
    connection.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
    File::open(paths.database())?.sync_all()?;
    Ok(())
}

pub(crate) fn migration_discard(paths: &Paths, owner: &OwnerLock, generation: &str) -> Result<()> {
    owner.validate()?;
    let uid = fs::metadata(paths.home())?.uid();
    for path in [staging(paths, generation)?, paths.database()] {
        if !validate_file(&path, uid)? {
            for suffix in ["-wal", "-shm"] {
                if validate_file(&PathBuf::from(format!("{}{suffix}", path.display())), uid)? {
                    return Err(Error::MigrationRequired);
                }
            }
        }
        if let Some(connection) = connection(&path, uid, false)? {
            let saved: (String, bool) = connection.query_row(
                "SELECT generation,rust_accepted FROM meta WHERE singleton=1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            if saved != (generation.to_owned(), false) {
                return Err(Error::MigrationRequired);
            }
        }
    }
    for path in [staging(paths, generation)?, paths.database()] {
        for suffix in ["-wal", "-shm", ""] {
            let sidecar = PathBuf::from(format!("{}{suffix}", path.display()));
            if validate_file(&sidecar, uid)? {
                fs::remove_file(sidecar)?;
            }
        }
    }
    File::open(paths.home().join("state"))?.sync_all()?;
    Ok(())
}
