use super::*;

impl Database {
    pub(super) fn handle(&mut self, envelope: Envelope) {
        let Envelope {
            request,
            reply,
            charge,
        } = envelope;
        drop(charge);
        if let Err(error) = self._owner.validate() {
            reply.send(Err(error.into()));
            return;
        }
        if self.rename_pending
            && !matches!(
                &request,
                DbRequest::ReadStatus
                    | DbRequest::UnitsRevision
                    | DbRequest::CheckClosedLaunch(_)
                    | DbRequest::Maintain
                    | DbRequest::Install(_)
                    | DbRequest::Units(
                        crate::units::Request::Read
                            | crate::units::Request::PendingJobs
                            | crate::units::Request::Launch { .. }
                            | crate::units::Request::History(_)
                            | crate::units::Request::View
                            | crate::units::Request::VerificationRoots
                    )
                    | DbRequest::Framework(
                        crate::framework::jobs::Request::Policy
                            | crate::framework::jobs::Request::Roots
                    )
                    | DbRequest::Transport(
                        crate::transport::inventory::Request::Open
                            | crate::transport::inventory::Request::List
                            | crate::transport::inventory::Request::PrepareRename(_)
                            | crate::transport::inventory::Request::RenameAcknowledged(_)
                            | crate::transport::inventory::Request::ActivateRename(_)
                    )
            )
            && !matches!(
                &request,
                DbRequest::ConfigWrite(crate::config::write::Request {
                    action: crate::config::write::Action::Host {
                        action: crate::config::write::HostAction::Add,
                        ..
                    },
                    ..
                })
            )
        {
            reply.send(Err(Error::StoreBusy));
            return;
        }
        if self.uninstall_pending
            && !(matches!(&request, DbRequest::Uninstall(_))
                && crate::install::uninstall::completed(self.paths.home()).unwrap_or(false))
            && !matches!(
                &request,
                DbRequest::ReadStatus
                    | DbRequest::UnitsRevision
                    | DbRequest::CheckClosedLaunch(_)
                    | DbRequest::Maintain
                    | DbRequest::Install(_)
                    | DbRequest::UninstallHandoff
                    | DbRequest::Units(
                        crate::units::Request::Read
                            | crate::units::Request::PendingJobs
                            | crate::units::Request::Launch { .. }
                            | crate::units::Request::History(_)
                            | crate::units::Request::View
                            | crate::units::Request::VerificationRoots
                    )
                    | DbRequest::Framework(
                        crate::framework::jobs::Request::Policy
                            | crate::framework::jobs::Request::Roots
                    )
                    | DbRequest::Transport(
                        crate::transport::inventory::Request::Open
                            | crate::transport::inventory::Request::List
                    )
            )
        {
            reply.send(Err(Error::StoreBusy));
            return;
        }
        if matches!(request, DbRequest::SnapshotAndSubscribe { .. })
            && let Err(error) = self.checkpoint_if_due(0)
        {
            reply.send(Err(error));
            return;
        }
        let reader = &self.readers[self.reader_index];
        self.reader_index = (self.reader_index + 1) % self.readers.len();
        match request {
            DbRequest::UninstallHandoff => {
                let result = (|| {
                    if !crate::install::uninstall::pending(self.paths.home())? {
                        return Err(Error::Refused);
                    }
                    self.connection
                        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
                    self.release_owner = true;
                    Ok(DbReply::Maintained)
                })();
                reply.send(result);
            }
            DbRequest::SignOut(request) => {
                let result = (|| {
                    self.reconcile_commit()?;
                    self.checkpoint_if_due(4 * 1024 * 1024)?;
                    crate::runtimes::signout::apply(&mut self.connection, request, self.clock.now())
                        .map(DbReply::SignOut)
                })();
                if result.is_ok() {
                    for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                        subscriber.invalidate();
                    }
                }
                reply.send(result);
            }
            DbRequest::SignIn(request) => {
                let result = (|| {
                    self.reconcile_commit()?;
                    self.checkpoint_if_due(4 * 1024 * 1024)?;
                    crate::runtimes::signin::apply(&mut self.connection, request, self.clock.now())
                        .map(DbReply::SignIn)
                })();
                if result.is_ok() {
                    for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                        subscriber.invalidate();
                    }
                }
                reply.send(result);
            }
            DbRequest::RuntimeCache(request) => {
                let result = (|| {
                    self.reconcile_commit()?;
                    self.checkpoint_if_due(4 * 1024 * 1024)?;
                    crate::runtimes::roster::cache(&self.connection, request, self.clock.now())
                        .map(DbReply::RuntimeCache)
                })();
                reply.send(result);
            }
            DbRequest::Providers(request) => {
                let result = (|| {
                    self.reconcile_commit()?;
                    self.checkpoint_if_due(4 * 1024 * 1024)?;
                    crate::runtimes::providers::apply(
                        &self.connection,
                        &self.paths,
                        request,
                        self.clock.now(),
                    )
                    .map(DbReply::Providers)
                })();
                reply.send(result);
            }
            DbRequest::Secrets(request) => {
                let result = (|| {
                    self.reconcile_commit()?;
                    self.checkpoint_if_due(4 * 1024 * 1024)?;
                    crate::secrets::apply(
                        &mut self.connection,
                        &self.paths,
                        &self._owner,
                        request,
                        self.clock.now(),
                    )
                    .map(DbReply::Secrets)
                })();
                if result.is_ok() {
                    for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                        subscriber.invalidate();
                    }
                }
                reply.send(result);
            }
            DbRequest::Moves(request) => {
                let changed = request.changes_state();
                let listing = match &request {
                    crate::moves::Request::List { active_only } => Some(usize::from(*active_only)),
                    _ => None,
                };
                let result = (|| {
                    self.reconcile_commit()?;
                    self.checkpoint_if_due(4 * 1024 * 1024)?;
                    if self.outstanding_wal_bytes.saturating_add(4 * 1024 * 1024) > 64 * 1024 * 1024
                    {
                        return Err(Error::StoreBusy);
                    }
                    let revision = self.connection.total_changes();
                    if let Some(slot) = listing
                        && let Some((_, records)) = self.read_memo.moves[slot]
                            .as_ref()
                            .filter(|(saved, _)| *saved == revision)
                    {
                        #[cfg(test)]
                        {
                            self.read_memo.hits += 1;
                        }
                        return Ok(DbReply::Moves(crate::moves::Reply::Records(
                            records.clone(),
                        )));
                    }
                    let units = self.revision().units;
                    let reply = crate::moves::store::apply(
                        &mut self.connection,
                        request,
                        self.clock.now(),
                    )?;
                    if changed && self.revision().units != units {
                        self.unit_changes.completions += 1;
                    }
                    if let (Some(slot), crate::moves::Reply::Records(records)) = (listing, &reply) {
                        self.read_memo.moves[slot] =
                            Some((self.connection.total_changes(), records.clone()));
                    }
                    Ok(DbReply::Moves(reply))
                })();
                if changed && result.is_ok() {
                    for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                        subscriber.invalidate();
                    }
                }
                reply.send(result);
            }
            DbRequest::Delivery(request) => {
                let changes_state = request.changes_state();
                let listing = match &request {
                    crate::delivery::Request::PendingUnits => Some(0),
                    crate::delivery::Request::WorkUnits => Some(1),
                    _ => None,
                };
                let before = self.connection.total_changes();
                let sequence = cursor(&self.connection).map(|value| value.0.seq);
                let result = (|| {
                    self.reconcile_commit()?;
                    self.checkpoint_if_due(4 * 1024 * 1024)?;
                    if self.outstanding_wal_bytes.saturating_add(4 * 1024 * 1024) > 64 * 1024 * 1024
                    {
                        return Err(Error::StoreBusy);
                    }
                    let revision = self.connection.total_changes();
                    if let Some(slot) = listing
                        && let Some((_, units)) = self.read_memo.delivery[slot]
                            .as_ref()
                            .filter(|(saved, _)| *saved == revision)
                    {
                        #[cfg(test)]
                        {
                            self.read_memo.hits += 1;
                        }
                        return Ok(DbReply::Delivery(crate::delivery::Reply::PendingUnits(
                            units.clone(),
                        )));
                    }
                    let reply = crate::delivery::store::apply(
                        &mut self.connection,
                        request,
                        self.clock.now(),
                    )?;
                    if let (Some(slot), crate::delivery::Reply::PendingUnits(units)) =
                        (listing, &reply)
                    {
                        self.read_memo.delivery[slot] =
                            Some((self.connection.total_changes(), units.clone()));
                    }
                    Ok(DbReply::Delivery(reply))
                })();
                if changes_state && result.is_ok() && self.connection.total_changes() != before {
                    self.publish_since(sequence);
                }
                reply.send(result);
            }
            DbRequest::Transport(request) => {
                let changed = !matches!(
                    &request,
                    crate::transport::inventory::Request::Open
                        | crate::transport::inventory::Request::List
                );
                let result = (|| {
                    self.reconcile_commit()?;
                    self.checkpoint_if_due(4 * 1024 * 1024)?;
                    if changed
                        && self.outstanding_wal_bytes.saturating_add(4 * 1024 * 1024)
                            > 64 * 1024 * 1024
                    {
                        return Err(Error::StoreBusy);
                    }
                    crate::transport::inventory::apply(
                        &mut self.connection,
                        &self.paths,
                        &self._owner,
                        &mut self.transport,
                        request,
                        self.clock.now(),
                    )
                    .map(DbReply::Transport)
                })();
                if changed {
                    self.rename_pending =
                        crate::transport::rename::pending_target(self.paths.home())
                            .map_or(true, |target| target.is_some());
                    for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                        subscriber.invalidate();
                    }
                }
                reply.send(result);
            }
            DbRequest::Framework(request) => {
                let changed = request.changes_state();
                let result = (|| {
                    self.reconcile_commit()?;
                    self.checkpoint_if_due(4 * 1024 * 1024)?;
                    if self.outstanding_wal_bytes.saturating_add(4 * 1024 * 1024) > 64 * 1024 * 1024
                    {
                        return Err(Error::StoreBusy);
                    }
                    self.helper_roots
                        .apply(&mut self.connection, request, self.clock.now())
                        .map(DbReply::Framework)
                })();
                if changed && result.is_ok() {
                    for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                        subscriber.invalidate();
                    }
                }
                reply.send(result);
            }
            DbRequest::Sessions(request) => {
                let result = (|| {
                    self._owner.validate()?;
                    self.reconcile_commit()?;
                    crate::sessions::apply(
                        &mut self.connection,
                        &self.paths,
                        request,
                        self.clock.now(),
                    )
                    .map(DbReply::Sessions)
                })();
                reply.send(result);
            }
            DbRequest::Notifications(request) => {
                let changed = matches!(
                    &request,
                    crate::notifications::Request::Emit(_)
                        | crate::notifications::Request::Blocked { .. }
                        | crate::notifications::Request::Maintain { .. }
                );
                let result =
                    crate::notifications::apply(&mut self.connection, request, self.clock.now())
                        .map(DbReply::Notifications);
                let changed = changed
                    || matches!(
                        &result,
                        Ok(DbReply::Notifications(
                            crate::notifications::Reply::Escalated(true)
                        ))
                    );
                if changed && result.is_ok() {
                    for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                        subscriber.invalidate();
                    }
                }
                reply.send(result);
            }
            DbRequest::Observations(request) => {
                match self
                    .reconcile_commit()
                    .and_then(|()| self.observation_commits.replay(&self.connection, &request))
                {
                    Ok(Some(cached)) => {
                        reply.send(Ok(DbReply::Observations(cached)));
                        return;
                    }
                    Err(error) => {
                        reply.send(Err(error));
                        return;
                    }
                    Ok(None) => {}
                }
                let before = cursor(&self.connection).map(|value| value.0.seq);
                let result = (|| {
                    self.reconcile_commit()?;
                    self.checkpoint_after_admission(4 * 1024 * 1024)?;
                    if self.outstanding_wal_bytes.saturating_add(4 * 1024 * 1024) > 64 * 1024 * 1024
                    {
                        return Err(Error::StoreBusy);
                    }
                    let floor = self.connection.query_row(
                        "SELECT clock_floor FROM meta WHERE singleton=1",
                        [],
                        |row| unsigned(row, 0),
                    )?;
                    self.observation_commits
                        .apply(&mut self.connection, request, self.clock.now().max(floor))
                        .map(DbReply::Observations)
                })();
                if matches!(
                    &result,
                    Ok(DbReply::Observations(
                        crate::observations::Reply::Committed { changed: true, .. }
                            | crate::observations::Reply::Policy(
                                crate::observations::policy::Reply::Queued { .. }
                                    | crate::observations::policy::Reply::Updated
                            )
                    ))
                ) {
                    self.publish_since(before);
                }
                reply.send(result);
            }
            DbRequest::Uninstall(request) => {
                let result = crate::install::uninstall::apply(
                    &mut self.connection,
                    &self.paths,
                    &self._owner,
                    request,
                    self.clock.now(),
                )
                .map(DbReply::Uninstalled);
                if matches!(&result, Ok(DbReply::Uninstalled(Ok((_, Some(_)))))) {
                    self.uninstall_pending = true;
                }
                reply.send(result);
            }
            DbRequest::Install(request) => {
                let result = (|| {
                    self.reconcile_commit()?;
                    self.checkpoint_if_due(4 * 1024 * 1024)?;
                    crate::install::apply(
                        &mut self.connection,
                        &self.paths,
                        &self._owner,
                        request,
                        self.clock.now(),
                    )
                    .map(DbReply::Installed)
                })();
                self.rename_pending = crate::transport::rename::pending_target(self.paths.home())
                    .map_or(true, |target| target.is_some());
                if matches!(&result, Ok(DbReply::Installed(Ok(_)))) {
                    self.uninstall_pending =
                        crate::install::uninstall::pending(self.paths.home()).unwrap_or(true);
                }
                for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                    subscriber.invalidate();
                }
                reply.send(result);
            }
            DbRequest::HostApply(request) => {
                let result = crate::config::host_apply::apply(
                    &mut self.connection,
                    &self.paths,
                    &self._owner,
                    request,
                    self.clock.now(),
                )
                .map(DbReply::HostApplied);
                reply.send(result);
            }
            DbRequest::Server(request) => {
                let result = crate::server::apply(
                    &mut self.connection,
                    &self.paths,
                    &self._owner,
                    request,
                    self.clock.now(),
                )
                .map(DbReply::Server);
                for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                    subscriber.invalidate();
                }
                reply.send(result);
            }
            DbRequest::Repos(request) => {
                let result = crate::repos::apply(
                    &mut self.connection,
                    &self._owner,
                    request,
                    self.clock.now(),
                )
                .map(DbReply::Repos);
                for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                    subscriber.invalidate();
                }
                reply.send(result);
            }
            DbRequest::Canary(request) => {
                reply.send(
                    canary::apply(&mut self.connection, request, self.clock.now())
                        .map(DbReply::Canary),
                );
            }
            DbRequest::ConfigControl(request) => {
                let result = crate::config::control::apply(
                    &mut self.connection,
                    &self.paths,
                    &self._owner,
                    request,
                    self.clock.now(),
                )
                .map(DbReply::ConfigControlled);
                reply.send(result);
            }
            DbRequest::ConfigWrite(request) => {
                let result = (|| {
                    self.reconcile_commit()?;
                    self.checkpoint_if_due(4 * 1024 * 1024)?;
                    if self.outstanding_wal_bytes.saturating_add(4 * 1024 * 1024) > 64 * 1024 * 1024
                    {
                        return Err(Error::StoreBusy);
                    }
                    let floor = self.connection.query_row(
                        "SELECT clock_floor FROM meta WHERE singleton=1",
                        [],
                        |row| unsigned(row, 0),
                    )?;
                    crate::config::write::apply(
                        &mut self.connection,
                        &self.paths,
                        &self._owner,
                        request,
                        self.clock.now().max(floor),
                    )
                    .map(DbReply::ConfigWritten)
                })();
                self.rename_pending = crate::transport::rename::pending_target(self.paths.home())
                    .map_or(true, |target| target.is_some());
                for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                    subscriber.invalidate();
                }
                reply.send(result);
            }
            DbRequest::UnitsAudit => {
                let result = (|| {
                    self.reconcile_commit()?;
                    let snapshot = self.unit_snapshot()?;
                    let eligible = crate::units::audit::eligible(
                        &mut self.connection,
                        &snapshot,
                        self.clock.now(),
                    )?;
                    Ok(DbReply::UnitsAudit(eligible.then_some(snapshot)))
                })();
                reply.send(result);
            }
            DbRequest::UnitsRevision => {
                let result = self
                    .reconcile_commit()
                    .map(|()| DbReply::UnitsRevision(self.revision()));
                reply.send(result);
            }
            DbRequest::Units(request) => {
                let mut changed = request.changes_state();
                let before = cursor(&self.connection).map(|value| value.0.seq);
                let result = (|| {
                    self.reconcile_commit()?;
                    self.checkpoint_after_admission(4 * 1024 * 1024)?;
                    if self.outstanding_wal_bytes.saturating_add(4 * 1024 * 1024) > 64 * 1024 * 1024
                    {
                        return Err(Error::StoreBusy);
                    }
                    let floor = self.connection.query_row(
                        "SELECT clock_floor FROM meta WHERE singleton=1",
                        [],
                        |row| unsigned(row, 0),
                    )?;
                    let now = self.clock.now().max(floor);
                    let reply = self.units_read(request, now)?;
                    changed = before.as_ref().is_ok_and(|before| {
                        cursor(&self.connection).is_ok_and(|value| value.0.seq > *before)
                    });
                    Ok(DbReply::Units(reply))
                })();
                if changed {
                    self.publish_since(before);
                }
                reply.send(result);
            }
            DbRequest::ListOperations {
                authorization,
                state,
                unit,
            } => {
                reply.send(
                    list_operations(&self.connection, &authorization, state, unit.as_deref())
                        .map(DbReply::Operations),
                );
            }
            DbRequest::ServiceStop(request) => {
                reply.send(
                    self.service_stop(request)
                        .map(|(receipt, shutdown)| DbReply::ServiceStopped { receipt, shutdown }),
                );
            }
            DbRequest::RegisterLaunchRoot(root) => {
                reply.send(
                    register_launch_root(&mut self.connection, root, self.clock.now())
                        .map(|()| DbReply::LaunchRootRegistered),
                );
            }
            DbRequest::CheckClosedLaunch(keys) => {
                reply.send(keys.closed_launch(&self.connection).map(|matched| {
                    DbReply::ClosedLaunch {
                        revision: self.revision().units,
                        matched,
                    }
                }));
            }
            DbRequest::ReadStatus => reader.submit(ReadJob::Status {
                now: self.clock.now(),
                materialization: self.materialization.clone(),
                initial_bytes: self.initial_bytes.clone(),
                reply,
            }),
            DbRequest::LookupOperation {
                authorization,
                operation_id,
            } => reader.submit(ReadJob::Lookup {
                authorization,
                id: operation_id,
                reply,
            }),
            DbRequest::SnapshotAndSubscribe {
                authorization,
                cursor,
            } => {
                self.subscribers
                    .retain(|subscriber| subscriber.strong_count() > 0);
                if self.subscribers.len() >= 32 || self.outstanding_wal_bytes >= 32 * 1024 * 1024 {
                    reply.send(Err(Error::StoreBusy));
                    return;
                }
                let (pinned_tx, pinned_rx) = mpsc::sync_channel(1);
                let (registered_tx, registered_rx) = mpsc::sync_channel(1);
                reader.submit(ReadJob::Subscribe {
                    request: SnapshotRequest {
                        cursor,
                        principal: authorization.principal_key,
                        global_bytes: self.global_bytes.clone(),
                        materialization: self.materialization.clone(),
                        initial_bytes: self.initial_bytes.clone(),
                        #[cfg(test)]
                        seam: None,
                    },
                    pinned: pinned_tx,
                    registered: registered_rx,
                    reply,
                });
                if let Ok(Ok((_, subscriber))) = pinned_rx.recv_timeout(Duration::from_secs(5)) {
                    self.subscribers.push(subscriber);
                    let _ = registered_tx.send(());
                }
            }
            DbRequest::HostProposalPrepare(request) => {
                let result = (|| {
                    self._owner.validate()?;
                    self.reconcile_commit()?;
                    self.checkpoint_if_due(4 * 1024 * 1024)?;
                    crate::doctor::proposals::prepare(
                        &mut self.connection,
                        &self.paths,
                        &self._owner,
                        request,
                        self.clock.now(),
                    )
                    .map(DbReply::ConfigControlled)
                })();
                for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                    subscriber.invalidate();
                }
                reply.send(result);
            }
            DbRequest::SettingsProposalApply(request) => {
                let result = (|| {
                    self._owner.validate()?;
                    self.reconcile_commit()?;
                    self.checkpoint_if_due(4 * 1024 * 1024)?;
                    crate::config::proposals::apply(
                        &mut self.connection,
                        &self.paths,
                        &self._owner,
                        request,
                        self.clock.now(),
                    )
                    .map(DbReply::ConfigControlled)
                })();
                for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                    subscriber.invalidate();
                }
                reply.send(result);
            }
            DbRequest::HostProposalFailure(request) => {
                let result = (|| {
                    self._owner.validate()?;
                    self.reconcile_commit()?;
                    self.checkpoint_if_due(4 * 1024 * 1024)?;
                    crate::doctor::proposals::record_failure(
                        &mut self.connection,
                        request,
                        self.clock.now(),
                    )
                    .map(DbReply::ConfigControlled)
                })();
                for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                    subscriber.invalidate();
                }
                reply.send(result);
            }
            DbRequest::CreateDecision(request) => {
                let result = self
                    .create_decision(request)
                    .map(|receipt| DbReply::Committed(Box::new(receipt)));
                reply.send(result);
            }
            DbRequest::ValidateDecision(request) => {
                reply.send(
                    self.prepare_decision(request, true)
                        .map(|_| DbReply::DecisionValidated),
                );
            }
            DbRequest::Maintain => {
                let result = self.maintain().map(|()| DbReply::Maintained);
                reply.send(result);
            }
            DbRequest::RotateGeneration => {
                let result = self.rotate_generation().map(DbReply::Generation);
                reply.send(result);
            }
        }
    }
}
