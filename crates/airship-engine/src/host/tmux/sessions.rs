use super::*;

impl ManagedServer {
    pub fn new_session(&self, name: &str, launch: &str, argv: &[String]) -> Result<()> {
        if let Some(registry) = &self.0.supervisors
            && registry.selected(name)?
        {
            return registry
                .start(name, launch, argv, |_| Ok(()))
                .map_err(Error::Io);
        }
        self.0
            .invoke(self.session_args(name, launch, argv)?)
            .map(|_| ())
    }
    pub fn new_session_recorded(
        &self,
        name: &str,
        launch: &str,
        argv: &[String],
        record: impl FnOnce(ProcessIdentity) -> Result<()>,
    ) -> Result<()> {
        if let Some(registry) = &self.0.supervisors
            && registry.selected(name)?
        {
            return registry
                .start(name, launch, argv, |identity| {
                    record(identity).map_err(io::Error::other)
                })
                .map_err(Error::Io);
        }
        command::run_recorded(&self.0, &self.session_args(name, launch, argv)?, record).map(|_| ())
    }
    fn session_args(&self, name: &str, launch: &str, argv: &[String]) -> Result<Vec<String>> {
        token(name)?;
        token(launch)?;
        if name.len() > 40 || argv.is_empty() {
            return Err(Error::Invalid("invalid launch"));
        }
        self.ensure()?;
        self.0.invoke(vec![
            "set-option".into(),
            "-g".into(),
            "remain-on-exit".into(),
            "on".into(),
        ])?;
        let mut args = vec![
            "new-session".into(),
            "-d".into(),
            "-s".into(),
            name.into(),
            "-e".into(),
            format!("AIRSHIP_LAUNCH={launch}"),
        ];
        args.extend(exec_args(argv));
        Ok(args)
    }
    pub fn new_step_window_recorded(
        &self,
        parent: &OwnedPane,
        window: &str,
        argv: &[String],
        record: impl FnOnce(ProcessIdentity) -> Result<()>,
    ) -> Result<()> {
        self.verify(parent)?;
        token(window)?;
        if !window.starts_with("step-") || argv.is_empty() {
            return Err(Error::Invalid("invalid step window"));
        }
        if self
            .read()
            .panes()?
            .iter()
            .any(|pane| pane.session == parent.unit && pane.window == window)
        {
            return Err(Error::IdentityChanged);
        }
        if let Some((registry, launch)) = self.supervisor(&parent.pane)? {
            if launch != parent.launch {
                return Err(Error::IdentityChanged);
            }
            return registry
                .start_step(&parent.unit, &parent.launch, window, argv, |identity| {
                    record(identity).map_err(io::Error::other)
                })
                .map_err(Error::Io);
        }
        let mut args = vec![
            "-N".into(),
            "new-window".into(),
            "-d".into(),
            "-t".into(),
            format!("={}", parent.unit),
            "-n".into(),
            window.into(),
            "-e".into(),
            format!("AIRSHIP_LAUNCH={}", parent.launch),
        ];
        args.extend(exec_args(argv));
        command::run_recorded(&self.0, &args, record).map(|_| ())
    }
    pub fn close_step_window(
        &self,
        pane: &str,
        unit: &str,
        launch: &str,
        window: &str,
    ) -> Result<()> {
        pane_id(pane)?;
        token(unit)?;
        token(launch)?;
        token(window)?;
        let row = self
            .read()
            .panes()?
            .into_iter()
            .find(|row| row.id == pane)
            .ok_or(Error::IdentityChanged)?;
        if !row.dead
            || row.session != unit
            || row.launch != launch
            || row.window != window
            || !window.starts_with("step-")
            || self.launch_receipt(unit)? != launch
        {
            return Err(Error::IdentityChanged);
        }
        if let Some((registry, id)) = self.supervisor(pane)? {
            registry.request(&id, super::super::supervisor::Request::Close)?;
            return Ok(());
        }
        self.0
            .invoke(vec!["kill-window".into(), "-t".into(), pane.into()])
            .map(|_| ())
    }
    pub fn publish_host_tag(&self, pane: &str, unit: &str, launch: &str, host: &str) -> Result<()> {
        if let Some((registry, current)) = self.supervisor(pane)? {
            let receipt = registry.receipt(&current)?;
            return if current == launch && receipt.unit == unit {
                Ok(())
            } else {
                Err(Error::IdentityChanged)
            };
        }
        pane_id(pane)?;
        token(unit)?;
        token(launch)?;
        token(host)?;
        let row = self
            .read()
            .panes()?
            .into_iter()
            .find(|row| row.id == pane)
            .ok_or(Error::IdentityChanged)?;
        if row.session != unit
            || row.unit != unit
            || row.launch != launch
            || self.launch_receipt(unit)? != launch
        {
            return Err(Error::IdentityChanged);
        }
        self.0
            .invoke(vec![
                "set-option".into(),
                "-p".into(),
                "-t".into(),
                pane.into(),
                "@airship_host".into(),
                host.into(),
            ])
            .map(|_| ())
    }
    pub fn rename_session(
        &self,
        pane: Option<&str>,
        unit: &str,
        launch: &str,
        name: &str,
    ) -> Result<()> {
        if !crate::units::valid_name(name) {
            return Err(Error::Invalid("invalid unit name"));
        }
        if let Some(pane) = pane {
            if let Some((registry, current)) = self.supervisor(pane)? {
                if current != launch {
                    return Err(Error::IdentityChanged);
                }
                return registry.rename(unit, launch, name).map_err(Error::Io);
            }
            pane_id(pane)?;
            let row = self
                .read()
                .panes()?
                .into_iter()
                .find(|row| row.id == pane)
                .ok_or(Error::IdentityChanged)?;
            if row.session != unit
                || row.unit != unit
                || row.launch != launch
                || self.launch_receipt(unit)? != launch
            {
                return Err(Error::IdentityChanged);
            }
            self.0.invoke(vec![
                "rename-session".into(),
                "-t".into(),
                format!("={unit}"),
                name.into(),
            ])?;
            self.0.invoke(vec![
                "set-option".into(),
                "-p".into(),
                "-t".into(),
                pane.into(),
                "@airship_unit".into(),
                name.into(),
            ])?;
        }
        Ok(())
    }
    pub fn launch_receipts(&self, names: &[&str]) -> Result<BTreeMap<String, String>> {
        let mut receipts = BTreeMap::new();
        let mut targets = Vec::new();
        let mut args = Vec::new();
        let supervisors = self
            .0
            .supervisors
            .as_ref()
            .map(|registry| registry.receipts())
            .transpose()?
            .unwrap_or_default();
        for name in names {
            token(name)?;
            let mut matching = supervisors
                .iter()
                .filter(|receipt| receipt.unit == *name && receipt.primary());
            if let Some(receipt) = matching.next() {
                if matching.next().is_some() {
                    return Err(Error::Io(io::Error::other("ambiguous supervisor unit")));
                }
                receipts.insert((*name).into(), receipt.launch.clone());
                continue;
            }
            if !args.is_empty() {
                args.push(";".into());
            }
            args.extend([
                "show-environment".into(),
                "-t".into(),
                format!("={name}"),
                "AIRSHIP_LAUNCH".into(),
            ]);
            targets.push(*name);
        }
        if !args.is_empty() {
            let output = self.0.invoke(args)?;
            let lines: Vec<_> = output.split_terminator('\n').collect();
            if lines.len() != targets.len() {
                return Err(Error::Invalid("invalid launch receipts"));
            }
            for (name, line) in targets.into_iter().zip(lines) {
                let launch = line
                    .strip_prefix("AIRSHIP_LAUNCH=")
                    .ok_or(Error::Invalid("missing launch receipt"))?;
                receipts.insert(name.into(), launch.into());
            }
        }
        Ok(receipts)
    }
    pub fn audit_panes(&self, names: &[&str]) -> Result<(Vec<Pane>, BTreeMap<String, String>)> {
        for name in names {
            token(name)?;
        }
        if let Some(registry) = &self.0.supervisors
            && registry
                .receipts()?
                .iter()
                .any(|receipt| receipt.primary() && names.contains(&receipt.unit.as_str()))
        {
            return Ok((self.read().panes()?, self.launch_receipts(names)?));
        }
        let mut args = vec![
            "list-panes".into(),
            "-a".into(),
            "-F".into(),
            format::pane_format(),
        ];
        for name in names {
            args.extend([
                ";".into(),
                "show-environment".into(),
                "-t".into(),
                format!("={name}"),
                "AIRSHIP_LAUNCH".into(),
            ]);
        }
        let output = self.0.invoke(args)?;
        let (mut panes, receipts) = format::audit(&output, names)?;
        if let Some(registry) = &self.0.supervisors {
            panes.extend(registry.panes()?);
        }
        Ok((panes, receipts))
    }
    pub fn launch_receipt(&self, name: &str) -> Result<String> {
        if let Some(registry) = &self.0.supervisors
            && let Some(receipt) = registry.for_unit(name)?
        {
            return Ok(receipt.launch);
        }
        token(name)?;
        let text = self.0.invoke(vec![
            "show-environment".into(),
            "-t".into(),
            format!("={name}"),
            "AIRSHIP_LAUNCH".into(),
        ])?;
        text.trim_end_matches('\n')
            .strip_prefix("AIRSHIP_LAUNCH=")
            .map(str::to_owned)
            .ok_or(Error::Invalid("missing launch receipt"))
    }
}
