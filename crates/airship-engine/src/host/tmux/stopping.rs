use super::*;

impl ManagedServer {
    pub fn own_stopping(
        &self,
        pane: &str,
        unit: &str,
        launch: &str,
        identity: ProcessIdentity,
    ) -> Result<OwnedPane> {
        pane_id(pane)?;
        token(unit)?;
        token(launch)?;
        let owned = OwnedPane {
            pane: pane.into(),
            unit: unit.into(),
            launch: launch.into(),
            identity,
            socket: self.0.socket.clone(),
        };
        self.verify_stopping(&owned)?;
        Ok(owned)
    }
    fn verify_stopping(&self, owned: &OwnedPane) -> Result<()> {
        if self.4.is_some() {
            return self.verify(owned);
        }
        let row = self
            .read()
            .panes()?
            .into_iter()
            .find(|row| row.id == owned.pane)
            .ok_or(Error::IdentityChanged)?;
        if owned.socket != self.0.socket
            || row.unit != owned.unit
            || row.launch != owned.launch
            || row.session != owned.unit
            || (!row.dead && row.pid != owned.identity.pid)
            || self.launch_receipt(&owned.unit)? != owned.launch
        {
            return Err(Error::IdentityChanged);
        }
        process_stop::matching_or_absent(&owned.identity).map_err(Error::StopUnconfirmed)
    }
    pub fn stop(&self, owned: &OwnedPane) -> Result<()> {
        self.stop_recorded(owned, &[], |_| Ok(()))
    }
    pub fn stop_recorded(
        &self,
        owned: &OwnedPane,
        known: &[StopMember],
        record: impl FnMut(&[StopMember]) -> io::Result<()>,
    ) -> Result<()> {
        self.verify_stopping(owned)?;
        if self.4.is_some() || super::super::supervisor::pane_unit(&owned.pane).is_some() {
            return self.confirm_stopped_tree_recorded(&owned.identity, known, record);
        }
        self.0.invoke(vec![
            "set-option".into(),
            "-w".into(),
            "-t".into(),
            owned.pane.clone(),
            "remain-on-exit".into(),
            "on".into(),
        ])?;
        self.verify_stopping(owned)?;
        self.confirm_stopped_tree_recorded(&owned.identity, known, record)?;
        let until = Instant::now() + Duration::from_secs(2);
        loop {
            let rows = self.read().panes()?;
            let row = rows
                .iter()
                .find(|pane| pane.id == owned.pane)
                .ok_or(Error::IdentityChanged)?;
            if row.session != owned.unit
                || (!row.dead && row.pid != owned.identity.pid)
                || self.launch_receipt(&owned.unit)? != owned.launch
            {
                return Err(Error::IdentityChanged);
            }
            if row.dead {
                return Ok(());
            }
            if Instant::now() >= until {
                return Err(Error::Deadline);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    pub fn confirm_stopped_tree(&self, root: &ProcessIdentity) -> Result<()> {
        process_stop::stop_tree(root, Duration::from_millis(500)).map_err(Error::StopUnconfirmed)
    }
    pub fn confirm_stopped_tree_recorded(
        &self,
        root: &ProcessIdentity,
        known: &[StopMember],
        record: impl FnMut(&[StopMember]) -> io::Result<()>,
    ) -> Result<()> {
        process_stop::stop_tree_recorded(root, Duration::from_millis(500), known, record)
            .map_err(Error::StopUnconfirmed)
    }

    pub fn respawn_stopped(
        &self,
        pane: &str,
        unit: &str,
        previous_launch: &str,
        launch: &str,
        argv: &[String],
        record: impl FnOnce(ProcessIdentity) -> Result<()>,
    ) -> Result<()> {
        pane_id(pane)?;
        token(unit)?;
        token(previous_launch)?;
        token(launch)?;
        if argv.is_empty() || previous_launch == launch {
            return Err(Error::Invalid("invalid replacement launch"));
        }
        let rows = self.read().panes()?;
        let row = rows
            .iter()
            .find(|row| row.id == pane)
            .ok_or(Error::IdentityChanged)?;
        if !row.dead
            || row.session != unit
            || row.unit != unit
            || row.launch != previous_launch
            || self.launch_receipt(unit)? != previous_launch
        {
            return Err(Error::IdentityChanged);
        }
        if let Some((registry, old_launch)) = self.supervisor(pane)? {
            registry.request(&old_launch, super::super::supervisor::Request::Close)?;
            let until = Instant::now() + Duration::from_secs(2);
            while registry.for_unit(unit)?.is_some() {
                if Instant::now() >= until {
                    return Err(Error::Deadline);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            return registry
                .start_in_pane(unit, launch, pane, argv, |identity| {
                    record(identity).map_err(io::Error::other)
                })
                .map_err(Error::Io);
        }
        let mut args = vec![
            "respawn-pane".into(),
            "-t".into(),
            pane.into(),
            "-e".into(),
            format!("AIRSHIP_LAUNCH={launch}"),
        ];
        args.extend(exec_args(argv));
        args.extend([
            ";".into(),
            "set-environment".into(),
            "-t".into(),
            format!("={unit}"),
            "AIRSHIP_LAUNCH".into(),
            launch.into(),
        ]);
        command::run_recorded(&self.0, &args, record).map(|_| ())
    }

    pub fn close_stopped(&self, pane: &str, unit: &str, launch: &str) -> Result<()> {
        pane_id(pane)?;
        token(unit)?;
        token(launch)?;
        let rows = self.read().panes()?;
        let row = rows
            .iter()
            .find(|row| row.id == pane)
            .ok_or(Error::IdentityChanged)?;
        if !row.dead
            || row.session != unit
            || row.unit != unit
            || row.launch != launch
            || self.launch_receipt(unit)? != launch
        {
            return Err(Error::IdentityChanged);
        }
        if let Some((registry, launch)) = self.supervisor(pane)? {
            registry.request(&launch, super::super::supervisor::Request::Close)?;
            return Ok(());
        }
        self.0
            .invoke(vec!["kill-pane".into(), "-t".into(), pane.into()])
            .map(|_| ())
    }

    pub fn close_aborted(&self, pane: &str, unit: &str, launch: &str) -> Result<()> {
        if let Err(error) = self.close_stopped(pane, unit, launch)
            && self
                .read()
                .panes()?
                .iter()
                .any(|row| row.id == pane && (row.launch.is_empty() || row.launch == launch))
        {
            return Err(error);
        }
        Ok(())
    }

    pub fn kill(&self, owned: &OwnedPane) -> Result<()> {
        if self.4.is_some() {
            return Err(Error::Invalid("adopted pane cannot be killed"));
        }
        self.verify(owned)?;
        self.0
            .invoke(vec!["kill-pane".into(), "-t".into(), owned.pane.clone()])
            .map(|_| ())
    }
    pub fn respawn(&self, owned: &OwnedPane, argv: &[String]) -> Result<()> {
        if self.4.is_some() {
            return Err(Error::Invalid("adopted pane cannot be respawned"));
        }
        if argv.is_empty() {
            return Err(Error::Invalid("empty respawn argv"));
        }
        self.verify(owned)?;
        let mut args = vec![
            "respawn-pane".into(),
            "-k".into(),
            "-t".into(),
            owned.pane.clone(),
        ];
        args.extend(exec_args(argv));
        self.0.invoke(args).map(|_| ())
    }
}
