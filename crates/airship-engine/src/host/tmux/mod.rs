mod hosting;
mod pane_input;
mod read;
mod sessions;
mod stopping;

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
#[path = "../process/stop.rs"]
mod process_stop;
pub use format::{Pane, Session};
pub use process_stop::StopMember;
pub(crate) use process_stop::{ProcessTable, process_absent, tree_absent};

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
impl Error {
    pub fn unproven(&self) -> bool {
        matches!(self, Self::StopUnconfirmed(cause) if process_stop::unproven(cause))
    }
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
    cleanup: Arc<super::probe::Cleanup>,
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
            cleanup: Arc::default(),
        })
    }
    #[cfg(test)]
    pub(crate) fn with_deadline(mut self, deadline: Duration) -> Self {
        self.deadline = deadline;
        self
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
