use super::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Teardown {
    executable: PathBuf,
    socket: PathBuf,
    identity: ProcessIdentity,
    sessions: Vec<Session>,
}

impl ManagedServer {
    pub fn record_teardown(
        &self,
        units: &[(String, String)],
        uid: u32,
        temporary: &Path,
    ) -> Result<Option<Teardown>> {
        if !self.read().running()? {
            return Ok(None);
        }
        let pid = self.read().server_pid()?.ok_or(Error::IdentityChanged)?;
        let identity = NativeProcessInspector.inspect(pid)?.identity;
        if identity.uid != uid {
            return Err(Error::IdentityChanged);
        }
        let sessions = sessions(&self.read())?;
        if sessions.is_empty() && self.hosted_by()?.is_none() {
            match self.1 {
                Hosting::Registered(owner)
                    if self.2.current_pid(owner, self.socket())? == Some(pid) => {}
                _ => {
                    return Err(Error::Invalid(
                        "empty server has no recorded managed ownership",
                    ));
                }
            }
        }
        let panes = if sessions.is_empty() {
            Vec::new()
        } else {
            self.read().panes()?
        };
        for session in &sessions {
            let (_, launch) = units
                .iter()
                .find(|(name, _)| name == &session.name)
                .ok_or(Error::IdentityChanged)?;
            if self.launch_receipt(&session.name)? != *launch
                || panes
                    .iter()
                    .filter(|p| p.session == session.name)
                    .any(|p| p.unit != session.name || p.launch != *launch)
            {
                return Err(Error::IdentityChanged);
            }
        }
        if self.read().server_pid()? != Some(pid)
            || NativeProcessInspector.inspect(pid)?.identity != identity
        {
            return Err(Error::IdentityChanged);
        }
        Ok(Some(Teardown {
            executable: self.0.executable.clone(),
            socket: self.socket().path(uid, temporary),
            identity,
            sessions,
        }))
    }
}

fn sessions(server: &ForeignServer) -> Result<Vec<Session>> {
    match server.sessions() {
        Err(Error::CommandFailed(message)) if message == "no sessions" => Ok(Vec::new()),
        result => result,
    }
}

impl Teardown {
    pub fn server_pid(&self) -> u32 {
        self.identity.pid
    }
    fn server(&self) -> Result<ForeignServer> {
        let environment = [
            "HOME",
            "PATH",
            "USER",
            "LOGNAME",
            "LANG",
            "LC_ALL",
            "TERM",
            "TMPDIR",
            "TMUX_TMPDIR",
            "AIRSHIP_HOME",
            "AIRSHIP_TEST_NO_SERVICES",
        ]
        .into_iter()
        .filter_map(|key| std::env::var_os(key).map(|value| (key.into(), value)))
        .collect();
        Client::new(
            self.executable.clone(),
            Socket::Path(self.socket.clone()),
            environment,
        )
        .map(Client::foreign)
    }
    pub fn verify_empty(&self) -> Result<()> {
        let server = self.server()?;
        if !server.running()? {
            return Ok(());
        }
        if server.server_pid()? != Some(self.identity.pid)
            || NativeProcessInspector.inspect(self.identity.pid)?.identity != self.identity
        {
            return Err(Error::IdentityChanged);
        }
        let remaining = sessions(&server)?;
        if !remaining.is_empty() {
            return Err(Error::Invalid(
                "recorded managed sessions have not been closed or a new session appeared",
            ));
        }
        Ok(())
    }
    pub fn finish(&self) -> Result<()> {
        self.verify_empty()?;
        let server = self.server()?;
        if !server.running()? {
            return Ok(());
        }
        server.0.invoke(vec![
            "if-shell".into(),
            "-F".into(),
            format!(
                "#{{&&:#{{==:#{{pid}},{}}},#{{==:#{{server_sessions}},0}}}}",
                self.identity.pid
            ),
            "kill-server".into(),
            "display-message -p teardown-refused".into(),
        ])?;
        if server.running()? {
            return Err(Error::IdentityChanged);
        }
        Ok(())
    }
}
