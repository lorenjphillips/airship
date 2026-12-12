use super::*;

impl ManagedServer {
    fn checked_pane(&self, pane: &str, unit: &str, launch: &str) -> Result<Pane> {
        let rows = if self.4.is_some() {
            self.read().panes()?
        } else {
            let (rows, receipts) = self.audit_panes(&[unit])?;
            if receipts.get(unit).map(String::as_str) != Some(launch) {
                return Err(Error::IdentityChanged);
            }
            rows
        };
        rows.into_iter()
            .find(|row| row.id == pane)
            .ok_or(Error::IdentityChanged)
    }

    pub fn own(
        &self,
        pane: &str,
        unit: &str,
        launch: &str,
        identity: ProcessIdentity,
    ) -> Result<OwnedPane> {
        pane_id(pane)?;
        token(unit)?;
        token(launch)?;
        let row = self.checked_pane(pane, unit, launch)?;
        if self.4.is_some() {
            if row.unit != unit || row.launch != launch || !self.process_matches(&row, &identity) {
                return Err(Error::IdentityChanged);
            }
            return Ok(OwnedPane {
                pane: pane.into(),
                unit: unit.into(),
                launch: launch.into(),
                identity,
                socket: self.0.socket.clone(),
            });
        }
        if row.pid != identity.pid
            || row.session != unit
            || NativeProcessInspector
                .inspect_metadata(identity.pid)?
                .identity
                != identity
        {
            return Err(Error::IdentityChanged);
        }
        if super::super::supervisor::pane_unit(pane).is_none()
            && (row.unit != unit || row.launch != launch)
        {
            self.0.invoke(vec![
                "set-option".into(),
                "-p".into(),
                "-t".into(),
                pane.into(),
                "@airship_unit".into(),
                unit.into(),
                ";".into(),
                "set-option".into(),
                "-p".into(),
                "-t".into(),
                pane.into(),
                "@airship_launch".into(),
                launch.into(),
            ])?;
        }
        Ok(OwnedPane {
            pane: pane.into(),
            unit: unit.into(),
            launch: launch.into(),
            identity,
            socket: self.0.socket.clone(),
        })
    }
    pub fn verify(&self, owned: &OwnedPane) -> Result<()> {
        if owned.socket != self.0.socket {
            return Err(Error::IdentityChanged);
        }
        let row = self.checked_pane(&owned.pane, &owned.unit, &owned.launch)?;
        if self.4.is_some() {
            if row.unit == owned.unit
                && row.launch == owned.launch
                && self.process_matches(&row, &owned.identity)
            {
                return Ok(());
            }
            return Err(Error::IdentityChanged);
        }
        if row.pid != owned.identity.pid
            || row.unit != owned.unit
            || row.launch != owned.launch
            || row.session != owned.unit
            || NativeProcessInspector.inspect_metadata(row.pid)?.identity != owned.identity
        {
            return Err(Error::IdentityChanged);
        }
        Ok(())
    }
    pub fn send_literal(
        &self,
        owned: &OwnedPane,
        text: &str,
        ready: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        self.send_literal_attempt(owned, text, ready, || Ok(()))
    }
    pub fn send_literal_attempt(
        &self,
        owned: &OwnedPane,
        text: &str,
        ready: impl FnOnce() -> Result<()>,
        intended: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        if text.len() > 16 * 1024 * 1024 {
            return Err(Error::Invalid("tmux text exceeds public content cap"));
        }
        self.verify(owned)?;
        ready()?;
        if let Some((registry, launch)) = self.supervisor(&owned.pane)? {
            self.verify(owned)?;
            intended()?;
            registry.request(
                &launch,
                super::super::supervisor::Request::Input {
                    bytes: text.as_bytes().to_vec(),
                    paste: true,
                },
            )?;
            return Ok(());
        }
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce)
            .map_err(|_| Error::Invalid("buffer name entropy unavailable"))?;
        let buffer = format!(
            "airship-{}",
            nonce
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        );
        self.verify(owned)?;
        intended()?;
        let result = command::run_input(
            &self.0,
            &[
                "load-buffer".into(),
                "-b".into(),
                buffer.clone(),
                "-".into(),
            ],
            text.as_bytes(),
        )
        .and_then(|_| {
            self.verify(owned)?;
            self.0
                .invoke(vec![
                    "paste-buffer".into(),
                    "-p".into(),
                    "-r".into(),
                    "-d".into(),
                    "-b".into(),
                    buffer.clone(),
                    "-t".into(),
                    owned.pane.clone(),
                ])
                .map(|_| ())
        });
        if result.is_err() {
            let _ = self
                .0
                .invoke(vec!["delete-buffer".into(), "-b".into(), buffer]);
        }
        result
    }
    pub fn send_key(
        &self,
        owned: &OwnedPane,
        key: &str,
        ready: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        self.send_key_attempt(owned, key, ready, || Ok(()))
    }
    pub fn send_key_attempt(
        &self,
        owned: &OwnedPane,
        key: &str,
        ready: impl FnOnce() -> Result<()>,
        intended: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        if !matches!(
            key,
            "Enter" | "Escape" | "C-c" | "Tab" | "Up" | "Down" | "Left" | "Right" | "BSpace"
        ) {
            return Err(Error::Invalid("unsupported named key"));
        }
        self.verify(owned)?;
        ready()?;
        self.verify(owned)?;
        if let Some((registry, launch)) = self.supervisor(&owned.pane)? {
            let bytes: &[u8] = match key {
                "Enter" => b"\r",
                "Escape" => b"\x1b",
                "C-c" => b"\x03",
                "Tab" => b"\t",
                "Up" => b"\x1b[A",
                "Down" => b"\x1b[B",
                "Right" => b"\x1b[C",
                "Left" => b"\x1b[D",
                "BSpace" => b"\x7f",
                _ => return Err(Error::Invalid("unsupported named key")),
            };
            intended()?;
            registry.request(
                &launch,
                super::super::supervisor::Request::Input {
                    bytes: bytes.to_vec(),
                    paste: false,
                },
            )?;
            return Ok(());
        }
        intended()?;
        self.0
            .invoke(vec![
                "send-keys".into(),
                "-t".into(),
                owned.pane.clone(),
                key.into(),
            ])
            .map(|_| ())
    }
}
