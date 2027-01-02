use super::*;

fn stop_failure(step: &'static str, cause: storage::Error) -> storage::Error {
    storage::Error::Stop {
        step,
        cause: Box::new(cause),
    }
}

fn tree_unconfirmed(error: tmux::Error) -> storage::Error {
    stop_failure(
        "confirming process tree stopped",
        storage::Error::Io(io::Error::new(io::ErrorKind::TimedOut, error)),
    )
}

enum StopOutcome {
    Unattempted,
    TerminalAbsent,
    Confirmed,
}

impl Launcher {
    pub(super) fn stop_evidence(&self, unit: &Unit) -> storage::Result<Vec<tmux::StopMember>> {
        let Reply::StopEvidence(evidence) = self.request(Request::ReadStopEvidence {
            launch: unit.launch_id.clone(),
        })?
        else {
            return Err(storage::Error::Closed);
        };
        let members: Vec<SavedStopMember> = serde_json::from_value(evidence)?;
        SavedStopMember::load(unit, &members)
    }
    pub(super) fn record_stop(&self, unit: &Unit, members: &[tmux::StopMember]) -> io::Result<()> {
        let saved = SavedStopMember::save(unit, members);
        let evidence = serde_json::to_value(saved).map_err(io::Error::other)?;
        let mut roots = self
            .roots
            .write()
            .map_err(|_| io::Error::other("launch roots unavailable"))?;
        self.request(Request::StopEvidence {
            launch: unit.launch_id.clone(),
            evidence,
        })
        .map_err(io::Error::other)?;
        for root in roots.iter_mut().filter(|root| root.unit_id == unit.id) {
            let mut pids: std::collections::HashSet<_> =
                root.known_descendants.iter().map(|p| p.pid).collect();
            for member in members {
                if member.process != root.process && pids.insert(member.process.pid) {
                    root.known_descendants.push(member.process.clone());
                }
            }
        }
        Ok(())
    }

    fn unattempted(&self, unit: &Unit) -> storage::Result<bool> {
        let Reply::Snapshot(snapshot) = self.request(Request::Read)? else {
            return Err(storage::Error::Closed);
        };
        Ok(matches!(
            unit.phase.as_str(),
            "stopped" | "stop_intent" | "restart_intent"
        ) && snapshot
            .launches
            .iter()
            .any(|launch| launch.id == unit.launch_id && launch.phase == "not_attempted"))
    }
    fn finish_unattempted_stop(&self, unit: &Unit) -> storage::Result<()> {
        if matches!(unit.phase.as_str(), "stop_intent" | "restart_intent") {
            self.mark(unit, "stopped", None)
        } else {
            Ok(())
        }
    }
    fn terminal_absent(&self, unit: &Unit, panes: &[tmux::Pane]) -> storage::Result<bool> {
        if panes
            .iter()
            .any(|pane| pane.session == unit.name || pane.launch == unit.launch_id)
        {
            return Ok(false);
        }
        Ok(!self
            .server
            .read()
            .sessions()
            .map_err(failure)?
            .iter()
            .any(|session| session.name == unit.name))
    }
    pub(super) fn ended_without_terminal(
        &self,
        unit: &Unit,
        root: &LaunchRoot,
        panes: &[tmux::Pane],
        table: &impl tmux::ProcessTable,
    ) -> storage::Result<bool> {
        if !self.terminal_absent(unit, panes)? {
            return Ok(false);
        }
        super::super::step_exec::finish(self, unit, Some(table))?;
        Ok(tmux::tree_absent(
            table,
            &root.managed()?.process,
            &self.stop_evidence(unit)?,
            |members| self.record_stop(unit, members),
        )?)
    }
    pub(super) fn finish_ended(
        &self,
        unit: &Unit,
        diagnostic: Option<String>,
    ) -> storage::Result<()> {
        self.mark(unit, "stopped", diagnostic)?;
        if let Some(pane) = &unit.pane {
            self.request(Request::RetirePane {
                unit: unit.id.clone(),
                launch: unit.launch_id.clone(),
                pane: pane.clone(),
            })?;
        }
        Ok(())
    }
    pub(in crate::units) fn tree_failure(&self, unit: &Unit, error: tmux::Error) -> storage::Error {
        if !error.unproven() {
            return failure(error);
        }
        let error = tree_unconfirmed(error);
        self.unconfirmed(unit, &error).err().unwrap_or(error)
    }
    fn confirm_without_terminal(&self, unit: &Unit, root: &LaunchRoot) -> storage::Result<()> {
        let known = self
            .stop_evidence(unit)
            .map_err(|error| stop_failure("reading process evidence", error))?;
        let process = root
            .managed()
            .map_err(|error| stop_failure("reading process identity", error))?
            .process;
        self.server
            .confirm_stopped_tree_recorded(&process, &known, |members| {
                self.record_stop(unit, members)
            })
            .map_err(|error| {
                if error.unproven() {
                    self.tree_failure(unit, error)
                } else {
                    stop_failure("confirming process tree stopped", failure(error))
                }
            })
    }
    pub fn stop(&self, unit: &Unit) -> storage::Result<()> {
        self.stop_process(unit, Self::finish_stop)
    }
    fn finish_stop(&self, unit: &Unit, outcome: StopOutcome) -> storage::Result<()> {
        match outcome {
            StopOutcome::Unattempted => self.finish_unattempted_stop(unit),
            StopOutcome::TerminalAbsent => self
                .finish_ended(unit, None)
                .map_err(|error| stop_failure("persisting stopped state", error)),
            StopOutcome::Confirmed => self.mark(unit, "stopped", None),
        }
    }
    pub fn abort_destination(&self, unit: &Unit) -> storage::Result<()> {
        self.stop_process(unit, |_, _, _| Ok(()))?;
        self.mark(
            unit,
            "closed",
            Some(super::super::move_hooks::DESTINATION_ABORTED.into()),
        )
    }
    fn stop_process(
        &self,
        unit: &Unit,
        finish: fn(&Self, &Unit, StopOutcome) -> storage::Result<()>,
    ) -> storage::Result<()> {
        if let Some(adoption) = self.adoption(unit)? {
            let server = self
                .server
                .for_adoption(adoption.clone())
                .map_err(failure)?;
            let owned = server
                .own(
                    &adoption.pane,
                    &unit.name,
                    &unit.launch_id,
                    adoption.runtime,
                )
                .map_err(failure)?;
            let known = self.stop_evidence(unit)?;
            server
                .stop_recorded(&owned, &known, |members| self.record_stop(unit, members))
                .map_err(|error| self.tree_failure(unit, error))?;
            return finish(self, unit, StopOutcome::Confirmed);
        }
        super::super::step_exec::stop(self, unit)?;
        if self.unattempted(unit)? {
            return finish(self, unit, StopOutcome::Unattempted);
        }
        let Reply::Snapshot(snapshot) = self.request(Request::Read)? else {
            return Err(storage::Error::Closed);
        };
        let launch = snapshot
            .launches
            .iter()
            .find(|launch| launch.id == unit.launch_id)
            .ok_or(storage::Error::NotFound)?;
        if launch.phase == "intent" && launch.client.is_none() && launch.root.is_none() {
            self.request(Request::NotAttempted {
                unit: unit.id.clone(),
                launch: unit.launch_id.clone(),
                revision: unit.revision,
                client: None,
            })?;
            return finish(self, unit, StopOutcome::Unattempted);
        }
        if self.prove_not_attempted(unit, launch)? {
            return finish(self, unit, StopOutcome::Unattempted);
        }
        let mut first_failure = if let Some(root) = launch.root.as_ref() {
            let absent = self
                .server
                .read()
                .panes()
                .map_err(failure)
                .and_then(|panes| self.terminal_absent(unit, &panes));
            match absent {
                Ok(true) => {
                    self.confirm_without_terminal(unit, root)?;
                    return finish(self, unit, StopOutcome::TerminalAbsent);
                }
                Ok(false) => None,
                Err(error) => Some(stop_failure("reading terminal state", error)),
            }
        } else {
            None
        };
        let outcome = (|| {
            if unit.pane.is_none() && launch.client.is_some() {
                self.receipt(unit, launch, false)?;
                let Reply::Snapshot(current) = self.request(Request::Read)? else {
                    return Err(storage::Error::Closed);
                };
                return self.stop_process(
                    current
                        .units
                        .iter()
                        .find(|saved| saved.id == unit.id)
                        .ok_or(storage::Error::NotFound)?,
                    finish,
                );
            }
            let pane_id = unit
                .pane
                .as_deref()
                .ok_or(storage::Error::RevisionChanged)?;
            if self.server.launch_receipt(&unit.name).map_err(failure)? != unit.launch_id {
                return Err(storage::Error::RevisionChanged);
            }
            let row = self
                .server
                .read()
                .panes()
                .map_err(failure)?
                .into_iter()
                .find(|pane| {
                    pane.id == pane_id
                        && pane.session == unit.name
                        && pane.launch == unit.launch_id
                        && pane.unit == unit.name
                })
                .ok_or(storage::Error::RevisionChanged)?;
            let Reply::Snapshot(snapshot) = self.request(Request::Read)? else {
                return Err(storage::Error::Closed);
            };
            let root = snapshot
                .launches
                .iter()
                .find(|launch| launch.id == unit.launch_id)
                .and_then(|launch| launch.root.as_ref())
                .ok_or(storage::Error::RevisionChanged)?
                .managed()?;
            let known = self.stop_evidence(unit)?;
            let stopped = if row.dead {
                self.server
                    .confirm_stopped_tree_recorded(&root.process, &known, |members| {
                        self.record_stop(unit, members)
                    })
            } else {
                let owned = self
                    .server
                    .own_stopping(pane_id, &unit.name, &unit.launch_id, root.process)
                    .map_err(failure)?;
                self.server
                    .stop_recorded(&owned, &known, |members| self.record_stop(unit, members))
            };
            if let Err(error) = stopped {
                if error.unproven() {
                    first_failure = None;
                    return Err(tree_unconfirmed(error));
                }
                return Err(storage::Error::Io(io::Error::new(
                    io::ErrorKind::TimedOut,
                    error,
                )));
            }
            finish(self, unit, StopOutcome::Confirmed)
        })();
        let outcome = outcome.map_err(|error| first_failure.unwrap_or(error));
        if let Err(error) = &outcome {
            let _ = self.unconfirmed(unit, error);
        }
        outcome
    }
    pub(super) fn unconfirmed(&self, unit: &Unit, error: &storage::Error) -> storage::Result<()> {
        let cause = match error {
            storage::Error::Io(cause) => cause.to_string(),
            _ => error.to_string(),
        };
        let diagnostic =
            format!("Stop evidence is incomplete. The reservation remains held. {cause}");
        self.mark(unit, "launch_unknown", Some(diagnostic))
    }
    fn cleanup(&self, unit: &Unit) -> storage::Result<Option<String>> {
        if worktree::owned_path(&unit.spec).is_none() {
            return Ok(None);
        }
        let Reply::Snapshot(snapshot) = self.request(Request::Read)? else {
            return Err(storage::Error::Closed);
        };
        worktree::cleanup(&self.paths, unit, &snapshot.units)
    }
    fn closed(&self, unit: &Unit) -> storage::Result<()> {
        let kept = self
            .cleanup(unit)
            .unwrap_or_else(|failure| Some(format!("Workspace was kept: {failure}")));
        self.mark(unit, "closed", kept)
    }
    pub fn close(&self, unit: &Unit) -> storage::Result<()> {
        if let Some(adoption) = self.adoption(unit)? {
            if unit.phase != "stopped" {
                self.stop(unit)?;
            }
            self.server
                .for_adoption(adoption)
                .map_err(failure)?
                .release_adoption(&unit.name, &unit.launch_id)
                .map_err(failure)?;
            return self.closed(unit);
        }
        super::super::step_exec::stop(self, unit)?;
        if self.unattempted(unit)? {
            return self.closed(unit);
        }
        let panes = self.server.read().panes().map_err(failure)?;
        let sessions = self.server.read().sessions().map_err(failure)?;
        if !panes
            .iter()
            .any(|pane| pane.session == unit.name || pane.launch == unit.launch_id)
            && !sessions.iter().any(|session| session.name == unit.name)
        {
            let Reply::Snapshot(snapshot) = self.request(Request::Read)? else {
                return Err(storage::Error::Closed);
            };
            let launch = snapshot
                .launches
                .iter()
                .find(|launch| launch.id == unit.launch_id)
                .ok_or(storage::Error::RevisionChanged)?;
            let Some(root) = launch.root.as_ref() else {
                if launch.phase == "not_attempted" {
                    return self.closed(unit);
                }
                self.stop(unit)?;
                let Reply::Snapshot(current) = self.request(Request::Read)? else {
                    return Err(storage::Error::Closed);
                };
                return self.close(
                    current
                        .units
                        .iter()
                        .find(|saved| saved.id == unit.id)
                        .ok_or(storage::Error::NotFound)?,
                );
            };
            let root = root.managed()?;
            let known = self.stop_evidence(unit)?;
            if let Err(error) =
                self.server
                    .confirm_stopped_tree_recorded(&root.process, &known, |members| {
                        self.record_stop(unit, members)
                    })
            {
                if error.unproven() {
                    return Err(self.tree_failure(unit, error));
                }
                self.mark(
                    unit,
                    "launch_unknown",
                    Some(
                        "Close tree termination is unconfirmed; the reservation remains held."
                            .into(),
                    ),
                )?;
                return Err(storage::Error::InvalidRequest("stop_unconfirmed"));
            }
            return self.closed(unit);
        }
        self.stop(unit)?;
        self.server
            .close_stopped(
                unit.pane
                    .as_deref()
                    .ok_or(storage::Error::RevisionChanged)?,
                &unit.name,
                &unit.launch_id,
            )
            .map_err(failure)?;
        self.closed(unit)
    }
}
