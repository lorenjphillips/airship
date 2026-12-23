use super::*;

fn screen_args(pane: &str, escapes: bool) -> Vec<String> {
    let mut args: Vec<String> = ["capture-pane", "-p", "-J", "-t", pane]
        .map(str::to_owned)
        .into();
    if escapes {
        args.push("-e".into());
    }
    args
}

impl ForeignServer {
    pub fn socket(&self) -> &Socket {
        &self.0.socket
    }
    pub fn at_socket(&self, socket: Socket) -> Result<Self> {
        socket.args()?;
        let mut client = self.0.clone();
        if client.socket != socket {
            client.supervisors = None;
        }
        client.socket = socket;
        Ok(Self(client))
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

    pub fn adopted_pane(
        &self,
        pane: &str,
        unit: &str,
        launch: &str,
        identity: ProcessIdentity,
    ) -> Result<AdoptedPane> {
        pane_id(pane)?;
        let row = self
            .panes()?
            .into_iter()
            .find(|row| row.id == pane)
            .ok_or(Error::IdentityChanged)?;
        if row.unit != unit
            || row.launch != launch
            || row.pid != identity.pid
            || NativeProcessInspector
                .inspect_metadata(identity.pid)?
                .identity
                != identity
        {
            return Err(Error::IdentityChanged);
        }
        Ok(AdoptedPane {
            server: self.clone(),
            pane: pane.into(),
            unit: unit.into(),
            launch: launch.into(),
            identity,
        })
    }
    pub fn adoption_warnings(&self, adoption: &Adoption) -> Result<Vec<String>> {
        let pane = self
            .panes()?
            .into_iter()
            .find(|pane| pane.id == adoption.pane)
            .ok_or(Error::IdentityChanged)?;
        adoption.verify(&pane)?;
        let mut warnings = Vec::new();
        let remain = self.0.invoke(vec![
            "show-options".into(),
            "-w".into(),
            "-v".into(),
            "-t".into(),
            pane.id,
            "remain-on-exit".into(),
        ])?;
        if matches!(remain.trim(), "on" | "failed") {
            warnings.push("adoption_remain_on_exit".into());
        }
        for process in crate::observations::process::descendants(&adoption.pane_root)? {
            if process == adoption.runtime {
                continue;
            }
            let Ok((argv, _)) = crate::observations::process::launch_details(&process) else {
                continue;
            };
            if argv.iter().any(|arg| {
                arg.contains("while ")
                    || arg.contains("until ")
                    || arg.contains("printf ")
                    || arg.contains("echo ")
            }) {
                warnings.push("adoption_wrapper".into());
                break;
            }
        }
        Ok(warnings)
    }
    pub fn panes(&self) -> Result<Vec<Pane>> {
        let mut panes = self.pane_snapshot()?;
        if let Some(registry) = &self.0.supervisors {
            panes.extend(registry.panes()?);
        }
        Ok(panes)
    }
    pub fn panes_with_screen(&self, pane: &str, escapes: bool) -> Result<(Vec<Pane>, String)> {
        pane_id(pane)?;
        if super::super::supervisor::pane_unit(pane).is_some() {
            return Ok((self.panes()?, self.capture_screen(pane, escapes)?));
        }
        let mut args = vec![
            "list-panes".into(),
            "-a".into(),
            "-F".into(),
            format::pane_format(),
            ";".into(),
            "display-message".into(),
            "-p".into(),
            format::SCREEN.into(),
            ";".into(),
        ];
        args.extend(screen_args(pane, escapes));
        let output = self.0.invoke(args)?;
        let (mut panes, screen) = format::panes_with_screen(&output)?;
        if let Some(registry) = &self.0.supervisors {
            panes.extend(registry.panes()?);
        }
        Ok((panes, screen))
    }
    fn pane_snapshot(&self) -> Result<Vec<Pane>> {
        let result = self
            .0
            .invoke(vec![
                "list-panes".into(),
                "-a".into(),
                "-F".into(),
                format::pane_format(),
            ])
            .and_then(|s| format::panes(&s));
        match result {
            Err(Error::Io(failure))
                if self.0.supervisors.is_some() && failure.kind() == io::ErrorKind::NotFound =>
            {
                Ok(Vec::new())
            }
            Err(Error::CommandFailed(message))
                if self.0.supervisors.is_some()
                    && (message.contains("no server running")
                        || message.contains("error connecting")) =>
            {
                Ok(Vec::new())
            }
            Err(Error::CommandFailed(message))
                if message == "no current target" || message == "no sessions" =>
            {
                Ok(Vec::new())
            }
            result => result,
        }
    }
    pub fn sessions(&self) -> Result<Vec<Session>> {
        let result = self
            .0
            .invoke(vec![
                "list-sessions".into(),
                "-F".into(),
                format::session_format(),
            ])
            .and_then(|s| format::sessions(&s));
        if let Some(registry) = &self.0.supervisors {
            let mut rows = match result {
                Ok(rows) => rows,
                Err(Error::CommandFailed(message))
                    if message.contains("no server running")
                        || message.contains("error connecting")
                        || message.contains("no sessions") =>
                {
                    Vec::new()
                }
                Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
                Err(error) => return Err(error),
            };
            rows.extend(
                registry
                    .receipts()?
                    .into_iter()
                    .filter(|receipt| receipt.primary())
                    .map(|receipt| Session {
                        id: receipt.pane(),
                        name: receipt.unit,
                    }),
            );
            return Ok(rows);
        }
        result
    }
    pub fn server_pid(&self) -> Result<Option<u32>> {
        let value = command::run(
            &self.0,
            &["display-message".into(), "-p".into(), "#{pid}".into()],
        )?;
        value
            .trim()
            .parse::<u32>()
            .map(Some)
            .map_err(|_| Error::Invalid("invalid server PID"))
    }
    pub fn version(&self) -> Result<String> {
        command::run(&self.0, &["-V".into()]).map(|value| value.trim().to_owned())
    }
    pub fn running(&self) -> Result<bool> {
        let mut client = self.0.clone();
        client.supervisors = None;
        match ForeignServer(client).sessions() {
            Ok(_) => Ok(true),
            Err(Error::CommandFailed(message)) if message.contains("no sessions") => Ok(true),
            Err(Error::CommandFailed(message))
                if message.contains("no server running")
                    || message.contains("error connecting") =>
            {
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }
    pub fn capture_screen(&self, pane: &str, escapes: bool) -> Result<String> {
        pane_id(pane)?;
        if super::super::supervisor::pane_unit(pane).is_some() {
            let registry = self.0.supervisors.as_ref().ok_or(Error::IdentityChanged)?;
            let receipt = registry.for_pane(pane)?.ok_or(Error::IdentityChanged)?;
            let reply = registry.request(
                &receipt.launch,
                super::super::supervisor::Request::Capture {
                    lines: 120,
                    escapes,
                    screen_only: true,
                },
            )?;
            return String::from_utf8(reply.bytes)
                .map_err(|_| Error::Invalid("invalid supervisor capture"));
        }
        self.0.invoke(screen_args(pane, escapes))
    }
    pub fn capture(&self, pane: &str, lines: usize, alternate: bool) -> Result<String> {
        self.capture_with_escapes(pane, lines, alternate, false)
    }
    pub fn capture_with_escapes(
        &self,
        pane: &str,
        lines: usize,
        alternate: bool,
        escapes: bool,
    ) -> Result<String> {
        pane_id(pane)?;
        if super::super::supervisor::pane_unit(pane).is_some() {
            let registry = self.0.supervisors.as_ref().ok_or(Error::IdentityChanged)?;
            let receipt = registry.for_pane(pane)?.ok_or(Error::IdentityChanged)?;
            let reply = registry.request(
                &receipt.launch,
                super::super::supervisor::Request::Capture {
                    lines,
                    escapes,
                    screen_only: false,
                },
            )?;
            return String::from_utf8(reply.bytes)
                .map_err(|_| Error::Invalid("invalid supervisor capture"));
        }
        if lines == 0 || lines > 50_000 {
            return Err(Error::Invalid("invalid capture line bound"));
        }
        let mut args = vec![
            "capture-pane".into(),
            "-p".into(),
            "-t".into(),
            pane.into(),
            "-S".into(),
            format!("-{lines}"),
        ];
        if alternate {
            args.push("-a".into());
        }
        if escapes {
            args.push("-e".into());
        }
        let text = self.0.invoke(args)?;
        let rows: Vec<_> = text.trim_end_matches('\n').lines().collect();
        Ok(rows[rows.len().saturating_sub(lines)..].join("\n"))
    }
}
