use crate::host::tmux::{self, HostingManager, RegisteredOwner, Socket};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    fs,
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Launchd,
    Systemd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Register,
    Start,
    Stop,
    Unregister,
}

#[derive(Clone, Debug)]
pub struct OwnedDefinition {
    pub path: PathBuf,
    pub digest: String,
    pub label: String,
    pub uid: u32,
    pub backend: Backend,
}

impl OwnedDefinition {
    pub(crate) fn validate(&self) -> io::Result<()> {
        let metadata = fs::symlink_metadata(&self.path)?;
        let label_valid = match self.backend {
            Backend::Launchd => {
                self.label.starts_with("party.airship.")
                    && self
                        .label
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'.' || byte == b'-')
            }
            Backend::Systemd => {
                ["airship.service", "airship-tmux.service"].contains(&self.label.as_str())
            }
        };
        if !self.path.is_absolute()
            || !metadata.is_file()
            || metadata.file_type().is_symlink()
            || metadata.uid() != self.uid
            || metadata.nlink() != 1
            || metadata.mode() & 0o022 != 0
            || !label_valid
            || metadata.len() > 1024 * 1024
        {
            return Err(io::Error::other("service definition ownership changed"));
        }
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
            .open(&self.path)?;
        let opened = file.metadata()?;
        if opened.dev() != metadata.dev() || opened.ino() != metadata.ino() {
            return Err(io::Error::other("service definition identity changed"));
        }
        let mut bytes = Vec::new();
        file.take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > 1024 * 1024 || digest(&bytes) != self.digest {
            return Err(io::Error::other("service definition ownership changed"));
        }
        Ok(())
    }
}

pub fn digest(bytes: &[u8]) -> String {
    format!(
        "sha256:{}",
        Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    )
}

pub trait CommandRunner: Send + Sync {
    fn run(&self, executable: &Path, arguments: &[OsString]) -> io::Result<()>;
}

pub struct NativeRunner;

impl CommandRunner for NativeRunner {
    fn run(&self, executable: &Path, arguments: &[OsString]) -> io::Result<()> {
        refuse_test_services()?;
        let mut child = Command::new(executable)
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    return if status.success() {
                        Ok(())
                    } else {
                        Err(io::Error::other("native service manager failed"))
                    };
                }
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                result => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(result.err().unwrap_or_else(|| {
                        io::Error::new(io::ErrorKind::TimedOut, "native service manager deadline")
                    }));
                }
            }
        }
    }
}

pub fn refuse_test_services() -> io::Result<()> {
    if std::env::var("AIRSHIP_TEST_NO_SERVICES").is_ok_and(|value| value == "1")
        || std::env::var("AIRSHIP_TEST").is_ok_and(|value| value == "1")
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "native service mutations are disabled in test mode",
        ));
    }
    Ok(())
}

pub struct NativeManager {
    pub definition: OwnedDefinition,
    runner: Arc<dyn CommandRunner>,
}

impl NativeManager {
    pub fn new(definition: OwnedDefinition) -> Self {
        Self {
            definition,
            runner: Arc::new(NativeRunner),
        }
    }

    pub fn with_runner(definition: OwnedDefinition, runner: Arc<dyn CommandRunner>) -> Self {
        Self { definition, runner }
    }

    pub fn apply(&self, action: Action) -> io::Result<()> {
        refuse_test_services()?;
        self.definition.validate()?;
        let (executable, arguments) = self.command(action);
        self.runner.run(&executable, &arguments)
    }

    fn command(&self, action: Action) -> (PathBuf, Vec<OsString>) {
        let definition = &self.definition;
        match definition.backend {
            Backend::Launchd => {
                let domain = format!("gui/{}", definition.uid);
                let service = format!("{domain}/{}", definition.label);
                let args = match action {
                    Action::Register => vec![
                        "bootstrap".into(),
                        domain.into(),
                        definition.path.as_os_str().into(),
                    ],
                    Action::Start => vec!["kickstart".into(), service.into()],
                    Action::Stop | Action::Unregister => vec!["bootout".into(), service.into()],
                };
                ("/bin/launchctl".into(), args)
            }
            Backend::Systemd => {
                let operation = match action {
                    Action::Register => "enable",
                    Action::Start => "start",
                    Action::Stop => "stop",
                    Action::Unregister => "disable",
                };
                (
                    "/usr/bin/systemctl".into(),
                    vec![
                        "--user".into(),
                        operation.into(),
                        definition.label.clone().into(),
                    ],
                )
            }
        }
    }
}

pub struct NativeHostingManager {
    pub manager: NativeManager,
    pub socket: Socket,
    pub owner: RegisteredOwner,
}

impl HostingManager for NativeHostingManager {
    fn request_start(&self, owner: RegisteredOwner, socket: &Socket) -> tmux::Result<()> {
        refuse_test_services().map_err(tmux::Error::Io)?;
        let expected_backend = match owner {
            RegisteredOwner::App | RegisteredOwner::LaunchAgent => Backend::Launchd,
            RegisteredOwner::Systemd => Backend::Systemd,
        };
        let expected_label = match owner {
            RegisteredOwner::App => "party.airship.app.tmux",
            RegisteredOwner::LaunchAgent => "party.airship.tmux",
            RegisteredOwner::Systemd => "airship-tmux.service",
        };
        if self.owner != owner
            || socket != &self.socket
            || self.manager.definition.backend != expected_backend
            || self.manager.definition.label != expected_label
        {
            return Err(tmux::Error::HostingUnavailable);
        }
        self.manager.apply(Action::Start).map_err(tmux::Error::Io)
    }
}

pub fn definition(
    backend: Backend,
    label: &str,
    argv: &[String],
    home: &Path,
) -> io::Result<String> {
    if argv.is_empty()
        || !Path::new(&argv[0]).is_absolute()
        || !home.is_absolute()
        || argv.iter().any(|value| value.chars().any(char::is_control))
        || home
            .to_str()
            .is_none_or(|home| home.chars().any(char::is_control))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid service arguments",
        ));
    }
    match backend {
        Backend::Launchd => {
            if ![
                "party.airship.service",
                "party.airship.tmux",
                "party.airship.app.tmux",
            ]
            .contains(&label)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid service label",
                ));
            }
            let arguments: String = argv
                .iter()
                .map(|value| format!("<string>{}</string>", xml(value)))
                .collect();
            Ok(format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict><key>Label</key><string>{label}</string><key>ProgramArguments</key><array>{arguments}</array><key>EnvironmentVariables</key><dict><key>AIRSHIP_HOME</key><string>{}</string></dict><key>RunAtLoad</key><true/><key>KeepAlive</key><true/><key>AbandonProcessGroup</key><true/></dict></plist>\n",
                xml(&home.to_string_lossy())
            ))
        }
        Backend::Systemd => {
            if !["airship.service", "airship-tmux.service"].contains(&label) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid service label",
                ));
            }
            let arguments = argv
                .iter()
                .map(|value| systemd(value))
                .collect::<Vec<_>>()
                .join(" ");
            Ok(format!(
                "[Unit]\nDescription=Airship service\n\n[Service]\nType=simple\nExecStart={arguments}\nEnvironment={}\nKillMode=process\nRestart=on-failure\n\n[Install]\nWantedBy=default.target\n",
                systemd_environment(&format!("AIRSHIP_HOME={}", home.display()))
            ))
        }
    }
}

fn xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}
fn systemd(value: &str) -> String {
    systemd_environment(value).replace('$', "$$")
}

fn systemd_environment(value: &str) -> String {
    format!(
        "\"{}\"",
        value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Counter(AtomicUsize);
    impl CommandRunner for Counter {
        fn run(&self, _: &Path, _: &[OsString]) -> io::Result<()> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    #[test]
    fn service_definitions_preserve_units_and_escape_arguments() -> io::Result<()> {
        let argv = vec![
            "/fixture/bin/airship".into(),
            "service".into(),
            "run".into(),
            "space <quote> %x $value".into(),
        ];
        let launchd = definition(
            Backend::Launchd,
            "party.airship.service",
            &argv,
            Path::new("/fixture/state"),
        )?;
        assert!(launchd.contains("<key>AbandonProcessGroup</key><true/>"));
        assert!(launchd.contains("space &lt;quote&gt;"));
        let systemd = definition(
            Backend::Systemd,
            "airship.service",
            &argv,
            Path::new("/fixture/state"),
        )?;
        assert!(systemd.contains("KillMode=process"));
        assert!(systemd.contains("%%x $$value"));
        assert!(!systemd.contains("ExecStop="));
        Ok(())
    }

    #[test]
    fn test_mode_refuses_all_native_mutations_before_runner_or_file_access() {
        assert_eq!(
            std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref(),
            Ok("1")
        );
        let runner = Arc::new(Counter(AtomicUsize::new(0)));
        let definition = OwnedDefinition {
            path: "/fixture/missing.service".into(),
            digest: String::new(),
            label: "airship.service".into(),
            uid: 0,
            backend: Backend::Systemd,
        };
        let manager = NativeManager::with_runner(definition, runner.clone());
        for action in [
            Action::Register,
            Action::Start,
            Action::Stop,
            Action::Unregister,
        ] {
            assert_eq!(
                manager.apply(action).err().map(|e| e.kind()),
                Some(io::ErrorKind::PermissionDenied)
            );
        }
        let hosting = NativeHostingManager {
            manager,
            socket: Socket::Name("fixture".into()),
            owner: RegisteredOwner::Systemd,
        };
        assert!(
            hosting
                .request_start(RegisteredOwner::Systemd, &Socket::Name("fixture".into()))
                .is_err()
        );
        assert_eq!(runner.0.load(Ordering::SeqCst), 0);
    }
}

pub trait ServiceManager: Send + Sync {
    fn preflight(&self) -> io::Result<()>;
    fn request(&self, definition: OwnedDefinition, action: Action) -> io::Result<()>;
}
pub struct NativeServiceManager;
impl ServiceManager for NativeServiceManager {
    fn preflight(&self) -> io::Result<()> {
        refuse_test_services()
    }
    fn request(&self, definition: OwnedDefinition, action: Action) -> io::Result<()> {
        NativeManager::new(definition).apply(action)
    }
}

pub fn activate(
    state: &super::State,
    uid: u32,
    manager: &dyn ServiceManager,
    tmux_running: bool,
) -> io::Result<bool> {
    if !state.scheduler {
        return Ok(false);
    }
    manager.preflight()?;
    let mut deferred = false;
    let mut registrations = state
        .outside
        .iter()
        .filter(|r| {
            [
                "party.airship.tmux",
                "party.airship.app.tmux",
                "party.airship.service",
                "airship-tmux.service",
                "airship.service",
            ]
            .contains(&r.label.as_str())
        })
        .collect::<Vec<_>>();
    registrations.sort_by_key(|r| !r.label.contains("tmux"));
    for registration in registrations {
        if registration.label.contains("tmux") && tmux_running {
            deferred = true;
            continue;
        }
        let definition = OwnedDefinition {
            path: registration.path.clone(),
            digest: registration.digest.clone(),
            label: registration.label.clone(),
            uid,
            backend: if cfg!(target_os = "macos") {
                Backend::Launchd
            } else {
                Backend::Systemd
            },
        };
        definition.validate()?;
        manager.request(definition.clone(), Action::Register)?;
        if registration.label == "party.airship.service" || registration.label == "airship.service"
        {
            manager.request(definition, Action::Start)?;
        }
    }
    Ok(deferred)
}
