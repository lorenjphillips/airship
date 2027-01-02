use super::*;

impl Database {
    pub(super) fn open(
        paths: Paths,
        host: String,
        clock: Arc<dyn Clock>,
        owner: OwnerLock,
        limits: DecisionLimits,
    ) -> Result<Self> {
        owner.validate()?;
        paths.prepare_database()?;
        let mut connection = open_connection(
            paths.database(),
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        owner.validate()?;
        let uid = std::fs::metadata(paths.home())?.uid();
        let selector = crate::migrate::selector::load(paths.home(), uid)?;
        if let Some(selector) = &selector {
            let selected: (String, u64, bool) = connection.query_row(
                "SELECT generation,migration_epoch,rust_accepted FROM meta WHERE singleton=1",
                [],
                |row| Ok((row.get(0)?, unsigned(row, 1)?, row.get(2)?)),
            )?;
            if selector.engine != "rust"
                || selected != (selector.generation.clone(), selector.migration_epoch, true)
            {
                return Err(Error::MigrationRequired);
            }
        }
        configure(&connection, true)?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        initialize_schema(&transaction)?;
        crate::units::store::locations::set_home(&transaction, paths.home())?;
        let existing: Option<(u64, String)> = transaction
            .query_row(
                "SELECT schema_version,host_identity FROM meta WHERE singleton=1",
                [],
                |row| Ok((unsigned(row, 0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((version, identity)) = existing {
            if !(1..=2).contains(&version)
                || (identity != host
                    && !crate::install::recovery_identity(&transaction, &identity, &host)?)
            {
                return Err(Error::SchemaMismatch);
            }
            transaction.execute("UPDATE meta SET schema_version=2 WHERE singleton=1", [])?;
            update_floor(&transaction, clock.now())?;
        } else {
            transaction.execute(
                "INSERT INTO meta VALUES(1,2,?1,?2,0,0,1,?3,0)",
                params![host, random_hex(16)?, db(clock.now())?],
            )?;
        }
        transaction.commit()?;
        if selector.is_none() {
            let generation: String = connection.query_row(
                "SELECT generation FROM meta WHERE singleton=1",
                [],
                |row| row.get(0),
            )?;
            crate::migrate::selector::save(
                paths.home(),
                &crate::migrate::selector::Selector {
                    format: 1,
                    home_identity: crate::migrate::selector::home_identity(paths.home())?,
                    engine: "rust".into(),
                    migration_epoch: 0,
                    generation,
                },
            )?;
        }
        let uninstall_pending = crate::install::uninstall::pending(paths.home())?;
        if !uninstall_pending {
            crate::config::write::recover(&mut connection, &paths, &owner, clock.now())?;
            crate::install::recover(&mut connection, &paths, &owner, clock.now())?;
            crate::server::recover(&mut connection, &paths, &owner, clock.now())?;
            crate::config::host_apply::recover(&mut connection, &paths, &owner, clock.now())?;
        }
        crate::delivery::store::recover(&mut connection, clock.now())?;
        let unit_changes = revision::UnitChanges::follow(&mut connection)?;
        let readers = vec![Reader::open(&paths)?, Reader::open(&paths)?];
        let watchdog = Watchdog::new(
            readers
                .iter()
                .map(|reader| reader.deadline.clone())
                .collect(),
        )?;
        let last_checkpoint = clock.now();
        let wal_frame_bytes =
            connection.query_row("PRAGMA page_size", [], |row| unsigned(row, 0))? + 24;
        let rename_pending = crate::transport::rename::pending_target(paths.home())?.is_some();
        Ok(Self {
            _watchdog: watchdog,
            connection,
            paths,
            clock,
            limits,
            readers,
            reader_index: 0,
            subscribers: Vec::new(),
            global_bytes: Arc::new(AtomicUsize::new(0)),
            materialization: Arc::new(Materialization::default()),
            initial_bytes: Arc::new(AtomicUsize::new(0)),
            last_maintenance: Instant::now(),
            outstanding_wal_bytes: 0,
            checkpoint_wal_bytes: 0,
            last_checkpoint,
            wal_frame_bytes,
            #[cfg(test)]
            checkpoint_count: 0,
            uncertain_commit: None,
            unit_changes,
            unit_snapshot: None,
            unit_roots: None,
            observation_commits: Default::default(),
            helper_roots: Default::default(),
            read_memo: Default::default(),
            rename_pending,
            uninstall_pending,
            release_owner: false,
            _owner: owner,
            transport: None,
            #[cfg(test)]
            fault: Fault::None,
        })
    }

    pub(super) fn run(
        &mut self,
        receiver: mpsc::Receiver<Envelope>,
        completed_revision: Arc<Mutex<Option<Revision>>>,
        changed: tokio::sync::watch::Sender<u64>,
        work_changed: tokio::sync::watch::Sender<u64>,
        title_changed: tokio::sync::watch::Sender<u64>,
    ) {
        loop {
            if let Ok(mut revision) = completed_revision.lock() {
                *revision = Some(self.revision());
            }
            let envelope = match receiver.recv_timeout(Duration::from_secs(1)) {
                Ok(envelope) => Some(envelope),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => None,
            };
            if let Ok(mut revision) = completed_revision.lock() {
                *revision = None;
            }
            let idle = envelope.is_none();
            let before = self.connection.total_changes();
            if let Some(envelope) = envelope {
                self.handle(envelope);
            }
            if self.release_owner {
                break;
            }
            if self.last_maintenance.elapsed() >= Duration::from_secs(30) {
                let _ = self.maintain();
                self.last_maintenance = Instant::now();
            }
            let next = self.revision();
            if let Ok(mut revision) = completed_revision.lock() {
                *revision = Some(next);
            }
            for (channel, count) in [
                (&changed, next.all),
                (&work_changed, next.work),
                (
                    &title_changed,
                    self.unit_changes.titles.load(Ordering::Relaxed),
                ),
            ] {
                channel.send_if_modified(|revision| std::mem::replace(revision, count) != count);
            }
            if idle
                || before != self.connection.total_changes()
                || self.clock.now().saturating_sub(self.last_checkpoint) >= 30
            {
                let _ = self.checkpoint_if_due(0);
            }
        }
        if let Ok(mut revision) = completed_revision.lock() {
            *revision = None;
        }
        for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
            subscriber.close();
        }
    }
}

fn fill_operation_totals(connection: &Connection) -> Result<usize> {
    Ok(connection.execute(
        "INSERT INTO operation_totals SELECT generation,count(*) FROM operations GROUP BY generation",
        [],
    )?)
}

fn require_operation_totals(connection: &Connection) -> Result<()> {
    if !connection.table_exists(None, "operation_totals")? {
        return Err(Error::OperationTotalsPending);
    }
    Ok(())
}

pub(crate) fn operation_totals_match(home: &std::path::Path, uid: u32) -> Result<bool> {
    let Some(database) = roots::existing_database(home, uid)? else {
        return Ok(true);
    };
    let (connection, _idle) = roots::identity_reader(home, &database)?;
    configure(&connection, false)?;
    require_operation_totals(&connection)?;
    Ok(connection.query_row(
        "WITH actual AS (SELECT generation,count(*) AS recorded FROM operations GROUP BY generation)
         SELECT NOT EXISTS (
             SELECT 1 FROM actual FULL OUTER JOIN operation_totals USING(generation)
             WHERE recorded IS NOT total
         )",
        [],
        |row| row.get(0),
    )?)
}

pub fn repair_operation_totals(home: &std::path::Path, uid: u32) -> Result<usize> {
    let paths = Paths::resolve(home, uid)?;
    let owner = paths.acquire_owner()?;
    if !paths.database().try_exists()? {
        return Err(Error::SchemaMismatch);
    }
    paths.prepare_database()?;
    let mut connection = open_connection(paths.database(), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    require_operation_totals(&connection)?;
    configure(&connection, true)?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    owner.validate()?;
    transaction.execute("DELETE FROM operation_totals", [])?;
    let generations = fill_operation_totals(&transaction)?;
    owner.validate()?;
    transaction.commit()?;
    Ok(generations)
}

pub(crate) fn initialize_schema(connection: &Connection) -> Result<()> {
    connection.execute_batch(SCHEMA)?;
    if !connection.query_row("SELECT EXISTS(SELECT 1 FROM operation_totals)", [], |row| {
        row.get::<_, bool>(0)
    })? {
        fill_operation_totals(connection)?;
    }
    connection.execute_batch(canary::SCHEMA)?;
    crate::units::store::initialize(connection)?;
    connection.execute_batch(crate::notifications::SCHEMA)?;
    let adopt_exports = !connection.table_exists(None, "move_decision_exports")?;
    connection.execute_batch(crate::units::move_hooks::SCHEMA)?;
    connection.execute_batch(crate::config::write::SCHEMA)?;
    connection.execute_batch(crate::config::host_apply::SCHEMA)?;
    connection.execute_batch(crate::config::permissions::SCHEMA)?;
    connection.execute_batch(crate::config::identity::SCHEMA)?;
    connection.execute_batch(crate::runtimes::providers::SCHEMA)?;
    connection.execute_batch(crate::runtimes::roster::CACHE_SCHEMA)?;
    connection.execute_batch(crate::runtimes::signin::SCHEMA)?;
    connection.execute_batch(crate::runtimes::signout::SCHEMA)?;
    connection.execute_batch(crate::server::SCHEMA)?;
    connection.execute_batch(crate::repos::SCHEMA)?;
    connection.execute_batch(crate::install::SCHEMA)?;
    connection.execute_batch(crate::install::uninstall::SCHEMA)?;
    connection.execute_batch(crate::moves::store::SCHEMA)?;
    if adopt_exports {
        connection.execute(
            "INSERT INTO move_decision_exports
             SELECT l.unit_id,l.move_id,d.id FROM move_unit_leases l
             JOIN move_records m ON m.id=l.move_id AND m.role='source'
             JOIN decisions d ON d.asker_key='unit:'||l.unit_id AND d.status='moving'
             WHERE l.role='source' AND d.delivered=0 AND d.moving_to=json_extract(m.payload,'$.binding.destination')
             AND EXISTS(SELECT 1 FROM events e WHERE e.entity_id=l.move_id AND e.kind='move.changed'
                        AND e.created_at=d.updated_at AND json_extract(e.payload,'$.role')='source'
                        AND json_extract(e.payload,'$.phase')='freeze')",
            [],
        )?;
    }
    crate::units::steps::repair_holds(connection)?;
    connection.execute_batch(crate::framework::jobs::SCHEMA)?;
    connection.execute_batch(crate::observations::store::SCHEMA)?;
    connection.execute_batch(crate::sessions::SCHEMA)?;
    connection.execute_batch(crate::units::move_hooks::imports::SCHEMA)?;
    crate::sessions::seed(connection)?;
    connection.execute_batch(crate::delivery::store::SCHEMA)?;
    connection.execute_batch(crate::transport::inventory::SCHEMA)?;
    connection.execute_batch(crate::transport::rename::SCHEMA)?;
    Ok(())
}

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta(singleton INTEGER PRIMARY KEY CHECK(singleton=1),schema_version INTEGER NOT NULL,host_identity TEXT NOT NULL,generation TEXT NOT NULL,migration_epoch INTEGER NOT NULL,oldest_retained_seq INTEGER NOT NULL,rust_accepted INTEGER NOT NULL,clock_floor INTEGER NOT NULL,policy_revision INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS launch_roots(launch_id TEXT PRIMARY KEY,unit_id TEXT NOT NULL,pid INTEGER NOT NULL,native_start TEXT NOT NULL,boot_id TEXT NOT NULL,uid INTEGER NOT NULL,gid INTEGER NOT NULL,restrictions TEXT NOT NULL,created_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS decisions(id TEXT PRIMARY KEY,host TEXT NOT NULL,asker_key TEXT NOT NULL,asker_kind TEXT NOT NULL,asker TEXT NOT NULL,question TEXT NOT NULL,recommendation TEXT NOT NULL,options TEXT NOT NULL,context TEXT NOT NULL,status TEXT NOT NULL,revision INTEGER NOT NULL,created_at INTEGER NOT NULL,updated_at INTEGER NOT NULL,answer TEXT,answered_at INTEGER,answered_by TEXT,delivery TEXT NOT NULL,delivered INTEGER NOT NULL DEFAULT 0,delivered_at INTEGER,delivered_via TEXT,moving_from_status TEXT,moving_to TEXT);
CREATE TABLE IF NOT EXISTS decision_actions(decision TEXT PRIMARY KEY REFERENCES decisions(id) ON DELETE CASCADE,content TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS decisions_order ON decisions(created_at,id);
CREATE INDEX IF NOT EXISTS decisions_asker ON decisions(asker_key,status);
CREATE INDEX IF NOT EXISTS decisions_undelivered ON decisions(asker_key,status) WHERE delivered=0;
CREATE TABLE IF NOT EXISTS operations(generation TEXT NOT NULL,id TEXT PRIMARY KEY,request_key TEXT NOT NULL,issued_at INTEGER NOT NULL,principal_key TEXT NOT NULL,payload_hash TEXT NOT NULL,payload BLOB,kind TEXT NOT NULL,phase TEXT NOT NULL,outcome TEXT NOT NULL,revision INTEGER NOT NULL,result TEXT,created_at INTEGER NOT NULL,updated_at INTEGER NOT NULL,deadline INTEGER,policy_revision INTEGER NOT NULL,UNIQUE(generation,request_key));
CREATE VIEW IF NOT EXISTS active_operations AS SELECT * FROM operations WHERE (phase NOT IN ('succeeded','failed','cancelled') OR outcome='unknown') AND NOT(kind='send' AND phase IN ('delivery_unknown','cancelled'));
CREATE INDEX IF NOT EXISTS operations_active ON operations(generation) WHERE (phase NOT IN ('succeeded','failed','cancelled') OR outcome='unknown') AND NOT(kind='send' AND phase IN ('delivery_unknown','cancelled'));
CREATE TABLE IF NOT EXISTS operation_totals(generation TEXT PRIMARY KEY,total INTEGER NOT NULL);
CREATE TRIGGER IF NOT EXISTS operation_added AFTER INSERT ON operations BEGIN
 INSERT INTO operation_totals VALUES(NEW.generation,1) ON CONFLICT(generation) DO UPDATE SET total=total+1;
END;
CREATE TRIGGER IF NOT EXISTS operation_removed AFTER DELETE ON operations BEGIN
 UPDATE operation_totals SET total=total-1 WHERE generation=OLD.generation;
 DELETE FROM operation_totals WHERE generation=OLD.generation AND total=0;
END;
CREATE TRIGGER IF NOT EXISTS operation_moved AFTER UPDATE OF generation ON operations WHEN NEW.generation<>OLD.generation BEGIN
 UPDATE operation_totals SET total=total-1 WHERE generation=OLD.generation;
 DELETE FROM operation_totals WHERE generation=OLD.generation AND total=0;
 INSERT INTO operation_totals VALUES(NEW.generation,1) ON CONFLICT(generation) DO UPDATE SET total=total+1;
END;
CREATE INDEX IF NOT EXISTS operations_retention ON operations(updated_at);
CREATE INDEX IF NOT EXISTS operations_cascade ON operations(payload_hash) WHERE kind IN ('stop','close');
CREATE TABLE IF NOT EXISTS events(seq INTEGER PRIMARY KEY AUTOINCREMENT,transaction_id TEXT NOT NULL,kind TEXT NOT NULL,entity_id TEXT NOT NULL,revision INTEGER NOT NULL,visibility TEXT NOT NULL,payload TEXT NOT NULL CHECK(length(CAST(payload AS BLOB))<=16384),created_at INTEGER NOT NULL);
";
