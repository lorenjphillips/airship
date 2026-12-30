use super::*;

type Terminals = (Vec<tmux::Pane>, std::collections::BTreeMap<String, String>);

impl Launcher {
    fn reconcile_end(&self, unit: &Unit, result: storage::Result<()>) -> storage::Result<()> {
        use storage::Error;
        let Err(error) = result else { return Ok(()) };
        let mut cause = &error;
        while let Error::Stop { cause: inner, .. } = cause {
            cause = inner;
        }
        match cause {
            Error::Io(_) | Error::RevisionChanged | Error::Refused | Error::InvalidRequest(_) => {
                self.unconfirmed(unit, &error)
            }
            _ => Err(error),
        }
    }
    pub(super) fn prove_not_attempted(
        &self,
        unit: &Unit,
        launch: &Launch,
    ) -> storage::Result<bool> {
        if launch.root.is_some() || launch.phase != "client" {
            return Ok(false);
        }
        let Some(client) = &launch.client else {
            return Ok(false);
        };
        let identity = client.managed()?.process;
        let absent = || -> storage::Result<bool> {
            let panes = self.server.read().panes().map_err(failure)?;
            let sessions = self.server.read().sessions().map_err(failure)?;
            let inherited = if let Some(id) = &unit.pane {
                let previous = self.stopped_pane_launch(unit)?;
                if previous == unit.launch_id
                    || !panes.iter().any(|pane| {
                        &pane.id == id
                            && pane.session == unit.name
                            && pane.unit == unit.name
                            && pane.launch == previous
                            && pane.dead
                    })
                {
                    return Ok(false);
                }
                Some(id)
            } else {
                None
            };
            if panes.iter().any(|pane| {
                pane.launch == unit.launch_id
                    || pane.session == unit.name && inherited != Some(&pane.id)
            }) || sessions
                .iter()
                .any(|session| session.name == unit.name && inherited.is_none())
            {
                return Ok(false);
            }
            for session in sessions {
                if self.server.launch_receipt(&session.name).map_err(failure)? == unit.launch_id {
                    return Ok(false);
                }
            }
            Ok(true)
        };
        if !absent()? {
            return Ok(false);
        }
        if !tmux::process_absent(&identity)? || !absent()? {
            return Ok(false);
        }
        self.request(Request::NotAttempted {
            unit: unit.id.clone(),
            launch: unit.launch_id.clone(),
            revision: unit.revision,
            client: Some(client.clone()),
        })?;
        Ok(true)
    }
    pub(super) fn terminals(&self, snapshot: &Snapshot) -> Result<Terminals, String> {
        let live: Vec<_> = snapshot
            .units
            .iter()
            .filter(|unit| {
                unit.closed.is_none() && matches!(unit.phase.as_str(), "live" | "launch_unknown")
            })
            .collect();
        let managed: Vec<_> = live
            .iter()
            .filter(|unit| matches!(self.adoption(unit), Ok(None)))
            .map(|unit| unit.name.as_str())
            .collect();
        let failed = |failure: tmux::Error| failure.to_string();
        match self.server.audit_panes(&managed) {
            Ok(terminals) => return Ok(terminals),
            Err(failure @ tmux::Error::Deadline) => return Err(failed(failure)),
            Err(_) => {}
        }
        let panes = self.server.read().panes().map_err(failed)?;
        let present: Vec<_> = live
            .iter()
            .map(|unit| unit.name.as_str())
            .filter(|name| panes.iter().any(|pane| pane.session == *name))
            .collect();
        let receipts = self.server.launch_receipts(&present).map_err(failed)?;
        Ok((panes, receipts))
    }
    pub fn reconcile(&self) -> storage::Result<()> {
        self.reconcile_with_process_check(ManagedServer::verify_process)
    }
    pub fn reconcile_with_process_check(
        &self,
        verify: impl Fn(
            &ManagedServer,
            &tmux::Pane,
            &crate::host::process::ProcessIdentity,
        ) -> tmux::Result<()>,
    ) -> storage::Result<()> {
        self.reconcile_with_table(verify, &NativeProcessInspector)
    }
    pub(crate) fn reconcile_with_table(
        &self,
        verify: impl Fn(
            &ManagedServer,
            &tmux::Pane,
            &crate::host::process::ProcessIdentity,
        ) -> tmux::Result<()>,
        table: &impl tmux::ProcessTable,
    ) -> storage::Result<()> {
        let Reply::Snapshot(snapshot) = self.request(Request::Read)? else {
            return Err(storage::Error::Closed);
        };
        let mut terminals = None;
        for unit in snapshot.units.iter().filter(|unit| unit.closed.is_none()) {
            if super::super::move_hooks::reconciliation_held(&self.writer, &unit.id)? {
                continue;
            }
            let Some(launch) = snapshot
                .launches
                .iter()
                .find(|launch| launch.id == unit.launch_id)
            else {
                return Err(storage::Error::SchemaMismatch);
            };
            if matches!(
                unit.phase.as_str(),
                "stopped" | "stop_intent" | "restart_intent"
            ) {
                continue;
            }
            if snapshot.jobs.iter().any(|job| {
                job.operation == unit.operation_id
                    && !["dispatching", "unknown", "finished"].contains(&job.phase.as_str())
            }) {
                continue;
            }
            if let Some(adoption) = self.adoption(unit)? {
                let server = self
                    .server
                    .for_adoption(adoption.clone())
                    .map_err(terminal_failure)?;
                let panes = match server.read().panes() {
                    Ok(panes) => panes,
                    Err(error) => {
                        self.probe_failed(unit, error)?;
                        continue;
                    }
                };
                let Some(pane) = panes.iter().find(|pane| pane.id == adoption.pane) else {
                    self.mark(unit, "closed", Some("adopted pane is gone".into()))?;
                    continue;
                };
                if pane.unit != unit.name || pane.launch != unit.launch_id {
                    self.probe_failed(unit, tmux::Error::IdentityChanged)?;
                    continue;
                }
                if pane.dead {
                    self.mark(unit, "closed", Some("adopted pane is gone".into()))?;
                    continue;
                }
                match verify(&server, pane, &adoption.runtime) {
                    Ok(()) => {
                        if unit.phase != "live" || unit.diagnostic.is_some() {
                            self.recover(
                                unit,
                                launch
                                    .root
                                    .as_ref()
                                    .ok_or(storage::Error::RevisionChanged)?,
                            )?;
                        }
                    }
                    Err(error) => self.probe_failed(unit, error)?,
                }
                continue;
            }
            if self.prove_not_attempted(unit, launch).unwrap_or(false) {
                continue;
            }
            if matches!(unit.phase.as_str(), "live" | "launch_unknown")
                && launch.phase == "released"
                && let Some(root) = launch.root.as_ref()
            {
                let terminals = match &terminals {
                    Some(terminals) => terminals,
                    None => terminals.insert(self.terminals(&snapshot)),
                };
                let (panes, receipts) = match terminals {
                    Ok(terminals) => terminals,
                    Err(detail) => {
                        self.probe_unavailable(unit, detail)?;
                        continue;
                    }
                };
                let pane = panes
                    .iter()
                    .find(|pane| Some(&pane.id) == unit.pane.as_ref());
                if receipts.get(&unit.name) != Some(&unit.launch_id)
                    || pane.is_none_or(|pane| {
                        pane.session != unit.name
                            || pane.unit != unit.name
                            || pane.launch != unit.launch_id
                    })
                {
                    let result = match self.ended_without_terminal(unit, root, panes, table) {
                        Ok(true) => self.finish_ended(
                            unit,
                            Some(
                                "Terminal ended (reboot or terminal restart); restart to resume."
                                    .into(),
                            ),
                        ),
                        Ok(false) => self.probe_failed(unit, tmux::Error::IdentityChanged),
                        Err(error) => Err(error),
                    };
                    self.reconcile_end(unit, result)?;
                    continue;
                }
                let pane = pane.ok_or(storage::Error::RevisionChanged)?;
                if pane.dead {
                    self.reconcile_end(unit, self.stop(unit))?;
                    continue;
                }
                match verify(&self.server, pane, &root.managed()?.process) {
                    Ok(()) => {
                        if unit.phase != "live" || unit.diagnostic.is_some() {
                            self.recover(unit, root)?;
                        }
                        if let Some(step) = super::super::step_exec::current(self, &unit.id)?
                            && super::super::step_exec::needs_reconciling(&step)
                        {
                            let _ = super::super::step_exec::reconcile(self, unit, &step);
                        }
                    }
                    Err(error) => self.probe_failed(unit, error)?,
                }
                continue;
            }
            let result = (|| {
                let stamp = self.server.launch_receipt(&unit.name).map_err(failure)?;
                if stamp != unit.launch_id {
                    return Err(storage::Error::RevisionChanged);
                }
                let panes = self.server.read().panes().map_err(failure)?;
                let pane = panes
                    .iter()
                    .find(|pane| pane.session == unit.name)
                    .ok_or(storage::Error::RevisionChanged)?;
                if pane.dead
                    && unit.pane.as_ref() == Some(&pane.id)
                    && pane.launch == unit.launch_id
                    && pane.unit == unit.name
                {
                    return self.reconcile_end(unit, self.stop(unit));
                }
                self.receipt(unit, launch, launch.phase != "released")?;
                if let Some(step) = super::super::step_exec::current(self, &unit.id)?
                    && super::super::step_exec::needs_reconciling(&step)
                {
                    let _ = super::super::step_exec::reconcile(self, unit, &step);
                }
                if unit.phase != "live" && unit.operation_id == launch.operation_id {
                    let command = if launch.previous.is_some() {
                        "restart"
                    } else {
                        "start"
                    };
                    let result = if command == "start" {
                        let Reply::Snapshot(current) = self.request(Request::Read)? else {
                            return Err(storage::Error::Closed);
                        };
                        super::super::start_result(
                            current
                                .units
                                .iter()
                                .find(|saved| saved.id == unit.id)
                                .ok_or(storage::Error::NotFound)?,
                        )
                    } else {
                        serde_json::json!({"unit":format!("{}:{}",unit.host,unit.name),"session_id":unit.session_id,"resumed":true})
                    };
                    self.request(Request::Complete {
                        unit: unit.id.clone(),
                        operation: unit.operation_id.clone(),
                        command: command.into(),
                        result,
                    })?;
                }
                Ok(())
            })();
            if let Err(error) = result {
                if let storage::Error::Io(cause) = error {
                    self.probe_unavailable(unit, &cause.to_string())?;
                } else {
                    self.mark(unit,"launch_unknown",Some(format!("Launch evidence contradicts the recorded launch or process identity; no spawn was retried. {error}")))?;
                }
            }
        }
        self.verification_roots()?;
        Ok(())
    }
}
