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
        let mut connection = Connection::open_with_flags(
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
            if let Ok(mut revision) = completed_revision.lock() {
                *revision = Some(self.revision());
            }
            changed.send_if_modified(|revision| {
                let next = self.connection.total_changes();
                if *revision == next {
                    false
                } else {
                    *revision = next;
                    true
                }
            });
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

pub(crate) fn initialize_schema(connection: &Connection) -> Result<()> {
    connection.execute_batch(SCHEMA)?;
    connection.execute_batch(canary::SCHEMA)?;
    crate::units::store::initialize(connection)?;
    connection.execute_batch(crate::notifications::SCHEMA)?;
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
    connection.execute_batch(crate::framework::jobs::SCHEMA)?;
    connection.execute_batch(crate::observations::store::SCHEMA)?;
    connection.execute_batch(crate::sessions::SCHEMA)?;
    crate::sessions::seed(connection)?;
    connection.execute_batch(crate::delivery::store::SCHEMA)?;
    connection.execute_batch(crate::transport::inventory::SCHEMA)?;
    connection.execute_batch(crate::transport::rename::SCHEMA)?;
    Ok(())
}
