use super::*;

impl Database {
    pub(super) fn wal_bytes(&self) -> u64 {
        std::fs::metadata(self.paths.wal()).map_or(0, |metadata| metadata.len())
    }

    fn refresh_wal_pressure(&mut self) -> Result<()> {
        let (frames, checkpointed): (i64, i64) = self
            .connection
            .prepare_cached("PRAGMA wal_checkpoint(NOOP)")?
            .query_row([], |row| Ok((row.get(1)?, row.get(2)?)))?;
        self.outstanding_wal_bytes = u64::try_from(frames.saturating_sub(checkpointed).max(0))
            .map_err(|_| Error::SchemaMismatch)?
            .saturating_mul(self.wal_frame_bytes);
        if self.outstanding_wal_bytes >= 32 * 1024 * 1024 {
            for reader in &self.readers {
                reader.deadline.cancel();
            }
        }
        Ok(())
    }

    pub(super) fn checkpoint_if_due(&mut self, write_reserve: u64) -> Result<()> {
        self._owner.validate()?;
        self.checkpoint_after_admission(write_reserve)
    }

    pub(super) fn checkpoint_after_admission(&mut self, write_reserve: u64) -> Result<()> {
        self.refresh_wal_pressure()?;
        if self.clock.now().saturating_sub(self.last_checkpoint) >= 30
            || self
                .outstanding_wal_bytes
                .saturating_sub(self.checkpoint_wal_bytes)
                >= 4 * 1024 * 1024
            || self.outstanding_wal_bytes.saturating_add(write_reserve) > 64 * 1024 * 1024
        {
            self.checkpoint()?;
        }
        Ok(())
    }

    pub(super) fn checkpoint(&mut self) -> Result<()> {
        self._owner.validate()?;
        let (_, frames, checkpointed): (i64, i64, i64) =
            self.connection
                .query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })?;
        self.outstanding_wal_bytes = u64::try_from(frames.saturating_sub(checkpointed).max(0))
            .map_err(|_| Error::SchemaMismatch)?
            .saturating_mul(self.wal_frame_bytes);
        self.checkpoint_wal_bytes = self.outstanding_wal_bytes;
        self.last_checkpoint = self.clock.now();
        #[cfg(test)]
        {
            self.checkpoint_count += 1;
        }
        if self.outstanding_wal_bytes >= 32 * 1024 * 1024 {
            for reader in &self.readers {
                reader.deadline.cancel();
            }
        }
        if frames == checkpointed && self.wal_bytes() >= 32 * 1024 * 1024 {
            self.connection.busy_timeout(Duration::ZERO)?;
            let reclaimed =
                self.connection
                    .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                        row.get::<_, i64>(0)
                    });
            self.connection.busy_timeout(Duration::from_millis(250))?;
            reclaimed?;
        }
        Ok(())
    }

    pub(super) fn publish_since(&mut self, before: Result<u64>) {
        let events = (|| -> Result<Vec<Arc<Event>>> {
            let before = before?;
            let generation = cursor(&self.connection)?.0.generation;
            let mut statement = self.connection.prepare("SELECT seq,transaction_id,kind,entity_id,revision,visibility,payload,created_at FROM events WHERE seq>?1 ORDER BY seq LIMIT 257")?;
            let events = statement
                .query_map([db(before)?], |row| {
                    Ok(Arc::new(Event {
                        cursor: Cursor {
                            generation: generation.clone(),
                            seq: unsigned(row, 0)?,
                        },
                        transaction_id: row.get(1)?,
                        kind: row.get(2)?,
                        entity_id: row.get(3)?,
                        revision: unsigned(row, 4)?,
                        visibility: row.get(5)?,
                        payload: row.get(6)?,
                        created_at: unsigned(row, 7)?,
                    }))
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            if events.is_empty() || events.len() > 256 {
                return Err(Error::StoreBusy);
            }
            Ok(events)
        })();
        match events {
            Ok(events) => {
                for event in events {
                    let Ok(bytes) = serde_json::to_vec(event.as_ref()) else {
                        for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                            subscriber.invalidate();
                        }
                        return;
                    };
                    for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                        subscriber.publish(event.clone(), bytes.len());
                    }
                }
            }
            Err(_) => {
                for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                    subscriber.invalidate();
                }
            }
        }
    }

    pub(super) fn reconcile_commit(&mut self) -> Result<()> {
        if let Some((generation, key)) = &self.uncertain_commit {
            if !self.connection.is_autocommit() {
                self.connection.execute_batch("ROLLBACK")?;
            }
            let _: Option<String> = self
                .connection
                .query_row(
                    "SELECT id FROM operations WHERE generation=?1 AND request_key=?2",
                    params![generation, key],
                    |row| row.get(0),
                )
                .optional()?;
            for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                subscriber.invalidate();
            }
            self.uncertain_commit = None;
        }
        Ok(())
    }

    pub(super) fn rotate_generation(&mut self) -> Result<String> {
        self._owner.validate()?;
        self.reconcile_commit()?;
        let trust = self.transport.as_ref().map(|context| context.trust.clone());
        let mut persist = || {
            let transaction = self
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            update_floor(&transaction, self.clock.now())?;
            let generation = random_hex(16)?;
            transaction.execute("UPDATE meta SET generation=?1,migration_epoch=migration_epoch+1,oldest_retained_seq=0 WHERE singleton=1",[&generation])?;
            transaction.execute("DELETE FROM events", [])?;
            transaction.execute("DELETE FROM sqlite_sequence WHERE name='events'", [])?;
            transaction.commit()?;
            Ok(generation)
        };
        let result = if let Some(trust) = trust {
            trust.transition_generation(persist)
        } else {
            persist()
        };
        self.transport = None;
        let generation = result?;
        let epoch: u64 = self.connection.query_row(
            "SELECT migration_epoch FROM meta WHERE singleton=1",
            [],
            |row| unsigned(row, 0),
        )?;
        crate::migrate::selector::save(
            self.paths.home(),
            &crate::migrate::selector::Selector {
                format: 1,
                home_identity: crate::migrate::selector::home_identity(self.paths.home())?,
                engine: "rust".into(),
                migration_epoch: epoch,
                generation: generation.clone(),
            },
        )?;
        for subscriber in self
            .subscribers
            .drain(..)
            .filter_map(|subscriber| subscriber.upgrade())
        {
            subscriber.invalidate();
        }
        Ok(generation)
    }

    pub(super) fn maintain(&mut self) -> Result<()> {
        let before = self.connection.total_changes();
        let result = self.maintain_retention();
        self.observation_commits
            .maintenance(before, self.connection.total_changes());
        result
    }

    fn maintain_retention(&mut self) -> Result<()> {
        self._owner.validate()?;
        if self.uninstall_pending {
            return Ok(());
        }
        self.reconcile_commit()?;
        loop {
            self._owner.validate()?;
            let transaction = self
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            let now = update_floor(&transaction, self.clock.now())?;
            let (count, bytes): (u64, u64) = transaction.query_row(
                "SELECT count(*),coalesce(sum(length(CAST(payload AS BLOB))),0) FROM events",
                [],
                |row| Ok((unsigned(row, 0)?, unsigned(row, 1)?)),
            )?;
            let mut removed = 0;
            let mut remaining = count;
            let mut remaining_bytes = bytes;
            let candidates: Vec<(u64, u64, u64)> = {
                let mut statement = transaction.prepare("SELECT seq,length(CAST(payload AS BLOB)),created_at FROM events ORDER BY seq LIMIT 1000")?;
                statement
                    .query_map([], |row| {
                        Ok((unsigned(row, 0)?, unsigned(row, 1)?, unsigned(row, 2)?))
                    })?
                    .collect::<std::result::Result<_, _>>()?
            };
            for (seq, size, created) in candidates {
                if remaining <= 100000
                    && remaining_bytes <= 64 * 1024 * 1024
                    && created.saturating_add(7 * 86400) >= now
                {
                    break;
                }
                transaction.execute("DELETE FROM events WHERE seq=?1", [db(seq)?])?;
                removed += 1;
                remaining -= 1;
                remaining_bytes = remaining_bytes.saturating_sub(size);
            }
            if removed > 0 {
                transaction.execute("UPDATE meta SET oldest_retained_seq=coalesce((SELECT min(seq) FROM events),(SELECT seq FROM sqlite_sequence WHERE name='events'),0) WHERE singleton=1", [])?;
            }
            let compacted = transaction.execute(
                "UPDATE operations SET result=NULL,payload=NULL WHERE rowid IN (
                   SELECT rowid FROM operations WHERE updated_at<?1 AND result IS NOT NULL
                   AND phase IN ('succeeded','failed','cancelled') AND outcome!='unknown'
                   AND NOT EXISTS (
                     SELECT 1 FROM delivery_jobs j WHERE j.operation=operations.id AND (
                       EXISTS (
                         SELECT 1 FROM delivery_queues q JOIN json_each(q.payload,'$.messages') m
                         WHERE q.unit=json_extract(j.action,'$.unit') AND json_extract(m.value,'$.operation')=operations.id
                         AND json_extract(m.value,'$.status') IN ('pending','delivering','delivery_unknown')
                       ) OR (j.armed=1 AND json_extract(j.action,'$.action')='answer_batch' AND EXISTS (
                         SELECT 1 FROM json_each(operations.result,'$.answered') a
                         JOIN decisions d ON d.id=CASE a.type WHEN 'text' THEN a.value
                              WHEN 'object' THEN json_extract(a.value,'$.decision.id') END
                         WHERE d.delivered=0 AND d.status IN ('answered','moving','delivery_unknown')
                       ))
                     )
                   ) LIMIT 1000)",
                [db(now.saturating_sub(7 * 86400))?],
            )?;
            let referenced = operation_references(&transaction)?;
            let deleted = transaction.execute(&format!("DELETE FROM operations WHERE id IN (SELECT id FROM operations WHERE phase IN ('succeeded','failed','cancelled') AND outcome!='unknown' AND updated_at<?1{referenced} LIMIT 1000)"), [db(now.saturating_sub(8 * 86400))?])?;
            transaction.commit()?;
            if removed < 1000 && deleted < 1000 && compacted < 1000 {
                break;
            }
        }
        self.checkpoint_if_due(0)
    }
}
fn operation_references(connection: &Connection) -> Result<String> {
    let quote = |name: String| format!("\"{}\"", name.replace('"', "\"\""));
    let mut statement = connection.prepare("SELECT m.name,f.\"from\" FROM sqlite_schema m JOIN pragma_foreign_key_list(m.name) f WHERE m.type='table' AND f.\"table\"='operations' AND upper(f.on_delete) NOT IN ('CASCADE','SET NULL','SET DEFAULT') ORDER BY 1,2")?;
    let references = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(references
        .into_iter()
        .map(|(table, column)| {
            format!(
                " AND NOT EXISTS(SELECT 1 FROM {} WHERE {}=operations.id)",
                quote(table),
                quote(column)
            )
        })
        .collect())
}
