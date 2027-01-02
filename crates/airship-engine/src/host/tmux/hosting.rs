use super::*;

fn server_gone(error: &Error, process: Option<&ProcessIdentity>) -> Result<bool> {
    let Error::CommandFailed(message) = error else {
        return Ok(false);
    };
    let unlinked =
        message.contains("error connecting") && message.contains("No such file or directory");
    if !unlinked && !message.contains("no server running") {
        return Ok(false);
    }
    match process {
        Some(process) => process_stop::live(process)
            .map(|live| !live)
            .map_err(Error::StopUnconfirmed),
        None => Ok(!unlinked),
    }
}

impl ManagedServer {
    pub fn with_supervisors(mut self, paths: crate::paths::Paths) -> Self {
        self.0.supervisors = Some(super::super::supervisor::Registry::new(paths));
        self
    }
    pub fn with_supervisor_registry(
        mut self,
        registry: super::super::supervisor::Registry,
    ) -> Self {
        self.0.supervisors = Some(registry);
        self
    }
    pub(super) fn supervisor(
        &self,
        pane: &str,
    ) -> Result<Option<(super::super::supervisor::Registry, String)>> {
        if super::super::supervisor::pane_unit(pane).is_none() {
            return Ok(None);
        }
        let registry = self.0.supervisors.as_ref().ok_or(Error::IdentityChanged)?;
        let receipt = registry.for_pane(pane)?.ok_or(Error::IdentityChanged)?;
        Ok(Some((registry.clone(), receipt.launch)))
    }
    pub async fn on_blocking_pool<T: Send + 'static>(
        &self,
        operation: impl FnOnce(Self) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let permit = self
            .0
            .pool
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| Error::Invalid("tmux pool closed"))?;
        let server = self.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            operation(server)
        })
        .await
        .map_err(|_| Error::Invalid("tmux worker failed"))?
    }

    pub fn for_adoption(&self, adoption: Adoption) -> Result<Self> {
        adoption.socket.args()?;
        pane_id(&adoption.pane)?;
        let mut server = self.clone();
        server.0.socket = adoption.socket.clone();
        server.4 = Some(adoption);
        Ok(server)
    }
    pub fn adopt(&self, unit: &str, launch: &str, host: &str) -> Result<()> {
        token(unit)?;
        token(launch)?;
        let adoption = self.4.as_ref().ok_or(Error::IdentityChanged)?;
        let row = self
            .read()
            .panes()?
            .into_iter()
            .find(|row| row.id == adoption.pane)
            .ok_or(Error::IdentityChanged)?;
        adoption.verify(&row)?;
        if !row.unit.is_empty() || !row.launch.is_empty() {
            return Err(Error::IdentityChanged);
        }
        for (key, value) in [
            ("@airship_unit", unit),
            ("@airship_launch", launch),
            ("@airship_host", host),
            ("@airship_origin", "adopted"),
        ] {
            adoption.verify(
                &self
                    .read()
                    .panes()?
                    .into_iter()
                    .find(|row| row.id == adoption.pane)
                    .ok_or(Error::IdentityChanged)?,
            )?;
            self.0.invoke(vec![
                "set-option".into(),
                "-p".into(),
                "-t".into(),
                adoption.pane.clone(),
                key.into(),
                value.into(),
            ])?;
        }
        Ok(())
    }
    pub fn rename_adoption(&self, unit: &str, launch: &str, name: &str) -> Result<()> {
        token(name)?;
        let adoption = self.4.as_ref().ok_or(Error::IdentityChanged)?;
        let owned = self.own(&adoption.pane, unit, launch, adoption.runtime.clone())?;
        self.verify(&owned)?;
        self.0.invoke(vec![
            "set-option".into(),
            "-p".into(),
            "-t".into(),
            adoption.pane.clone(),
            "@airship_unit".into(),
            name.into(),
        ])?;
        Ok(())
    }
    pub fn release_adoption(&self, unit: &str, launch: &str) -> Result<()> {
        let adoption = self.4.as_ref().ok_or(Error::IdentityChanged)?;
        let row = self
            .read()
            .panes()?
            .into_iter()
            .find(|row| row.id == adoption.pane);
        let Some(row) = row else {
            return Ok(());
        };
        if row.pid != adoption.pane_root.pid
            || !row.dead
                && NativeProcessInspector.inspect_metadata(row.pid)?.identity != adoption.pane_root
            || row.unit != unit
            || row.launch != launch
        {
            return Err(Error::IdentityChanged);
        }
        for key in [
            "@airship_unit",
            "@airship_launch",
            "@airship_host",
            "@airship_origin",
        ] {
            self.0.invoke(vec![
                "set-option".into(),
                "-p".into(),
                "-u".into(),
                "-t".into(),
                adoption.pane.clone(),
                key.into(),
            ])?;
        }
        Ok(())
    }
    pub fn process_matches(&self, pane: &Pane, identity: &ProcessIdentity) -> bool {
        self.verify_process(pane, identity).is_ok()
    }
    pub fn verify_process(&self, pane: &Pane, identity: &ProcessIdentity) -> Result<()> {
        match &self.4 {
            Some(adoption) if adoption.runtime == *identity => adoption.verify(pane),
            Some(_) => Err(Error::IdentityChanged),
            None => {
                if pane.pid != identity.pid || pane.dead {
                    return Err(Error::IdentityChanged);
                }
                if NativeProcessInspector
                    .inspect_metadata(identity.pid)?
                    .identity
                    != *identity
                {
                    return Err(Error::IdentityChanged);
                }
                Ok(())
            }
        }
    }
    pub fn with_hosting(&self, hosting: Hosting, manager: Arc<dyn HostingManager>) -> Self {
        self.0.clone().managed_with_hosting(hosting, manager)
    }
    pub fn socket(&self) -> &Socket {
        &self.0.socket
    }
    pub fn read(&self) -> ForeignServer {
        ForeignServer(self.0.clone())
    }
    pub fn hosted_by(&self) -> Result<Option<HostedBy>> {
        self.3
            .lock()
            .map(|value| *value)
            .map_err(|_| Error::Invalid("hosting record poisoned"))
    }
    pub fn refresh_path(&self) -> Result<()> {
        if let Some(path) = self.0.configured_path()? {
            self.0.invoke(vec![
                "-N".into(),
                "set-environment".into(),
                "-g".into(),
                "PATH".into(),
                path.to_string_lossy().into_owned(),
            ])?;
        }
        Ok(())
    }
    pub fn ensure(&self) -> Result<()> {
        if self.read().running()? {
            return self.refresh_path();
        }
        let hosted_by = if let Some(owner) = self.2.ensure_override(&self.0.socket)? {
            owner
        } else {
            match self.1 {
                Hosting::Registered(owner) => {
                    self.2.request_start(owner, &self.0.socket)?;
                    HostedBy::Registered(owner)
                }
                Hosting::Unregistered => {
                    command::start_server(
                        &self.0,
                        &[
                            "-f".into(),
                            "/dev/null".into(),
                            "start-server".into(),
                            ";".into(),
                            "set-option".into(),
                            "-g".into(),
                            "exit-empty".into(),
                            "off".into(),
                        ],
                    )?;
                    HostedBy::Cli
                }
            }
        };
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            let remaining = until.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(Error::Deadline);
            }
            let mut probe = self.read();
            probe.0.deadline = remaining;
            if probe.running()? {
                *self
                    .3
                    .lock()
                    .map_err(|_| Error::Invalid("hosting record poisoned"))? = Some(hosted_by);
                return self.refresh_path();
            }
            if Instant::now() >= until {
                return Err(Error::Deadline);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    pub(crate) fn scratch_helper(
        &self,
        name: &str,
        launch: &str,
        argv: &[String],
        record: impl FnOnce(&ProcessIdentity) -> io::Result<()>,
    ) -> Result<OwnedPane> {
        token(name)?;
        token(launch)?;
        if name.len() > 40 || argv.is_empty() {
            return Err(Error::Invalid("invalid helper launch"));
        }
        self.refresh_path()?;
        let mut args = vec![
            "-N".into(),
            "new-session".into(),
            "-d".into(),
            "-s".into(),
            name.into(),
            "-e".into(),
            format!("AIRSHIP_LAUNCH={launch}"),
        ];
        args.extend(exec_args(argv));
        self.0.invoke(args)?;
        let row = self
            .read()
            .panes()?
            .into_iter()
            .find(|row| row.session == name)
            .ok_or(Error::IdentityChanged)?;
        let identity = NativeProcessInspector.inspect_metadata(row.pid)?.identity;
        record(&identity)?;
        let owned = self.own(&row.id, name, launch, identity)?;
        self.0.invoke(vec![
            "set-option".into(),
            "-w".into(),
            "-t".into(),
            owned.pane.clone(),
            "remain-on-exit".into(),
            "on".into(),
        ])?;
        Ok(owned)
    }
    pub(crate) fn finish_helper(
        &self,
        name: &str,
        launch: &str,
        process: Option<&ProcessIdentity>,
    ) -> Result<()> {
        let mut tmux = self.read();
        tmux.0.supervisors = None;
        let find = || -> Result<Option<Pane>> {
            let panes = match tmux.panes() {
                Err(error) if server_gone(&error, process)? => Vec::new(),
                panes => panes?,
            };
            Ok(panes.into_iter().find(|row| {
                row.session == name && process.is_none_or(|process| process.pid == row.pid)
            }))
        };
        let Some(row) = find()? else {
            return Ok(());
        };
        if self.launch_receipt(name)? != launch {
            return Err(Error::IdentityChanged);
        }
        if !row.dead {
            let identity = match process {
                Some(process) => process.clone(),
                None => NativeProcessInspector.inspect_metadata(row.pid)?.identity,
            };
            process_stop::matching_or_absent(&identity).map_err(Error::StopUnconfirmed)?;
            let stopped = self.confirm_stopped_tree(&identity);
            if stopped.as_ref().is_err_and(Error::unproven) {
                return stopped;
            }
            let until = Instant::now() + Duration::from_secs(2);
            while find()?.is_some_and(|row| !row.dead) {
                if Instant::now() >= until {
                    return stopped.and(Err(Error::Deadline));
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        }
        match find()? {
            Some(last) if last.id == row.id && last.dead => self
                .0
                .invoke(vec!["kill-pane".into(), "-t".into(), row.id])
                .map(|_| ()),
            Some(_) => Err(Error::IdentityChanged),
            None => Ok(()),
        }
    }
    pub(in crate::host) fn helper_cleanup(&self) -> &super::super::probe::Cleanup {
        &self.0.cleanup
    }
}
