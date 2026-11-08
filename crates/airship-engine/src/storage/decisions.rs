use super::*;

impl Database {
    pub(super) fn create_decision(&mut self, request: CreateDecision) -> Result<CommitReceipt> {
        self.prepare_decision(request, false)?
            .ok_or(Error::SchemaMismatch)
    }

    pub(super) fn prepare_decision(
        &mut self,
        request: CreateDecision,
        dry_run: bool,
    ) -> Result<Option<CommitReceipt>> {
        self._owner.validate()?;
        self.reconcile_commit()?;
        request.input.validate()?;
        self.checkpoint_if_due(4 * 1024 * 1024)?;
        if self.outstanding_wal_bytes.saturating_add(4 * 1024 * 1024) > 64 * 1024 * 1024 {
            return Err(Error::StoreBusy);
        }
        let canonical = serde_json::to_vec(&(
            1u8,
            "ask",
            &request.input,
            request.expected_policy_revision,
            request.key.issued_at,
        ))?;
        if canonical.len() > 1024 * 1024 {
            return Err(Error::InvalidRequest("payload"));
        }
        let payload_hash = hash(&canonical);
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (host, generation, policy): (String, String, u64) = transaction.query_row(
            "SELECT host_identity,generation,policy_revision FROM meta WHERE singleton=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, unsigned(row, 2)?)),
        )?;
        let now = update_floor(&transaction, self.clock.now())?;
        if generation != request.generation {
            return Err(Error::IdempotencyConflict("generation"));
        }
        let existing: Option<(String, String, Option<String>)> = transaction.query_row("SELECT principal_key,payload_hash,result FROM operations WHERE request_key=?1 AND generation=?2", params![request.key.random, request.generation], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?))).optional()?;
        if let Some((principal, stored_hash, result)) = existing {
            if principal != request.authorization.principal_key || stored_hash != payload_hash {
                return Err(Error::IdempotencyConflict("payload_or_principal"));
            }
            let receipt = result.ok_or(Error::IdempotencyConflict("key_expired"))?;
            let receipt = serde_json::from_str(&receipt)?;
            if !dry_run {
                transaction.commit()?;
            }
            return Ok(Some(receipt));
        }
        request.key.validate(now)?;
        if request.expected_policy_revision != policy
            || request.authorization.policy_revision != policy
        {
            return Err(Error::RevisionChanged);
        }
        crate::framework::jobs::check_decision(
            &transaction,
            &request.authorization,
            &request.input.asker,
            now,
        )?;
        let operations: u64 = transaction.query_row(
            "SELECT count(*) FROM operations WHERE generation=?1",
            [&request.generation],
            |row| unsigned(row, 0),
        )?;
        let nonterminal: u64 = transaction.query_row("SELECT count(*) FROM operations WHERE generation=?1 AND (phase NOT IN ('succeeded','failed','cancelled') OR outcome='unknown')", [&request.generation], |row| unsigned(row,0))?;
        if operations >= 180000 || nonterminal >= 1024 {
            return Err(Error::StoreBusy);
        }
        let asker_key = match &request.input.asker {
            Asker::Unit { unit } => format!("unit:{unit}"),
            Asker::External { label, .. } => format!("label:{label}"),
            Asker::Core { label } => label
                .as_ref()
                .map_or_else(|| "core".into(), |label| format!("core:{label}")),
        };
        let open: u64 = transaction.query_row(
            "SELECT count(*) FROM decisions WHERE asker_key=?1 AND status IN ('open','moving','delivery_unknown')",
            [&asker_key],
            |row| unsigned(row, 0),
        )?;
        if open >= u64::from(self.limits.max_open) {
            return Err(Error::AskCap);
        }
        if matches!(request.input.asker, Asker::External { .. }) {
            let external: u64 = transaction.query_row(
                "SELECT count(*) FROM decisions WHERE asker_kind='external' AND status IN ('open','moving','delivery_unknown')",
                [],
                |row| unsigned(row, 0),
            )?;
            if external >= u64::from(self.limits.max_open_external) {
                return Err(Error::AskCapHost);
            }
        }
        if dry_run {
            return Ok(None);
        }
        let id = format!("d-{}", random_hex(6)?);
        let operation_id = format!("op-{}", random_hex(16)?);
        let transaction_id = random_hex(16)?;
        let delivery = if matches!(request.input.asker, Asker::Unit { .. }) {
            "pane"
        } else {
            "poll"
        };
        let decision = Decision {
            id: id.clone(),
            host,
            input: request.input,
            status: "open".into(),
            revision: 1,
            created_at: now,
            updated_at: now,
            answer: None,
            answered_at: None,
            answered_by: None,
            delivery: delivery.into(),
            delivered: false,
            delivered_at: None,
            delivered_via: None,
            moving_from_status: None,
            moving_to: None,
        };
        let asker_kind = match decision.input.asker {
            Asker::Unit { .. } => "unit",
            Asker::External { .. } => "external",
            Asker::Core { .. } => "core",
        };
        transaction.execute("INSERT INTO decisions(id,host,asker_key,asker_kind,asker,question,recommendation,options,context,status,revision,created_at,updated_at,delivery) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,'open',1,?10,?10,?11)", params![id,decision.host,asker_key,asker_kind,serde_json::to_string(&decision.input.asker)?,decision.input.question,decision.input.recommendation,serde_json::to_string(&decision.input.options)?,decision.input.context,db(now)?,delivery])?;
        if let Some(action) = &decision.input.action {
            transaction.execute(
                "INSERT INTO decision_actions(decision,content) VALUES(?1,?2)",
                params![id, action.to_string()],
            )?;
        }
        let before = cursor(&transaction)?.0.seq;
        crate::notifications::emit(
            &transaction,
            &crate::notifications::Event {
                kind: "decision".into(),
                level: "normal".into(),
                unit: match &decision.input.asker {
                    Asker::Unit { unit } => Some(unit.clone()),
                    _ => None,
                },
                title: "Decision requested".into(),
                body: decision.input.question.clone(),
                key: format!("decision:{id}"),
                data: serde_json::json!({"id":id}),
            },
            now,
        )?;
        let payload = "{\"status\":\"open\"}";
        transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'decision.created',?2,1,'public',?3,?4)", params![transaction_id,id,payload,db(now)?])?;
        let seq =
            u64::try_from(transaction.last_insert_rowid()).map_err(|_| Error::SchemaMismatch)?;
        let cursor = Cursor { generation, seq };
        let receipt = CommitReceipt {
            operation_id: operation_id.clone(),
            cursor: cursor.clone(),
            result: decision,
        };
        transaction.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,payload,kind,phase,outcome,revision,result,created_at,updated_at,policy_revision) VALUES(?10,?1,?2,?3,?4,?5,?6,'ask','succeeded','confirmed',1,?7,?8,?8,?9)", params![operation_id,request.key.random,db(request.key.issued_at)?,request.authorization.principal_key,payload_hash,canonical,serde_json::to_string(&receipt)?,db(now)?,db(policy)?,request.generation])?;
        let events = {
            let mut statement = transaction.prepare("SELECT seq,transaction_id,kind,entity_id,revision,visibility,payload,created_at FROM events WHERE seq>?1 ORDER BY seq")?;
            statement
                .query_map([db(before)?], |row| {
                    Ok(Arc::new(Event {
                        cursor: Cursor {
                            generation: cursor.generation.clone(),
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
                .collect::<std::result::Result<Vec<_>, _>>()?
        };
        self.uncertain_commit = Some((request.generation.clone(), request.key.random.clone()));
        transaction.commit()?;
        #[cfg(test)]
        if self.fault == Fault::DropPublish {
            return Err(Error::Closed);
        }
        for event in events {
            let event_bytes = serde_json::to_vec(event.as_ref())?.len();
            self.subscribers.retain(|subscriber| {
                if let Some(subscriber) = subscriber.upgrade() {
                    subscriber.publish(event.clone(), event_bytes);
                    true
                } else {
                    false
                }
            });
        }
        self.uncertain_commit = None;
        Ok(Some(receipt))
    }

    pub(super) fn service_stop(
        &mut self,
        request: ServiceStop,
    ) -> Result<(Option<StopReceipt>, bool)> {
        self._owner.validate()?;
        self.reconcile_commit()?;
        if !matches!(
            request.authorization.inspect,
            crate::operations::InspectionScope::Operator
        ) {
            return Err(Error::Refused);
        }
        if !request.dry_run {
            self.checkpoint_if_due(4 * 1024 * 1024)?;
        }
        if self.outstanding_wal_bytes.saturating_add(4 * 1024 * 1024) > 64 * 1024 * 1024 {
            return Err(Error::StoreBusy);
        }
        let canonical = serde_json::to_vec(&(1u8, "service_stop", 0u64, request.key.issued_at))?;
        let payload_hash = hash(&canonical);
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (generation, policy, host): (String, u64, String) = transaction.query_row(
            "SELECT generation,policy_revision,host_identity FROM meta WHERE singleton=1",
            [],
            |row| Ok((row.get(0)?, unsigned(row, 1)?, row.get(2)?)),
        )?;
        let now = update_floor(&transaction, self.clock.now())?;
        if generation != request.generation {
            return Err(Error::IdempotencyConflict("generation"));
        }
        let existing: Option<(String, String, Option<String>)> = transaction.query_row(
            "SELECT principal_key,payload_hash,result FROM operations WHERE request_key=?1 AND generation=?2",
            params![request.key.random, request.generation],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).optional()?;
        if let Some((principal, stored_hash, result)) = existing {
            if principal != request.authorization.principal_key || stored_hash != payload_hash {
                return Err(Error::IdempotencyConflict("payload_or_principal"));
            }
            let receipt =
                serde_json::from_str(&result.ok_or(Error::IdempotencyConflict("key_expired"))?)?;
            if !request.dry_run {
                transaction.commit()?;
            }
            return Ok((Some(receipt), false));
        }
        request.key.validate(now)?;
        if request.authorization.policy_revision != policy {
            return Err(Error::RevisionChanged);
        }
        let operations: u64 = transaction.query_row(
            "SELECT count(*) FROM operations WHERE generation=?1",
            [&generation],
            |row| unsigned(row, 0),
        )?;
        let nonterminal: u64 = transaction.query_row(
            "SELECT count(*) FROM operations WHERE generation=?1 AND (phase NOT IN ('succeeded','failed','cancelled') OR outcome='unknown')",
            [&generation], |row| unsigned(row, 0),
        )?;
        if operations >= 180000 || nonterminal >= 1024 {
            return Err(Error::StoreBusy);
        }
        if request.dry_run {
            return Ok((None, false));
        }
        let operation_id = format!("op-{}", random_hex(16)?);
        transaction.execute(
            "INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,payload,kind,phase,outcome,revision,result,created_at,updated_at,policy_revision) VALUES(?1,?2,?3,?4,?5,?6,?7,'service_stop','accepted','confirmed',1,NULL,?8,?8,?9)",
            params![generation,operation_id,request.key.random,db(request.key.issued_at)?,request.authorization.principal_key,payload_hash,canonical,db(now)?,db(policy)?],
        )?;
        transaction.execute(
            "INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'service.stop_requested',?2,1,'public','{}',?3)",
            params![random_hex(16)?, host, db(now)?],
        )?;
        let seq =
            u64::try_from(transaction.last_insert_rowid()).map_err(|_| Error::SchemaMismatch)?;
        let receipt = StopReceipt {
            operation_id: operation_id.clone(),
            cursor: Cursor { generation, seq },
            command: "service stop".into(),
            result: serde_json::json!({"stopped": true, "units_preserved": true}),
        };
        transaction.execute(
            "UPDATE operations SET phase='succeeded',revision=2,result=?1 WHERE id=?2",
            params![serde_json::to_string(&receipt)?, operation_id],
        )?;
        self.uncertain_commit = Some((request.generation, request.key.random));
        transaction.commit()?;
        self.uncertain_commit = None;
        Ok((Some(receipt), true))
    }
}
