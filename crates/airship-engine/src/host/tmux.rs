use super::process::{NativeProcessInspector, ProcessIdentity, ProcessInspector};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fmt, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

mod command;
mod format;
mod teardown;
pub use teardown::Teardown;
#[path = "process/stop.rs"]
mod process_stop;
pub use format::{Pane, Session};
pub use process_stop::StopMember;

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    Invalid(&'static str),
    CommandFailed(String),
    DuplicateSession,
    Deadline,
    OutputLimit,
    IdentityChanged,
    StopUnconfirmed(io::Error),
    GateClosed,
    HostingUnavailable,
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) | Self::StopUnconfirmed(e) => e.fmt(f),
            Self::Invalid(e) => f.write_str(e),
            Self::CommandFailed(e) => write!(f, "tmux failed: {e}"),
            other => write!(f, "tmux {other:?}"),
        }
    }
}
impl std::error::Error for Error {}
impl From<io::Error> for Error {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Socket {
    Name(String),
    Path(PathBuf),
}
impl Socket {
    pub fn path(&self, uid: u32, temporary: &Path) -> PathBuf {
        match self {
            Self::Name(name) => temporary.join(format!("tmux-{uid}")).join(name),
            Self::Path(path) => path.clone(),
        }
    }
    fn args(&self) -> Result<[OsString; 2]> {
        match self {
            Self::Name(name)
                if !name.is_empty()
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') =>
            {
                Ok(["-L".into(), name.into()])
            }
            Self::Path(path) if path.is_absolute() => Ok(["-S".into(), path.into()]),
            _ => Err(Error::Invalid("invalid explicit tmux socket")),
        }
    }
}

#[derive(Clone)]
pub struct Client {
    executable: PathBuf,
    socket: Socket,
    environment: BTreeMap<OsString, OsString>,
    deadline: Duration,
    output_limit: usize,
    pool: Arc<tokio::sync::Semaphore>,
    supervisors: Option<super::supervisor::Registry>,
}
impl Client {
    pub fn new(
        executable: PathBuf,
        socket: Socket,
        mut environment: BTreeMap<OsString, OsString>,
    ) -> Result<Self> {
        socket.args()?;
        if !executable.is_absolute() {
            return Err(Error::Invalid("tmux executable must be absolute"));
        }
        let allowed = [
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
        ];
        if environment
            .keys()
            .any(|key| !allowed.iter().any(|allowed| key == allowed))
        {
            return Err(Error::Invalid("tmux environment outside allowlist"));
        }
        if std::env::var_os("AIRSHIP_TEST_NO_SERVICES").as_deref()
            == Some(std::ffi::OsStr::new("1"))
        {
            environment.insert("AIRSHIP_TEST_NO_SERVICES".into(), "1".into());
        }
        Ok(Self {
            executable,
            socket,
            environment,
            deadline: Duration::from_secs(10),
            output_limit: 1024 * 1024,
            pool: Arc::new(tokio::sync::Semaphore::new(4)),
            supervisors: None,
        })
    }
    fn configured_path(&self) -> Result<Option<OsString>> {
        let Some(home) = self.environment.get(std::ffi::OsStr::new("AIRSHIP_HOME")) else {
            return Ok(None);
        };
        let base = self
            .environment
            .get(std::ffi::OsStr::new("PATH"))
            .cloned()
            .unwrap_or_default();
        crate::config::command_path(Path::new(home), &base)
            .map(Some)
            .map_err(|failure| Error::Io(io::Error::other(failure.message)))
    }
    fn command(&self) -> Result<Command> {
        let mut command = Command::new(&self.executable);
        command
            .args(self.socket.args()?)
            .env_clear()
            .envs(&self.environment)
            .stdin(Stdio::null());
        if let Some(path) = self.configured_path()? {
            command.env("PATH", path);
        }
        Ok(command)
    }
    fn invoke(&self, args: Vec<String>) -> Result<String> {
        command::run(self, &args)
    }
    pub fn foreign(self) -> ForeignServer {
        ForeignServer(self)
    }
    pub fn managed(self, hosting: Hosting) -> ManagedServer {
        self.managed_with_hosting(hosting, Arc::new(RefusingHostingManager))
    }
    pub fn managed_with_hosting(
        self,
        hosting: Hosting,
        manager: Arc<dyn HostingManager>,
    ) -> ManagedServer {
        ManagedServer(self, hosting, manager, Arc::new(Mutex::new(None)), None)
    }
}

#[derive(Clone)]
pub struct AdoptedPane {
    server: ForeignServer,
    pane: String,
    unit: String,
    launch: String,
    identity: ProcessIdentity,
}
impl AdoptedPane {
    pub fn release(&self) -> Result<()> {
        let Some(row) = self
            .server
            .panes()?
            .into_iter()
            .find(|row| row.id == self.pane)
        else {
            return Ok(());
        };
        if row.unit != self.unit
            || row.launch != self.launch
            || row.pid != self.identity.pid
            || NativeProcessInspector.inspect_metadata(row.pid)?.identity != self.identity
        {
            return Err(Error::IdentityChanged);
        }
        for key in [
            "@airship_unit",
            "@airship_launch",
            "@airship_host",
            "@airship_origin",
        ] {
            self.server.0.invoke(vec![
                "set-option".into(),
                "-p".into(),
                "-u".into(),
                "-t".into(),
                self.pane.clone(),
                key.into(),
            ])?;
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct ForeignServer(Client);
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
        for _ in 0..10 {
            if !panes
                .iter()
                .any(|pane| pane.dead && pane.exit_status.is_none())
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(30));
            panes = self.pane_snapshot()?;
        }
        if let Some(registry) = &self.0.supervisors {
            panes.extend(registry.panes()?);
        }
        Ok(panes)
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
        if super::supervisor::pane_unit(pane).is_some() {
            let registry = self.0.supervisors.as_ref().ok_or(Error::IdentityChanged)?;
            let receipt = registry.for_pane(pane)?.ok_or(Error::IdentityChanged)?;
            let reply = registry.request(
                &receipt.launch,
                super::supervisor::Request::Capture {
                    lines: 120,
                    escapes,
                    screen_only: true,
                },
            )?;
            return String::from_utf8(reply.bytes)
                .map_err(|_| Error::Invalid("invalid supervisor capture"));
        }
        let mut args = vec!["capture-pane".into(), "-p".into(), "-t".into(), pane.into()];
        if escapes {
            args.push("-e".into());
        }
        self.0.invoke(args)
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
        if super::supervisor::pane_unit(pane).is_some() {
            let registry = self.0.supervisors.as_ref().ok_or(Error::IdentityChanged)?;
            let receipt = registry.for_pane(pane)?.ok_or(Error::IdentityChanged)?;
            let reply = registry.request(
                &receipt.launch,
                super::supervisor::Request::Capture {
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

#[derive(Clone)]
pub struct ManagedServer(
    Client,
    Hosting,
    Arc<dyn HostingManager>,
    Arc<Mutex<Option<HostedBy>>>,
    Option<Adoption>,
);

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Adoption {
    pub socket: Socket,
    pub pane: String,
    pub pane_root: ProcessIdentity,
    pub runtime: ProcessIdentity,
}
impl Adoption {
    fn verify_tree(&self, pane: &Pane, tree: &[ProcessIdentity]) -> Result<()> {
        if pane.id != self.pane
            || pane.pid != self.pane_root.pid
            || pane.dead
            || tree.first() != Some(&self.pane_root)
            || !tree.contains(&self.runtime)
        {
            return Err(Error::IdentityChanged);
        }
        Ok(())
    }
    pub fn verify(&self, pane: &Pane) -> Result<()> {
        self.verify_observed_tree(
            pane,
            crate::observations::process::descendants(&self.pane_root),
        )
    }
    fn verify_observed_tree(
        &self,
        pane: &Pane,
        tree: io::Result<Vec<ProcessIdentity>>,
    ) -> Result<()> {
        self.verify_tree(pane, &tree?)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegisteredOwner {
    App,
    LaunchAgent,
    Systemd,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hosting {
    Unregistered,
    Registered(RegisteredOwner),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostedBy {
    Cli,
    Registered(RegisteredOwner),
}
pub trait HostingManager: Send + Sync {
    fn current_pid(&self, _owner: RegisteredOwner, _socket: &Socket) -> Result<Option<u32>> {
        Err(Error::HostingUnavailable)
    }
    fn ensure_override(&self, _: &Socket) -> Result<Option<HostedBy>> {
        Ok(None)
    }
    fn request_start(&self, owner: RegisteredOwner, socket: &Socket) -> Result<()>;
}
pub struct RefusingHostingManager;
impl HostingManager for RefusingHostingManager {
    fn request_start(&self, _owner: RegisteredOwner, _socket: &Socket) -> Result<()> {
        Err(Error::HostingUnavailable)
    }
}
#[derive(Clone, Debug)]
pub struct OwnedPane {
    pane: String,
    unit: String,
    launch: String,
    identity: ProcessIdentity,
    socket: Socket,
}
impl ManagedServer {
    pub fn with_supervisors(mut self, paths: crate::paths::Paths) -> Self {
        self.0.supervisors = Some(super::supervisor::Registry::new(paths));
        self
    }
    pub fn with_supervisor_registry(mut self, registry: super::supervisor::Registry) -> Self {
        self.0.supervisors = Some(registry);
        self
    }
    fn supervisor(&self, pane: &str) -> Result<Option<(super::supervisor::Registry, String)>> {
        if super::supervisor::pane_unit(pane).is_none() {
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
    pub(crate) fn finish_helper(&self, owned: &OwnedPane) -> Result<()> {
        let row = self
            .read()
            .panes()?
            .into_iter()
            .find(|row| row.id == owned.pane)
            .ok_or(Error::IdentityChanged)?;
        if !row.dead
            && let Err(error) = self.stop(owned)
        {
            // The helper exits by itself once its stream closes, which can beat stop.
            let until = Instant::now() + Duration::from_secs(2);
            while !self
                .read()
                .panes()?
                .iter()
                .any(|row| row.id == owned.pane && row.dead)
            {
                if Instant::now() >= until {
                    return Err(error);
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        }
        self.close_stopped(&owned.pane, &owned.unit, &owned.launch)
    }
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
            registry.request(&id, super::supervisor::Request::Close)?;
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
        let row = self
            .read()
            .panes()?
            .into_iter()
            .find(|row| row.id == pane)
            .ok_or(Error::IdentityChanged)?;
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
            || self.launch_receipt(unit)? != launch
            || NativeProcessInspector
                .inspect_metadata(identity.pid)?
                .identity
                != identity
        {
            return Err(Error::IdentityChanged);
        }
        if super::supervisor::pane_unit(pane).is_some() {
            return Ok(OwnedPane {
                pane: pane.into(),
                unit: unit.into(),
                launch: launch.into(),
                identity,
                socket: self.0.socket.clone(),
            });
        }
        for (key, value) in [("@airship_unit", unit), ("@airship_launch", launch)] {
            self.0.invoke(vec![
                "set-option".into(),
                "-p".into(),
                "-t".into(),
                pane.into(),
                key.into(),
                value.into(),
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
        let row = self
            .read()
            .panes()?
            .into_iter()
            .find(|row| row.id == owned.pane)
            .ok_or(Error::IdentityChanged)?;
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
            || self.launch_receipt(&owned.unit)? != owned.launch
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
                super::supervisor::Request::Input {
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
                super::supervisor::Request::Input {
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
        if self.4.is_some() || super::supervisor::pane_unit(&owned.pane).is_some() {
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
            registry.request(&old_launch, super::supervisor::Request::Close)?;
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
            registry.request(&launch, super::supervisor::Request::Close)?;
            return Ok(());
        }
        self.0
            .invoke(vec!["kill-pane".into(), "-t".into(), pane.into()])
            .map(|_| ())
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
fn token(text: &str) -> Result<()> {
    if text.is_empty()
        || !text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        Err(Error::Invalid("invalid tmux identifier"))
    } else {
        Ok(())
    }
}
fn pane_id(text: &str) -> Result<()> {
    if super::supervisor::pane_unit(text).is_some() {
        return Ok(());
    }
    if text
        .strip_prefix('%')
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
    {
        Ok(())
    } else {
        Err(Error::Invalid("invalid pane id"))
    }
}

#[cfg(test)]
mod tests;

fn literal_arg(text: &str) -> String {
    if let Some(prefix) = text.strip_suffix(';') {
        format!("{prefix}\\;")
    } else {
        text.to_owned()
    }
}

fn exec_args(argv: &[String]) -> Vec<String> {
    ["/bin/sh", "-c", "exec \"$0\" \"$@\""]
        .into_iter()
        .map(str::to_owned)
        .chain(argv.iter().map(|arg| literal_arg(arg)))
        .collect()
}

impl OwnedPane {
    pub(crate) fn process(&self) -> &ProcessIdentity {
        &self.identity
    }
    pub(crate) fn pane(&self) -> &str {
        &self.pane
    }
}

pub(crate) fn stop_helper_children(identity: &ProcessIdentity) -> io::Result<()> {
    process_stop::helper_children(identity)
}

pub fn stop_process_tree(root: &ProcessIdentity, grace: Duration) -> io::Result<()> {
    process_stop::stop_tree(root, grace)
}
